use std::net::{Ipv4Addr, SocketAddr};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hickory_net::proto::dnssec::crypto::Ed25519SigningKey;
use hickory_net::proto::dnssec::rdata::{DNSSECRData, DNSKEY, RRSIG};
use hickory_net::proto::dnssec::{DnssecSigner, SigningKey, TrustAnchors};
use hickory_net::proto::op::{Edns, Message, MessageType, OpCode, Query, ResponseCode};
use hickory_net::proto::rr::rdata::A;
use hickory_net::proto::rr::{DNSClass, LowerName, Name, RData, Record, RecordSet, RecordType};
use time::OffsetDateTime;
use tokio::net::UdpSocket;

use super::{Behavior, Mock};
use crate::config::{Config, Dnssec, Method, Server, Transport};
use crate::Forwarder;

const GOOD: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
const FORGED: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 66);

/// A server for the zone `example.`, signed with a fresh key: `www.example.` is signed
/// correctly, and `forged.example.` carries a signature over a different address. Every
/// reply has the AD bit set.
struct SignedZone {
    addr: SocketAddr,
    dnskey: DNSKEY,
    queries: Arc<Mutex<Vec<Message>>>,
}

fn name(s: &str) -> Name {
    Name::from_str(s).unwrap()
}

fn signed(set_name: &Name, rdata: Vec<RData>, signer: &DnssecSigner) -> Vec<Record> {
    let ty = rdata[0].record_type();
    let mut set = RecordSet::with_ttl(set_name.clone(), ty, 300);
    for data in &rdata {
        set.add_rdata(data.clone());
    }
    let inception = OffsetDateTime::now_utc() - time::Duration::hours(1);
    let rrsig = RRSIG::from_rrset(&set, DNSClass::IN, inception, signer).unwrap();
    let mut records: Vec<_> = rdata
        .into_iter()
        .map(|data| Record::from_rdata(set_name.clone(), 300, data))
        .collect();
    records.push(Record::from_rdata(
        set_name.clone(),
        300,
        RData::DNSSEC(DNSSECRData::RRSIG(rrsig)),
    ));
    records
}

impl SignedZone {
    async fn spawn() -> Self {
        let pkcs8 = Ed25519SigningKey::generate_pkcs8().unwrap();
        let key = Ed25519SigningKey::from_pkcs8(&pkcs8).unwrap();
        let dnskey = DNSKEY::from_key(&key.to_public_key().unwrap());
        let zone = name("example.");
        let signer = DnssecSigner::new(
            dnskey.clone(),
            Box::new(key),
            zone.clone(),
            Duration::from_secs(86_400),
        );

        let a = |ip| RData::A(A(ip));
        let keys = signed(
            &zone,
            vec![RData::DNSSEC(DNSSECRData::DNSKEY(dnskey.clone()))],
            &signer,
        );
        let www = signed(&name("www.example."), vec![a(GOOD)], &signer);
        let mut forged = signed(&name("forged.example."), vec![a(GOOD)], &signer);
        forged[0].data = a(FORGED);

        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = udp.local_addr().unwrap();
        let queries = Arc::new(Mutex::new(Vec::new()));
        let log = queries.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            while let Ok((len, peer)) = udp.recv_from(&mut buf).await {
                let query = Message::from_vec(&buf[..len]).unwrap();
                log.lock().unwrap().push(query.clone());
                let q = &query.queries[0];
                let answers = match (q.name().to_string().as_str(), q.query_type()) {
                    ("example.", RecordType::DNSKEY) => keys.clone(),
                    ("www.example.", RecordType::A) => www.clone(),
                    ("forged.example.", RecordType::A) => forged.clone(),
                    _ => Vec::new(),
                };
                let mut reply = Message::response(query.metadata.id, OpCode::Query);
                reply.queries = query.queries.clone();
                reply.metadata.recursion_desired = query.metadata.recursion_desired;
                reply.metadata.recursion_available = true;
                reply.metadata.authentic_data = true;
                reply.answers = answers;
                reply.edns = query.edns.clone();
                udp.send_to(&reply.to_vec().unwrap(), peer).await.unwrap();
            }
        });
        Self {
            addr,
            dnskey,
            queries,
        }
    }

    fn forwarder(&self, dnssec: Dnssec) -> Forwarder {
        let mut anchors = TrustAnchors::empty();
        anchors.insert_with_name(self.dnskey.public_key(), LowerName::new(&name("example.")));
        Forwarder::build(&self.config(dnssec), Arc::new(anchors), || true).unwrap()
    }

    fn config(&self, dnssec: Dnssec) -> Config {
        Config {
            listen: "127.0.0.1:0".parse().unwrap(),
            interface: None,
            method: Method::InOrder,
            dnssec,
            servers: vec![Server {
                transport: Transport::Plain,
                address: self.addr.ip(),
                port: Some(self.addr.port()),
                name: None,
                path: None,
                stamp: None,
                relays: Vec::new(),
                timeout_ms: 2000,
            }],
            resolv_file: None,
        }
    }
}

fn query(host: &str, dnssec_ok: bool, checking_disabled: bool) -> Message {
    let mut query = Message::new(7, MessageType::Query, OpCode::Query);
    query.metadata.recursion_desired = true;
    query.metadata.checking_disabled = checking_disabled;
    query.add_query(Query::query(name(host), RecordType::A));
    let mut edns = Edns::new();
    edns.set_dnssec_ok(dnssec_ok);
    query.edns = Some(edns);
    query
}

