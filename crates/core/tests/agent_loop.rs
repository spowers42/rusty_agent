//! The agent loop against a scripted model and the testkit fake guest.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rusty_agent_core::models::{Model, ModelError, ModelRequest, ModelResponse, Role};
use rusty_agent_core::protocol::{ExecStatus, HostMessage, VersionRange};
use rusty_agent_core::{Agent, AgentConfig, AgentError, StopReason};
use rusty_agent_testkit::{ExecResult, FakeGuest, ScriptedModel};
use serde_json::json;

fn py(code: &str) -> String {
    format!("Thought: go.\n```python\n{code}\n```")
}

fn agent(replies: Vec<String>, max_steps: u32) -> Agent {
    Agent::new(Arc::new(ScriptedModel::new(replies))).with_config(AgentConfig {
        max_steps,
        ..AgentConfig::default()
    })
}

/// Records every request, then answers from a script.
struct Recording {
    inner: ScriptedModel,
    seen: Mutex<Vec<ModelRequest>>,
}

#[async_trait]
impl Model for Recording {
    fn id(&self) -> &'static str {
        "recording"
    }
    async fn generate(&self, request: ModelRequest) -> Result<ModelResponse, ModelError> {
        self.seen.lock().unwrap().push(request.clone());
        self.inner.generate(request).await
    }
}

#[tokio::test]
async fn answers_in_one_step_and_shuts_down() {
    let mut guest = FakeGuest::toy();
    let out = agent(vec![py("print('working')\nfinal_answer(42)")], 5)
        .run("What is 6 * 7?", &mut guest)
        .await
        .unwrap();
    assert_eq!(out.stop, StopReason::FinalAnswer);
    assert_eq!(out.final_answer, Some(json!(42)));
    assert_eq!(out.steps.len(), 1);
    assert_eq!(out.steps[0].observation, "working\n");
    assert_eq!(out.steps[0].status, Some(ExecStatus::Ok));
    assert!(guest.is_shut_down());
    assert!(matches!(guest.received()[0], HostMessage::Hello { .. }));
}

#[tokio::test]
async fn errors_and_missing_code_become_observations() {
    let model = Arc::new(Recording {
        inner: ScriptedModel::new([
            "I'll call the search tool.".to_string(),
            py("x = 1"),
            py("final_answer('done')"),
        ]),
        seen: Mutex::new(Vec::new()),
    });
    let mut guest = FakeGuest::toy();
    let out = Agent::new(model.clone())
        .run("task", &mut guest)
        .await
        .unwrap();

    assert_eq!(out.final_answer, Some(json!("done")));
    assert_eq!(out.steps.len(), 3);
    assert_eq!(out.steps[0].code, None);
    assert!(out.steps[0].observation.contains("no ```python code block"));
    assert_eq!(out.steps[1].status, Some(ExecStatus::Error));
    assert!(out.steps[1].observation.contains("NameError"));
    // Only code that was extracted reached the guest.
    assert_eq!(guest.executed(), vec!["x = 1", "final_answer('done')"]);

    // The third call saw both earlier observations, in order.
    let seen = model.seen.lock().unwrap();
    let last = &seen[2].messages;
    assert_eq!(last[0].role, Role::System);
    assert_eq!(last[1].content, "task");
    let observations: Vec<_> = last
        .iter()
        .filter(|m| m.role == Role::User && m.content.starts_with("Observation:"))
        .collect();
    assert_eq!(observations.len(), 2);
    assert!(observations[1].content.contains("NameError"));
}

#[tokio::test]
async fn running_out_of_steps_is_an_outcome() {
    let mut guest = FakeGuest::toy();
    let out = agent(vec![py("print(1)"), py("print(2)")], 2)
        .run("loop", &mut guest)
        .await
        .unwrap();
    assert_eq!(out.stop, StopReason::MaxSteps);
    assert_eq!(out.final_answer, None);
    assert_eq!(out.steps.len(), 2);
    assert!(guest.is_shut_down());
}

#[tokio::test]
async fn final_answer_none_is_kept() {
    let mut guest = FakeGuest::toy();
    let out = agent(vec![py("final_answer(None)")], 1)
        .run("t", &mut guest)
        .await
        .unwrap();
    assert_eq!(out.stop, StopReason::FinalAnswer);
    assert_eq!(out.final_answer, Some(serde_json::Value::Null));
}

#[tokio::test]
async fn silent_execution_says_so() {
    let mut guest = FakeGuest::with_handler(|_| ExecResult::default());
    let out = agent(vec![py("pass")], 1)
        .run("t", &mut guest)
        .await
        .unwrap();
    assert_eq!(out.steps[0].observation, "(no output)");
}

#[tokio::test]
async fn incompatible_guest_fails_the_run() {
    let mut guest = FakeGuest::toy().speaking(VersionRange { min: 9, max: 9 });
    let err = agent(vec![py("final_answer(1)")], 1)
        .run("t", &mut guest)
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::Protocol(_)), "{err}");
}

#[tokio::test]
async fn model_failure_still_shuts_the_guest_down() {
    let mut guest = FakeGuest::toy();
    let err = agent(vec![], 3).run("t", &mut guest).await.unwrap_err();
    assert!(matches!(err, AgentError::Model(_)));
    assert!(guest.is_shut_down());
}

#[tokio::test]
async fn zero_steps_is_rejected() {
    let mut guest = FakeGuest::toy();
    let err = agent(vec![], 0).run("t", &mut guest).await.unwrap_err();
    assert!(matches!(err, AgentError::InvalidConfig(_)));
}
