//! Test helpers: packet builders and an in-process `DNSCrypt` resolver.

use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ed25519_dalek::{Signer, SigningKey};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};
use x25519_dalek::{PublicKey, StaticSecret};

use crate::crypto::CipherSuite;
use crate::net::{ANON_MAGIC, Transport};
use crate::packet::{DomainName, build_query, pad_query, question_end, unpad_response};
use crate::session::{RESOLVER_MAGIC, query_nonce};
use crate::{RecordType, Resolver};

pub(crate) fn signing_key() -> (SigningKey, [u8; 32]) {
    let key = SigningKey::from_bytes(&rand::random());
    let pk = key.verifying_key().to_bytes();
    (key, pk)
}

pub(crate) fn signed_cert(
    key: &SigningKey,
    es_version: u8,
    resolver_pk: [u8; 32],
    client_magic: [u8; 8],
    serial: u32,
    ts_start: u32,
    ts_end: u32,
) -> Vec<u8> {
    let mut cert = [
        b"DNSC".as_slice(),
        &[0, es_version, 0, 0],
        &[0; 64],
        &resolver_pk,
        &client_magic,
        &serial.to_be_bytes(),
        &ts_start.to_be_bytes(),
        &ts_end.to_be_bytes(),
    ]
    .concat();
    let signature = key.sign(&cert[72..]);
    cert[8..72].copy_from_slice(&signature.to_bytes());
    cert
}

/// A DNSSEC-validated (AD) response to `query` carrying `(type, ttl, rdata)`
/// answer records, without the query's additional section.
pub(crate) fn build_response(query: &[u8], records: &[(RecordType, u32, Vec<u8>)]) -> Vec<u8> {
    let mut response = query[..question_end(query)].to_vec();
    response[2..4].copy_from_slice(&[0x81, 0xa0]);
    response[6..8].copy_from_slice(&u16::try_from(records.len()).unwrap().to_be_bytes());
    response[10..12].copy_from_slice(&[0, 0]);
    for (rtype, ttl, rdata) in records {
        response.extend_from_slice(&[0xc0, 0x0c]); // pointer to the question name
        response.extend_from_slice(&rtype.0.to_be_bytes());
        response.extend_from_slice(&[0x00, 0x01]);
        response.extend_from_slice(&ttl.to_be_bytes());
        response.extend_from_slice(&u16::try_from(rdata.len()).unwrap().to_be_bytes());
        response.extend_from_slice(rdata);
    }
    response
}

#[derive(Clone, Debug)]
pub(crate) struct Behavior {
    pub(crate) suite: CipherSuite,
    /// Answer encrypted queries over these transports with an empty,
    /// truncated response.
    pub(crate) truncate: &'static [Transport],
    /// Corrupt every encrypted response.
    pub(crate) corrupt: bool,
    /// Answer with a different inner transaction ID.
    pub(crate) wrong_txid: bool,
    /// RCODE of every encrypted response; non-zero ones carry no records.
    pub(crate) rcode: u8,
    /// The name that has records; random if `None`.
    pub(crate) domain: Option<String>,
}

