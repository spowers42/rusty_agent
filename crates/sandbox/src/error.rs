use thiserror::Error;

/// Failures of the sandbox itself, as opposed to the workload it ran.
///
/// A workload that exits non-zero, times out or runs out of memory is a
/// successful execution with a non-success [`crate::ExitStatus`].
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum SandboxError {
    /// The request is malformed or violates policy, and was never started.
    #[error("invalid execution request: {0}")]
    InvalidRequest(String),
    /// The backend cannot enforce something the request asks for.
    #[error("unsupported by this backend: {0}")]
    Unsupported(String),
    /// The backend is not reachable (daemon down, binary missing, no KVM).
    #[error("sandbox backend unavailable: {0}")]
    Unavailable(String),
    /// The backend failed while setting up, running or tearing down.
    #[error("sandbox backend error: {0}")]
    Backend(String),
}
