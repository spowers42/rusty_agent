//! Core of `rusty_agent`: agent configuration and the error type that ties
//! models, tools and sandboxes together.
//!
//! `rusty_agent` is a code-writing agent only. Each step, the model writes
//! code; the code runs in a sandbox, where tools (and MCP servers, in code
//! mode) are importable functions. There is no structured tool-calling mode
//! and no fallback to one.
//!
//! The agent loop itself lands in a follow-up; this crate fixes the shared
//! vocabulary first.

use rusty_agent_sandbox::ResourceLimits;
use thiserror::Error;

pub use rusty_agent_models as models;
pub use rusty_agent_sandbox as sandbox;
pub use rusty_agent_tools as tools;

/// Settings for one agent run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentConfig {
    /// Most think/act steps before the run is stopped.
    pub max_steps: u32,
    /// Limits for every sandboxed execution in the run.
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
    /// The run hit `max_steps` without a final answer.
    #[error("agent stopped after {0} steps without a final answer")]
    MaxStepsReached(u32),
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
