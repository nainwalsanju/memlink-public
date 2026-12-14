use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use memlink_core::protocol::{FrameFlags, FrameHeader, OpCode, ProtocolError, HEADER_SIZE};
use memlink_core::{Client, Error, Host, MAX_PAYLOAD_BYTES, MAX_SLAB_BYTES};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::timeout;

const TEST_LIMIT: Duration = Duration::from_secs(5);
const IO_LIMIT: Duration = Duration::from_secs(2);
const SHORT_LIMIT: Duration = Duration::from_millis(120);
const SLAB_BYTES: usize = 128 * 1024;

fn loopback() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, 0))
}

async fn host(io_limit: Duration) -> (SocketAddr, JoinHandle<Result<(), Error>>) {
    let host = Host::bind(loopback(), SLAB_BYTES, io_limit).await.unwrap();
    (host.local_addr().unwrap(), tokio::spawn(host.serve()))
}

async fn finish(task: JoinHandle<Result<(), Error>>) -> Result<(), Error> {
    timeout(TEST_LIMIT, task).await.unwrap().unwrap()
}

fn header(opcode: OpCode, sequence: u64, lba: u64, body: &[u8]) -> FrameHeader {
    let mut header = FrameHeader::new(
        opcode,
        FrameFlags::empty(),
        0,
        sequence,
        lba,
        body.len().try_into().unwrap(),
        0,
    );
    header.seal_payload(body).unwrap();
    header
}

async fn send(peer: &mut TcpStream, frame: FrameHeader, body: &[u8]) {
    timeout(TEST_LIMIT, async {
        peer.write_all(frame.as_bytes()).await.unwrap();
        peer.write_all(body).await.unwrap();
    })
    .await
    .unwrap();
}

async fn receive(peer: &mut TcpStream) -> (FrameHeader, Vec<u8>) {
    timeout(TEST_LIMIT, async {
        let mut bytes = [0; HEADER_SIZE];
        peer.read_exact(&mut bytes).await.unwrap();
        let header = FrameHeader::parse_from_slice(&bytes).unwrap();
        let length = header.data_length() as usize;
        assert!(length <= MAX_PAYLOAD_BYTES);
        let mut payload = vec![0; length];
        peer.read_exact(&mut payload).await.unwrap();
        header.validate_payload(&payload).unwrap();
        (header, payload)
    })
    .await
    .unwrap()
}

async fn expect_rejection(mut peer: TcpStream, message: &str) {
    let (response, body) = receive(&mut peer).await;
    assert_eq!(response.op_code(), Ok(OpCode::ErrorResponse));
    assert_eq!(response.sequence_id(), 0);
    assert!(str::from_utf8(&body).unwrap().contains(message));
    assert_eq!(
        timeout(TEST_LIMIT, peer.read(&mut [0; 1]))
            .await
            .unwrap()
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn negotiates_version_measures_rtt_and_round_trips_bytes() {
    let (address, task) = host(IO_LIMIT).await;
    let mut client = Client::connect(address, IO_LIMIT).await.unwrap();
    let _measured_rtt = client.heartbeat().await.unwrap();
    assert_eq!(client.read(0, 4).await.unwrap(), [0; 4]);
    client.verify_round_trip(1, b"MemLink\0\xff").await.unwrap();
    client
        .verify_round_trip(16, &vec![0xa5; MAX_PAYLOAD_BYTES])
        .await
        .unwrap();
    assert_eq!(client.read(1, 9).await.unwrap(), b"MemLink\0\xff");
    drop(client);
    finish(task).await.unwrap();
}

#[tokio::test]
async fn refuses_non_loopback_and_invalid_slab_sizes() {
    let any = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0));
    assert!(matches!(
        Host::bind(any, 1, IO_LIMIT).await,
        Err(Error::NonLoopback(_))
    ));
    assert!(matches!(
        Client::connect(any, IO_LIMIT).await,
        Err(Error::NonLoopback(_))
    ));
    for size in [0, MAX_SLAB_BYTES + 1] {
        assert!(matches!(
            Host::bind(loopback(), size, IO_LIMIT).await,
            Err(Error::InvalidSlabSize(_))
        ));
    }
}

