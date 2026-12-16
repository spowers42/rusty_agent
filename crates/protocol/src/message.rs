//! Message types carried in frame bodies.
//!
//! Every message is a JSON object with a `"type"` tag. Unknown fields and
//! unknown types are rejected: the version handshake, not leniency, is how
//! the protocol evolves.
//!
//! There is no "tool call" message. Code runs in the guest and calls tools
//! as plain Python; the only host round trips are the narrow bridges (MCP,
//! sub-agents, decision models), each initiated by code in the guest.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A protocol version number. Bumped on any incompatible change.
pub type Version = u16;

/// Identifies one `Exec` within a session. Chosen by the host, strictly
/// increasing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct ExecId(pub u64);

/// Identifies one bridge call within a session. Chosen by the guest,
/// strictly increasing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct CallId(pub u64);

/// An inclusive range of protocol versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct VersionRange {
    /// Oldest supported version.
    pub min: Version,
    /// Newest supported version.
    pub max: Version,
}

impl VersionRange {
    /// Whether `v` lies in the range.
    #[must_use]
    pub fn contains(self, v: Version) -> bool {
        self.min <= v && v <= self.max
    }
}

/// Body encoding. Only JSON exists today; CBOR may follow behind the
/// handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Encoding {
    /// UTF-8 JSON.
    Json,
}

/// Limits the host enforces, announced in `Hello` so the guest can stay
/// inside them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WireLimits {
    /// Largest frame body either side may send.
    pub max_frame_bytes: u32,
    /// Most bridge calls the guest may have outstanding at once.
    pub max_pending_calls: u32,
}

/// Messages the host sends to the guest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum HostMessage {
    /// First message on every session. The guest answers `Ready` or
    /// `Incompatible`.
    Hello {
        /// Versions the host speaks.
        versions: VersionRange,
        /// Encodings the host accepts, in order of preference.
        encodings: Vec<Encoding>,
        /// Opaque session label, for the guest's logs.
        session_id: String,
        /// Limits the host will enforce.
        limits: WireLimits,
    },
    /// Install tool bundles and generated stub modules before any `Exec`.
    Install {
        /// Content-addressed tool bundles, already mounted read-only in the
        /// guest. The guest verifies each hash before importing.
        bundles: Vec<BundleRef>,
        /// Generated Python modules (MCP servers, sub-agents, decisions).
        stubs: Vec<StubModule>,
    },
    /// Run model-written code in the persistent interpreter.
    Exec {
        /// Host-chosen id, strictly increasing.
        exec_id: ExecId,
        /// Python source.
        code: String,
        /// Wall-clock limit for this execution, in milliseconds.
        timeout_ms: u64,
    },
    /// Answer to an `McpCall`.
    McpResult {
        /// The call being answered.
        call_id: CallId,
        /// What happened.
        outcome: CallOutcome,
    },
    /// Answer to a `SubAgentCall`.
    SubAgentResult {
        /// The call being answered.
        call_id: CallId,
        /// What happened.
        outcome: CallOutcome,
    },
    /// Answer to a `DecisionCall`.
    DecisionResult {
        /// The call being answered.
        call_id: CallId,
        /// What happened.
        outcome: CallOutcome,
    },
    /// Interrupt a running execution. The guest still sends `ExecDone`.
    Cancel {
        /// Execution to interrupt.
        exec_id: ExecId,
    },
    /// Stop the guest. The host force-kills the sandbox after the grace
    /// period.
    Shutdown {
        /// How long the guest has to exit, in milliseconds.
        grace_ms: u64,
    },
}

