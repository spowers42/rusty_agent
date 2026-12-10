//! Tools an agent can call: the [`Tool`] trait, its [`ToolSpec`], and a
//! [`ToolRegistry`] that dispatches calls by name.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// Description of a tool, as shown to the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    /// Unique name: ASCII letters, digits and `_`, starting with a letter.
    pub name: String,
    /// What the tool does and when to use it.
    pub description: String,
    /// JSON Schema for the arguments object.
    pub parameters: Value,
}

/// Errors from registering or calling tools.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ToolError {
    /// No tool with this name is registered.
    #[error("unknown tool {0:?}")]
    NotFound(String),
    /// A tool with this name is already registered.
    #[error("tool {0:?} is already registered")]
    Duplicate(String),
    /// The tool name does not follow the naming rules.
    #[error("invalid tool name {0:?}")]
    InvalidName(String),
    /// The arguments do not match what the tool expects.
    #[error("invalid arguments: {0}")]
    InvalidArguments(String),
    /// The tool ran and failed.
    #[error("tool failed: {0}")]
    Failed(String),
}

/// A capability the agent can invoke with JSON arguments.
#[async_trait]
pub trait Tool: Send + Sync {
    /// The tool's description for the model.
    fn spec(&self) -> ToolSpec;

    /// Run the tool.
    async fn call(&self, arguments: Value) -> Result<Value, ToolError>;
}

/// Tools available to an agent, keyed by name.
#[derive(Default, Clone)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
}

impl std::fmt::Debug for ToolRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolRegistry")
            .field("tools", &self.tools.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl ToolRegistry {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a tool.
    ///
    /// # Errors
    ///
    /// [`ToolError::InvalidName`] if the name breaks the naming rules, and
    /// [`ToolError::Duplicate`] if the name is taken.
    pub fn register(&mut self, tool: Arc<dyn Tool>) -> Result<(), ToolError> {
        let name = tool.spec().name;
        let valid = name.starts_with(|c: char| c.is_ascii_alphabetic())
            && name.len() <= 64
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid {
            return Err(ToolError::InvalidName(name));
        }
        if self.tools.contains_key(&name) {
            return Err(ToolError::Duplicate(name));
        }
        self.tools.insert(name, tool);
        Ok(())
    }

    /// Look up a tool by name.
    pub fn get(&self, name: &str) -> Option<&Arc<dyn Tool>> {
        self.tools.get(name)
    }

    /// Specs of every registered tool, sorted by name.
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools.values().map(|t| t.spec()).collect()
    }

    /// Call a tool by name.
    ///
    /// # Errors
    ///
    /// [`ToolError::NotFound`] if no such tool, or whatever the tool returns.
    pub async fn call(&self, name: &str, arguments: Value) -> Result<Value, ToolError> {
        let tool = self
            .get(name)
            .ok_or_else(|| ToolError::NotFound(name.to_owned()))?;
        tool.call(arguments).await
    }

    /// Number of registered tools.
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// True if no tools are registered.
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Echo(&'static str);

    #[async_trait]
    impl Tool for Echo {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: self.0.into(),
                description: "Returns its arguments.".into(),
                parameters: json!({"type": "object"}),
            }
        }
        async fn call(&self, arguments: Value) -> Result<Value, ToolError> {
            Ok(arguments)
        }
    }

    #[tokio::test]
    async fn register_and_call() {
        let mut reg = ToolRegistry::new();
        reg.register(Arc::new(Echo("echo"))).unwrap();
        assert_eq!(reg.len(), 1);
        assert_eq!(
            reg.call("echo", json!({"a": 1})).await.unwrap(),
            json!({"a": 1})
        );
        assert!(matches!(
            reg.call("nope", json!({})).await,
            Err(ToolError::NotFound(_))
        ));
    }

    #[test]
    fn rejects_duplicates_and_bad_names() {
        let mut reg = ToolRegistry::new();
        reg.register(Arc::new(Echo("echo"))).unwrap();
        assert!(matches!(
            reg.register(Arc::new(Echo("echo"))),
            Err(ToolError::Duplicate(_))
        ));
        for bad in ["", "1x", "a-b", "a b"] {
            assert!(matches!(
                reg.register(Arc::new(Echo(bad))),
                Err(ToolError::InvalidName(_))
            ));
        }
    }
}
