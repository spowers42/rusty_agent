//! Language model abstraction: the [`Model`] trait and its message types.
//!
//! Provider clients (Anthropic, OpenAI-compatible, local) will implement
//! [`Model`]. [`testing::ScriptedModel`] replays fixed replies for tests.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Who wrote a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Instructions to the model.
    System,
    /// Input from the user, or observations fed back by the agent.
    User,
    /// Output from the model.
    Assistant,
}

/// One message in a conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    /// Author.
    pub role: Role,
    /// Text content.
    pub content: String,
}

impl Message {
    /// A system message.
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: content.into(),
        }
    }
    /// A user message.
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
        }
    }
    /// An assistant message.
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
        }
    }
}

/// Input to one model call.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRequest {
    /// Conversation so far.
    pub messages: Vec<Message>,
    /// Generation stops before any of these strings.
    pub stop_sequences: Vec<String>,
    /// Upper bound on generated tokens.
    pub max_tokens: Option<u32>,
}

/// Token accounting for one call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Tokens read.
    pub input_tokens: u64,
    /// Tokens generated.
    pub output_tokens: u64,
}

/// Output of one model call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelResponse {
    /// Generated text.
    pub content: String,
    /// Token usage, if the provider reports it.
    pub usage: Option<Usage>,
}

/// Errors from a model provider.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ModelError {
    /// The provider refused the request as malformed.
    #[error("invalid model request: {0}")]
    InvalidRequest(String),
    /// Rate limited or overloaded; safe to retry later.
    #[error("model provider is rate limiting or overloaded: {0}")]
    Retryable(String),
    /// Any other provider failure.
    #[error("model provider error: {0}")]
    Provider(String),
}

/// A language model that turns a conversation into a reply.
#[async_trait]
pub trait Model: Send + Sync {
    /// Model identifier, for logs.
    fn id(&self) -> &str;

    /// Generate a reply.
    async fn generate(&self, request: ModelRequest) -> Result<ModelResponse, ModelError>;
}

/// Test doubles.
pub mod testing {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::{Model, ModelError, ModelRequest, ModelResponse, async_trait};

    /// Returns pre-set replies in order, then errors.
    #[derive(Debug, Default)]
    pub struct ScriptedModel {
        replies: Mutex<VecDeque<String>>,
    }

    impl ScriptedModel {
        /// A model that will answer with `replies`, one per call.
        pub fn new<I, S>(replies: I) -> Self
        where
            I: IntoIterator<Item = S>,
            S: Into<String>,
        {
            Self {
                replies: Mutex::new(replies.into_iter().map(Into::into).collect()),
            }
        }
    }

    #[async_trait]
    impl Model for ScriptedModel {
        fn id(&self) -> &'static str {
            "scripted"
        }

        async fn generate(&self, _request: ModelRequest) -> Result<ModelResponse, ModelError> {
            let next = self
                .replies
                .lock()
                .map_err(|_| ModelError::Provider("script lock poisoned".into()))?
                .pop_front();
            next.map(|content| ModelResponse {
                content,
                usage: None,
            })
            .ok_or_else(|| ModelError::Provider("script exhausted".into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::ScriptedModel;
    use super::*;

    #[tokio::test]
    async fn scripted_model_replays_then_errors() {
        let model = ScriptedModel::new(["one", "two"]);
        let req = ModelRequest {
            messages: vec![Message::user("hi")],
            ..Default::default()
        };
        assert_eq!(model.generate(req.clone()).await.unwrap().content, "one");
        assert_eq!(model.generate(req.clone()).await.unwrap().content, "two");
        assert!(model.generate(req).await.is_err());
    }
}
