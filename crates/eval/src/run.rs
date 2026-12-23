//! Running cases and reporting results.

use std::fmt::Write as _;

use rusty_agent_core::{AgentError, RunOutcome};

use crate::case::Case;
use crate::score::score;

/// What is being evaluated: anything that can turn a case into a run.
///
/// The runner owns how each trial gets a fresh model and sandbox. A replay
/// subject serves recorded model replies; a live one calls a real model.
pub trait Subject {
    /// Run one trial of `case`.
    fn run(&mut self, case: &Case) -> impl Future<Output = Result<RunOutcome, AgentError>>;
}

/// Results of one case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseReport {
    /// Case id.
    pub id: String,
    /// Trials run.
    pub trials: u32,
    /// Trials where every check passed.
    pub passes: u32,
    /// Why each failed trial failed, as `trial N: reason`.
    pub failures: Vec<String>,
}

/// Results of a suite.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// One entry per case, in run order.
    pub cases: Vec<CaseReport>,
}

impl Report {
    /// Fraction of all trials that passed, or 0 for an empty suite.
    #[must_use]
    pub fn pass_rate(&self) -> f64 {
        let (passes, trials) = self
            .cases
            .iter()
            .fold((0u32, 0u32), |(p, t), c| (p + c.passes, t + c.trials));
        if trials == 0 {
            0.0
        } else {
            f64::from(passes) / f64::from(trials)
        }
    }

    /// A short human-readable summary, one line per case plus a total.
    #[must_use]
    pub fn summary(&self) -> String {
        let mut out = String::new();
        for c in &self.cases {
            let mark = if c.passes == c.trials { "PASS" } else { "FAIL" };
            let _ = writeln!(out, "{mark} {} ({}/{})", c.id, c.passes, c.trials);
            for f in &c.failures {
                let _ = writeln!(out, "    {f}");
            }
        }
        let _ = write!(out, "pass rate: {:.1}%", self.pass_rate() * 100.0);
        out
    }
}

/// Run every trial of every case against `subject`. A run that errors
/// counts as a failed trial; the suite carries on.
pub async fn run_suite<S: Subject>(cases: &[Case], subject: &mut S) -> Report {
    let mut report = Report::default();
    for case in cases {
        let mut entry = CaseReport {
            id: case.id.clone(),
            trials: case.trials,
            passes: 0,
            failures: Vec::new(),
        };
        for trial in 1..=case.trials {
            match subject.run(case).await {
                Ok(outcome) => {
                    let failures = score(&case.checks, &outcome);
                    if failures.is_empty() {
                        entry.passes += 1;
                    } else {
                        entry
                            .failures
                            .push(format!("trial {trial}: {}", failures.join("; ")));
                    }
                }
                Err(e) => entry
                    .failures
                    .push(format!("trial {trial}: run failed: {e}")),
            }
        }
        report.cases.push(entry);
    }
    report
}