async fn ask(forwarder: &Forwarder, query: &Message) -> Message {
    let reply = forwarder
        .answer(&query.to_vec().unwrap(), true)
        .await
        .unwrap();
    Message::from_vec(&reply).unwrap()
}

fn address(reply: &Message) -> Option<Ipv4Addr> {
    reply.answers.iter().find_map(|r| match &r.data {
        RData::A(a) => Some(a.0),
        _ => None,
    })
}

fn has_rrsig(reply: &Message) -> bool {
    reply
        .answers
        .iter()
        .any(|r| r.record_type() == RecordType::RRSIG)
}

#[tokio::test]
async fn a_signed_answer_carries_the_ad_bit_in_both_modes() {
    let zone = SignedZone::spawn().await;
    for mode in [Dnssec::Check, Dnssec::Enforce] {
        let forwarder = zone.forwarder(mode);
        let reply = ask(&forwarder, &query("www.example.", true, false)).await;
        assert_eq!(reply.metadata.response_code, ResponseCode::NoError);
        assert_eq!(reply.metadata.id, 7);
        assert!(reply.metadata.authentic_data, "{mode:?}");
        assert_eq!(address(&reply), Some(GOOD));
        assert!(has_rrsig(&reply));
    }
    let queries = zone.queries.lock().unwrap();
    assert!(!queries.is_empty());
    assert!(queries.iter().all(|q| q.metadata.checking_disabled));
}

#[tokio::test]
async fn a_client_without_the_do_bit_gets_no_signatures() {
    let zone = SignedZone::spawn().await;
    let forwarder = zone.forwarder(Dnssec::Enforce);
    let reply = ask(&forwarder, &query("www.example.", false, false)).await;
    assert_eq!(address(&reply), Some(GOOD));
    assert!(!has_rrsig(&reply));
    assert!(!reply.metadata.authentic_data);
    assert!(!reply.edns.unwrap().flags().dnssec_ok);
}

#[tokio::test]
async fn enforce_answers_servfail_for_a_forged_answer() {
    let zone = SignedZone::spawn().await;
    let forwarder = zone.forwarder(Dnssec::Enforce);
    let reply = ask(&forwarder, &query("forged.example.", true, false)).await;
    assert_eq!(reply.metadata.response_code, ResponseCode::ServFail);
    assert_eq!(address(&reply), None);
}

#[tokio::test]
async fn check_passes_a_forged_answer_without_the_ad_bit() {
    let zone = SignedZone::spawn().await;
    let forwarder = zone.forwarder(Dnssec::Check);
    let reply = ask(&forwarder, &query("forged.example.", true, false)).await;
    assert_eq!(reply.metadata.response_code, ResponseCode::NoError);
    assert_eq!(address(&reply), Some(FORGED));
    assert!(!reply.metadata.authentic_data);
}

#[tokio::test]
async fn a_checked_answer_too_large_for_udp_keeps_its_response_code() {
    let mock = Mock::spawn(Behavior {
        rcode: Some(ResponseCode::NXDomain),
        txt_records: 8,
        ..Default::default()
    })
    .await;
    let mut config = SignedZone::spawn().await.config(Dnssec::Check);
    config.servers = vec![mock.server(2000)];
    let anchors = Arc::new(TrustAnchors::default());
    let forwarder = Forwarder::build(&config, anchors, || true).unwrap();
    let mut query = query("www.example.", true, false);
    query.edns.as_mut().unwrap().set_max_payload(512);
    let reply = ask(&forwarder, &query).await;
    assert!(reply.metadata.truncation, "{reply:?}");
    assert_eq!(reply.metadata.response_code, ResponseCode::NXDomain);
    let queries = mock.queries();
    assert!(queries.iter().all(|(q, _)| q.metadata.checking_disabled));
}

#[tokio::test]
async fn off_and_the_cd_bit_forward_the_query_unchecked() {
    let zone = SignedZone::spawn().await;
    for (mode, cd) in [(Dnssec::Off, false), (Dnssec::Enforce, true)] {
        zone.queries.lock().unwrap().clear();
        let forwarder = zone.forwarder(mode);
        let reply = ask(&forwarder, &query("forged.example.", true, cd)).await;
        assert_eq!(address(&reply), Some(FORGED), "{mode:?}");
        let asked: Vec<_> = zone
            .queries
            .lock()
            .unwrap()
            .iter()
            .map(|q| q.queries[0].query_type())
            .collect();
        assert_eq!(asked, [RecordType::A], "{mode:?} fetched keys");
    }
}

#[tokio::test]
async fn an_unsynced_clock_skips_validation() {
    let zone = SignedZone::spawn().await;
    let mut forwarder = zone.forwarder(Dnssec::Enforce);
    forwarder.clock_trusted = || false;
    let reply = ask(&forwarder, &query("forged.example.", true, false)).await;
    assert_eq!(address(&reply), Some(FORGED));
    assert!(!reply.metadata.authentic_data);
    let cached = ask(&forwarder, &query("forged.example.", true, false)).await;
    assert!(!cached.metadata.authentic_data);
}
