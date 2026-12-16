//! Message ↔ frame encoding.

use serde::{Serialize, de::DeserializeOwned};
use thiserror::Error;

use crate::frame::{FrameError, encode_frame};

/// Failure to encode or decode a message.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum CodecError {
    /// The frame itself was bad.
    #[error(transparent)]
    Frame(#[from] FrameError),
    /// The body was not a valid message.
    #[error("malformed message: {0}")]
    Malformed(String),
}

/// Serialize `msg` as JSON and wrap it in a frame.
///
/// # Errors
///
/// [`CodecError::Frame`] if the encoded body exceeds `max_frame_bytes`.
pub fn encode<M: Serialize>(msg: &M, max_frame_bytes: u32) -> Result<Vec<u8>, CodecError> {
    let body = encode_body(msg)?;
    Ok(encode_frame(&body, max_frame_bytes)?)
}

/// Serialize `msg` as a JSON frame body, without the header.
///
/// # Errors
///
/// [`CodecError::Malformed`] if serialization fails, which for the types in
/// this crate does not happen.
pub fn encode_body<M: Serialize>(msg: &M) -> Result<Vec<u8>, CodecError> {
    serde_json::to_vec(msg).map_err(|e| CodecError::Malformed(e.to_string()))
}

/// Longest error detail kept from a failed decode, in characters.
pub const MAX_ERROR_DETAIL_CHARS: usize = 200;

/// Parse a frame body as a message. Never panics; recursion depth is
/// bounded by `serde_json`'s limit.
///
/// # Errors
///
/// [`CodecError::Malformed`] if the body is not valid JSON for `M`. The
/// parser's message can quote the input, so it is escaped and cut to
/// [`MAX_ERROR_DETAIL_CHARS`] before it can reach a log.
pub fn decode<M: DeserializeOwned>(body: &[u8]) -> Result<M, CodecError> {
    serde_json::from_slice(body).map_err(|e| CodecError::Malformed(sanitize(&e.to_string())))
}

fn sanitize(detail: &str) -> String {
    let mut out: String = detail.escape_debug().take(MAX_ERROR_DETAIL_CHARS).collect();
    if out.chars().count() == MAX_ERROR_DETAIL_CHARS {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, serde::Deserialize)]
    #[serde(tag = "type")]
    enum Probe {
        #[allow(dead_code)]
        Known,
    }

    #[test]
    fn decode_errors_do_not_echo_hostile_input() {
        let body = format!("{{\"type\":\"x\\ninjected {}\"}}", "A".repeat(100_000));
        let err = decode::<Probe>(body.as_bytes()).unwrap_err().to_string();
        assert!(err.chars().count() < MAX_ERROR_DETAIL_CHARS + 40, "{err}");
        assert!(!err.contains('\n'));
    }
}
