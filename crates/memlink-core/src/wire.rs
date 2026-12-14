use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::protocol::{FrameFlags, FrameHeader, OpCode, HEADER_SIZE};
use crate::{Error, MAX_PAYLOAD_BYTES};

pub(crate) struct Connection {
    stream: TcpStream,
    deadline: Duration,
}

impl Connection {
    pub(crate) fn new(stream: TcpStream, deadline: Duration) -> Result<Self, Error> {
        stream.set_nodelay(true)?;
        Ok(Self { stream, deadline })
    }

    pub(crate) async fn receive(&mut self) -> Result<Option<(FrameHeader, Vec<u8>)>, Error> {
        timeout(self.deadline, async {
            let mut bytes = [0; HEADER_SIZE];
            let received = self.stream.read(&mut bytes).await?;
            if received == 0 {
                return Ok(None);
            }
            self.stream.read_exact(&mut bytes[received..]).await?;
            let header = FrameHeader::parse_from_slice(&bytes)?;
            let length =
                usize::try_from(header.data_length()).map_err(|_| Error::PayloadTooLarge)?;
            if length > MAX_PAYLOAD_BYTES {
                return Err(Error::PayloadTooLarge);
            }
            if header.session_id() != 0 || header.queue_id() != 0 {
                return Err(Error::InvalidFrame(
                    "loopback requires zero session and queue IDs",
                ));
            }
            if !(header.flags() - FrameFlags::PAYLOAD_CHECKSUM).is_empty() {
                return Err(Error::InvalidFrame("unsupported loopback frame flags"));
            }
            let mut payload = vec![0; length];
            self.stream.read_exact(&mut payload).await?;
            header.validate_payload(&payload)?;
            Ok(Some((header, payload)))
        })
        .await?
    }

    pub(crate) async fn send(
        &mut self,
        op: OpCode,
        sequence: u64,
        lba: u64,
        payload: &[u8],
    ) -> Result<(), Error> {
        if payload.len() > MAX_PAYLOAD_BYTES {
            return Err(Error::PayloadTooLarge);
        }
        let mut header = FrameHeader::new(
            op,
            FrameFlags::empty(),
            0,
            sequence,
            lba,
            payload.len() as u32,
            0,
        );
        header.seal_payload(payload)?;
        timeout(self.deadline, async {
            self.stream.write_all(header.as_bytes()).await?;
            self.stream.write_all(payload).await
        })
        .await??;
        Ok(())
    }
}
