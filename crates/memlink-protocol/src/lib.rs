#![no_std]
#![deny(missing_docs)]

//! # MemLink Protocol
//!
//! Fixed-size, big-endian wire headers for MemLink. The Rust header type is
//! 64-byte aligned. Decoding copies a header so the input bytes can start at
//! any address.

#[cfg(feature = "std")]
extern crate std;

/// Wire header layout, opcodes, and frame validation.
pub mod frame;

pub use frame::{
    FrameFlags, FrameHeader, OpCode, ProtocolError, HEADER_SIZE, MEMLINK_MAGIC, MEMLINK_VERSION,
};
