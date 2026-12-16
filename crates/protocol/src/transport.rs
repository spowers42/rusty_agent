//! Blocking transports over byte streams.
//!
//! The protocol crate has no async runtime dependency. Backends wrap the
//! stream they have (a container's stdio pipes, a vsock connection) in
//! [`StreamTransport`], and async hosts drive it from a blocking task.

use std::io::{self, Read, Write};

use thiserror::Error;

use crate::frame::{FrameError, HEADER_LEN, check_len};

/// Transport failures. All are fatal for the session.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum TransportError {
    /// The underlying stream failed.
    #[error("transport I/O error: {0}")]
    Io(#[from] io::Error),
    /// The peer sent a bad frame header.
    #[error(transparent)]
    Frame(#[from] FrameError),
    /// The stream ended part-way through a frame.
    #[error("stream ended inside a frame")]
    Truncated,
}

/// Moves whole frame bodies between host and guest.
pub trait Transport {
    /// Send one frame body. The transport adds the header.
    ///
    /// # Errors
    ///
    /// On I/O failure or a body over the frame cap.
    fn send(&mut self, body: &[u8]) -> Result<(), TransportError>;

    /// Receive one frame body, or `None` if the peer closed the stream
    /// cleanly between frames.
    ///
    /// # Errors
    ///
    /// On I/O failure, a bad header, or a stream that ends inside a frame.
    fn recv(&mut self) -> Result<Option<Vec<u8>>, TransportError>;
}

/// A [`Transport`] over any reader/writer pair, such as stdio pipes or a
/// vsock stream.
#[derive(Debug)]
pub struct StreamTransport<R, W> {
    reader: R,
    writer: W,
    max_frame_bytes: u32,
}

impl<R: Read, W: Write> StreamTransport<R, W> {
    /// Wrap a reader and writer, enforcing `max_frame_bytes` both ways.
    pub fn new(reader: R, writer: W, max_frame_bytes: u32) -> Self {
        Self {
            reader,
            writer,
            max_frame_bytes,
        }
    }

    /// Give back the reader and writer.
    pub fn into_inner(self) -> (R, W) {
        (self.reader, self.writer)
    }
}

impl<R: Read, W: Write> Transport for StreamTransport<R, W> {
    fn send(&mut self, body: &[u8]) -> Result<(), TransportError> {
        let len = check_len(body.len() as u64, self.max_frame_bytes)?;
        self.writer.write_all(&len.to_be_bytes())?;
        self.writer.write_all(body)?;
        self.writer.flush()?;
        Ok(())
    }

    fn recv(&mut self) -> Result<Option<Vec<u8>>, TransportError> {
        let mut header = [0u8; HEADER_LEN];
        let mut filled = 0;
        while filled < HEADER_LEN {
            match self.reader.read(&mut header[filled..]) {
                Ok(0) if filled == 0 => return Ok(None),
                Ok(0) => return Err(TransportError::Truncated),
                Ok(n) => filled += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
        let len = check_len(u64::from(u32::from_be_bytes(header)), self.max_frame_bytes)?;
        // The cap has been checked, so this allocation is bounded.
        let mut body = vec![0u8; len as usize];
        self.reader.read_exact(&mut body).map_err(|e| {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                TransportError::Truncated
            } else {
                e.into()
            }
        })?;
        Ok(Some(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_clean_eof() {
        let mut out = Vec::new();
        StreamTransport::new(io::empty(), &mut out, 64)
            .send(b"{}")
            .unwrap();
        let mut t = StreamTransport::new(out.as_slice(), io::sink(), 64);
        assert_eq!(t.recv().unwrap().unwrap(), b"{}");
        assert!(t.recv().unwrap().is_none());
    }

    #[test]
    fn truncated_header_and_body() {
        let mut t = StreamTransport::new(&[0u8, 0][..], io::sink(), 64);
        assert!(matches!(t.recv(), Err(TransportError::Truncated)));
        let mut t = StreamTransport::new(&[0u8, 0, 0, 5, b'a'][..], io::sink(), 64);
        assert!(matches!(t.recv(), Err(TransportError::Truncated)));
    }

    #[test]
    fn oversize_header_rejected_without_reading_body() {
        let header = u32::MAX.to_be_bytes();
        let mut t = StreamTransport::new(&header[..], io::sink(), 64);
        assert!(matches!(
            t.recv(),
            Err(TransportError::Frame(FrameError::TooLarge { .. }))
        ));
    }

    #[test]
    fn send_rejects_oversize() {
        let mut t = StreamTransport::new(io::empty(), io::sink(), 4);
        assert!(matches!(
            t.send(b"12345"),
            Err(TransportError::Frame(FrameError::TooLarge { .. }))
        ));
    }
}
