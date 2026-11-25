//! Bare UDP and TCP exchanges of a single DNS-framed message.
//!
//! TCP uses the standard DNS-over-TCP framing: a big-endian `u16` length
//! followed by the payload. Messages can be sent through an Anonymized
//! `DNSCrypt` relay. Deciding when to fall back from UDP to TCP is left to the
//! caller.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;

use crate::{Error, Sockets, Timeouts};

/// Prefix of every query sent to an Anonymized `DNSCrypt` relay.
pub(crate) const ANON_MAGIC: [u8; 10] = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0];

const UDP_MAX_ATTEMPTS: u32 = 2;
const UDP_RETRY_DELAY: Duration = Duration::from_millis(200);
const UDP_BUF_SIZE: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Transport {
    Udp,
    Tcp,
}

/// Send `message` to `server`, through `relay` if given, on a socket from
/// `sockets`, and return the reply as validated and decoded by `open`.
///
/// # Errors
///
/// As [`udp_exchange`], or as [`tcp_exchange`] and `open`.
pub(crate) async fn exchange<T: Send>(
    sockets: &dyn Sockets,
    server: SocketAddr,
    relay: Option<SocketAddr>,
    message: &[u8],
    transport: Transport,
    timeouts: Timeouts,
    open: impl Fn(&[u8]) -> Result<T, Error> + Send + Sync,
) -> Result<T, Error> {
    let relayed = relay.map(|relay| (relay, relay_query(server, message)));
    let (target, message) = relayed
        .as_ref()
        .map_or((server, message), |(relay, query)| {
            (*relay, query.as_slice())
        });
    match transport {
        Transport::Udp => udp_exchange(sockets, target, message, timeouts.udp, open).await,
        Transport::Tcp => open(&tcp_exchange(sockets, target, message, timeouts.tcp).await?),
    }
}

/// `<anon-magic> <server-ip as IPv6> <server-port> <message>`, per the
/// Anonymized `DNSCrypt` specification.
fn relay_query(server: SocketAddr, message: &[u8]) -> Vec<u8> {
    let ip = match server.ip() {
        IpAddr::V4(v4) => v4.to_ipv6_mapped(),
        IpAddr::V6(v6) => v6,
    };
    [
        ANON_MAGIC.as_slice(),
        &ip.octets(),
        &server.port().to_be_bytes(),
        message,
    ]
    .concat()
}

/// Send `message` over UDP, retrying once on timeout, and return the first
/// reply that `open` accepts.
///
/// The socket is connected, so the kernel drops datagrams from any source
/// other than `server`. Replies `open` rejects are skipped, so a spoofed
/// datagram cannot end the exchange before the genuine reply arrives.
///
/// # Errors
///
/// The last rejection from `open` if no reply was accepted, otherwise
/// [`Error::Network`] if the socket cannot be set up, an attempt fails (e.g.
/// the port is unreachable), or every attempt exceeds `attempt_timeout`.
pub(crate) async fn udp_exchange<T: Send>(
    sockets: &dyn Sockets,
    server: SocketAddr,
    message: &[u8],
    attempt_timeout: Duration,
    open: impl Fn(&[u8]) -> Result<T, Error> + Send + Sync,
) -> Result<T, Error> {
    let socket = sockets.udp(server)?;
    socket.connect(server).await?;

    let mut buf = vec![0u8; UDP_BUF_SIZE];
    let mut rejected = None;
    let mut last_err = io::Error::from(io::ErrorKind::TimedOut);
    for attempt in 1..=UDP_MAX_ATTEMPTS {
        if attempt > 1 {
            tokio::time::sleep(UDP_RETRY_DELAY).await;
        }
        let exchange = async {
            socket.send(message).await?;
            loop {
                let len = socket.recv(&mut buf).await?;
                match open(buf.get(..len).unwrap_or_default()) {
                    Ok(reply) => return Ok::<_, io::Error>(reply),
                    Err(e) => rejected = Some(e),
                }
            }
        };
        match timeout(attempt_timeout, exchange).await {
            Ok(Ok(reply)) => return Ok(reply),
            Ok(Err(e)) => {
                last_err = e;
                break;
            }
            Err(_) => last_err = io::ErrorKind::TimedOut.into(),
        }
    }
    Err(rejected.unwrap_or_else(|| last_err.into()))
}

