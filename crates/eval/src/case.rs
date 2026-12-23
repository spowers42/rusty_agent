//! Eval cases and how they are stored.
//!
//! A case file is JSON Lines: one case per line, blank lines ignored.
//!
//! ```json
//! {"id": "multiply", "task": "What is 6 * 7?", "checks": [{"answer_equals": 42}, {"max_steps": 3}]}
//! ```

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use rusty_agent_core::StopReason;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// One eval case: a task and what a good run looks like.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    /// Stable identifier, unique within a suite. Used in reports and to find
    /// fixtures.
    pub id: String,
    /// The task given to the agent.
    pub task: String,
    /// Every check must pass for a trial to pass.
    pub checks: Vec<Check>,
    /// Trials to run. Defaults to 1 until the trial statistics land.
    #[serde(default = "one")]
    pub trials: u32,
}

fn one() -> u32 {
    1
}

/// Something a run must satisfy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum Check {
    /// The final answer equals this JSON value exactly.
    AnswerEquals(Value),
    /// The final answer is a string containing this text.
    AnswerContains(String),
    /// The run stopped for this reason.
    Stopped(StopReason),
    /// The run took at most this many steps.
    MaxSteps(usize),
    /// No execution in the run raised an error.
    NoExecErrors,
}

/// A case file could not be loaded.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum CaseError {
    /// The file could not be read.
    #[error("cannot read {path}: {source}")]
    Io {
        /// File.
        path: PathBuf,
        /// Cause.
        source: std::io::Error,
    },
    /// A line is not a valid case.
    #[error("{path}:{line}: {message}")]
    Invalid {
        /// File.
        path: PathBuf,
        /// 1-based line number.
        line: usize,
        /// What is wrong.
        message: String,
    },
}

/// Parse a JSON Lines case file's contents. `path` is only used in errors.
///
/// # Errors
///
/// [`CaseError::Invalid`] for a malformed line, an empty id, task or check
/// list, zero trials, or a duplicate id.
pub fn parse_cases(path: &Path, contents: &str) -> Result<Vec<Case>, CaseError> {
    let mut cases: Vec<Case> = Vec::new();
    let mut ids = BTreeSet::new();
    for (i, line) in contents.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let invalid = |message: String| CaseError::Invalid {
            path: path.to_owned(),
            line: i + 1,
            message,
        };
        let case: Case = serde_json::from_str(line).map_err(|e| invalid(e.to_string()))?;
        if case.id.trim().is_empty() || case.task.trim().is_empty() {
            return Err(invalid("id and task must not be empty".into()));
        }
        if case.checks.is_empty() {
            return Err(invalid(format!("case {:?} has no checks", case.id)));
        }
        if case.trials == 0 {
            return Err(invalid(format!("case {:?} has zero trials", case.id)));
        }
        if !ids.insert(case.id.clone()) {
            return Err(invalid(format!("duplicate case id {:?}", case.id)));
        }
        cases.push(case);
    }
    Ok(cases)
}

/// Load every `*.jsonl` file in `dir`, in file-name order.
///
/// # Errors
///
/// Any [`CaseError`]; ids must be unique across all files.
pub fn load_cases(dir: &Path) -> Result<Vec<Case>, CaseError> {
    let io = |path: &Path, source| CaseError::Io {
        path: path.to_owned(),
        source,
    };
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| io(dir, e))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    files.sort();
    let mut all: Vec<Case> = Vec::new();
    for file in files {
        let contents = std::fs::read_to_string(&file).map_err(|e| io(&file, e))?;
        for case in parse_cases(&file, &contents)? {
            if all.iter().any(|c| c.id == case.id) {
                return Err(CaseError::Invalid {
                    path: file,
                    line: 0,
                    message: format!("duplicate case id {:?} across files", case.id),
                });
            }
            all.push(case);
        }
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Result<Vec<Case>, CaseError> {
        parse_cases(Path::new("t.jsonl"), s)
    }

    #[test]
    fn parses_all_check_kinds() {
        let cases = parse(
            r#"{"id":"a","task":"t","checks":[{"answer_equals":{"x":1}},{"answer_contains":"hi"},{"stopped":"final_answer"},{"max_steps":3},"no_exec_errors"],"trials":2}

{"id":"b","task":"t","checks":[{"max_steps":1}]}"#,
        )
        .unwrap();
        assert_eq!(cases.len(), 2);
        assert_eq!(cases[0].checks.len(), 5);
        assert_eq!(cases[0].trials, 2);
        assert_eq!(cases[1].trials, 1);
    }

    #[test]
    fn reports_bad_lines_with_line_numbers() {
        let err = parse("{\"id\":\"a\",\"task\":\"t\",\"checks\":[\"no_exec_errors\"]}\n\n{\"id\":\"a\",\"task\":\"t\",\"checks\":[\"no_exec_errors\"]}")
            .unwrap_err()
            .to_string();
        assert!(err.starts_with("t.jsonl:3:"), "{err}");
        assert!(err.contains("duplicate"));
        for bad in [
            r#"{"id":"a","task":"t","checks":[]}"#,
            r#"{"id":"","task":"t","checks":["no_exec_errors"]}"#,
            r#"{"id":"a","task":"t","checks":["no_exec_errors"],"trials":0}"#,
            r#"{"id":"a","task":"t","checks":[{"unknown_check":1}]}"#,
            r#"{"id":"a","task":"t","checks":["no_exec_errors"],"extra":1}"#,
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