#[tokio::test]
async fn malformed_headers_are_rejected_and_connections_close() {
    for (offset, mask, error) in [
        (0, 1, ProtocolError::InvalidMagic),
        (4, 1, ProtocolError::UnsupportedVersion),
        (5, 0x80, ProtocolError::InvalidOpCode),
        (6, 0x80, ProtocolError::InvalidFlags),
        (46, 1, ProtocolError::NonzeroReserved),
    ] {
        let (address, task) = host(IO_LIMIT).await;
        let mut peer = TcpStream::connect(address).await.unwrap();
        let mut bytes = [0; HEADER_SIZE];
        bytes.copy_from_slice(header(OpCode::Hello, 1, 0, &[]).as_bytes());
        bytes[offset] ^= mask;
        timeout(TEST_LIMIT, peer.write_all(&bytes))
            .await
            .unwrap()
            .unwrap();
        expect_rejection(peer, &error.to_string()).await;
        assert!(matches!(finish(task).await, Err(Error::Protocol(actual)) if actual == error));
    }
}

#[tokio::test]
async fn rejects_oversized_body_from_its_header_without_waiting_for_body() {
    let (address, task) = host(IO_LIMIT).await;
    let mut peer = TcpStream::connect(address).await.unwrap();
    let oversized = FrameHeader::new(
        OpCode::Write,
        FrameFlags::PAYLOAD_CHECKSUM,
        0,
        1,
        0,
        u32::MAX,
        0,
    );
    send(&mut peer, oversized, &[]).await;
    expect_rejection(peer, "payload exceeds").await;
    assert!(matches!(finish(task).await, Err(Error::PayloadTooLarge)));
}

#[tokio::test]
async fn requires_hello_before_any_memory_request() {
    let (address, task) = host(IO_LIMIT).await;
    let mut peer = TcpStream::connect(address).await.unwrap();
    send(&mut peer, header(OpCode::Write, 1, 0, b"x"), b"x").await;
    expect_rejection(peer, "expected Hello").await;
    assert!(matches!(finish(task).await, Err(Error::InvalidFrame(_))));
}

#[tokio::test]
async fn rejects_ranges_beyond_the_slab_or_integer_limit() {
    for lba in [32, u64::MAX] {
        let (address, task) = host(IO_LIMIT).await;
        let mut client = Client::connect(address, IO_LIMIT).await.unwrap();
        assert!(matches!(
            client.write(lba, b"x").await,
            Err(Error::PeerRejected(_))
        ));
        assert!(matches!(finish(task).await, Err(Error::OutOfBounds)));
    }
}

#[tokio::test]
async fn rejects_read_lengths_above_the_transfer_limit() {
    let (address, task) = host(IO_LIMIT).await;
    let mut peer = TcpStream::connect(address).await.unwrap();
    send(&mut peer, header(OpCode::Hello, 1, 0, &[]), &[]).await;
    receive(&mut peer).await;
    let length = (MAX_PAYLOAD_BYTES as u32 + 1).to_be_bytes();
    send(&mut peer, header(OpCode::Read, 2, 0, &length), &length).await;
    expect_rejection(peer, "payload exceeds").await;
    assert!(matches!(finish(task).await, Err(Error::PayloadTooLarge)));
}

#[tokio::test]
async fn rejects_corrupted_write_payload_before_acknowledging_it() {
    let (address, task) = host(IO_LIMIT).await;
    let mut peer = TcpStream::connect(address).await.unwrap();
    send(&mut peer, header(OpCode::Hello, 1, 0, &[]), &[]).await;
    receive(&mut peer).await;
    send(&mut peer, header(OpCode::Write, 2, 0, b"x"), b"y").await;
    expect_rejection(peer, "payload checksum mismatch").await;
    assert!(matches!(
        finish(task).await,
        Err(Error::Protocol(
            ProtocolError::PayloadChecksumMismatch { .. }
        ))
    ));
}

