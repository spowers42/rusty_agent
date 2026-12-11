//! Sandboxed execution interface for `rusty_agent`.
//!
//! Everything an agent runs (generated code, tool binaries) goes through an
//! [`Executor`]. Executors are expected to isolate the workload outside the
//! agent process, in a container or a microVM, and to enforce the
//! [`ResourceLimits`] attached to every [`ExecutionRequest`].
//!
//! Defaults are deliberately restrictive: no network, one CPU, 512 MiB of
//! memory, a 30 second wall clock, and bounded output.

mod error;
mod limits;
mod request;

pub use error::SandboxError;
pub use limits::{NetworkPolicy, ResourceLimits};
pub use request::{Artifact, ExecutionOutput, ExecutionRequest, ExitStatus, InputFile};

use async_trait::async_trait;

/// How strongly a backend isolates the workload from the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsolationLevel {
    /// Linux container sharing the host kernel (Docker, Podman).
    Container,
    /// Container with a user-space kernel (for example gVisor).
    SandboxedContainer,
    /// Hardware-virtualised microVM with its own kernel (for example Firecracker).
    MicroVm,
}

/// What a backend can enforce. Callers use this to refuse a backend that
/// cannot honour the policy they need, instead of silently degrading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capabilities {
    /// Isolation boundary the backend provides.
    pub isolation: IsolationLevel,
    /// Whether [`NetworkPolicy::AllowList`] can be enforced.
    pub network_allow_list: bool,
}

/// A backend that runs an [`ExecutionRequest`] in isolation.
///
/// Implementations must:
/// - call [`ExecutionRequest::validate`] (or equivalent) before doing work;
/// - enforce every field of [`ResourceLimits`] or return
///   [`SandboxError::Unsupported`];
/// - report a timeout or out-of-memory kill through [`ExitStatus`], not as an
///   error, because those are outcomes of the workload rather than failures of
///   the sandbox;
/// - clean up any container or VM they create, including on cancellation.
#[async_trait]
pub trait Executor: Send + Sync {
    /// Short, stable backend name, for logs and metrics.
    fn name(&self) -> &str;

    /// What this backend can enforce.
    fn capabilities(&self) -> Capabilities;

    /// Run the request to completion and collect its output.
    async fn execute(&self, request: ExecutionRequest) -> Result<ExecutionOutput, SandboxError>;
}
