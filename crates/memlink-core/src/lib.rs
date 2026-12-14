//! A single-client TCP memory exchange on 127.0.0.1.

#![forbid(unsafe_code)]

mod client;
mod host;
mod wire;

use std::collections::TryReserveError;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

pub use client::Client;
pub use host::Host;
pub use memlink_protocol as protocol;

/// Default byte capacity of the host slab.
pub const DEFAULT_SLAB_BYTES: usize = 1024 * 1024;
/// Largest slab a host may allocate.
pub const MAX_SLAB_BYTES: usize = 16 * 1024 * 1024;
/// Largest frame body and read or write transfer in bytes.
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;
const BLOCK_BYTES: u64 = 4096;

/// Failures in the local exchange.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("loopback prototype requires 127.0.0.1 (requested {0})")]
    NonLoopback(IpAddr),
    #[error("invalid slab size {0} (expected 1..={MAX_SLAB_BYTES} bytes)")]
    InvalidSlabSize(usize),
    #[error("could not allocate the slab: {0}")]
    SlabAllocation(#[from] TryReserveError),
    #[error("payload exceeds the {MAX_PAYLOAD_BYTES}-byte limit")]
    PayloadTooLarge,
    #[error("range is outside the allocated slab")]
    OutOfBounds,
    #[error("{0}")]
    InvalidFrame(&'static str),
    #[error("host rejected the request: {0:?}")]
    PeerRejected(String),
    #[error("read-back bytes differ from the bytes written")]
    ReadbackMismatch,
    #[error("connection or frame I/O deadline expired")]
    TimedOut,
    #[error("peer disconnected")]
    Disconnected,
    #[error("{0}")]
    Protocol(#[from] protocol::ProtocolError),
    #[error("socket I/O failed: {0}")]
    Io(#[from] io::Error),
}

impl From<tokio::time::error::Elapsed> for Error {
    fn from(_: tokio::time::error::Elapsed) -> Self {
        Self::TimedOut
    }
}

fn loopback_only(requested: SocketAddr) -> Result<SocketAddr, Error> {
    let allowed = SocketAddr::from((Ipv4Addr::LOCALHOST, requested.port()));
    if requested != allowed {
        return Err(Error::NonLoopback(requested.ip()));
    }
    Ok(allowed)
}

fn transfer_length(length: usize) -> Result<u32, Error> {
    if length == 0 {
        return Err(Error::InvalidFrame("zero-length memory transfer"));
    }
    if length > MAX_PAYLOAD_BYTES {
        return Err(Error::PayloadTooLarge);
    }
    Ok(length as u32)
}
