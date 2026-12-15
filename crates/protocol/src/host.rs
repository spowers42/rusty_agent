//! Host-side session state machine.
//!
//! [`HostSession`] is sans-IO. It builds the messages the host sends and
//! checks every message the guest sends against the session's state: the
//! handshake, which execution is running, which bridge calls are pending,
//! and the rate and output limits. Any violation closes the session for
//! good; the caller should then kill the sandbox.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use thiserror::Error;

use crate::codec::{CodecError, decode};
use crate::message::{
    BundleRef, CallId, CallOutcome, Encoding, ExecId, ExecStatus, FinalAnswer, GuestError,
    GuestInfo, GuestMessage, HostMessage, Stream, StubModule, Version, VersionRange,
};
use crate::rate::RateLimiter;
use crate::validate::InvalidField;
use crate::{InvalidLimits, Limits, SUPPORTED_VERSIONS};

/// Which bridge a call went through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeKind {
    /// MCP in code mode.
    Mcp,
    /// Sub-agent.
    SubAgent,
    /// Decision model.
    Decision,
}

/// A bridge call the host must serve, then answer with
/// [`HostSession::answer`].
#[derive(Debug, Clone, PartialEq)]
pub enum BridgeRequest {
    /// Call `tool` on MCP server `server`.
    Mcp {
        /// Server name.
        server: String,
        /// Tool name.
        tool: String,
        /// Arguments, not yet validated against the tool's schema.
        args: Map<String, Value>,
    },
    /// Run sub-agent `agent`.
    SubAgent {
        /// Sub-agent name.
        agent: String,
        /// Task text.
        task: String,
        /// Extra keyword arguments.
        kwargs: Map<String, Value>,
    },
    /// Ask a decision model.
    Decision {
        /// Request, not yet validated.
        request: Value,
    },
}

impl BridgeRequest {
    /// Which bridge serves this request.
    #[must_use]
    pub fn kind(&self) -> BridgeKind {
        match self {
            Self::Mcp { .. } => BridgeKind::Mcp,
            Self::SubAgent { .. } => BridgeKind::SubAgent,
            Self::Decision { .. } => BridgeKind::Decision,
        }
    }
}

/// A checked message from the guest.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum GuestEvent {
    /// Handshake complete; the session is ready for `Install` or `Exec`.
    Ready {
        /// Negotiated version.
        version: Version,
        /// Guest build information.
        guest: GuestInfo,
    },
    /// `Install` finished. On error the session is closed.
    Installed(Result<(), GuestError>),
    /// Output from the running execution, already capped.
    Output {
        /// Execution.
        exec_id: ExecId,
        /// Stream.
        stream: Stream,
        /// Text kept after the per-execution cap. Empty once the cap is hit.
        chunk: String,
        /// Whether bytes were dropped from this chunk.
        truncated: bool,
    },
    /// Code in the guest made a bridge call.
    BridgeCall {
        /// Id to answer with.
        call_id: CallId,
        /// Execution that made it.
        exec_id: ExecId,
        /// What it asks for.
        request: BridgeRequest,
    },
    /// The running execution finished.
    ExecDone {
        /// Execution.
        exec_id: ExecId,
        /// How it ended.
        status: ExecStatus,
        /// Set if `final_answer(...)` was called.
        final_answer: Option<FinalAnswer>,
        /// Error details.
        error: Option<GuestError>,
        /// Calls still pending when it ended. Their answers are no longer
        /// accepted; the host should abandon them.
        abandoned_calls: Vec<CallId>,
    },
    /// Liveness signal.
    Heartbeat,
}