impl Default for Behavior {
    fn default() -> Self {
        Self {
            suite: CipherSuite::XChaCha20Poly1305,
            truncate: &[],
            corrupt: false,
            wrong_txid: false,
            rcode: 0,
            domain: None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Log {
    pub(crate) cert_fetches: usize,
    pub(crate) query_nonces: Vec<[u8; 12]>,
    /// Every decrypted query, in order.
    pub(crate) queries: Vec<Vec<u8>>,
    /// Answer certificate queries without any certificate.
    refuse_certs: bool,
}

/// A `DNSCrypt` resolver on localhost (UDP and TCP on the same port) with a
/// random provider key, cert and records.
pub(crate) struct MockServer {
    pub(crate) resolver: Resolver,
    pub(crate) domain: String,
    /// A records followed by AAAA records.
    pub(crate) ips: Vec<IpAddr>,
    log: Arc<Mutex<Log>>,
}

struct State {
    behavior: Behavior,
    cert: Vec<u8>,
    secret: StaticSecret,
    client_magic: [u8; 8],
    name: DomainName,
    ips: Vec<IpAddr>,
    ttl: u32,
    log: Arc<Mutex<Log>>,
}

impl MockServer {
    pub(crate) async fn spawn(behavior: Behavior) -> Self {
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = udp.local_addr().unwrap();
        let tcp = TcpListener::bind(addr).await.unwrap();

        let (signing, provider_pk) = signing_key();
        let secret = StaticSecret::from(rand::random::<[u8; 32]>());
        let resolver_pk = PublicKey::from(&secret).to_bytes();
        let client_magic = rand::random();
        let es_version = match behavior.suite {
            CipherSuite::XSalsa20Poly1305 => 1,
            CipherSuite::XChaCha20Poly1305 => 2,
        };
        let now = u32::try_from(crate::unix_now()).unwrap();
        let cert = signed_cert(
            &signing,
            es_version,
            resolver_pk,
            client_magic,
            rand::random(),
            now - 60,
            now + 3600,
        );

        let domain = behavior
            .domain
            .clone()
            .unwrap_or_else(|| format!("mock-{}.test", rand::random::<u32>()));
        let v4 = (0..rand::random_range(1..4)).map(|_| IpAddr::from(rand::random::<[u8; 4]>()));
        let v6 = (0..rand::random_range(1..4)).map(|_| IpAddr::from(rand::random::<[u8; 16]>()));
        let ips: Vec<IpAddr> = v4.chain(v6).collect();
        let ttl = rand::random_range(1..=3600);
        let log = Arc::default();

        let state = Arc::new(State {
            behavior,
            cert,
            secret,
            client_magic,
            name: DomainName::new(&domain).unwrap(),
            ips: ips.clone(),
            ttl,
            log: Arc::clone(&log),
        });
        tokio::spawn(serve_udp(udp, Arc::clone(&state)));
        tokio::spawn(serve_tcp(tcp, state));

        Self {
            resolver: Resolver {
                addr,
                provider_name: "2.dnscrypt-cert.mock.test".into(),
                provider_pk,
            },
            domain,
            ips,
            log,
        }
    }

    pub(crate) fn name(&self) -> DomainName {
        DomainName::new(&self.domain).unwrap()
    }

    pub(crate) fn log(&self) -> Log {
        self.log.lock().unwrap().clone()
    }

    pub(crate) fn refuse_certs(&self) {
        self.log.lock().unwrap().refuse_certs = true;
    }
}

/// An Anonymized `DNSCrypt` relay (UDP only) that counts forwarded packets.
pub(crate) struct MockRelay {
    pub(crate) addr: SocketAddr,
    forwarded: Arc<AtomicUsize>,
}

impl MockRelay {
    pub(crate) fn forwarded(&self) -> usize {
        self.forwarded.load(Ordering::SeqCst)
    }
}

pub(crate) async fn spawn_relay(bind: &str) -> MockRelay {
    let socket = UdpSocket::bind(bind).await.unwrap();
    let addr = socket.local_addr().unwrap();
    let forwarded = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&forwarded);
    tokio::spawn(async move {
        let mut buf = vec![0u8; 8192];
        while let Ok((len, client)) = socket.recv_from(&mut buf).await {
            let packet = &buf[..len];
            assert_eq!(packet[..10], ANON_MAGIC);
            let ip = Ipv6Addr::from(<[u8; 16]>::try_from(&packet[10..26]).unwrap());
            let port = u16::from_be_bytes([packet[26], packet[27]]);
            let server = SocketAddr::new(ip.to_canonical(), port);
            let reply = crate::net::udp_exchange(
                &crate::sockets::SystemSockets,
                server,
                &packet[28..],
                std::time::Duration::from_secs(2),
                |r| Ok(r.to_vec()),
            )
            .await
            .unwrap();
            assert!(
                reply.len() < packet.len() - 28,
                "relays drop answers larger than the query"
            );
            counter.fetch_add(1, Ordering::SeqCst);
            socket.send_to(&reply, client).await.unwrap();
        }
    });
    MockRelay { addr, forwarded }
}

async fn serve_udp(socket: UdpSocket, state: Arc<State>) {
    let mut buf = vec![0u8; 4096];
    while let Ok((len, peer)) = socket.recv_from(&mut buf).await {
        if let Some(reply) = state.handle(&buf[..len], false) {
            let _ = socket.send_to(&reply, peer).await;
        }
    }
}

async fn serve_tcp(listener: TcpListener, state: Arc<State>) {
    while let Ok((mut stream, _)) = listener.accept().await {
        let state = Arc::clone(&state);
        tokio::spawn(async move {
            let mut len = [0u8; 2];
            stream.read_exact(&mut len).await.ok()?;
            let mut message = vec![0u8; usize::from(u16::from_be_bytes(len))];
            stream.read_exact(&mut message).await.ok()?;
            let reply = state.handle(&message, true)?;
            let len = u16::try_from(reply.len()).unwrap().to_be_bytes();
            stream
                .write_all(&[len.as_slice(), &reply].concat())
                .await
                .ok()
        });
    }
}

impl State {
    fn handle(&self, packet: &[u8], tcp: bool) -> Option<Vec<u8>> {
        if packet.starts_with(&self.client_magic) {
            self.encrypted_response(packet, tcp)
        } else {
            let refuse = {
                let mut log = self.log.lock().unwrap();
                log.cert_fetches += 1;
                log.refuse_certs
            };
            if refuse {
                return Some(build_response(packet, &[]));
            }
            let txt = [
                &[u8::try_from(self.cert.len()).unwrap()],
                self.cert.as_slice(),
            ]
            .concat();
            Some(build_response(packet, &[(RecordType::TXT, 60, txt)]))
        }
    }

    fn encrypted_response(&self, packet: &[u8], tcp: bool) -> Option<Vec<u8>> {
        let suite = self.behavior.suite;
        let peer: [u8; 32] = packet.get(8..40)?.try_into().ok()?;
        let shared = self.secret.diffie_hellman(&PublicKey::from(peer));
        let key = suite.derive_key(shared.as_bytes());
        let client_nonce: [u8; 12] = packet.get(40..52)?.try_into().ok()?;
        let nonce = query_nonce(client_nonce);
        let query = unpad_response(suite.open(&key, &nonce, packet.get(52..)?).ok()?).ok()?;
        {
            let mut log = self.log.lock().unwrap();
            log.query_nonces.push(client_nonce);
            log.queries.push(query.clone());
        }

        let transport = if tcp { Transport::Tcp } else { Transport::Udp };
        let mut response = if self.behavior.truncate.contains(&transport) {
            let mut truncated = build_response(&query, &[]);
            truncated[2] |= 0x02;
            truncated
        } else if self.behavior.rcode != 0 {
            let mut failed = build_response(&query, &[]);
            failed[3] |= self.behavior.rcode;
            failed
        } else {
            build_response(&query, &self.records(&query))
        };
        if self.behavior.wrong_txid {
            response[0] ^= 0xff;
        }

        let mut response_nonce = nonce;
        response_nonce[12..].copy_from_slice(&rand::random::<[u8; 12]>());
        let mut sealed = suite.seal(&key, &response_nonce, &pad_query(&response, 64));
        if self.behavior.corrupt {
            sealed[0] ^= 1;
        }
        Some([RESOLVER_MAGIC.as_slice(), &response_nonce, &sealed].concat())
    }

    fn records(&self, query: &[u8]) -> Vec<(RecordType, u32, Vec<u8>)> {
        let end = question_end(query);
        let qtype = RecordType(u16::from_be_bytes([query[end - 4], query[end - 3]]));
        let expected = build_query(&self.name, qtype, [0, 0], 0);
        if query[12..end] != expected[12..question_end(&expected)] {
            return Vec::new();
        }
        self.ips
            .iter()
            .filter_map(|ip| match (qtype, ip) {
                (RecordType::A, IpAddr::V4(v4)) => Some((qtype, self.ttl, v4.octets().to_vec())),
                (RecordType::AAAA, IpAddr::V6(v6)) => Some((qtype, self.ttl, v6.octets().to_vec())),
                _ => None,
            })
            .collect()
    }
}
