use bitflags::bitflags;
use core::fmt;
use crc32fast::Hasher;
use zerocopy::{AsBytes, FromBytes, FromZeroes};

/// Magic identifier: "MLNK" in ASCII (0x4D4C4E4B)
pub const MEMLINK_MAGIC: u32 = 0x4D4C4E4B;

/// Protocol version with full header coverage and mandatory payload checksums.
pub const MEMLINK_VERSION: u8 = 0x02;

/// Fixed wire header size in bytes
pub const HEADER_SIZE: usize = 64;

bitflags! {
    /// Operational modifier flags for MemLink frames
    #[repr(transparent)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct FrameFlags: u16 {
        /// Receiver must acknowledge frame receipt immediately
        const ACK_REQUESTED     = 1 << 0;
        /// Direct I/O: bypass host intermediate cache
        const DIRECT_IO         = 1 << 1;
        /// Payload is compressed using LZ4
        const COMPRESSED_LZ4    = 1 << 2;
        /// Frame originated from emergency NVMe spillover buffer
        const SPILLOVER_REPLAY  = 1 << 3;
        /// Frame carries a CRC-32/ISO-HDLC checksum of its nonempty payload.
        const PAYLOAD_CHECKSUM  = 1 << 4;
        /// Barrier flush: sync physical RAM/flash before acknowledgment
        const FORCE_FLUSH       = 1 << 5;
        /// Jumbo Frame PDU (payload size > 1500 bytes)
        const JUMBO_PAYLOAD     = 1 << 6;
    }
}

/// Core protocol operation codes
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpCode {
    /// Read block range from Host RAM
    Read = 0x01,
    /// Write block range to Host RAM
    Write = 0x02,
    /// Flush volatile buffers to persistent media
    Flush = 0x03,
    /// Discard/TRIM unused blocks
    Trim = 0x04,
    /// Keep-alive heartbeat & micro-latency probe
    Heartbeat = 0x05,
    /// Dynamic memory balloon resize request
    BalloonResize = 0x06,
    /// Begin emergency spillover journal replay
    JournalDrainStart = 0x07,
    /// Acknowledge journal replay chunk
    JournalDrainAck = 0x08,
    /// Dynamic Path MTU discovery probe
    PmtuProbe = 0x09,
    /// Standard operation acknowledgment
    Ack = 0x0A,
    /// Check protocol compatibility before issuing requests.
    Hello = 0x0B,
    /// Error status response
    ErrorResponse = 0xFF,
}

impl OpCode {
    /// Converts a raw u8 value to an `OpCode`
    #[inline(always)]
    pub fn from_u8(val: u8) -> Option<Self> {
        match val {
            0x01 => Some(OpCode::Read),
            0x02 => Some(OpCode::Write),
            0x03 => Some(OpCode::Flush),
            0x04 => Some(OpCode::Trim),
            0x05 => Some(OpCode::Heartbeat),
            0x06 => Some(OpCode::BalloonResize),
            0x07 => Some(OpCode::JournalDrainStart),
            0x08 => Some(OpCode::JournalDrainAck),
            0x09 => Some(OpCode::PmtuProbe),
            0x0A => Some(OpCode::Ack),
            0x0B => Some(OpCode::Hello),
            0xFF => Some(OpCode::ErrorResponse),
            _ => None,
        }
    }
}

