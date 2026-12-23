//! The code-only agent loop.

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusty_agent_models::{Message, Model, ModelRequest};
use rusty_agent_protocol::{
    BridgeError, BridgeErrorCode, CallOutcome, ExecStatus, GuestError, GuestEvent, HostMessage,
    HostSession, Limits, Transport, codec,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::extract::extract_code;
use crate::{AgentConfig, AgentError};

/// System prompt for every run. Code is the only way to act.
pub const SYSTEM_PROMPT: &str = "\
You solve tasks by writing Python code. Each turn, reply with your reasoning \
and then exactly one fenced code block:

```python
# your code
```

The code runs in a persistent Python session; variables survive between \
turns. Only what the code prints comes back to you, as an observation. When \
you have the answer, call `final_answer(value)` in your code. There is no \
other way to act: no tool-call syntax, only code.";

/// Grace period given to the guest on shutdown.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// One think/act step of a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    /// The model's full reply.
    pub model_output: String,
    /// Code extracted from the reply, if there was exactly one block.
    pub code: Option<String>,
    /// What the model is shown next: output, error, or why no code ran.
    pub observation: String,
    /// How the execution ended, if code ran.
    pub status: Option<ExecStatus>,
}

/// Why a run stopped without failing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// Code called `final_answer(...)`.
    FinalAnswer,
    /// The run used `max_steps` without a final answer.
    MaxSteps,
}

/// The result of a run that ended normally.
///
/// Running out of steps is an outcome, not an error, so evals can score it.
/// Errors are reserved for failures of the model, sandbox or protocol.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunOutcome {
    /// Why the run stopped.
    pub stop: StopReason,
    /// The value passed to `final_answer(...)`, when `stop` is
    /// [`StopReason::FinalAnswer`].
    pub final_answer: Option<Value>,
    /// Every step, in order: the trajectory.
    pub steps: Vec<Step>,
}

/// A code-writing agent.
///
/// ```
/// # use std::sync::Arc;
/// # use rusty_agent_core::{Agent, AgentConfig};
/// # use rusty_agent_core::models::testing::ScriptedModel;
/// let agent = Agent::new(Arc::new(ScriptedModel::new(["```python\nfinal_answer(1)\n```"])))
///     .with_config(AgentConfig { max_steps: 3, ..AgentConfig::default() });
/// ```
#[derive(Clone)]
pub struct Agent {
    model: Arc<dyn Model>,
    config: AgentConfig,
}

impl std::fmt::Debug for Agent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Agent")
            .field("model", &self.model.id())
            .field("config", &self.config)
            .finish()
    }
}

impl Agent {
    /// An agent using `model` with the default [`AgentConfig`].
    pub fn new(model: Arc<dyn Model>) -> Self {
        Self {
            model,
            config: AgentConfig::default(),
        }
    }

    /// Replace the configuration.
    #[must_use]
    pub fn with_config(mut self, config: AgentConfig) -> Self {
        self.config = config;
        self
    }

    /// The configuration in force.
    #[must_use]
    pub fn config(&self) -> &AgentConfig {
        &self.config
    }

    /// Run `task` against a guest reached through `transport`.
    ///
    /// The run opens the session, loops model → code → guest until code
    /// calls `final_answer(...)` or `max_steps` is used, and always tries to
    /// shut the guest down. Bridge calls are refused for now; MCP,
    /// sub-agents and decisions arrive with their epics.
    ///
    /// The transport is blocking. That is fine for in-process fakes; real
    /// backends will hand the loop an async session (#9).
    ///
    /// # Errors
    ///
    /// [`AgentError`] when the model, transport or protocol fails. Running
    /// out of steps is not an error; see [`RunOutcome::stop`].
    pub async fn run(
        &self,
        task: &str,
        transport: &mut dyn Transport,
    ) -> Result<RunOutcome, AgentError> {
        if self.config.max_steps == 0 {
            return Err(AgentError::InvalidConfig("max_steps must be at least 1"));
        }
        let mut session = HostSession::new(Limits::default(), Instant::now())?;
        let result = self.run_session(task, &mut session, transport).await;
        if !session.is_closed() {
            // Best effort: a guest that is already gone cannot be told.
            let _ = send(transport, &session.shutdown(SHUTDOWN_GRACE));
        }
        result
    }

