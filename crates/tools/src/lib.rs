//! Tools for a code-writing agent.
//!
//! `rusty_agent` never asks the model for structured tool calls. The model
//! writes code, and that code calls tools as ordinary functions inside the
//! sandbox. A [`ToolDefinition`] is therefore two things:
//!
//! - a **signature** the model sees in its prompt, rendered as a Python stub
//!   by [`ToolDefinition::render_stub`];
//! - an **implementation** that is shipped into the sandbox as source code by
//!   [`Toolbox::sandbox_files`], so the call runs under the sandbox's limits.
//!
//! There is deliberately no host-side `call` method and no registry that
//! dispatches by name: nothing the model emits is executed outside the
//! sandbox. MCP servers will follow the same rule ("code mode"): their tools
//! are generated into a client module the model's code imports.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

use rusty_agent_sandbox::InputFile;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Directory, relative to the sandbox working directory, that holds tool code.
pub const TOOLS_PACKAGE: &str = "tools";

/// Language the agent writes and tools are implemented in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Language {
    /// Python 3.
    #[default]
    Python,
}

/// Value types a tool can take or return, mapped to Python annotations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueType {
    /// `str`
    String,
    /// `int`
    Integer,
    /// `float`
    Number,
    /// `bool`
    Boolean,
    /// `list`
    Array,
    /// `dict`
    Object,
    /// `Any`
    Any,
    /// `None`
    Null,
}

impl ValueType {
    /// Python annotation for this type.
    pub fn python(self) -> &'static str {
        match self {
            Self::String => "str",
            Self::Integer => "int",
            Self::Number => "float",
            Self::Boolean => "bool",
            Self::Array => "list",
            Self::Object => "dict",
            Self::Any => "Any",
            Self::Null => "None",
        }
    }
}

/// One parameter of a tool function.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Parameter {
    /// Parameter name; must be a valid identifier.
    pub name: String,
    /// Expected type.
    pub value_type: ValueType,
    /// What the parameter means.
    pub description: String,
    /// If false, the parameter defaults to `None`.
    pub required: bool,
}

/// A function the agent's code can call inside the sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDefinition {
    /// Function name; must be a valid identifier and not a keyword.
    pub name: String,
    /// What the tool does and when to use it. Becomes the docstring.
    pub description: String,
    /// Parameters, in call order. Required ones must come first.
    pub parameters: Vec<Parameter>,
    /// Return type.
    pub returns: ValueType,
    /// Language of `source`.
    pub language: Language,
    /// Module source defining a function called `name`.
    pub source: String,
}

impl ToolDefinition {
    /// Check names and parameter order.
    ///
    /// # Errors
    ///
    /// [`ToolError::InvalidName`] for a bad tool or parameter name,
    /// [`ToolError::InvalidDefinition`] for duplicate parameters, a required
    /// parameter after an optional one, or empty source.
    pub fn validate(&self) -> Result<(), ToolError> {
        if !is_identifier(&self.name) {
            return Err(ToolError::InvalidName(self.name.clone()));
        }
        let mut seen_optional = false;
        let mut names = Vec::with_capacity(self.parameters.len());
        for p in &self.parameters {
            if !is_identifier(&p.name) {
                return Err(ToolError::InvalidName(p.name.clone()));
            }
            if names.contains(&p.name.as_str()) {
                return Err(self.invalid(format!("duplicate parameter {:?}", p.name)));
            }
            names.push(&p.name);
            if p.required && seen_optional {
                return Err(self.invalid(format!(
                    "required parameter {:?} follows an optional one",
                    p.name
                )));
            }
            seen_optional |= !p.required;
        }
        if self.source.trim().is_empty() {
            return Err(self.invalid("source is empty".into()));
        }
        Ok(())
    }

    fn invalid(&self, reason: String) -> ToolError {
        ToolError::InvalidDefinition {
            tool: self.name.clone(),
            reason,
        }
    }

