//! Stateless checks on message contents: names, hashes, module paths.
//!
//! Serde already enforces shape. These checks enforce what shape cannot:
//! that names are short and drawn from a safe alphabet before they reach
//! logs, policy lookups or file paths.

use crate::message::{BundleRef, ExecStatus, GuestMessage, HostMessage, StubModule};

/// Longest identifier accepted (server, agent, package and module names).
pub const MAX_IDENT_LEN: usize = 64;
/// Longest MCP tool name accepted, as in the MCP specification.
pub const MAX_TOOL_NAME_LEN: usize = 128;

/// A field that failed validation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid {field}: {reason}")]
pub struct InvalidField {
    /// Which field.
    pub field: &'static str,
    /// What was wrong with it. Never echoes the hostile value in full.
    pub reason: &'static str,
}

fn invalid(field: &'static str, reason: &'static str) -> InvalidField {
    InvalidField { field, reason }
}

/// A Python identifier in ASCII: `[A-Za-z_][A-Za-z0-9_]*`, at most
/// [`MAX_IDENT_LEN`] bytes.
#[must_use]
pub fn is_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && s.len() <= MAX_IDENT_LEN
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// An MCP tool name: 1 to [`MAX_TOOL_NAME_LEN`] of `[A-Za-z0-9_.-]`.
#[must_use]
pub fn is_tool_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_TOOL_NAME_LEN
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// A dotted path of identifiers, for example `mcp.github`.
#[must_use]
pub fn is_module_path(s: &str) -> bool {
    s.len() <= 4 * MAX_IDENT_LEN && s.split('.').all(is_identifier)
}

/// 64 lowercase hex digits.
#[must_use]
pub fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn check(ok: bool, field: &'static str, reason: &'static str) -> Result<(), InvalidField> {
    if ok {
        Ok(())
    } else {
        Err(invalid(field, reason))
    }
}

fn check_kwargs(kwargs: &serde_json::Map<String, serde_json::Value>) -> Result<(), InvalidField> {
    check(
        kwargs.keys().all(|k| is_identifier(k)),
        "kwargs",
        "keys must be Python identifiers",
    )
}

impl GuestMessage {
    /// Check names and identifiers in a message from the guest.
    ///
    /// # Errors
    ///
    /// The first field that fails.
    pub fn validate(&self) -> Result<(), InvalidField> {
        match self {
            Self::McpCall { server, tool, .. } => {
                check(
                    is_identifier(server),
                    "server",
                    "must be a Python identifier",
                )?;
                check(
                    is_tool_name(tool),
                    "tool",
                    "must match [A-Za-z0-9_.-]{1,128}",
                )
            }
            Self::SubAgentCall { agent, kwargs, .. } => {
                check(is_identifier(agent), "agent", "must be a Python identifier")?;
                check_kwargs(kwargs)
            }
            Self::ExecDone { status, error, .. } => check(
                (*status == ExecStatus::Ok) == error.is_none(),
                "exec_done.error",
                "must be set exactly when status is not ok",
            ),
            Self::Incompatible { supported, .. } => {
                check(supported.min <= supported.max, "supported", "min > max")
            }
            _ => Ok(()),
        }
    }
}

impl BundleRef {
    /// Check the package name and hash.
    ///
    /// # Errors
    ///
    /// The first field that fails.
    pub fn validate(&self) -> Result<(), InvalidField> {
        check(
            is_identifier(&self.name),
            "bundle.name",
            "must be a Python identifier",
        )?;
        check(
            !self.version.is_empty()
                && self.version.len() <= MAX_IDENT_LEN
                && self
                    .version
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '_')),
            "bundle.version",
            "must be a short version string",
        )?;
        check(
            is_sha256_hex(&self.sha256),
            "bundle.sha256",
            "must be 64 lowercase hex digits",
        )
    }
}

impl StubModule {
    /// Check the module path.
    ///
    /// # Errors
    ///
    /// If the path is not a dotted path of identifiers.
    pub fn validate(&self) -> Result<(), InvalidField> {
        check(
            is_module_path(&self.module),
            "stub.module",
            "must be a dotted path of Python identifiers",
        )
    }
}

impl HostMessage {
    /// Check a message the host is about to send. The guest runs the same
    /// check on receipt, so a bad message fails here, close to its cause.
    ///
    /// # Errors
    ///
    /// The first field that fails.
    pub fn validate(&self) -> Result<(), InvalidField> {
        match self {
            Self::Hello {
                versions,
                encodings,
                ..
            } => {
                check(versions.min <= versions.max, "versions", "min > max")?;
                check(!encodings.is_empty(), "encodings", "must not be empty")
            }
            Self::Install { bundles, stubs } => {
                bundles.iter().try_for_each(BundleRef::validate)?;
                stubs.iter().try_for_each(StubModule::validate)
            }
            Self::Exec { timeout_ms, .. } => {
                check(*timeout_ms > 0, "timeout_ms", "must be greater than zero")
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers() {
        for ok in ["a", "_x", "github", "Tool_2"] {
            assert!(is_identifier(ok), "{ok}");
        }
        for bad in ["", "2a", "a-b", "a.b", "../x", "ä", &"a".repeat(65)] {
            assert!(!is_identifier(bad), "{bad}");
        }
    }

    #[test]
    fn tool_names() {
        assert!(is_tool_name("create-issue.v2"));
        assert!(!is_tool_name("a b"));
        assert!(!is_tool_name("a/b"));
        assert!(!is_tool_name(""));
    }

    #[test]
    fn module_paths() {
        assert!(is_module_path("mcp.github"));
        assert!(!is_module_path("mcp..github"));
        assert!(!is_module_path("../etc"));
        assert!(!is_module_path(""));
    }

    #[test]
    fn exec_done_status_and_error_agree() {
        let msg = |status, error: Option<crate::GuestError>| GuestMessage::ExecDone {
            exec_id: crate::ExecId(1),
            status,
            final_answer: None,
            error,
        };
        let err = || {
            Some(crate::GuestError {
                kind: "ValueError".into(),
                message: String::new(),
                traceback: None,
            })
        };
        assert!(msg(ExecStatus::Ok, None).validate().is_ok());
        assert!(msg(ExecStatus::Timeout, err()).validate().is_ok());
        assert!(msg(ExecStatus::Ok, err()).validate().is_err());
        assert!(msg(ExecStatus::Error, None).validate().is_err());
        assert!(msg(ExecStatus::Cancelled, None).validate().is_err());
    }

    #[test]
    fn hashes() {
        assert!(is_sha256_hex(&"ab".repeat(32)));
        assert!(!is_sha256_hex(&"AB".repeat(32)));
        assert!(!is_sha256_hex("ab"));
    }
}