/// Errors encountered when validating a wire header or its payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolError {
    /// Magic constant does not match 0x4D4C4E4B ("MLNK")
    InvalidMagic,
    /// Protocol version is unsupported
    UnsupportedVersion,
    /// Header CRC-32 does not match the covered wire bytes.
    HeaderChecksumMismatch {
        /// Checksum value specified in the header
        expected: u32,
        /// Checksum calculated from the received byte stream
        actual: u32,
    },
    /// Buffer passed is smaller than 64 bytes
    BufferTooShort,
    /// OpCode value is unknown or reserved
    InvalidOpCode,
    /// At least one flag bit is unknown.
    InvalidFlags,
    /// Reserved bytes are nonzero.
    NonzeroReserved,
    /// Nonempty payloads require the checksum flag. Empty payloads require
    /// both the flag and the checksum field to be zero.
    InvalidPayloadChecksumFlag,
    /// The number of payload bytes differs from the header declaration.
    PayloadLengthMismatch {
        /// Declared wire length.
        expected: u32,
        /// Supplied payload length.
        actual: usize,
    },
    /// Payload CRC-32 does not match the received bytes.
    PayloadChecksumMismatch {
        /// Checksum specified in the header.
        expected: u32,
        /// Checksum calculated from the payload.
        actual: u32,
    },
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMagic => f.write_str("invalid frame magic"),
            Self::UnsupportedVersion => f.write_str("unsupported protocol version"),
            Self::HeaderChecksumMismatch { .. } => f.write_str("header checksum mismatch"),
            Self::BufferTooShort => f.write_str("incomplete frame header"),
            Self::InvalidOpCode => f.write_str("unknown opcode"),
            Self::InvalidFlags => f.write_str("unknown flag bits"),
            Self::NonzeroReserved => f.write_str("nonzero reserved header bytes"),
            Self::InvalidPayloadChecksumFlag => {
                f.write_str("invalid payload checksum flag or field")
            }
            Self::PayloadLengthMismatch { expected, actual } => {
                write!(f, "expected {expected} payload bytes, received {actual}")
            }
            Self::PayloadChecksumMismatch { .. } => f.write_str("payload checksum mismatch"),
        }
    }
}

impl core::error::Error for ProtocolError {}

/// 64-byte binary frame header.
///
/// The Rust value has 64-byte alignment and contains big-endian wire bytes.
/// Network buffers can have arbitrary alignment.
#[repr(C, align(64))]
#[derive(Debug, Clone, Copy, AsBytes, FromBytes, FromZeroes)]
pub struct FrameHeader {
    /// Magic identifier (0x4D4C4E4B)
    magic: [u8; 4],
    /// Protocol version
    version: u8,
    /// Operation code
    raw_op_code: u8,
    /// Protocol modifier flags (Big-Endian)
    raw_flags: u16,
    /// Session epoch identifier (Big-Endian)
    raw_session_id: u64,
    /// Monotonic per-queue sequence number (Big-Endian)
    raw_sequence_id: u64,
    /// Logical Block Address offset in 4096-byte sectors (Big-Endian)
    raw_lba_offset: u64,
    /// Payload length in bytes (Big-Endian)
    raw_data_length: u32,
    /// CRC-32/ISO-HDLC of bytes 0..36 followed by bytes 40..64 (big-endian).
    raw_header_crc: u32,
    /// Checksum of trailing payload (0 if not flagged, Big-Endian)
    raw_payload_crc: u32,
    /// Virtual queue identifier (Big-Endian)
    raw_queue_id: u16,
    /// Reserved wire bytes, required to be zero.
    reserved: [u8; 18],
}

// Compile-time layout invariants
const _: () = assert!(core::mem::size_of::<FrameHeader>() == 64);
const _: () = assert!(core::mem::align_of::<FrameHeader>() == 64);

impl FrameHeader {
    /// Creates a new `FrameHeader` with fields initialized in Network Byte Order
    #[inline]
    pub fn new(
        op_code: OpCode,
        flags: FrameFlags,
        session_id: u64,
        sequence_id: u64,
        lba_offset: u64,
        data_length: u32,
        queue_id: u16,
    ) -> Self {
        let mut header = Self {
            magic: MEMLINK_MAGIC.to_be_bytes(),
            version: MEMLINK_VERSION,
            raw_op_code: op_code as u8,
            raw_flags: flags.bits().to_be(),
            raw_session_id: session_id.to_be(),
            raw_sequence_id: sequence_id.to_be(),
            raw_lba_offset: lba_offset.to_be(),
            raw_data_length: data_length.to_be(),
            raw_header_crc: 0,
            raw_payload_crc: 0,
            raw_queue_id: queue_id.to_be(),
            reserved: [0; 18],
        };
        header.seal();
        header
    }

