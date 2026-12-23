//! M0 done-when: a fake run completes end to end and is scored by an eval.
//!
//! Replay mode: model replies come from `evals/smoke/fixtures`, code runs in
//! the testkit fake guest over the real wire protocol.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusty_agent_core::{Agent, AgentConfig, AgentError, RunOutcome};
use rusty_agent_eval::{Case, Check, Subject, load_cases, run_suite};
use rusty_agent_testkit::{FakeGuest, ScriptedModel};

fn suite() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals/smoke")
}

/// Serves each case's recorded replies to a fresh agent and fake guest.
struct Replay {
    fixtures: PathBuf,
}

impl Subject for Replay {
    async fn run(&mut self, case: &Case) -> Result<RunOutcome, AgentError> {
        let path = self.fixtures.join(format!("{}.replies.json", case.id));
        let replies: Vec<String> = serde_json::from_str(
            &std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())),
        )
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let agent = Agent::new(Arc::new(ScriptedModel::new(replies))).with_config(AgentConfig {
            max_steps: 5,
            ..AgentConfig::default()
        });
        agent.run(&case.task, &mut FakeGuest::toy()).await
    }
}

#[tokio::test]
async fn smoke_suite_passes_in_replay() {
    let cases = load_cases(&suite().join("cases")).unwrap();
    assert_eq!(cases.len(), 3);
    let report = run_suite(
        &cases,
        &mut Replay {
            fixtures: suite().join("fixtures"),
        },
    )
    .await;
    println!("{}", report.summary());
    assert!(
        (report.pass_rate() - 1.0).abs() < f64::EPSILON,
        "{}",
        report.summary()
    );
}

/// The harness must be able to fail: a run that never answers fails its
/// checks, and a run that errors is a failed trial, not a crash.
#[tokio::test]
async fn failing_and_erroring_runs_are_reported() {
    struct NeverAnswers;
    impl Subject for NeverAnswers {
        async fn run(&mut self, case: &Case) -> Result<RunOutcome, AgentError> {
            let agent = Agent::new(Arc::new(ScriptedModel::new(["```python\nprint(1)\n```"])))
                .with_config(AgentConfig {
                    max_steps: 1,
                    ..AgentConfig::default()
                });
            agent.run(&case.task, &mut FakeGuest::toy()).await
        }
    }
    struct Breaks;
    impl Subject for Breaks {
        async fn run(&mut self, case: &Case) -> Result<RunOutcome, AgentError> {
            // An empty script makes the model call fail.
            Agent::new(Arc::new(ScriptedModel::new(Vec::<String>::new())))
                .run(&case.task, &mut FakeGuest::toy())
                .await
        }
    }

    let cases = vec![Case {
        id: "c".into(),
        task: "t".into(),
        checks: vec![Check::AnswerEquals(serde_json::json!(1))],
        trials: 2,
    }];
    let report = run_suite(&cases, &mut NeverAnswers).await;
    assert_eq!(report.cases[0].passes, 0);
    assert_eq!(report.cases[0].failures.len(), 2);
    assert!(report.summary().contains("FAIL c (0/2)"));

    let report = run_suite(&cases, &mut Breaks).await;
    assert!(report.cases[0].failures[0].contains("run failed"));
    assert!(report.pass_rate().abs() < f64::EPSILON);
}