    async fn run_session(
        &self,
        task: &str,
        session: &mut HostSession,
        transport: &mut dyn Transport,
    ) -> Result<RunOutcome, AgentError> {
        send(transport, &session.hello("run")?)?;
        match next_event(session, transport)? {
            GuestEvent::Ready { .. } => {}
            other => return Err(AgentError::UnexpectedEvent(format!("{other:?}"))),
        }

        let mut messages = vec![Message::system(SYSTEM_PROMPT), Message::user(task)];
        let mut steps = Vec::new();
        for _ in 0..self.config.max_steps {
            let reply = self
                .model
                .generate(ModelRequest {
                    messages: messages.clone(),
                    ..ModelRequest::default()
                })
                .await?
                .content;

            let (step, final_answer) = match extract_code(&reply) {
                Err(e) => (
                    Step {
                        model_output: reply,
                        code: None,
                        observation: format!(
                            "Error: {e}. Reply with exactly one ```python code block."
                        ),
                        status: None,
                    },
                    None,
                ),
                Ok(code) => {
                    let done = self.execute(session, transport, &code)?;
                    (
                        Step {
                            model_output: reply,
                            code: Some(code),
                            observation: done.observation,
                            status: Some(done.status),
                        },
                        done.final_answer,
                    )
                }
            };
            if final_answer.is_some() {
                steps.push(step);
                return Ok(RunOutcome {
                    stop: StopReason::FinalAnswer,
                    final_answer,
                    steps,
                });
            }
            messages.push(Message::assistant(step.model_output.clone()));
            messages.push(Message::user(format!("Observation:\n{}", step.observation)));
            steps.push(step);
        }
        Ok(RunOutcome {
            stop: StopReason::MaxSteps,
            final_answer: None,
            steps,
        })
    }

    fn execute(
        &self,
        session: &mut HostSession,
        transport: &mut dyn Transport,
        code: &str,
    ) -> Result<ExecOutcome, AgentError> {
        let (_, exec) = session.exec(code, self.config.execution_limits.wall_time)?;
        send(transport, &exec)?;
        let mut output = String::new();
        let mut truncated = false;
        loop {
            match next_event(session, transport)? {
                GuestEvent::Output {
                    chunk,
                    truncated: cut,
                    ..
                } => {
                    output.push_str(&chunk);
                    truncated |= cut;
                }
                GuestEvent::BridgeCall {
                    call_id, request, ..
                } => {
                    let refusal = CallOutcome::Err {
                        error: BridgeError {
                            code: BridgeErrorCode::NotFound,
                            message: format!(
                                "{:?} bridge calls are not available in this build",
                                request.kind()
                            ),
                        },
                    };
                    send(transport, &session.answer(call_id, refusal)?)?;
                }
                GuestEvent::Heartbeat => {}
                GuestEvent::ExecDone {
                    status,
                    final_answer,
                    error,
                    ..
                } => {
                    return Ok(ExecOutcome {
                        observation: observation(output, truncated, status, error.as_ref()),
                        status,
                        final_answer: final_answer.map(|a| a.value),
                    });
                }
                other => return Err(AgentError::UnexpectedEvent(format!("{other:?}"))),
            }
        }
    }
}

struct ExecOutcome {
    observation: String,
    status: ExecStatus,
    final_answer: Option<Value>,
}

fn observation(
    mut output: String,
    truncated: bool,
    status: ExecStatus,
    error: Option<&GuestError>,
) -> String {
    if truncated {
        output.push_str("\n[output truncated]\n");
    }
    match (status, error) {
        (ExecStatus::Ok, _) if output.is_empty() => "(no output)".into(),
        (ExecStatus::Ok, _) => output,
        (_, Some(e)) => {
            let _ = write!(output, "Error: {}: {}", e.kind, e.message);
            if let Some(tb) = &e.traceback {
                let _ = write!(output, "\n{tb}");
            }
            output
        }
        (status, None) => {
            let _ = write!(output, "Error: execution ended with status {status:?}");
            output
        }
    }
}

fn send(transport: &mut dyn Transport, msg: &HostMessage) -> Result<(), AgentError> {
    let body = codec::encode_body(msg).map_err(rusty_agent_protocol::Violation::from)?;
    transport.send(&body)?;
    Ok(())
}

fn next_event(
    session: &mut HostSession,
    transport: &mut dyn Transport,
) -> Result<GuestEvent, AgentError> {
    let frame = transport.recv()?.ok_or(AgentError::GuestClosed)?;
    Ok(session.receive_frame(&frame, Instant::now())?)
}