    /// Copies and validates the first 64 wire bytes, regardless of alignment.
    ///
    /// The caller must enforce a payload limit before reading or allocating the
    /// body, then pass the body to [Self::validate_payload].
    pub fn parse_from_slice(bytes: &[u8]) -> Result<Self, ProtocolError> {
        let prefix = bytes
            .get(..HEADER_SIZE)
            .ok_or(ProtocolError::BufferTooShort)?;
        let header = Self::read_from(prefix).ok_or(ProtocolError::BufferTooShort)?;
        if header.magic != MEMLINK_MAGIC.to_be_bytes() {
            return Err(ProtocolError::InvalidMagic);
        }
        if header.version != MEMLINK_VERSION {
            return Err(ProtocolError::UnsupportedVersion);
        }
        header.op_code()?;
        if FrameFlags::from_bits(u16::from_be(header.raw_flags)).is_none() {
            return Err(ProtocolError::InvalidFlags);
        }
        if header.reserved != [0; 18] {
            return Err(ProtocolError::NonzeroReserved);
        }
        let calculated = header_checksum(prefix);
        if calculated != header.header_crc() {
            return Err(ProtocolError::HeaderChecksumMismatch {
                expected: header.header_crc(),
                actual: calculated,
            });
        }
        let checksummed = header.flags().contains(FrameFlags::PAYLOAD_CHECKSUM);
        if checksummed != (header.data_length() != 0) || (!checksummed && header.payload_crc() != 0)
        {
            return Err(ProtocolError::InvalidPayloadChecksumFlag);
        }
        Ok(header)
    }

    /// Returns the header's wire bytes.
    pub fn as_bytes(&self) -> &[u8] {
        AsBytes::as_bytes(self)
    }

    /// Calculates the header checksum after writing the canonical magic and version.
    pub fn seal(&mut self) {
        self.magic = MEMLINK_MAGIC.to_be_bytes();
        self.version = MEMLINK_VERSION;
        self.raw_header_crc = header_checksum(self.as_bytes()).to_be();
    }

    // --- Endianness-Safe Getters ---

    /// Returns the decoded OpCode
    #[inline(always)]
    pub fn op_code(&self) -> Result<OpCode, ProtocolError> {
        OpCode::from_u8(self.raw_op_code).ok_or(ProtocolError::InvalidOpCode)
    }

    /// Returns the active frame flags
    #[inline(always)]
    pub fn flags(&self) -> FrameFlags {
        FrameFlags::from_bits_retain(u16::from_be(self.raw_flags))
    }

    /// Returns the session ID in host endianness
    #[inline(always)]
    pub fn session_id(&self) -> u64 {
        u64::from_be(self.raw_session_id)
    }

    /// Returns the sequence ID in host endianness
    #[inline(always)]
    pub fn sequence_id(&self) -> u64 {
        u64::from_be(self.raw_sequence_id)
    }

    /// Returns the target LBA sector offset in host endianness
    #[inline(always)]
    pub fn lba_offset(&self) -> u64 {
        u64::from_be(self.raw_lba_offset)
    }

    /// Returns the payload length in bytes in host endianness
    #[inline(always)]
    pub fn data_length(&self) -> u32 {
        u32::from_be(self.raw_data_length)
    }

    /// Returns the header CRC-32 in host endianness.
    #[inline(always)]
    pub fn header_crc(&self) -> u32 {
        u32::from_be(self.raw_header_crc)
    }

    /// Returns the payload CRC-32 in host endianness.
    #[inline(always)]
    pub fn payload_crc(&self) -> u32 {
        u32::from_be(self.raw_payload_crc)
    }

    /// Returns the target virtual queue ID in host endianness
    #[inline(always)]
    pub fn queue_id(&self) -> u16 {
        u16::from_be(self.raw_queue_id)
    }

