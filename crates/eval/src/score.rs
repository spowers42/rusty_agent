//! Checking a run against a case.

use rusty_agent_core::RunOutcome;
use rusty_agent_core::protocol::ExecStatus;
use serde_json::Value;

use crate::case::Check;

/// Check one run. Returns a description of every failed check; empty means
/// the run passed.
#[must_use]
pub fn score(checks: &[Check], outcome: &RunOutcome) -> Vec<String> {
    checks
        .iter()
        .filter_map(|check| check_one(check, outcome).err())
        .collect()
}

fn check_one(check: &Check, run: &RunOutcome) -> Result<(), String> {
    match check {
        Check::AnswerEquals(want) => match &run.final_answer {
            Some(got) if got == want => Ok(()),
            got => Err(format!(
                "answer_equals: want {want}, got {}",
                show(got.as_ref())
            )),
        },
        Check::AnswerContains(needle) => match &run.final_answer {
            Some(Value::String(s)) if s.contains(needle.as_str()) => Ok(()),
            got => Err(format!(
                "answer_contains: want a string containing {needle:?}, got {}",
                show(got.as_ref())
            )),
        },
        Check::Stopped(want) => {
            if run.stop == *want {
                Ok(())
            } else {
                Err(format!("stopped: want {want:?}, got {:?}", run.stop))
            }
        }
        Check::MaxSteps(max) => {
            if run.steps.len() <= *max {
                Ok(())
            } else {
                Err(format!(
                    "max_steps: took {} steps, limit {max}",
                    run.steps.len()
                ))
            }
        }
        Check::NoExecErrors => match run
            .steps
            .iter()
            .position(|s| s.status.is_some_and(|st| st != ExecStatus::Ok))
        {
            None => Ok(()),
            Some(i) => Err(format!("no_exec_errors: step {} failed", i + 1)),
        },
    }
}

fn show(v: Option<&Value>) -> String {
    v.map_or_else(|| "no final answer".into(), Value::to_string)
}

#[cfg(test)]
mod tests {
    use rusty_agent_core::{Step, StopReason};
    use serde_json::json;

    use super::*;

    const NO_FAILURES: Vec<String> = Vec::new();

    fn run(answer: Option<Value>, statuses: &[ExecStatus]) -> RunOutcome {
        RunOutcome {
            stop: if answer.is_some() {
                StopReason::FinalAnswer
            } else {
                StopReason::MaxSteps
            },
            final_answer: answer,
            steps: statuses
                .iter()
                .map(|s| Step {
                    model_output: String::new(),
                    code: Some(String::new()),
                    observation: String::new(),
                    status: Some(*s),
                })
                .collect(),
        }
    }

    #[test]
    fn passing_run_has_no_failures() {
        let checks = [
            Check::AnswerEquals(json!(42)),
            Check::Stopped(StopReason::FinalAnswer),
            Check::MaxSteps(2),
            Check::NoExecErrors,
        ];
        assert_eq!(
            score(
                &checks,
                &run(Some(json!(42)), &[ExecStatus::Ok, ExecStatus::Ok])
            ),
            NO_FAILURES
        );
    }

    #[test]
    fn each_failed_check_is_reported() {
        let checks = [
            Check::AnswerEquals(json!(42)),
            Check::AnswerContains("x".into()),
            Check::Stopped(StopReason::FinalAnswer),
            Check::MaxSteps(1),
            Check::NoExecErrors,
        ];
        let failures = score(&checks, &run(None, &[ExecStatus::Ok, ExecStatus::Error]));
        assert_eq!(failures.len(), 5, "{failures:?}");
        assert!(failures[0].contains("no final answer"));
        assert!(failures[4].contains("step 2"));
    }

    #[test]
    fn contains_needs_a_string() {
        let checks = [Check::AnswerContains("4".into())];
        assert_eq!(score(&checks, &run(Some(json!(42)), &[])).len(), 1);
        assert_eq!(score(&checks, &run(Some(json!("42")), &[])), NO_FAILURES);
    }

    #[test]
    fn null_answer_is_an_answer() {
        let checks = [Check::AnswerEquals(Value::Null)];
        assert_eq!(score(&checks, &run(Some(Value::Null), &[])), NO_FAILURES);
        assert_eq!(score(&checks, &run(None, &[])).len(), 1);
    }
}