/// The guest broke the protocol. The session is closed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum Violation {
    /// Bad frame or malformed body.
    #[error(transparent)]
    Codec(#[from] CodecError),
    /// A field failed validation.
    #[error(transparent)]
    Invalid(#[from] InvalidField),
    /// The guest sent frames or bytes faster than allowed.
    #[error("guest exceeded the frame or byte rate limit")]
    RateLimited,
    /// A message arrived that the current state does not allow.
    #[error("unexpected {message} while {state}")]
    Unexpected {
        /// Message type.
        message: &'static str,
        /// Session state.
        state: &'static str,
    },
    /// A message named an execution that is not running.
    #[error("{0:?} is not the running execution")]
    WrongExec(ExecId),
    /// A call id was not greater than the previous one.
    #[error("call id {0:?} is not strictly increasing")]
    CallIdReused(CallId),
    /// Too many bridge calls outstanding.
    #[error("more than {0} pending bridge calls")]
    TooManyPendingCalls(u32),
    /// A heartbeat sequence number went backwards.
    #[error("heartbeat sequence is not strictly increasing")]
    HeartbeatReplayed,
    /// The guest picked a version the host did not offer.
    #[error("guest chose version {chosen}, host offered {offered:?}")]
    VersionMismatch {
        /// Version the guest chose.
        chosen: Version,
        /// What the host offered.
        offered: VersionRange,
    },
    /// The guest picked an encoding the host did not offer.
    #[error("guest chose an encoding the host did not offer")]
    EncodingNotOffered,
    /// The guest refused the handshake.
    #[error("guest is incompatible (speaks {supported:?}): {reason}")]
    Incompatible {
        /// Versions the guest speaks.
        supported: VersionRange,
        /// Guest's reason, truncated.
        reason: String,
    },
    /// The session already closed.
    #[error("session is closed")]
    Closed,
}

/// The host asked for something the session's state does not allow. The
/// session is unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum UsageError {
    /// Wrong state for this action.
    #[error("cannot {action} while {state}")]
    WrongState {
        /// What was attempted.
        action: &'static str,
        /// Session state.
        state: &'static str,
    },
    /// No pending call with this id, for example because its execution
    /// ended.
    #[error("no pending call {0:?}")]
    UnknownCall(CallId),
    /// The message would fail the guest's validation.
    #[error(transparent)]
    Invalid(#[from] InvalidField),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    New,
    AwaitingReady,
    Idle,
    Installing,
    Executing(ExecId),
    Closed,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            Self::New => "before hello",
            Self::AwaitingReady => "awaiting ready",
            Self::Idle => "idle",
            Self::Installing => "installing",
            Self::Executing(_) => "executing",
            Self::Closed => "closed",
        }
    }
}

const MAX_REASON_LEN: usize = 256;

/// Host side of one session. See the [module docs](self).
#[derive(Debug)]
pub struct HostSession {
    limits: Limits,
    state: State,
    rate: RateLimiter,
    byte_rate: RateLimiter,
    next_exec: u64,
    last_call: Option<CallId>,
    pending: BTreeMap<CallId, BridgeKind>,
    last_heartbeat: Option<u64>,
    last_seen: Instant,
    output_bytes: u64,
}

impl HostSession {
    /// A new session that will enforce `limits`.
    ///
    /// # Errors
    ///
    /// [`InvalidLimits`] if a limit is zero or the frame cap is above
    /// [`crate::MAX_FRAME_BYTES_CEILING`].
    pub fn new(limits: Limits, now: Instant) -> Result<Self, InvalidLimits> {
        limits.validate()?;
        Ok(Self {
            rate: RateLimiter::new(limits.max_frames_per_sec, limits.frame_burst, now),
            byte_rate: RateLimiter::new(
                limits.max_bytes_per_sec,
                limits.max_bytes_per_sec.max(limits.max_frame_bytes),
                now,
            ),
            limits,
            state: State::New,
            next_exec: 1,
            last_call: None,
            pending: BTreeMap::new(),
            last_heartbeat: None,
            last_seen: now,
            output_bytes: 0,
        })
    }