    /// Records the checksum of an exact-length payload and reseals the header.
    pub fn seal_payload(&mut self, payload: &[u8]) -> Result<(), ProtocolError> {
        self.check_payload_length(payload.len())?;
        let mut flags = self.flags();
        flags.set(FrameFlags::PAYLOAD_CHECKSUM, !payload.is_empty());
        self.raw_flags = flags.bits().to_be();
        self.raw_payload_crc = crc32fast::hash(payload).to_be();
        self.seal();
        Ok(())
    }

    /// Validates the exact body length and checksum after parsing the header.
    pub fn validate_payload(&self, payload: &[u8]) -> Result<(), ProtocolError> {
        self.check_payload_length(payload.len())?;
        let actual = crc32fast::hash(payload);
        let expected = self.payload_crc();
        if actual != expected {
            return Err(ProtocolError::PayloadChecksumMismatch { expected, actual });
        }
        Ok(())
    }

    fn check_payload_length(&self, actual: usize) -> Result<(), ProtocolError> {
        let expected = self.data_length();
        if usize::try_from(expected).ok() != Some(actual) {
            return Err(ProtocolError::PayloadLengthMismatch { expected, actual });
        }
        Ok(())
    }
}

fn header_checksum(bytes: &[u8]) -> u32 {
    let mut hasher = Hasher::new();
    hasher.update(&bytes[..36]);
    hasher.update(&bytes[40..HEADER_SIZE]);
    hasher.finalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_header_size_and_alignment() {
        assert_eq!(core::mem::size_of::<FrameHeader>(), 64);
        assert_eq!(core::mem::align_of::<FrameHeader>(), 64);
    }

    #[test]
    fn test_roundtrip_seal_and_parse() {
        #[repr(align(64))]
        struct AlignedBuffer([u8; 64]);

        let mut buf = AlignedBuffer([0u8; 64]);
        let mut original = FrameHeader::new(
            OpCode::Write,
            FrameFlags::DIRECT_IO | FrameFlags::ACK_REQUESTED,
            0x1122334455667788,
            42,
            1024,
            4096,
            1,
        );
        original.seal_payload(&[0; 4096]).unwrap();

        buf.0
            .copy_from_slice(zerocopy::AsBytes::as_bytes(&original));

        let parsed = FrameHeader::parse_from_slice(&buf.0).expect("Header parse failed");
        assert_eq!(parsed.op_code().unwrap(), OpCode::Write);
        assert_eq!(parsed.session_id(), 0x1122334455667788);
        assert_eq!(parsed.sequence_id(), 42);
        assert_eq!(parsed.lba_offset(), 1024);
        assert_eq!(parsed.data_length(), 4096);
        assert_eq!(parsed.queue_id(), 1);
        assert!(parsed.flags().contains(FrameFlags::DIRECT_IO));
        assert!(parsed.flags().contains(FrameFlags::ACK_REQUESTED));
    }

    #[test]
    fn parses_ordinary_unaligned_network_bytes() {
        #[repr(align(64))]
        struct AlignedBuffer([u8; HEADER_SIZE + 1]);

        let header = FrameHeader::new(OpCode::Heartbeat, FrameFlags::empty(), 0, 1, 0, 0, 0);
        let mut buffer = AlignedBuffer([0; HEADER_SIZE + 1]);
        buffer.0[1..].copy_from_slice(header.as_bytes());
        let parsed = FrameHeader::parse_from_slice(&buffer.0[1..]).unwrap();
        assert_eq!(parsed.op_code(), Ok(OpCode::Heartbeat));
    }

    #[test]
    fn parser_rejects_an_unknown_opcode_even_with_a_valid_checksum() {
        let mut header = FrameHeader::new(OpCode::Heartbeat, FrameFlags::empty(), 0, 1, 0, 0, 0);
        header.raw_op_code = 0x7f;
        header.seal();
        assert!(matches!(
            FrameHeader::parse_from_slice(header.as_bytes()),
            Err(ProtocolError::InvalidOpCode)
        ));
    }

    #[test]
    fn checksum_covers_the_queue_id() {
        let mut header = FrameHeader::new(OpCode::Heartbeat, FrameFlags::empty(), 0, 1, 0, 0, 0);
        header.raw_queue_id = 1u16.to_be();
        assert!(matches!(
            FrameHeader::parse_from_slice(header.as_bytes()),
            Err(ProtocolError::HeaderChecksumMismatch { .. })
        ));
    }

    #[test]
    fn encodes_wire_fields_in_big_endian_order() {
        let mut header = FrameHeader::new(
            OpCode::Write,
            FrameFlags::ACK_REQUESTED,
            0x0102_0304_0506_0708,
            0x1112_1314_1516_1718,
            0x2122_2324_2526_2728,
            9,
            0x3132,
        );
        header.seal_payload(b"123456789").unwrap();
        let bytes = header.as_bytes();
        assert_eq!(&bytes[..8], b"MLNK\x02\x02\x00\x11");
        assert_eq!(&bytes[8..16], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(
            &bytes[16..24],
            &[0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18]
        );
        assert_eq!(
            &bytes[24..32],
            &[0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28]
        );
        assert_eq!(&bytes[32..36], &[0, 0, 0, 9]);
        assert_eq!(&bytes[40..44], &[0xcb, 0xf4, 0x39, 0x26]);
        assert_eq!(&bytes[44..46], &[0x31, 0x32]);
        assert_eq!(&bytes[46..], &[0; 18]);
    }

    #[test]
    fn rejects_invalid_magic_version_flags_reserved_and_short_headers() {
        let header = FrameHeader::new(OpCode::Hello, FrameFlags::empty(), 0, 1, 0, 0, 0);
        for (offset, bits, expected) in [
            (0, 1, ProtocolError::InvalidMagic),
            (4, 1, ProtocolError::UnsupportedVersion),
            (6, 0x80, ProtocolError::InvalidFlags),
            (46, 1, ProtocolError::NonzeroReserved),
        ] {
            let mut bytes = [0; HEADER_SIZE];
            bytes.copy_from_slice(header.as_bytes());
            bytes[offset] ^= bits;
            assert_eq!(FrameHeader::parse_from_slice(&bytes).unwrap_err(), expected);
        }
        assert_eq!(
            FrameHeader::parse_from_slice(&header.as_bytes()[..63]).unwrap_err(),
            ProtocolError::BufferTooShort
        );
    }

    #[test]
    fn validates_exact_payload_length_and_ieee_crc32() {
        let mut header = FrameHeader::new(OpCode::Write, FrameFlags::empty(), 0, 1, 0, 9, 0);
        header.seal_payload(b"123456789").unwrap();
        let parsed = FrameHeader::parse_from_slice(header.as_bytes()).unwrap();
        assert_eq!(parsed.payload_crc(), 0xcbf4_3926);
        assert_eq!(parsed.validate_payload(b"123456789"), Ok(()));
        for payload in [&b"12345678"[..], &b"1234567890"[..]] {
            assert_eq!(
                parsed.validate_payload(payload),
                Err(ProtocolError::PayloadLengthMismatch {
                    expected: 9,
                    actual: payload.len(),
                })
            );
        }
        assert!(matches!(
            parsed.validate_payload(b"123456780"),
            Err(ProtocolError::PayloadChecksumMismatch { .. })
        ));
    }

    #[test]
    fn rejects_checksum_fields_inconsistent_with_body_length() {
        for (flags, length) in [(FrameFlags::PAYLOAD_CHECKSUM, 0), (FrameFlags::empty(), 1)] {
            let header = FrameHeader::new(OpCode::Write, flags, 0, 1, 0, length, 0);
            assert_eq!(
                FrameHeader::parse_from_slice(header.as_bytes()).unwrap_err(),
                ProtocolError::InvalidPayloadChecksumFlag
            );
        }
        let mut header = FrameHeader::new(OpCode::Hello, FrameFlags::empty(), 0, 1, 0, 0, 0);
        header.raw_payload_crc = 1u32.to_be();
        header.seal();
        assert_eq!(
            FrameHeader::parse_from_slice(header.as_bytes()).unwrap_err(),
            ProtocolError::InvalidPayloadChecksumFlag
        );
    }
}
