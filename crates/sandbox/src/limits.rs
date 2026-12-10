use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::SandboxError;

/// Outbound network access granted to a workload.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "mode", content = "hosts")]
pub enum NetworkPolicy {
    /// No network interfaces besides loopback. The default.
    #[default]
    Disabled,
    /// Egress only to the listed host names (exact match, no wildcards).
    AllowList(Vec<String>),
}

/// Hard limits applied to a single execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceLimits {
    /// CPU quota in thousandths of a core (1000 = one full core).
    pub cpu_millicores: u32,
    /// Memory ceiling in bytes, swap included.
    pub memory_bytes: u64,
    /// Wall-clock limit after which the workload is killed.
    pub wall_time: Duration,
    /// Maximum number of processes and threads.
    pub max_pids: u32,
    /// Bytes kept from each of stdout and stderr; the rest is dropped.
    pub max_output_bytes: u64,
    /// Outbound network access.
    pub network: NetworkPolicy,
}

impl ResourceLimits {
    /// Smallest memory ceiling accepted, to catch unit mistakes.
    pub const MIN_MEMORY_BYTES: u64 = 4 * 1024 * 1024;

    /// Check that every limit is usable.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError::InvalidRequest`] if a limit is zero, the memory
    /// ceiling is below [`Self::MIN_MEMORY_BYTES`], or an allow-listed host is
    /// empty or not a plain host name.
    pub fn validate(&self) -> Result<(), SandboxError> {
        let invalid = |msg: &str| Err(SandboxError::InvalidRequest(msg.to_owned()));
        if self.cpu_millicores == 0 {
            return invalid("cpu_millicores must be greater than zero");
        }
        if self.memory_bytes < Self::MIN_MEMORY_BYTES {
            return invalid("memory_bytes is below the 4 MiB minimum");
        }
        if self.wall_time.is_zero() {
            return invalid("wall_time must be greater than zero");
        }
        if self.max_pids == 0 {
            return invalid("max_pids must be greater than zero");
        }
        if self.max_output_bytes == 0 {
            return invalid("max_output_bytes must be greater than zero");
        }
        if let NetworkPolicy::AllowList(hosts) = &self.network {
            for host in hosts {
                let ok = !host.is_empty()
                    && host
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
                if !ok {
                    return Err(SandboxError::InvalidRequest(format!(
                        "invalid allow-listed host {host:?}"
                    )));
                }
            }
        }
        Ok(())
    }
}

impl Default for ResourceLimits {
    /// Restrictive defaults: 1 CPU, 512 MiB, 30 s, 64 processes, 1 MiB of
    /// output per stream, no network.
    fn default() -> Self {
        Self {
            cpu_millicores: 1000,
            memory_bytes: 512 * 1024 * 1024,
            wall_time: Duration::from_secs(30),
            max_pids: 64,
            max_output_bytes: 1024 * 1024,
            network: NetworkPolicy::Disabled,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_and_offline() {
        let limits = ResourceLimits::default();
        limits.validate().unwrap();
        assert_eq!(limits.network, NetworkPolicy::Disabled);
    }

    #[test]
    fn rejects_zero_limits() {
        for limits in [
            ResourceLimits {
                cpu_millicores: 0,
                ..Default::default()
            },
            ResourceLimits {
                memory_bytes: 1024,
                ..Default::default()
            },
            ResourceLimits {
                wall_time: Duration::ZERO,
                ..Default::default()
            },
            ResourceLimits {
                max_pids: 0,
                ..Default::default()
            },
            ResourceLimits {
                max_output_bytes: 0,
                ..Default::default()
            },
        ] {
            assert!(limits.validate().is_err(), "{limits:?} should be rejected");
        }
    }

    #[test]
    fn rejects_malformed_hosts() {
        for host in ["", "https://example.com", "a b", "*.example.com"] {
            let limits = ResourceLimits {
                network: NetworkPolicy::AllowList(vec![host.into()]),
                ..Default::default()
            };
            assert!(limits.validate().is_err(), "{host:?} should be rejected");
        }
        let ok = ResourceLimits {
            network: NetworkPolicy::AllowList(vec!["pypi.org".into()]),
            ..Default::default()
        };
        ok.validate().unwrap();
    }

    #[test]
    fn network_policy_serde_shape() {
        let json = serde_json::to_string(&NetworkPolicy::AllowList(vec!["a.io".into()])).unwrap();
        assert_eq!(json, r#"{"mode":"allow_list","hosts":["a.io"]}"#);
        let json = serde_json::to_string(&NetworkPolicy::Disabled).unwrap();
        assert_eq!(json, r#"{"mode":"disabled"}"#);
    }
}
