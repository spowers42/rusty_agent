//! Test doubles for `rusty_agent`.
//!
//! - [`ScriptedModel`]: replays fixed model replies.
//! - [`FakeGuest`]: an in-process guest that speaks the real wire protocol,
//!   so host code (the agent loop, evals) runs end to end in a unit test
//!   without containers or Python.
//!
//! This crate is for tests only and is never published.

pub mod guest;

pub use guest::{ExecResult, FakeGuest, toy_interpreter};
pub use rusty_agent_models::testing::ScriptedModel;
