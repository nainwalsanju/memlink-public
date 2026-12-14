use std::io;
use std::net::SocketAddr;
use std::ops::Range;
use std::time::Duration;

use tokio::net::TcpListener;

use crate::protocol::OpCode;
use crate::wire::Connection;
use crate::{loopback_only, transfer_length, Error, BLOCK_BYTES, MAX_SLAB_BYTES};

/// One listening host and its private, zero-initialized slab.
pub struct Host {
    listener: TcpListener,
    slab: Vec<u8>,
    deadline: Duration,
}

impl Host {
    /// Binds to 127.0.0.1 and allocates a bounded slab. Port zero is allowed.
    pub async fn bind(
        address: SocketAddr,
        slab_bytes: usize,
        deadline: Duration,
    ) -> Result<Self, Error> {
        let address = loopback_only(address)?;
        if !(1..=MAX_SLAB_BYTES).contains(&slab_bytes) {
            return Err(Error::InvalidSlabSize(slab_bytes));
        }
        let listener = TcpListener::bind(address).await?;
        let mut slab = Vec::new();
        slab.try_reserve_exact(slab_bytes)?;
        slab.resize(slab_bytes, 0);
        Ok(Self {
            listener,
            slab,
            deadline,
        })
    }

    /// Returns the bound address, including the selected port.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Serves one connection until EOF or failure. Dropping the future closes
    /// the listener or active connection and releases the slab.
    pub async fn serve(mut self) -> Result<(), Error> {
        let (stream, _) = self.listener.accept().await?;
        drop(self.listener);
        let mut connection = Connection::new(stream, self.deadline)?;
        let result = serve_client(&mut connection, &mut self.slab).await;
        if let Err(
            error @ (Error::Protocol(_)
            | Error::InvalidFrame(_)
            | Error::PayloadTooLarge
            | Error::OutOfBounds),
        ) = &result
        {
            let message = error.to_string();
            let _ = connection
                .send(OpCode::ErrorResponse, 0, 0, message.as_bytes())
                .await;
        }
        result
    }
}

async fn serve_client(connection: &mut Connection, slab: &mut [u8]) -> Result<(), Error> {
    for sequence in 1..=u64::MAX {
        let Some((header, body)) = connection.receive().await? else {
            return if sequence == 1 {
                Err(Error::Disconnected)
            } else {
                Ok(())
            };
        };
        if header.sequence_id() != sequence {
            return Err(Error::InvalidFrame("unexpected request sequence"));
        }
        let lba = header.lba_offset();
        let reply: &[u8] = match (sequence == 1, header.op_code()?) {
            (true, OpCode::Hello) | (false, OpCode::Heartbeat) => {
                if lba != 0 || !body.is_empty() {
                    return Err(Error::InvalidFrame(
                        "control frame requires zero LBA and empty body",
                    ));
                }
                &[]
            }
            (true, _) => return Err(Error::InvalidFrame("expected Hello version handshake")),
            (false, OpCode::Write) => {
                let range = slab_range(slab.len(), lba, body.len())?;
                slab[range].copy_from_slice(&body);
                &[]
            }
            (false, OpCode::Read) => {
                let encoded_length = body
                    .as_slice()
                    .try_into()
                    .map_err(|_| Error::InvalidFrame("read request requires a four-byte length"))?;
                let length = usize::try_from(u32::from_be_bytes(encoded_length))
                    .map_err(|_| Error::PayloadTooLarge)?;
                &slab[slab_range(slab.len(), lba, length)?]
            }
            (false, _) => return Err(Error::InvalidFrame("opcode is unavailable on loopback")),
        };
        connection.send(OpCode::Ack, sequence, lba, reply).await?;
    }
    Ok(())
}

fn slab_range(capacity: usize, lba: u64, length: usize) -> Result<Range<usize>, Error> {
    transfer_length(length)?;
    let start = lba
        .checked_mul(BLOCK_BYTES)
        .and_then(|bytes| usize::try_from(bytes).ok())
        .ok_or(Error::OutOfBounds)?;
    let end = start
        .checked_add(length)
        .filter(|end| *end <= capacity)
        .ok_or(Error::OutOfBounds)?;
    Ok(start..end)
}
