//! An in-process stand-in for the `ra-guest` shim.
//!
//! [`FakeGuest`] implements [`Transport`], so host code drives it exactly as
//! it would drive a real sandbox: it sends frames and reads frames back. The
//! guest answers synchronously, so tests are deterministic and need no
//! threads, containers or Python.

use std::collections::VecDeque;
use std::io;

use rusty_agent_protocol::{
    ExecStatus, FinalAnswer, GuestError, GuestInfo, GuestMessage, HostMessage, Limits,
    PROTOCOL_VERSION, Stream, Transport, TransportError, VersionRange, codec,
};
use serde_json::Value;

/// What one fake execution produces.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExecResult {
    /// Chunks written to stdout, in order.
    pub stdout: Vec<String>,
    /// Chunks written to stderr, in order.
    pub stderr: Vec<String>,
    /// Set if the code called `final_answer(...)`.
    pub final_answer: Option<Value>,
    /// Set if the code raised.
    pub error: Option<GuestError>,
}

impl ExecResult {
    /// Code that printed `text`.
    #[must_use]
    pub fn printed(text: impl Into<String>) -> Self {
        Self {
            stdout: vec![text.into()],
            ..Self::default()
        }
    }

    /// Code that called `final_answer(value)`.
    #[must_use]
    pub fn answered(value: Value) -> Self {
        Self {
            final_answer: Some(value),
            ..Self::default()
        }
    }

    /// Code that raised `kind: message`.
    #[must_use]
    pub fn raised(kind: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            error: Some(GuestError {
                kind: kind.into(),
                message: message.into(),
                traceback: None,
            }),
            ..Self::default()
        }
    }
}

type Handler = Box<dyn FnMut(&str) -> ExecResult + Send>;

/// A fake guest that speaks the real wire protocol.
///
/// Every `Exec` is passed to a handler that decides what the code "did".
/// [`FakeGuest::toy`] uses [`toy_interpreter`]; [`FakeGuest::with_handler`]
/// takes any closure.
pub struct FakeGuest {
    handler: Handler,
    outbox: VecDeque<Vec<u8>>,
    received: Vec<HostMessage>,
    supported: VersionRange,
    max_frame_bytes: u32,
    shut_down: bool,
}

impl std::fmt::Debug for FakeGuest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeGuest")
            .field("queued_frames", &self.outbox.len())
            .field("received", &self.received.len())
            .field("shut_down", &self.shut_down)
            .finish_non_exhaustive()
    }
}

impl FakeGuest {
    /// A guest that runs code through `handler`.
    pub fn with_handler(handler: impl FnMut(&str) -> ExecResult + Send + 'static) -> Self {
        Self {
            handler: Box::new(handler),
            outbox: VecDeque::new(),
            received: Vec::new(),
            supported: VersionRange {
                min: PROTOCOL_VERSION,
                max: PROTOCOL_VERSION,
            },
            max_frame_bytes: Limits::default().max_frame_bytes,
            shut_down: false,
        }
    }

    /// A guest that runs code through [`toy_interpreter`].
    #[must_use]
    pub fn toy() -> Self {
        Self::with_handler(toy_interpreter)
    }

    /// Pretend to speak only `supported`, to test handshake failures.
    #[must_use]
    pub fn speaking(mut self, supported: VersionRange) -> Self {
        self.supported = supported;
        self
    }

    /// Every message the host has sent, in order.
    #[must_use]
    pub fn received(&self) -> &[HostMessage] {
        &self.received
    }

