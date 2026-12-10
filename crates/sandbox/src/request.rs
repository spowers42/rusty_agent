use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{ResourceLimits, SandboxError};

/// A file placed in the sandbox working directory before the command starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputFile {
    /// Path relative to the working directory.
    pub path: PathBuf,
    /// File contents.
    pub contents: Vec<u8>,
}

/// One command to run in a fresh, isolated environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionRequest {
    /// Program and arguments, passed as argv without a shell.
    pub command: Vec<String>,
    /// Bytes written to the command's stdin, which is then closed.
    pub stdin: Option<Vec<u8>>,
    /// Environment variables. Nothing from the host is inherited.
    pub env: BTreeMap<String, String>,
    /// Files written into the working directory before the run.
    pub files: Vec<InputFile>,
    /// Paths, relative to the working directory, collected after the run.
    pub artifact_paths: Vec<PathBuf>,
    /// Limits enforced on the run.
    pub limits: ResourceLimits,
}

impl ExecutionRequest {
    /// A request for `command` with no input and default limits.
    pub fn new<I, S>(command: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            command: command.into_iter().map(Into::into).collect(),
            stdin: None,
            env: BTreeMap::new(),
            files: Vec::new(),
            artifact_paths: Vec::new(),
            limits: ResourceLimits::default(),
        }
    }

    /// Check the request before it reaches a backend.
    ///
    /// # Errors
    ///
    /// Returns [`SandboxError::InvalidRequest`] if the command is empty, an
    /// environment variable name is malformed, a file or artifact path is
    /// absolute or escapes the working directory, or a limit is invalid.
    pub fn validate(&self) -> Result<(), SandboxError> {
        if self.command.first().is_none_or(String::is_empty) {
            return Err(SandboxError::InvalidRequest("command is empty".into()));
        }
        if self.command.iter().any(|a| a.contains('\0')) {
            return Err(SandboxError::InvalidRequest(
                "command contains a NUL byte".into(),
            ));
        }
        for (key, value) in &self.env {
            let key_ok = !key.is_empty()
                && !key.starts_with(|c: char| c.is_ascii_digit())
                && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !key_ok || value.contains('\0') {
                return Err(SandboxError::InvalidRequest(format!(
                    "invalid environment variable {key:?}"
                )));
            }
        }
        for file in &self.files {
            check_relative(&file.path)?;
        }
        for path in &self.artifact_paths {
            check_relative(path)?;
        }
        self.limits.validate()
    }
}

/// Reject paths that are absolute or could leave the working directory.
fn check_relative(path: &Path) -> Result<(), SandboxError> {
    let mut components = path.components().peekable();
    if components.peek().is_none() {
        return Err(SandboxError::InvalidRequest("empty path".into()));
    }
    if components.all(|c| matches!(c, Component::Normal(_) | Component::CurDir)) {
        Ok(())
    } else {
        Err(SandboxError::InvalidRequest(format!(
            "path {} must be relative and stay inside the working directory",
            path.display()
        )))
    }
}

/// How the workload ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "value")]
pub enum ExitStatus {
    /// The process exited with this code.
    Exited(i32),
    /// The process was killed by this signal.
    Signaled(i32),
    /// The wall-clock limit was reached and the workload was killed.
    TimedOut,
    /// The memory limit was reached and the workload was killed.
    OutOfMemory,
}

impl ExitStatus {
    /// True only for a clean exit with code 0.
    pub fn success(self) -> bool {
        self == Self::Exited(0)
    }
}

/// A file collected from the sandbox after the run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    /// Path relative to the working directory, as requested.
    pub path: PathBuf,
    /// File contents.
    pub contents: Vec<u8>,
}

/// Everything observed from one execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionOutput {
    /// How the workload ended.
    pub status: ExitStatus,
    /// Captured stdout, at most `max_output_bytes` long.
    pub stdout: Vec<u8>,
    /// Captured stderr, at most `max_output_bytes` long.
    pub stderr: Vec<u8>,
    /// True if stdout was cut at the limit.
    pub stdout_truncated: bool,
    /// True if stderr was cut at the limit.
    pub stderr_truncated: bool,
    /// Requested artifacts that existed after the run. Missing ones are skipped.
    pub artifacts: Vec<Artifact>,
    /// Wall-clock time of the run.
    pub duration: Duration,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_request() {
        let mut req = ExecutionRequest::new(["python3", "-c", "print(1)"]);
        req.env.insert("PYTHONUNBUFFERED".into(), "1".into());
        req.files.push(InputFile {
            path: "src/main.py".into(),
            contents: b"x".to_vec(),
        });
        req.artifact_paths.push("./out/result.json".into());
        req.validate().unwrap();
    }

    #[test]
    fn rejects_empty_command() {
        assert!(
            ExecutionRequest::new(Vec::<String>::new())
                .validate()
                .is_err()
        );
        assert!(ExecutionRequest::new([""]).validate().is_err());
    }

    #[test]
    fn rejects_bad_env() {
        for key in ["", "1ABC", "A-B", "A=B"] {
            let mut req = ExecutionRequest::new(["true"]);
            req.env.insert(key.into(), "v".into());
            assert!(req.validate().is_err(), "{key:?} should be rejected");
        }
    }

    #[test]
    fn rejects_escaping_paths() {
        for path in ["/etc/passwd", "../x", "a/../../x", ""] {
            let mut req = ExecutionRequest::new(["true"]);
            req.artifact_paths.push(path.into());
            assert!(req.validate().is_err(), "{path:?} should be rejected");
        }
    }

    #[test]
    fn only_zero_exit_is_success() {
        assert!(ExitStatus::Exited(0).success());
        assert!(!ExitStatus::Exited(1).success());
        assert!(!ExitStatus::TimedOut.success());
        assert!(!ExitStatus::OutOfMemory.success());
    }
}