    /// Python signature and docstring shown to the model in its prompt.
    pub fn render_stub(&self) -> String {
        let params = self
            .parameters
            .iter()
            .map(|p| {
                if p.required {
                    format!("{}: {}", p.name, p.value_type.python())
                } else {
                    format!("{}: {} | None = None", p.name, p.value_type.python())
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let mut out = format!(
            "def {}({params}) -> {}:\n    \"\"\"{}\n",
            self.name,
            self.returns.python(),
            self.description.replace("\"\"\"", "\\\"\\\"\\\"")
        );
        if !self.parameters.is_empty() {
            out.push_str("\n    Args:\n");
            for p in &self.parameters {
                let _ = writeln!(out, "        {}: {}", p.name, p.description);
            }
        }
        out.push_str("    \"\"\"\n");
        out
    }
}

/// Errors from defining tools.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ToolError {
    /// A tool with this name is already in the toolbox.
    #[error("tool {0:?} is already defined")]
    Duplicate(String),
    /// A tool or parameter name is not a valid, non-keyword identifier.
    #[error("invalid identifier {0:?}")]
    InvalidName(String),
    /// The definition is inconsistent.
    #[error("invalid tool {tool:?}: {reason}")]
    InvalidDefinition {
        /// Tool name.
        tool: String,
        /// What is wrong.
        reason: String,
    },
}

/// The set of tools available to the agent's code.
#[derive(Debug, Clone, Default)]
pub struct Toolbox {
    tools: BTreeMap<String, ToolDefinition>,
}

impl Toolbox {
    /// An empty toolbox.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a tool.
    ///
    /// # Errors
    ///
    /// Any error from [`ToolDefinition::validate`], or
    /// [`ToolError::Duplicate`] if the name is taken.
    pub fn add(&mut self, tool: ToolDefinition) -> Result<(), ToolError> {
        tool.validate()?;
        if self.tools.contains_key(&tool.name) {
            return Err(ToolError::Duplicate(tool.name));
        }
        self.tools.insert(tool.name.clone(), tool);
        Ok(())
    }

    /// Look up a tool by name.
    pub fn get(&self, name: &str) -> Option<&ToolDefinition> {
        self.tools.get(name)
    }

    /// Tools in name order.
    pub fn iter(&self) -> impl Iterator<Item = &ToolDefinition> {
        self.tools.values()
    }

    /// Number of tools.
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// True if there are no tools.
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// Stubs for every tool, for the system prompt.
    pub fn render_stubs(&self) -> String {
        self.iter()
            .map(ToolDefinition::render_stub)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Files that install the toolbox as the `tools` package in the sandbox:
    /// one module per tool plus an `__init__.py` that re-exports each
    /// function, so the agent's code can `from tools import name`.
    pub fn sandbox_files(&self) -> Vec<InputFile> {
        let mut init = String::from("# Generated by rusty_agent. Do not edit.\n");
        let mut files = Vec::with_capacity(self.tools.len() + 1);
        for tool in self.iter() {
            let _ = writeln!(init, "from .{0} import {0}", tool.name);
            files.push(InputFile {
                path: PathBuf::from(TOOLS_PACKAGE).join(format!("{}.py", tool.name)),
                contents: tool.source.clone().into_bytes(),
            });
        }
        files.push(InputFile {
            path: PathBuf::from(TOOLS_PACKAGE).join("__init__.py"),
            contents: init.into_bytes(),
        });
        files
    }
}

/// Python 3 keywords and soft keywords that cannot be function names.
const PYTHON_KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield", "match", "case", "type", "_",
];

/// ASCII identifier, at most 64 characters, not a keyword.
fn is_identifier(name: &str) -> bool {
    name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !PYTHON_KEYWORDS.contains(&name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search() -> ToolDefinition {
        ToolDefinition {
            name: "web_search".into(),
            description: "Search the web.".into(),
            parameters: vec![
                Parameter {
                    name: "query".into(),
                    value_type: ValueType::String,
                    description: "What to look for.".into(),
                    required: true,
                },
                Parameter {
                    name: "limit".into(),
                    value_type: ValueType::Integer,
                    description: "Most results to return.".into(),
                    required: false,
                },
            ],
            returns: ValueType::Array,
            language: Language::Python,
            source: "def web_search(query, limit=None):\n    return []\n".into(),
        }
    }

    #[test]
    fn renders_python_stub() {
        let stub = search().render_stub();
        assert!(
            stub.starts_with("def web_search(query: str, limit: int | None = None) -> list:\n")
        );
        assert!(stub.contains("        query: What to look for.\n"));
    }

    #[test]
    fn sandbox_files_form_a_package() {
        let mut tb = Toolbox::new();
        tb.add(search()).unwrap();
        let files = tb.sandbox_files();
        let paths: Vec<_> = files.iter().map(|f| f.path.clone()).collect();
        assert_eq!(
            paths,
            [
                PathBuf::from("tools/web_search.py"),
                PathBuf::from("tools/__init__.py")
            ]
        );
        let init = String::from_utf8(files[1].contents.clone()).unwrap();
        assert!(init.contains("from .web_search import web_search\n"));
    }

    #[test]
    fn rejects_bad_definitions() {
        let mut tb = Toolbox::new();
        tb.add(search()).unwrap();
        assert!(matches!(tb.add(search()), Err(ToolError::Duplicate(_))));

        for bad in ["", "1x", "a-b", "class", "import"] {
            let t = ToolDefinition {
                name: bad.into(),
                ..search()
            };
            assert!(
                matches!(t.validate(), Err(ToolError::InvalidName(_))),
                "{bad:?}"
            );
        }

        let mut t = search();
        t.parameters.reverse();
        assert!(matches!(
            t.validate(),
            Err(ToolError::InvalidDefinition { .. })
        ));

        let t = ToolDefinition {
            source: " \n".into(),
            ..search()
        };
        assert!(t.validate().is_err());
    }
}
