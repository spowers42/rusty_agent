//! Evaluation harness for `rusty_agent` (v0).
//!
//! Agents are defined by their evals. A suite is a directory of JSON Lines
//! case files ([`load_cases`]); each [`Case`] is a task plus [`Check`]s on
//! the outcome and trajectory. [`run_suite`] runs every trial against a
//! [`Subject`] and returns a [`Report`] with a pass rate.
//!
//! This is the M0 slice: outcome and trajectory checks and a pass rate.
//! Fixtures for every bridge, N-trial statistics, LLM judges and baseline
//! diffs follow in later milestones (see `docs/ARCHITECTURE.md` §8).

mod case;
mod run;
mod score;

pub use case::{Case, CaseError, Check, load_cases, parse_cases};
pub use run::{CaseReport, Report, Subject, run_suite};
pub use score::score;
