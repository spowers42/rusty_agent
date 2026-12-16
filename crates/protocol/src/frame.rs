//! Length-prefixed framing.
//!
//! A frame is a 4-byte big-endian `u32` body length followed by that many
//! bytes of body. The length must be at least 1 and at most the negotiated
//! frame cap (`Limits::max_frame_bytes` in a host session). A declared
//! length over the cap is rejected as soon as the header arrives, before
//! any body byte is buffered, so a hostile peer cannot make the reader
//! allocate more than the cap.
//!
//! [`FrameDecoder`] is sans-IO: callers push whatever bytes they read and
//! pull complete frames. After any error the decoder is poisoned, because
//! the stream can no longer be trusted to be aligned on a frame boundary.

use thiserror::Error;

/// Size of the length prefix in bytes.
pub const HEADER_LEN: usize = 4;

/// Framing failures. All of them are fatal for the stream.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum FrameError {
    /// A frame declared a zero-length body.
    #[error("empty frame")]
    Empty,
    /// A frame declared a body longer than the cap.
    #[error("frame of {len} bytes exceeds the {max} byte cap")]
    TooLarge {
        /// Declared body length.
        len: u64,
        /// Cap in force.
        max: u32,
    },
    /// The peer sent more unread bytes than the decoder will buffer.
    #[error("receive buffer full ({buffered} bytes buffered)")]
    BufferFull {
        /// Bytes that would have been buffered.
        buffered: usize,
    },
    /// An earlier error left the stream misaligned.
    #[error("frame decoder poisoned by an earlier error")]
    Poisoned,
}

/// Write the frame header and `body` into a new buffer.
///
/// # Errors
///
/// [`FrameError::Empty`] for an empty body, [`FrameError::TooLarge`] if
/// `body` is longer than `max_frame_bytes`.
pub fn encode_frame(body: &[u8], max_frame_bytes: u32) -> Result<Vec<u8>, FrameError> {
    let len = check_len(body.len() as u64, max_frame_bytes)?;
    let mut out = Vec::with_capacity(HEADER_LEN + body.len());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(body);
    Ok(out)
}

/// Validate a declared body length against the cap.
///
/// # Errors
///
/// [`FrameError::Empty`] or [`FrameError::TooLarge`].
pub fn check_len(len: u64, max_frame_bytes: u32) -> Result<u32, FrameError> {
    if len == 0 {
        return Err(FrameError::Empty);
    }
    match u32::try_from(len) {
        Ok(l) if l <= max_frame_bytes => Ok(l),
        _ => Err(FrameError::TooLarge {
            len,
            max: max_frame_bytes,
        }),
    }
}

/// Incremental, allocation-bounded frame decoder.
///
/// At most two maximum-size frames' worth of bytes are buffered; pushing
/// more without draining frames is an error.
#[derive(Debug)]
pub struct FrameDecoder {
    buf: Vec<u8>,
    start: usize,
    max_frame_bytes: u32,
    poisoned: bool,
}

impl FrameDecoder {
    /// Create a decoder that accepts bodies up to `max_frame_bytes`.
    #[must_use]
    pub fn new(max_frame_bytes: u32) -> Self {
        Self {
            buf: Vec::new(),
            start: 0,
            max_frame_bytes,
            poisoned: false,
        }
    }

    /// Most bytes this decoder will hold unread.
    #[must_use]
    pub fn max_buffered(&self) -> usize {
        2 * (HEADER_LEN + self.max_frame_bytes as usize)
    }

    /// Bytes pushed but not yet returned as frames.
    #[must_use]
    pub fn buffered(&self) -> usize {
        self.buf.len() - self.start
    }

    /// Whether the decoder holds a partial frame. A stream that ends while
    /// this is true was truncated.
    #[must_use]
    pub fn has_partial(&self) -> bool {
        self.buffered() > 0
    }

