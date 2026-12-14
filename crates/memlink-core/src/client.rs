use std::net::SocketAddr;
use std::time::{Duration, Instant};

use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::protocol::OpCode;
use crate::wire::Connection;
use crate::{loopback_only, transfer_length, Error};

/// A version-checked connection to a local MemLink host.
pub struct Client {
    connection: Option<Connection>,
    sequence: u64,
}

impl Client {
    /// Connects to 127.0.0.1 and checks the protocol version with Hello/Ack.
    pub async fn connect(address: SocketAddr, deadline: Duration) -> Result<Self, Error> {
        let address = loopback_only(address)?;
        let stream = timeout(deadline, TcpStream::connect(address)).await??;
        let mut client = Self {
            connection: Some(Connection::new(stream, deadline)?),
            sequence: 0,
        };
        client.exchange(OpCode::Hello, 0, &[], 0).await?;
        Ok(client)
    }

    /// Measures a real heartbeat request and acknowledgement round trip.
    pub async fn heartbeat(&mut self) -> Result<Duration, Error> {
        let start = Instant::now();
        self.exchange(OpCode::Heartbeat, 0, &[], 0).await?;
        Ok(start.elapsed())
    }

    /// Writes bytes starting at a 4096-byte logical block address.
    pub async fn write(&mut self, lba: u64, payload: &[u8]) -> Result<(), Error> {
        transfer_length(payload.len())?;
        self.exchange(OpCode::Write, lba, payload, 0).await?;
        Ok(())
    }

    /// Reads an exact byte count starting at a 4096-byte logical block address.
    pub async fn read(&mut self, lba: u64, length: usize) -> Result<Vec<u8>, Error> {
        let request = transfer_length(length)?.to_be_bytes();
        self.exchange(OpCode::Read, lba, &request, length).await
    }

    /// Writes, reads, and compares a payload byte for byte.
    pub async fn verify_round_trip(&mut self, lba: u64, payload: &[u8]) -> Result<(), Error> {
        self.write(lba, payload).await?;
        let readback = self.read(lba, payload.len()).await?;
        if readback != payload {
            self.connection = None;
            return Err(Error::ReadbackMismatch);
        }
        Ok(())
    }

    async fn exchange(
        &mut self,
        request: OpCode,
        lba: u64,
        body: &[u8],
        reply_length: usize,
    ) -> Result<Vec<u8>, Error> {
        // Returning early or cancelling the future drops a possibly partial stream.
        let mut connection = self.connection.take().ok_or(Error::Disconnected)?;
        let sequence = self
            .sequence
            .checked_add(1)
            .ok_or(Error::InvalidFrame("sequence exhausted"))?;
        connection.send(request, sequence, lba, body).await?;
        let (header, payload) = connection.receive().await?.ok_or(Error::Disconnected)?;
        let op = header.op_code()?;
        if op == OpCode::ErrorResponse && header.sequence_id() == 0 && header.lba_offset() == 0 {
            let message = String::from_utf8(payload)
                .map_err(|_| Error::InvalidFrame("error response must be UTF-8"))?;
            return Err(Error::PeerRejected(message));
        }
        if op != OpCode::Ack || header.sequence_id() != sequence || header.lba_offset() != lba {
            return Err(Error::InvalidFrame(
                "unexpected response opcode, sequence, or LBA",
            ));
        }
        if payload.len() != reply_length {
            return Err(Error::InvalidFrame("unexpected response payload length"));
        }
        self.sequence = sequence;
        self.connection = Some(connection);
        Ok(payload)
    }
}