    /// Code of every `Exec` received, in order.
    #[must_use]
    pub fn executed(&self) -> Vec<&str> {
        self.received
            .iter()
            .filter_map(|m| match m {
                HostMessage::Exec { code, .. } => Some(code.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Whether the host sent `Shutdown`.
    #[must_use]
    pub fn is_shut_down(&self) -> bool {
        self.shut_down
    }

    fn reply(&mut self, msg: &GuestMessage) -> Result<(), TransportError> {
        let body = codec::encode_body(msg).map_err(invalid)?;
        self.outbox.push_back(body);
        Ok(())
    }

    fn handle(&mut self, msg: &HostMessage) -> Result<(), TransportError> {
        match msg {
            HostMessage::Hello {
                versions, limits, ..
            } => {
                self.max_frame_bytes = limits.max_frame_bytes;
                let common = versions.max.min(self.supported.max);
                if common >= versions.min.max(self.supported.min) {
                    self.reply(&GuestMessage::Ready {
                        version: common,
                        encoding: rusty_agent_protocol::Encoding::Json,
                        guest: GuestInfo {
                            version: concat!("testkit-", env!("CARGO_PKG_VERSION")).into(),
                            runtime: "fake".into(),
                        },
                    })
                } else {
                    self.reply(&GuestMessage::Incompatible {
                        supported: self.supported,
                        reason: "no common protocol version".into(),
                    })
                }
            }
            HostMessage::Install { .. } => self.reply(&GuestMessage::InstallDone { error: None }),
            HostMessage::Exec { exec_id, code, .. } => {
                let result = (self.handler)(code);
                for (stream, chunks) in [
                    (Stream::Stdout, &result.stdout),
                    (Stream::Stderr, &result.stderr),
                ] {
                    for chunk in chunks {
                        self.reply(&GuestMessage::Output {
                            exec_id: *exec_id,
                            stream,
                            chunk: chunk.clone(),
                        })?;
                    }
                }
                let status = if result.error.is_some() {
                    ExecStatus::Error
                } else {
                    ExecStatus::Ok
                };
                self.reply(&GuestMessage::ExecDone {
                    exec_id: *exec_id,
                    status,
                    final_answer: result.final_answer.map(|value| FinalAnswer { value }),
                    error: result.error,
                })
            }
            HostMessage::Shutdown { .. } => {
                self.shut_down = true;
                Ok(())
            }
            // Executions finish synchronously, so there is nothing to cancel,
            // and this guest never makes bridge calls.
            _ => Ok(()),
        }
    }
}

fn invalid(e: impl std::fmt::Display) -> TransportError {
    TransportError::Io(io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
}

impl Transport for FakeGuest {
    fn send(&mut self, body: &[u8]) -> Result<(), TransportError> {
        rusty_agent_protocol::frame::check_len(body.len() as u64, self.max_frame_bytes)?;
        let msg: HostMessage = codec::decode(body).map_err(invalid)?;
        msg.validate().map_err(invalid)?;
        self.handle(&msg)?;
        self.received.push(msg);
        Ok(())
    }

    fn recv(&mut self) -> Result<Option<Vec<u8>>, TransportError> {
        match self.outbox.pop_front() {
            Some(frame) => Ok(Some(frame)),
            None if self.shut_down => Ok(None),
            // A real transport would block forever here; fail loudly instead.
            None => Err(TransportError::Io(io::Error::new(
                io::ErrorKind::WouldBlock,
                "fake guest has nothing to send; the host is waiting for a reply that will never come",
            ))),
        }
    }
}

/// A tiny line-based stand-in for Python, enough for scripted runs.
///
/// Each non-blank line that is not a comment must be `print(<literal>)` or
/// `final_answer(<literal>)`. A literal is JSON, or `None`, `True`, `False`,
/// or a single-quoted string without escapes. Anything else raises
/// `NameError` or `SyntaxError`, which lets tests exercise the error path.
#[must_use]
pub fn toy_interpreter(code: &str) -> ExecResult {
    let mut out = ExecResult::default();
    for line in code.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((func, rest)) = line.split_once('(') else {
            return ExecResult {
                error: Some(error("NameError", format!("name {line:?} is not defined"))),
                ..out
            };
        };
        let Some(arg) = rest.strip_suffix(')') else {
            return ExecResult {
                error: Some(error("SyntaxError", "'(' was never closed")),
                ..out
            };
        };
        let Some(value) = literal(arg.trim()) else {
            return ExecResult {
                error: Some(error("SyntaxError", format!("unsupported literal {arg:?}"))),
                ..out
            };
        };
        match func.trim() {
            "print" => out.stdout.push(match value {
                Value::String(s) => s + "\n",
                Value::Null => "None\n".into(),
                other => format!("{other}\n"),
            }),
            "final_answer" => out.final_answer = Some(value),
            other => {
                return ExecResult {
                    error: Some(error("NameError", format!("name {other:?} is not defined"))),
                    ..out
                };
            }
        }
    }
    out
}

fn error(kind: &str, message: impl Into<String>) -> GuestError {
    GuestError {
        kind: kind.into(),
        message: message.into(),
        traceback: None,
    }
}

fn literal(s: &str) -> Option<Value> {
    match s {
        "None" => Some(Value::Null),
        "True" => Some(Value::Bool(true)),
        "False" => Some(Value::Bool(false)),
        _ => {
            if let Some(inner) = s.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) {
                (!inner.contains(['\'', '\\'])).then(|| Value::String(inner.into()))
            } else {
                serde_json::from_str(s).ok()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use rusty_agent_protocol::{GuestEvent, HostSession, Violation};
    use serde_json::json;

    use super::*;

    fn send(guest: &mut FakeGuest, msg: &HostMessage) {
        guest.send(&codec::encode_body(msg).unwrap()).unwrap();
    }

    fn next(guest: &mut FakeGuest, session: &mut HostSession) -> Result<GuestEvent, Violation> {
        let frame = guest.recv().unwrap().unwrap();
        session.receive_frame(&frame, Instant::now())
    }

    #[test]
    fn toy_interpreter_handles_prints_answers_and_errors() {
        let r = toy_interpreter("# hi\nprint('a')\nprint(2)\nfinal_answer({\"x\": [1, None]})");
        assert_eq!(r.stdout, vec!["a\n", "2\n"]);
        // Nested literals are JSON only, so Python's None inside one is a syntax error.
        assert_eq!(r.error.unwrap().kind, "SyntaxError");
        let r = toy_interpreter("final_answer({\"x\": [1, null]})");
        assert_eq!(r.final_answer, Some(json!({"x": [1, null]})));
        assert_eq!(
            toy_interpreter("final_answer(None)").final_answer,
            Some(Value::Null)
        );
        assert_eq!(toy_interpreter("x = 1").error.unwrap().kind, "NameError");
        assert_eq!(
            toy_interpreter("print(1").error.unwrap().kind,
            "SyntaxError"
        );
        let r = toy_interpreter("print('before')\nopen('/etc/passwd')");
        assert_eq!(r.stdout, vec!["before\n"]);
        assert_eq!(r.error.unwrap().kind, "NameError");
    }

    #[test]
    fn drives_a_real_host_session() {
        let now = Instant::now();
        let mut session = HostSession::new(Limits::default(), now).unwrap();
        let mut guest = FakeGuest::toy();

        let hello = session.hello("t").unwrap();
        send(&mut guest, &hello);
        assert!(matches!(
            next(&mut guest, &mut session),
            Ok(GuestEvent::Ready { .. })
        ));

        let (id, exec) = session
            .exec("print('hi')\nfinal_answer(42)", Duration::from_secs(1))
            .unwrap();
        send(&mut guest, &exec);
        assert!(matches!(
            next(&mut guest, &mut session),
            Ok(GuestEvent::Output { ref chunk, .. }) if chunk == "hi\n"
        ));
        match next(&mut guest, &mut session).unwrap() {
            GuestEvent::ExecDone {
                exec_id,
                status,
                final_answer,
                ..
            } => {
                assert_eq!(exec_id, id);
                assert_eq!(status, ExecStatus::Ok);
                assert_eq!(final_answer.unwrap().value, json!(42));
            }
            other => panic!("{other:?}"),
        }

        let bye = session.shutdown(Duration::from_secs(1));
        send(&mut guest, &bye);
        assert!(guest.recv().unwrap().is_none());
        assert!(guest.is_shut_down());
        assert_eq!(guest.executed(), vec!["print('hi')\nfinal_answer(42)"]);
    }

    #[test]
    fn refuses_incompatible_versions() {
        let now = Instant::now();
        let mut session = HostSession::new(Limits::default(), now).unwrap();
        let mut guest = FakeGuest::toy().speaking(VersionRange { min: 90, max: 99 });
        let hello = session.hello("t").unwrap();
        send(&mut guest, &hello);
        assert!(matches!(
            next(&mut guest, &mut session),
            Err(Violation::Incompatible { .. })
        ));
    }

    #[test]
    fn waiting_on_a_silent_guest_fails_instead_of_hanging() {
        let mut guest = FakeGuest::toy();
        assert!(matches!(guest.recv(), Err(TransportError::Io(_))));
    }
}