/// Messages the guest sends to the host. The host treats all of them as
/// hostile input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum GuestMessage {
    /// Handshake accepted.
    Ready {
        /// Chosen version, inside the host's range.
        version: Version,
        /// Chosen encoding, one the host offered.
        encoding: Encoding,
        /// Guest build information.
        guest: GuestInfo,
    },
    /// Handshake refused. The guest exits after sending this.
    Incompatible {
        /// Versions the guest speaks.
        supported: VersionRange,
        /// Human-readable reason.
        reason: String,
    },
    /// Result of `Install`.
    InstallDone {
        /// Set when installation failed; the session is then unusable.
        error: Option<GuestError>,
    },
    /// A chunk of output from the running execution.
    Output {
        /// Execution that produced it.
        exec_id: ExecId,
        /// Which stream.
        stream: Stream,
        /// UTF-8 text; the guest replaces invalid bytes.
        chunk: String,
    },
    /// Code in the guest called an MCP tool through a generated stub.
    McpCall {
        /// Guest-chosen id, strictly increasing.
        call_id: CallId,
        /// Execution the call belongs to.
        exec_id: ExecId,
        /// Configured MCP server name.
        server: String,
        /// Tool name on that server.
        tool: String,
        /// Arguments, validated by the host against the tool's schema.
        args: Map<String, Value>,
    },
    /// Code in the guest called a sub-agent.
    SubAgentCall {
        /// Guest-chosen id, strictly increasing.
        call_id: CallId,
        /// Execution the call belongs to.
        exec_id: ExecId,
        /// Configured sub-agent name.
        agent: String,
        /// Task text.
        task: String,
        /// Extra keyword arguments.
        kwargs: Map<String, Value>,
    },
    /// Code in the guest asked a decision model a question.
    DecisionCall {
        /// Guest-chosen id, strictly increasing.
        call_id: CallId,
        /// Execution the call belongs to.
        exec_id: ExecId,
        /// Decision request, validated by the host's decision layer.
        request: Value,
    },
    /// An execution finished.
    ExecDone {
        /// Execution that finished.
        exec_id: ExecId,
        /// How it ended.
        status: ExecStatus,
        /// Set if `final_answer(...)` was called, even with `None`.
        final_answer: Option<FinalAnswer>,
        /// Error details: set exactly when `status` is not `ok`.
        error: Option<GuestError>,
    },
    /// Liveness signal, sent periodically while the guest is up.
    Heartbeat {
        /// Strictly increasing counter.
        seq: u64,
    },
}

/// Guest build information reported in `Ready`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct GuestInfo {
    /// Shim version.
    pub version: String,
    /// Interpreter, for example `cpython-3.12.8`.
    pub runtime: String,
}

/// A tool bundle the guest must install, identified by content hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BundleRef {
    /// Package name, a Python identifier.
    pub name: String,
    /// Package version.
    pub version: String,
    /// Lowercase hex SHA-256 of the bundle archive.
    pub sha256: String,
}

/// A generated Python module to install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct StubModule {
    /// Dotted module path, for example `mcp.github`.
    pub module: String,
    /// Python source.
    pub source: String,
}

/// The value code passed to `final_answer(...)`.
///
/// Wrapped so that `final_answer(None)` (`{"value": null}`) stays distinct
/// from never calling it (`null`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct FinalAnswer {
    /// The answer, as JSON.
    pub value: Value,
}

/// Output stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Stream {
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
}

/// How an execution ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ExecStatus {
    /// Ran to completion.
    Ok,
    /// Raised an exception, or failed to parse.
    Error,
    /// Hit its `timeout_ms`.
    Timeout,
    /// Stopped by `Cancel`.
    Cancelled,
}

/// An error raised in the guest, reported back to the model as an
/// observation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct GuestError {
    /// Exception type, for example `SyntaxError`.
    pub kind: String,
    /// Exception message.
    pub message: String,
    /// Formatted traceback, if any.
    pub traceback: Option<String>,
}

/// Result of a bridge call, as returned to the guest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum CallOutcome {
    /// The call succeeded.
    Ok {
        /// Returned value.
        value: Value,
    },
    /// The call failed. The guest raises this as a Python exception.
    Err {
        /// Why.
        error: BridgeError,
    },
}

/// Why a bridge call failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BridgeError {
    /// Machine-readable category.
    pub code: BridgeErrorCode,
    /// Human-readable detail, safe to show the model.
    pub message: String,
}

/// Categories of bridge failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum BridgeErrorCode {
    /// Arguments failed validation.
    InvalidArguments,
    /// Policy forbids the call; the message names the missing grant.
    Denied,
    /// No such server, tool, agent or question.
    NotFound,
    /// A quota or budget is exhausted.
    LimitExceeded,
    /// The upstream service failed.
    Upstream,
    /// The execution was cancelled while the call was in flight.
    Cancelled,
}