    /// Limits in force.
    #[must_use]
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Whether the session has closed, by shutdown or violation.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.state == State::Closed
    }

    /// The running execution, if any.
    #[must_use]
    pub fn running(&self) -> Option<ExecId> {
        match self.state {
            State::Executing(id) => Some(id),
            _ => None,
        }
    }

    /// Time since the last valid frame from the guest. Callers compare this
    /// to their heartbeat timeout.
    #[must_use]
    pub fn silent_for(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.last_seen)
    }

    fn wrong_state(&self, action: &'static str) -> UsageError {
        UsageError::WrongState {
            action,
            state: self.state.name(),
        }
    }

    /// Open the handshake.
    ///
    /// # Errors
    ///
    /// [`UsageError::WrongState`] unless this is the first message.
    pub fn hello(&mut self, session_id: impl Into<String>) -> Result<HostMessage, UsageError> {
        if self.state != State::New {
            return Err(self.wrong_state("send hello"));
        }
        self.state = State::AwaitingReady;
        Ok(HostMessage::Hello {
            versions: SUPPORTED_VERSIONS,
            encodings: vec![Encoding::Json],
            session_id: session_id.into(),
            limits: self.limits.wire(),
        })
    }

    /// Install tool bundles and stubs.
    ///
    /// # Errors
    ///
    /// [`UsageError::WrongState`] unless idle; [`UsageError::Invalid`] for a
    /// bad name or hash.
    pub fn install(
        &mut self,
        bundles: Vec<BundleRef>,
        stubs: Vec<StubModule>,
    ) -> Result<HostMessage, UsageError> {
        if self.state != State::Idle {
            return Err(self.wrong_state("install"));
        }
        let msg = HostMessage::Install { bundles, stubs };
        msg.validate()?;
        self.state = State::Installing;
        Ok(msg)
    }

    /// Start an execution.
    ///
    /// # Errors
    ///
    /// [`UsageError::WrongState`] unless idle; [`UsageError::Invalid`] for a
    /// zero timeout.
    pub fn exec(
        &mut self,
        code: impl Into<String>,
        timeout: Duration,
    ) -> Result<(ExecId, HostMessage), UsageError> {
        if self.state != State::Idle {
            return Err(self.wrong_state("exec"));
        }
        let exec_id = ExecId(self.next_exec);
        let msg = HostMessage::Exec {
            exec_id,
            code: code.into(),
            timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
        };
        msg.validate()?;
        self.next_exec += 1;
        self.output_bytes = 0;
        self.state = State::Executing(exec_id);
        Ok((exec_id, msg))
    }

    /// Interrupt the running execution. The guest still sends `ExecDone`.
    ///
    /// # Errors
    ///
    /// [`UsageError::WrongState`] if nothing is running.
    pub fn cancel(&mut self) -> Result<HostMessage, UsageError> {
        match self.state {
            State::Executing(exec_id) => Ok(HostMessage::Cancel { exec_id }),
            _ => Err(self.wrong_state("cancel")),
        }
    }

    /// Answer a pending bridge call.
    ///
    /// # Errors
    ///
    /// [`UsageError::UnknownCall`] if the call is not pending, for example
    /// because its execution already ended.
    pub fn answer(
        &mut self,
        call_id: CallId,
        outcome: CallOutcome,
    ) -> Result<HostMessage, UsageError> {
        let kind = self
            .pending
            .remove(&call_id)
            .ok_or(UsageError::UnknownCall(call_id))?;
        Ok(match kind {
            BridgeKind::Mcp => HostMessage::McpResult { call_id, outcome },
            BridgeKind::SubAgent => HostMessage::SubAgentResult { call_id, outcome },
            BridgeKind::Decision => HostMessage::DecisionResult { call_id, outcome },
        })
    }

    /// Ask the guest to exit and close the session.
    pub fn shutdown(&mut self, grace: Duration) -> HostMessage {
        self.close();
        HostMessage::Shutdown {
            grace_ms: u64::try_from(grace.as_millis()).unwrap_or(u64::MAX),
        }
    }

    fn close(&mut self) {
        self.state = State::Closed;
        self.pending.clear();
    }

    /// Decode, validate and apply one frame body from the guest.
    ///
    /// # Errors
    ///
    /// Any [`Violation`]; the session is closed afterwards.
    pub fn receive_frame(&mut self, body: &[u8], now: Instant) -> Result<GuestEvent, Violation> {
        if self.state == State::Closed {
            return Err(Violation::Closed);
        }
        let within_rate =
            self.rate.try_acquire(now) && self.byte_rate.try_acquire_n(body.len() as u64, now);
        let result = if within_rate {
            decode::<GuestMessage>(body)
                .map_err(Violation::from)
                .and_then(|msg| self.apply(msg))
        } else {
            Err(Violation::RateLimited)
        };
        self.settle(result, now)
    }

    /// Validate and apply an already-decoded message. Prefer
    /// [`Self::receive_frame`], which also enforces the rate limit.
    ///
    /// # Errors
    ///
    /// Any [`Violation`]; the session is closed afterwards.
    pub fn receive(&mut self, msg: GuestMessage, now: Instant) -> Result<GuestEvent, Violation> {
        if self.state == State::Closed {
            return Err(Violation::Closed);
        }
        let result = self.apply(msg);
        self.settle(result, now)
    }

    fn settle(
        &mut self,
        result: Result<GuestEvent, Violation>,
        now: Instant,
    ) -> Result<GuestEvent, Violation> {
        match &result {
            Ok(_) => self.last_seen = now,
            Err(_) => self.close(),
        }
        result
    }

    fn unexpected(&self, msg: &GuestMessage) -> Violation {
        Violation::Unexpected {
            message: message_name(msg),
            state: self.state.name(),
        }
    }

    fn apply(&mut self, msg: GuestMessage) -> Result<GuestEvent, Violation> {
        msg.validate()?;
        match (self.state, msg) {
            (
                State::AwaitingReady,
                GuestMessage::Ready {
                    version,
                    encoding,
                    guest,
                },
            ) => {
                if !SUPPORTED_VERSIONS.contains(version) {
                    return Err(Violation::VersionMismatch {
                        chosen: version,
                        offered: SUPPORTED_VERSIONS,
                    });
                }
                if encoding != Encoding::Json {
                    return Err(Violation::EncodingNotOffered);
                }
                self.state = State::Idle;
                Ok(GuestEvent::Ready { version, guest })
            }
            (State::AwaitingReady, GuestMessage::Incompatible { supported, reason }) => {
                Err(Violation::Incompatible {
                    supported,
                    reason: truncate(&reason, MAX_REASON_LEN).0.to_owned(),
                })
            }
            (State::Installing, GuestMessage::InstallDone { error }) => {
                if error.is_some() {
                    self.close();
                } else {
                    self.state = State::Idle;
                }
                Ok(GuestEvent::Installed(error.map_or(Ok(()), Err)))
            }
            (
                State::Executing(running),
                GuestMessage::Output {
                    exec_id,
                    stream,
                    chunk,
                },
            ) => {
                check_exec(running, exec_id)?;
                Ok(self.cap_output(exec_id, stream, &chunk))
            }
            (
                State::Executing(running),
                msg @ (GuestMessage::McpCall { .. }
                | GuestMessage::SubAgentCall { .. }
                | GuestMessage::DecisionCall { .. }),
            ) => self.bridge_call(running, msg),
            (
                State::Executing(running),
                GuestMessage::ExecDone {
                    exec_id,
                    status,
                    final_answer,
                    error,
                },
            ) => {
                check_exec(running, exec_id)?;
                let abandoned_calls = std::mem::take(&mut self.pending).into_keys().collect();
                self.state = State::Idle;
                Ok(GuestEvent::ExecDone {
                    exec_id,
                    status,
                    final_answer,
                    error,
                    abandoned_calls,
                })
            }
            (
                State::Idle | State::Installing | State::Executing(_),
                GuestMessage::Heartbeat { seq },
            ) => {
                if self.last_heartbeat.is_some_and(|last| seq <= last) {
                    return Err(Violation::HeartbeatReplayed);
                }
                self.last_heartbeat = Some(seq);
                Ok(GuestEvent::Heartbeat)
            }
            (_, msg) => Err(self.unexpected(&msg)),
        }
    }

    fn bridge_call(&mut self, running: ExecId, msg: GuestMessage) -> Result<GuestEvent, Violation> {
        let (call_id, exec_id, request) = match msg {
            GuestMessage::McpCall {
                call_id,
                exec_id,
                server,
                tool,
                args,
            } => (call_id, exec_id, BridgeRequest::Mcp { server, tool, args }),
            GuestMessage::SubAgentCall {
                call_id,
                exec_id,
                agent,
                task,
                kwargs,
            } => (
                call_id,
                exec_id,
                BridgeRequest::SubAgent {
                    agent,
                    task,
                    kwargs,
                },
            ),
            GuestMessage::DecisionCall {
                call_id,
                exec_id,
                request,
            } => (call_id, exec_id, BridgeRequest::Decision { request }),
            other => return Err(self.unexpected(&other)),
        };
        check_exec(running, exec_id)?;
        if self.last_call.is_some_and(|last| call_id <= last) {
            return Err(Violation::CallIdReused(call_id));
        }
        if self.pending.len() >= self.limits.max_pending_calls as usize {
            return Err(Violation::TooManyPendingCalls(
                self.limits.max_pending_calls,
            ));
        }
        self.last_call = Some(call_id);
        self.pending.insert(call_id, request.kind());
        Ok(GuestEvent::BridgeCall {
            call_id,
            exec_id,
            request,
        })
    }

    fn cap_output(&mut self, exec_id: ExecId, stream: Stream, chunk: &str) -> GuestEvent {
        let room = self
            .limits
            .max_output_bytes_per_exec
            .saturating_sub(self.output_bytes);
        let room = usize::try_from(room).unwrap_or(usize::MAX);
        let (kept, truncated) = truncate(chunk, room);
        self.output_bytes += kept.len() as u64;
        GuestEvent::Output {
            exec_id,
            stream,
            chunk: kept.to_owned(),
            truncated,
        }
    }
}

