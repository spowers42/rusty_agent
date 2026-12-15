//! Host↔guest wire protocol for `rusty_agent`.
//!
//! The host (agent loop, model, credentials) and the `ra-guest` shim inside
//! every sandbox talk over one framed duplex stream: container stdio for
//! Docker and gVisor, vsock for Firecracker. This crate defines that
//! conversation and nothing else. It has no async runtime dependency and no
//! knowledge of any backend.
//!
//! - [`frame`]: 4-byte big-endian length prefix, hard size cap, a sans-IO
//!   [`frame::FrameDecoder`].
//! - [`message`]: [`HostMessage`] and [`GuestMessage`], JSON bodies tagged by
//!   `"type"`, unknown fields rejected.
//! - [`host`]: [`HostSession`], the host-side state machine that treats every
//!   guest frame as hostile: handshake, execution and call bookkeeping, rate
//!   and output limits. Any violation closes the session.
//! - [`transport`]: the [`Transport`] trait and a blocking
//!   [`StreamTransport`] over any `Read`/`Write` pair.
//!
//! A session runs: `Hello` → `Ready`, optionally `Install` → `InstallDone`,
//! then any number of `Exec` → (`Output` | bridge call/result)* → `ExecDone`,
//! and finally `Shutdown`. `Heartbeat` may arrive at any time after `Ready`.
//!
//! ```
//! use std::time::{Duration, Instant};
//! use rusty_agent_protocol::{GuestMessage, HostSession, Limits, codec};
//!
//! let now = Instant::now();
//! let mut session = HostSession::new(Limits::default(), now).unwrap();
//! let hello = session.hello("session-1").unwrap();
//! let frame = codec::encode(&hello, session.limits().max_frame_bytes).unwrap();
//! assert_eq!(&frame[4..15], br#"{"type":"he"#);
//!
//! // A guest that answers with garbage closes the session.
//! assert!(session.receive_frame(b"{\"type\":\"nope\"}", now).is_err());
//! assert!(session.is_closed());
//! ```

pub mod codec;
pub mod frame;
pub mod host;
pub mod message;
pub mod rate;
pub mod transport;
pub mod validate;

pub use host::{BridgeKind, BridgeRequest, GuestEvent, HostSession, UsageError, Violation};
pub use message::{
    BridgeError, BridgeErrorCode, BundleRef, CallId, CallOutcome, Encoding, ExecId, ExecStatus,
    FinalAnswer, GuestError, GuestInfo, GuestMessage, HostMessage, Stream, StubModule, Version,
    VersionRange, WireLimits,
};
pub use transport::{StreamTransport, Transport, TransportError};

/// The protocol version this crate implements.
pub const PROTOCOL_VERSION: Version = 1;

/// Versions this crate can speak. A peer outside this range is refused.
pub const SUPPORTED_VERSIONS: VersionRange = VersionRange {
    min: PROTOCOL_VERSION,
    max: PROTOCOL_VERSION,
};

/// Largest frame cap that may be configured, whatever the caller asks for.
pub const MAX_FRAME_BYTES_CEILING: u32 = 16 * 1024 * 1024;

/// A [`Limits`] value that cannot be enforced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid limits: {0}")]
pub struct InvalidLimits(pub &'static str);

/// Limits the host enforces on a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Largest frame body, either direction. Default 4 MiB.
    pub max_frame_bytes: u32,
    /// Most outstanding bridge calls. Default 16.
    pub max_pending_calls: u32,
    /// Sustained inbound frame rate. Default 1000/s.
    pub max_frames_per_sec: u32,
    /// Inbound frames allowed in a burst. Default 2000.
    pub frame_burst: u32,
    /// Sustained inbound bytes per second. The burst is this or one
    /// maximum-size frame, whichever is larger. Default 8 MiB/s.
    pub max_bytes_per_sec: u32,
    /// Output bytes kept per execution; the rest is dropped. Default 1 MiB.
    pub max_output_bytes_per_exec: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_frame_bytes: 4 * 1024 * 1024,
            max_pending_calls: 16,
            max_frames_per_sec: 1000,
            frame_burst: 2000,
            max_bytes_per_sec: 8 * 1024 * 1024,
            max_output_bytes_per_exec: 1024 * 1024,
        }
    }
}

impl Limits {
    /// Check that every limit is usable.
    ///
    /// # Errors
    ///
    /// [`InvalidLimits`] naming the first bad limit.
    pub fn validate(&self) -> Result<(), InvalidLimits> {
        if self.max_frame_bytes == 0 || self.max_frame_bytes > MAX_FRAME_BYTES_CEILING {
            return Err(InvalidLimits(
                "max_frame_bytes must be between 1 byte and 16 MiB",
            ));
        }
        if self.max_pending_calls == 0 {
            return Err(InvalidLimits("max_pending_calls must be greater than zero"));
        }
        if self.max_frames_per_sec == 0 || self.frame_burst == 0 || self.max_bytes_per_sec == 0 {
            return Err(InvalidLimits(
                "frame rate and burst must be greater than zero",
            ));
        }
        Ok(())
    }

    /// The part of the limits announced to the guest in `Hello`.
    #[must_use]
    pub fn wire(&self) -> WireLimits {
        WireLimits {
            max_frame_bytes: self.max_frame_bytes,
            max_pending_calls: self.max_pending_calls,
        }
    }
}

#[cfg(test)]
mod schema;
