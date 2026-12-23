//! Pull the one code block out of a model reply.
//!
//! The model must answer with exactly one fenced Python block. There is no
//! other way to act: no tool-call syntax, no fallback parser. A reply that
//! breaks the rule becomes an error observation and costs a step.

use thiserror::Error;

/// Why a reply has no usable code.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum ExtractError {
    /// No fenced Python block.
    #[error("no ```python code block found")]
    NoCode,
    /// More than one fenced Python block.
    #[error("found {0} ```python code blocks; write exactly one")]
    MultipleBlocks(usize),
    /// A Python fence was opened and never closed.
    #[error("a ```python code block was opened but never closed")]
    Unclosed,
    /// The block holds only whitespace.
    #[error("the ```python code block is empty")]
    Empty,
}

/// Fence info strings accepted as Python. A bare fence counts too, because
/// models often omit the language.
fn is_python(info: &str) -> bool {
    matches!(info.trim(), "" | "python" | "py" | "python3")
}

/// Return the code inside the single fenced Python block of `reply`.
///
/// Fences must start a line (leading spaces allowed). Blocks fenced with
/// another language, such as `json` or `text`, are skipped, so a model can
/// still show data without it being run.
///
/// # Errors
///
/// Any [`ExtractError`].
pub fn extract_code(reply: &str) -> Result<String, ExtractError> {
    let mut blocks: Vec<String> = Vec::new();
    let mut lines = reply.lines();
    while let Some(line) = lines.next() {
        let Some(info) = line.trim_start().strip_prefix("```") else {
            continue;
        };
        let python = is_python(info);
        let mut body = Vec::new();
        let mut closed = false;
        for inner in lines.by_ref() {
            if inner.trim() == "```" {
                closed = true;
                break;
            }
            body.push(inner);
        }
        if !closed {
            if python {
                return Err(ExtractError::Unclosed);
            }
            break;
        }
        if python {
            blocks.push(body.join("\n"));
        }
    }
    match blocks.len() {
        0 => Err(ExtractError::NoCode),
        1 => {
            let code = blocks.pop().unwrap_or_default();
            if code.trim().is_empty() {
                Err(ExtractError::Empty)
            } else {
                Ok(code)
            }
        }
        n => Err(ExtractError::MultipleBlocks(n)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_one_block() {
        let reply = "Thought: add.\n```python\nx = 1 + 1\nfinal_answer(x)\n```\n";
        assert_eq!(extract_code(reply).unwrap(), "x = 1 + 1\nfinal_answer(x)");
        assert_eq!(extract_code("```py\nprint(1)\n```").unwrap(), "print(1)");
        assert_eq!(extract_code("```\nprint(1)\n```").unwrap(), "print(1)");
        assert_eq!(
            extract_code("  ```python\n  print(1)\n  ```").unwrap(),
            "  print(1)"
        );
    }

    #[test]
    fn skips_other_languages() {
        let reply = "```json\n{\"a\": 1}\n```\n```python\nprint(1)\n```";
        assert_eq!(extract_code(reply).unwrap(), "print(1)");
        assert_eq!(extract_code("```json\n{}\n```"), Err(ExtractError::NoCode));
    }

    #[test]
    fn rejects_bad_replies() {
        assert_eq!(
            extract_code("I will call the tool."),
            Err(ExtractError::NoCode)
        );
        assert_eq!(
            extract_code("```python\na\n```\n```python\nb\n```"),
            Err(ExtractError::MultipleBlocks(2))
        );
        assert_eq!(
            extract_code("```python\nprint(1)"),
            Err(ExtractError::Unclosed)
        );
        assert_eq!(extract_code("```python\n  \n```"), Err(ExtractError::Empty));
    }

    #[test]
    fn inline_backticks_are_not_fences() {
        assert_eq!(
            extract_code("use `x` then\n```python\nprint(x)\n```"),
            Ok("print(x)".into())
        );
    }
}