/// Send `message` over TCP and return the reply payload.
///
/// # Errors
///
/// [`Error::Protocol`] if `message` exceeds 65535 bytes, or
/// [`Error::Network`] if connecting, writing or reading fails, or the whole
/// exchange exceeds `exchange_timeout`.
pub(crate) async fn tcp_exchange(
    sockets: &dyn Sockets,
    server: SocketAddr,
    message: &[u8],
    exchange_timeout: Duration,
) -> Result<Vec<u8>, Error> {
    let len = u16::try_from(message.len())
        .map_err(|_| Error::Protocol("message too large for DNS-over-TCP framing"))?;
    let mut framed = Vec::with_capacity(message.len().saturating_add(2));
    framed.extend_from_slice(&len.to_be_bytes());
    framed.extend_from_slice(message);

    let exchange = async {
        let mut stream = sockets.tcp(server)?.connect(server).await?;
        stream.write_all(&framed).await?;
        let mut len_buf = [0u8; 2];
        stream.read_exact(&mut len_buf).await?;
        let mut reply = vec![0u8; usize::from(u16::from_be_bytes(len_buf))];
        stream.read_exact(&mut reply).await?;
        Ok::<_, io::Error>(reply)
    };
    timeout(exchange_timeout, exchange)
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
        .map_err(Error::from)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use tokio::net::UdpSocket;

    use super::*;
    use crate::sockets::SystemSockets;

    const T: Duration = Duration::from_secs(2);

    fn random_payload() -> Vec<u8> {
        let mut payload = vec![0u8; rand::random_range(1..512)];
        rand::fill(&mut payload[..]);
        payload
    }

    fn accept(reply: &[u8]) -> Result<Vec<u8>, Error> {
        if reply == b"junk" {
            Err(Error::Protocol("junk"))
        } else {
            Ok(reply.to_vec())
        }
    }

    /// Echoes once, after a datagram from another source and junk from its own.
    async fn udp_echo_after_junk(bind: &str) -> Option<SocketAddr> {
        let server = UdpSocket::bind(bind).await.ok()?;
        let spoofer = UdpSocket::bind(bind).await.ok()?;
        let addr = server.local_addr().ok()?;
        tokio::spawn(async move {
            let mut buf = [0u8; 1024];
            let (len, client) = server.recv_from(&mut buf).await.unwrap();
            spoofer.send_to(b"spoofed", client).await.unwrap();
            server.send_to(b"junk", client).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            server.send_to(&buf[..len], client).await.unwrap();
        });
        Some(addr)
    }

    #[tokio::test]
    async fn test_udp_skips_other_sources_and_rejected_replies_on_both_families() {
        for bind in ["127.0.0.1:0", "[::1]:0"] {
            // Skip IPv6 on hosts without an IPv6 loopback.
            let Some(server) = udp_echo_after_junk(bind).await else {
                continue;
            };
            let payload = random_payload();
            assert_eq!(
                udp_exchange(&SystemSockets, server, &payload, T, accept)
                    .await
                    .unwrap(),
                payload
            );
        }
    }

    #[tokio::test]
    async fn test_udp_reports_refused_silent_and_rejecting_servers() {
        let short = Duration::from_millis(50);

        // Bind then drop to get a port with nothing listening.
        let refused = UdpSocket::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap();
        let started = std::time::Instant::now();
        let err = udp_exchange(&SystemSockets, refused, b"x", short, accept)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Network(e) if e.kind() == io::ErrorKind::ConnectionRefused));
        assert!(
            started.elapsed() < UDP_RETRY_DELAY,
            "refusal is not retried"
        );

        let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let err = udp_exchange(
            &SystemSockets,
            silent.local_addr().unwrap(),
            b"x",
            short,
            accept,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, Error::Network(e) if e.kind() == io::ErrorKind::TimedOut));

        let junk = udp_echo_after_junk("127.0.0.1:0").await.unwrap();
        let err = udp_exchange(&SystemSockets, junk, b"junk", short, accept)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Protocol("junk")));
    }

    #[test]
    fn test_relay_query_matches_spec_example() {
        let message = random_payload();
        let relayed = relay_query("192.0.2.1:443".parse().unwrap(), &message);
        let mut header = ANON_MAGIC.to_vec();
        header.extend_from_slice(&[0; 10]);
        header.extend_from_slice(&[0xff, 0xff, 0xc0, 0x00, 0x02, 0x01, 0x01, 0xbb]);
        assert_eq!(relayed, [header, message.clone()].concat());

        let v6: [u8; 16] = rand::random();
        let port: u16 = rand::random();
        let relayed = relay_query(SocketAddr::new(v6.into(), port), &message);
        assert_eq!(
            relayed[10..28],
            [v6.as_slice(), &port.to_be_bytes()].concat()
        );
    }

    #[tokio::test]
    async fn test_tcp_exchange_roundtrip_and_size_limit() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut len = [0u8; 2];
            stream.read_exact(&mut len).await.unwrap();
            let mut msg = vec![0u8; usize::from(u16::from_be_bytes(len))];
            stream.read_exact(&mut msg).await.unwrap();
            stream.write_all(&len).await.unwrap();
            stream.write_all(&msg).await.unwrap();
        });

        let payload = random_payload();
        assert_eq!(
            tcp_exchange(&SystemSockets, addr, &payload, T)
                .await
                .unwrap(),
            payload
        );

        let oversized = vec![0u8; 65536];
        assert!(matches!(
            tcp_exchange(&SystemSockets, addr, &oversized, T).await,
            Err(Error::Protocol(_))
        ));
    }
}
