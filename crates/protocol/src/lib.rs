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
//! - [`codec`]: JSON bodies in and out of frames, with decode errors that
//!   never echo hostile input.
//! - [`message`]: [`HostMessage`] and [`GuestMessage`], JSON bodies tagged by
//!   `"type"`, unknown fields rejected.
//! - [`validate`]: name, hash and consistency checks serde cannot express.
//! - [`transport`]: the [`Transport`] trait and a blocking
//!   [`StreamTransport`] over any `Read`/`Write` pair.
//!
//! A session runs: `Hello` → `Ready`, optionally `Install` → `InstallDone`,
//! then any number of `Exec` → (`Output` | bridge call/result)* → `ExecDone`,
//! and finally `Shutdown`. `Heartbeat` may arrive at any time after `Ready`.

pub mod codec;
pub mod frame;
pub mod message;
pub mod transport;
pub mod validate;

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

#[cfg(test)]
mod schema;
