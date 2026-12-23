//! Core of `rusty_agent`: agent configuration and the error type that ties
//! models, tools and sandboxes together.
//!
//! `rusty_agent` is a code-writing agent only. Each step, the model writes
//! code; the code runs in a sandbox, where tools (and MCP servers, in code
//! mode) are importable functions. There is no structured tool-calling mode
//! and no fallback to one.
//!
//! [`Agent::run`] is the loop: build the prompt, call the model, extract
//! exactly one code block ([`extract_code`]), run it in the guest over the
//! wire protocol, and feed what it printed back as the next observation,
//! until the code calls `final_answer(...)` or the step budget runs out.

mod agent;
mod extract;

use rusty_agent_sandbox::ResourceLimits;
use thiserror::Error;

pub use agent::{Agent, RunOutcome, SYSTEM_PROMPT, Step, StopReason};
pub use extract::{ExtractError, extract_code};
pub use rusty_agent_protocol as protocol;

pub use rusty_agent_models as models;
pub use rusty_agent_sandbox as sandbox;
pub use rusty_agent_tools as tools;

/// Settings for one agent run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentConfig {
    /// Most think/act steps before the run is stopped. Replies without a
    /// usable code block count as steps.
    pub max_steps: u32,
    /// Limits for every sandboxed execution in the run. `wall_time` is the
    /// timeout of each `exec`.
    pub execution_limits: ResourceLimits,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            max_steps: 20,
            execution_limits: ResourceLimits::default(),
        }
    }
}

/// Anything that can stop an agent run.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum AgentError {
    /// The model call failed.
    #[error(transparent)]
    Model(#[from] rusty_agent_models::ModelError),
    /// A tool definition is invalid.
    #[error(transparent)]
    Tool(#[from] rusty_agent_tools::ToolError),
    /// The sandbox failed (not the workload inside it).
    #[error(transparent)]
    Sandbox(#[from] rusty_agent_sandbox::SandboxError),
    /// The guest broke the wire protocol; the session is closed.
    #[error("guest protocol violation: {0}")]
    Protocol(#[from] rusty_agent_protocol::Violation),
    /// The host side misused the session. This is a bug in the loop.
    #[error("host protocol misuse: {0}")]
    Usage(#[from] rusty_agent_protocol::UsageError),
    /// The channel to the guest failed.
    #[error(transparent)]
    Transport(#[from] rusty_agent_protocol::TransportError),
    /// The guest closed the channel mid-run.
    #[error("guest closed the session unexpectedly")]
    GuestClosed,
    /// The guest sent a valid message the loop did not expect here.
    #[error("unexpected guest event: {0}")]
    UnexpectedEvent(String),
    /// The configuration cannot be run.
    #[error("invalid agent configuration: {0}")]
    InvalidConfig(&'static str),
    /// The protocol limits cannot be enforced.
    #[error(transparent)]
    Limits(#[from] rusty_agent_protocol::InvalidLimits),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_offline() {
        let cfg = AgentConfig::default();
        assert_eq!(
            cfg.execution_limits.network,
            sandbox::NetworkPolicy::Disabled
        );
        cfg.execution_limits.validate().unwrap();
    }

    #[test]
    fn errors_convert() {
        let err: AgentError = sandbox::SandboxError::Unavailable("no daemon".into()).into();
        assert!(matches!(err, AgentError::Sandbox(_)));
        assert_eq!(err.to_string(), "sandbox backend unavailable: no daemon");
    }
}