    /// Append bytes read from the stream.
    ///
    /// # Errors
    ///
    /// [`FrameError::BufferFull`] if the unread bytes would exceed
    /// [`Self::max_buffered`]; [`FrameError::Poisoned`] after any error.
    pub fn push(&mut self, bytes: &[u8]) -> Result<(), FrameError> {
        if self.poisoned {
            return Err(FrameError::Poisoned);
        }
        let buffered = self.buffered().saturating_add(bytes.len());
        if buffered > self.max_buffered() {
            self.poisoned = true;
            return Err(FrameError::BufferFull { buffered });
        }
        if self.start > 0 {
            self.buf.drain(..self.start);
            self.start = 0;
        }
        self.buf.extend_from_slice(bytes);
        Ok(())
    }

    /// Return the next complete frame body, if one is buffered.
    ///
    /// # Errors
    ///
    /// [`FrameError::Empty`] or [`FrameError::TooLarge`] for a bad header,
    /// [`FrameError::Poisoned`] after any error.
    pub fn next_frame(&mut self) -> Result<Option<Vec<u8>>, FrameError> {
        if self.poisoned {
            return Err(FrameError::Poisoned);
        }
        let avail = &self.buf[self.start..];
        let Some(header) = avail.first_chunk::<HEADER_LEN>() else {
            return Ok(None);
        };
        let len = match check_len(u64::from(u32::from_be_bytes(*header)), self.max_frame_bytes) {
            Ok(len) => len as usize,
            Err(e) => {
                self.poisoned = true;
                return Err(e);
            }
        };
        let Some(body) = avail.get(HEADER_LEN..HEADER_LEN + len) else {
            return Ok(None);
        };
        let body = body.to_vec();
        self.start += HEADER_LEN + len;
        if self.start == self.buf.len() {
            self.buf.clear();
            self.start = 0;
        }
        Ok(Some(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_split_frames() {
        let mut wire = encode_frame(b"hello", 16).unwrap();
        wire.extend(encode_frame(b"world!", 16).unwrap());
        let mut dec = FrameDecoder::new(16);
        let mut frames = Vec::new();
        for b in &wire {
            dec.push(std::slice::from_ref(b)).unwrap();
            while let Some(f) = dec.next_frame().unwrap() {
                frames.push(f);
            }
        }
        assert_eq!(frames, vec![b"hello".to_vec(), b"world!".to_vec()]);
        assert!(!dec.has_partial());
    }

    #[test]
    fn rejects_oversize_header_before_body() {
        let mut dec = FrameDecoder::new(8);
        dec.push(&9u32.to_be_bytes()).unwrap();
        assert_eq!(
            dec.next_frame(),
            Err(FrameError::TooLarge { len: 9, max: 8 })
        );
        assert_eq!(dec.next_frame(), Err(FrameError::Poisoned));
        assert_eq!(dec.push(b"x"), Err(FrameError::Poisoned));
    }

    #[test]
    fn rejects_empty_frames() {
        let mut dec = FrameDecoder::new(8);
        dec.push(&[0, 0, 0, 0]).unwrap();
        assert_eq!(dec.next_frame(), Err(FrameError::Empty));
        assert_eq!(encode_frame(b"", 8), Err(FrameError::Empty));
    }

    #[test]
    fn bounds_buffering() {
        let mut dec = FrameDecoder::new(8);
        let max = dec.max_buffered();
        dec.push(&vec![1; max + 1]).unwrap_err();
        let mut dec = FrameDecoder::new(8);
        dec.push(&vec![0; max - 1]).unwrap();
        assert!(matches!(
            dec.push(&[0, 0]),
            Err(FrameError::BufferFull { .. })
        ));
    }

    #[test]
    fn encode_rejects_oversize() {
        assert!(matches!(
            encode_frame(&[0; 9], 8),
            Err(FrameError::TooLarge { len: 9, max: 8 })
        ));
    }
}
