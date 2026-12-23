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
//! - [`transport`]: the [`Transport`] trait and a blocking
//!   [`StreamTransport`] over any `Read`/`Write` pair.

pub mod codec;
pub mod frame;
pub mod transport;

pub use transport::{StreamTransport, Transport, TransportError};