fn check_exec(running: ExecId, got: ExecId) -> Result<(), Violation> {
    if running == got {
        Ok(())
    } else {
        Err(Violation::WrongExec(got))
    }
}

/// The longest prefix of `s` that fits in `max` bytes on a char boundary.
fn truncate(s: &str, max: usize) -> (&str, bool) {
    if s.len() <= max {
        return (s, false);
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    (&s[..end], true)
}

fn message_name(msg: &GuestMessage) -> &'static str {
    match msg {
        GuestMessage::Ready { .. } => "ready",
        GuestMessage::Incompatible { .. } => "incompatible",
        GuestMessage::InstallDone { .. } => "install_done",
        GuestMessage::Output { .. } => "output",
        GuestMessage::McpCall { .. } => "mcp_call",
        GuestMessage::SubAgentCall { .. } => "sub_agent_call",
        GuestMessage::DecisionCall { .. } => "decision_call",
        GuestMessage::ExecDone { .. } => "exec_done",
        GuestMessage::Heartbeat { .. } => "heartbeat",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::GuestInfo;
    use serde_json::json;

    fn ready() -> GuestMessage {
        GuestMessage::Ready {
            version: 1,
            encoding: Encoding::Json,
            guest: GuestInfo {
                version: "0.1.0".into(),
                runtime: "cpython-3.12".into(),
            },
        }
    }

    fn started() -> (HostSession, Instant) {
        let now = Instant::now();
        let mut s = HostSession::new(Limits::default(), now).unwrap();
        s.hello("s1").unwrap();
        assert!(matches!(
            s.receive(ready(), now),
            Ok(GuestEvent::Ready { .. })
        ));
        (s, now)
    }

    fn mcp_call(call: u64, exec: u64) -> GuestMessage {
        GuestMessage::McpCall {
            call_id: CallId(call),
            exec_id: ExecId(exec),
            server: "github".into(),
            tool: "create_issue".into(),
            args: Map::new(),
        }
    }

    fn done(exec: u64) -> GuestMessage {
        GuestMessage::ExecDone {
            exec_id: ExecId(exec),
            status: ExecStatus::Ok,
            final_answer: Some(FinalAnswer { value: json!(42) }),
            error: None,
        }
    }

    #[test]
    fn full_exec_with_bridge_call() {
        let (mut s, now) = started();
        let (id, msg) = s.exec("print(1)", Duration::from_secs(5)).unwrap();
        assert!(matches!(
            msg,
            HostMessage::Exec {
                timeout_ms: 5000,
                ..
            }
        ));
        assert_eq!(s.running(), Some(id));

        let ev = s.receive(mcp_call(1, id.0), now).unwrap();
        assert!(matches!(
            ev,
            GuestEvent::BridgeCall {
                call_id: CallId(1),
                ..
            }
        ));
        let answer = s
            .answer(
                CallId(1),
                CallOutcome::Ok {
                    value: json!({"n": 1}),
                },
            )
            .unwrap();
        assert!(matches!(answer, HostMessage::McpResult { .. }));
        assert_eq!(
            s.answer(CallId(1), CallOutcome::Ok { value: json!(null) }),
            Err(UsageError::UnknownCall(CallId(1)))
        );

        let ev = s.receive(done(id.0), now).unwrap();
        assert!(
            matches!(ev, GuestEvent::ExecDone { ref abandoned_calls, .. } if abandoned_calls.is_empty())
        );
        assert_eq!(s.running(), None);
        // Ids keep increasing across executions.
        let (id2, _) = s.exec("x", Duration::from_secs(1)).unwrap();
        assert!(id2 > id);
    }

    #[test]
    fn rejects_messages_before_ready() {
        let now = Instant::now();
        let mut s = HostSession::new(Limits::default(), now).unwrap();
        s.hello("s").unwrap();
        assert!(matches!(
            s.receive(done(1), now),
            Err(Violation::Unexpected { .. })
        ));
        assert!(s.is_closed());
        assert_eq!(s.receive(ready(), now), Err(Violation::Closed));
    }

    #[test]
    fn handshake_fails_closed_on_version_mismatch() {
        let now = Instant::now();
        let mut s = HostSession::new(Limits::default(), now).unwrap();
        s.hello("s").unwrap();
        let mut msg = ready();
        if let GuestMessage::Ready { version, .. } = &mut msg {
            *version = 99;
        }
        assert!(matches!(
            s.receive(msg, now),
            Err(Violation::VersionMismatch { chosen: 99, .. })
        ));
        assert!(s.is_closed());
    }

    #[test]
    fn incompatible_guest_closes() {
        let now = Instant::now();
        let mut s = HostSession::new(Limits::default(), now).unwrap();
        s.hello("s").unwrap();
        let err = s
            .receive(
                GuestMessage::Incompatible {
                    supported: VersionRange { min: 7, max: 9 },
                    reason: "x".repeat(10_000),
                },
                now,
            )
            .unwrap_err();
        match err {
            Violation::Incompatible { reason, .. } => assert_eq!(reason.len(), MAX_REASON_LEN),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn rejects_wrong_exec_and_reused_call_ids() {
        let (mut s, now) = started();
        let (id, _) = s.exec("x", Duration::from_secs(1)).unwrap();
        assert_eq!(
            s.receive(mcp_call(1, id.0 + 1), now),
            Err(Violation::WrongExec(ExecId(id.0 + 1)))
        );

        let (mut s, now) = started();
        let (id, _) = s.exec("x", Duration::from_secs(1)).unwrap();
        s.receive(mcp_call(5, id.0), now).unwrap();
        assert_eq!(
            s.receive(mcp_call(5, id.0), now),
            Err(Violation::CallIdReused(CallId(5)))
        );
    }

    #[test]
    fn caps_pending_calls() {
        let now = Instant::now();
        let mut s = HostSession::new(
            Limits {
                max_pending_calls: 2,
                ..Limits::default()
            },
            now,
        )
        .unwrap();
        s.hello("s").unwrap();
        s.receive(ready(), now).unwrap();
        let (id, _) = s.exec("x", Duration::from_secs(1)).unwrap();
        s.receive(mcp_call(1, id.0), now).unwrap();
        s.receive(mcp_call(2, id.0), now).unwrap();
        assert_eq!(
            s.receive(mcp_call(3, id.0), now),
            Err(Violation::TooManyPendingCalls(2))
        );
    }

    #[test]
    fn exec_done_abandons_pending_calls() {
        let (mut s, now) = started();
        let (id, _) = s.exec("x", Duration::from_secs(1)).unwrap();
        s.receive(mcp_call(1, id.0), now).unwrap();
        let ev = s.receive(done(id.0), now).unwrap();
        assert!(
            matches!(ev, GuestEvent::ExecDone { ref abandoned_calls, .. } if abandoned_calls == &[CallId(1)])
        );
        assert_eq!(
            s.answer(CallId(1), CallOutcome::Ok { value: json!(1) }),
            Err(UsageError::UnknownCall(CallId(1)))
        );
    }

    #[test]
    fn caps_output_per_exec_on_char_boundary() {
        let now = Instant::now();
        let mut s = HostSession::new(
            Limits {
                max_output_bytes_per_exec: 5,
                ..Limits::default()
            },
            now,
        )
        .unwrap();
        s.hello("s").unwrap();
        s.receive(ready(), now).unwrap();
        let (id, _) = s.exec("x", Duration::from_secs(1)).unwrap();
        let out = |chunk: &str| GuestMessage::Output {
            exec_id: id,
            stream: Stream::Stdout,
            chunk: chunk.into(),
        };
        let GuestEvent::Output {
            chunk, truncated, ..
        } = s.receive(out("abcé"), now).unwrap()
        else {
            panic!()
        };
        assert_eq!((chunk.as_str(), truncated), ("abcé", false));
        let GuestEvent::Output {
            chunk, truncated, ..
        } = s.receive(out("éx"), now).unwrap()
        else {
            panic!()
        };
        assert_eq!((chunk.as_str(), truncated), ("", true));
    }

    #[test]
    fn rate_limits_frames() {
        let now = Instant::now();
        let mut s = HostSession::new(
            Limits {
                max_frames_per_sec: 1,
                frame_burst: 2,
                ..Limits::default()
            },
            now,
        )
        .unwrap();
        s.hello("s").unwrap();
        let ready = crate::codec::encode_body(&ready()).unwrap();
        let hb = crate::codec::encode_body(&GuestMessage::Heartbeat { seq: 1 }).unwrap();
        s.receive_frame(&ready, now).unwrap();
        s.receive_frame(&hb, now).unwrap();
        assert_eq!(s.receive_frame(&hb, now), Err(Violation::RateLimited));
    }

    #[test]
    fn rate_limits_bytes() {
        let now = Instant::now();
        let mut s = HostSession::new(
            Limits {
                max_frame_bytes: 256,
                max_bytes_per_sec: 256,
                ..Limits::default()
            },
            now,
        )
        .unwrap();
        s.hello("s").unwrap();
        s.receive_frame(&crate::codec::encode_body(&ready()).unwrap(), now)
            .unwrap();
        // Frames are well under the frame-rate limit, so only bytes can stop them.
        let mut result = Ok(GuestEvent::Heartbeat);
        let mut seq = 0;
        while result.is_ok() {
            seq += 1;
            assert!(seq < 256, "byte limit never applied");
            let hb = crate::codec::encode_body(&GuestMessage::Heartbeat { seq }).unwrap();
            result = s.receive_frame(&hb, now);
        }
        assert_eq!(result, Err(Violation::RateLimited));
    }

    #[test]
    fn heartbeats_must_increase() {
        let (mut s, now) = started();
        s.receive(GuestMessage::Heartbeat { seq: 3 }, now).unwrap();
        assert_eq!(
            s.receive(GuestMessage::Heartbeat { seq: 3 }, now),
            Err(Violation::HeartbeatReplayed)
        );
    }

    #[test]
    fn host_misuse_is_reported_not_applied() {
        let now = Instant::now();
        let mut s = HostSession::new(Limits::default(), now).unwrap();
        assert!(s.exec("x", Duration::from_secs(1)).is_err());
        s.hello("s").unwrap();
        assert!(s.hello("s").is_err());
        s.receive(ready(), now).unwrap();
        assert!(s.cancel().is_err());
        assert!(matches!(
            s.exec("x", Duration::ZERO),
            Err(UsageError::Invalid(_))
        ));
        assert!(matches!(
            s.install(
                vec![BundleRef {
                    name: "../evil".into(),
                    version: "1".into(),
                    sha256: "0".repeat(64),
                }],
                vec![]
            ),
            Err(UsageError::Invalid(_))
        ));
        // Still idle and usable.
        s.exec("x", Duration::from_secs(1)).unwrap();
        assert!(s.cancel().is_ok());
    }

    #[test]
    fn install_failure_closes_session() {
        let (mut s, now) = started();
        s.install(vec![], vec![]).unwrap();
        let ev = s
            .receive(
                GuestMessage::InstallDone {
                    error: Some(GuestError {
                        kind: "HashMismatch".into(),
                        message: "bad".into(),
                        traceback: None,
                    }),
                },
                now,
            )
            .unwrap();
        assert!(matches!(ev, GuestEvent::Installed(Err(_))));
        assert!(s.is_closed());
    }
}