#[tokio::test]
async fn rejects_disconnect_during_a_header_or_body() {
    for bytes in [1, HEADER_SIZE + 1] {
        let (address, task) = host(IO_LIMIT).await;
        let mut peer = TcpStream::connect(address).await.unwrap();
        send(&mut peer, header(OpCode::Hello, 1, 0, &[]), &[]).await;
        receive(&mut peer).await;
        let mut partial = header(OpCode::Write, 2, 0, b"xy").as_bytes().to_vec();
        partial.push(b'x');
        peer.write_all(&partial[..bytes]).await.unwrap();
        peer.shutdown().await.unwrap();
        assert!(
            matches!(finish(task).await, Err(Error::Io(error)) if error.kind() == io::ErrorKind::UnexpectedEof)
        );
    }
}

#[tokio::test]
async fn incomplete_header_expires_while_peer_stays_connected() {
    let (address, task) = host(SHORT_LIMIT).await;
    let mut peer = TcpStream::connect(address).await.unwrap();
    peer.write_all(b"M").await.unwrap();
    assert!(matches!(finish(task).await, Err(Error::TimedOut)));
}

#[tokio::test]
async fn client_deadline_covers_a_silent_peer() {
    let listener = TcpListener::bind(loopback()).await.unwrap();
    let address = listener.local_addr().unwrap();
    let (result, accepted) = timeout(TEST_LIMIT, async {
        tokio::join!(Client::connect(address, SHORT_LIMIT), listener.accept())
    })
    .await
    .unwrap();
    let _peer = accepted.unwrap().0;
    assert!(matches!(result, Err(Error::TimedOut)));
}

#[tokio::test]
async fn client_rejects_a_corrupted_read_response_and_closes_the_stream() {
    let listener = TcpListener::bind(loopback()).await.unwrap();
    let address = listener.local_addr().unwrap();
    let bad_peer = tokio::spawn(async move {
        let (mut peer, _) = listener.accept().await.unwrap();
        receive(&mut peer).await;
        send(&mut peer, header(OpCode::Ack, 1, 0, &[]), &[]).await;
        receive(&mut peer).await;
        send(&mut peer, header(OpCode::Ack, 2, 0, b"x"), b"y").await;
    });
    let mut client = Client::connect(address, IO_LIMIT).await.unwrap();
    assert!(matches!(
        client.read(0, 1).await,
        Err(Error::Protocol(
            ProtocolError::PayloadChecksumMismatch { .. }
        ))
    ));
    assert!(matches!(client.heartbeat().await, Err(Error::Disconnected)));
    timeout(TEST_LIMIT, bad_peer).await.unwrap().unwrap();
}

#[tokio::test]
async fn client_rejects_an_ack_with_the_wrong_sequence() {
    let listener = TcpListener::bind(loopback()).await.unwrap();
    let address = listener.local_addr().unwrap();
    let bad_peer = tokio::spawn(async move {
        let (mut peer, _) = listener.accept().await.unwrap();
        receive(&mut peer).await;
        send(&mut peer, header(OpCode::Ack, 2, 0, &[]), &[]).await;
    });
    assert!(matches!(
        Client::connect(address, IO_LIMIT).await,
        Err(Error::InvalidFrame(_))
    ));
    timeout(TEST_LIMIT, bad_peer).await.unwrap().unwrap();
}

#[tokio::test]
async fn client_rejects_wrong_readback_even_when_the_response_checksum_matches() {
    let listener = TcpListener::bind(loopback()).await.unwrap();
    let address = listener.local_addr().unwrap();
    let bad_peer = tokio::spawn(async move {
        let (mut peer, _) = listener.accept().await.unwrap();
        receive(&mut peer).await;
        send(&mut peer, header(OpCode::Ack, 1, 0, &[]), &[]).await;
        receive(&mut peer).await;
        send(&mut peer, header(OpCode::Ack, 2, 0, &[]), &[]).await;
        receive(&mut peer).await;
        send(&mut peer, header(OpCode::Ack, 3, 0, b"y"), b"y").await;
    });
    let mut client = Client::connect(address, IO_LIMIT).await.unwrap();
    assert!(matches!(
        client.verify_round_trip(0, b"x").await,
        Err(Error::ReadbackMismatch)
    ));
    timeout(TEST_LIMIT, bad_peer).await.unwrap().unwrap();
}
