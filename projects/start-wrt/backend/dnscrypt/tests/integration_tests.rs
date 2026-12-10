//! Live-network integration tests against real `DNSCrypt` resolvers. They are
//! not part of the hermetic unit test run.
#![allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use dnscrypt::{Client, DEFAULT_RESOLVERS, Error, RecordType, Relay, Resolver};

const CUSTOM_RESOLVERS: &[Resolver] = &[
    Resolver::new(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9)), 8443),
        "2.dnscrypt-cert.quad9.net",
        [
            0x67, 0xc8, 0x47, 0xb8, 0xc8, 0x75, 0x8c, 0xd1, 0x20, 0x24, 0x55, 0x43, 0xbe, 0x75,
            0x67, 0x46, 0xdf, 0x34, 0xdf, 0x1d, 0x84, 0xc0, 0x0b, 0x8c, 0x47, 0x03, 0x68, 0xdf,
            0x82, 0x1d, 0x86, 0x3e,
        ],
    ),
    Resolver::new(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(102, 214, 10, 82)), 8443),
        "2.dnscrypt-cert.jb1.cipherdns.co.za",
        [
            0x29, 0xfd, 0x92, 0xbc, 0x01, 0xbe, 0xfb, 0xc8, 0x85, 0xc5, 0x23, 0xb0, 0x08, 0x79,
            0x2a, 0xe0, 0x8d, 0x98, 0xd4, 0x27, 0x6c, 0xc6, 0xf5, 0xa7, 0x0a, 0x0b, 0x45, 0xc0,
            0x44, 0x96, 0x69, 0xad,
        ],
    ),
];

/// OpenDNS on port 443, which relays commonly restrict forwarding to.
const OPENDNS_STAMP: &str = "sdns://AQEAAAAAAAAADjIwOC42Ny4yMjAuMjIwILc1EUAgbyJdPivYItf9aR6hwzzI1maNDL4Ev6vKQ_t5GzIuZG5zY3J5cHQtY2VydC5vcGVuZG5zLmNvbQ";

/// Relays run by dnscry.pt and cryptostorm, independently of OpenDNS.
const RELAY_STAMPS: &[&str] = &[
    "sdns://gQ4xOTguMTQwLjE0MS40Ng",
    "sdns://gQ8xNDYuNzAuODIuMzo0NDM",
];

fn is_network_failure(e: &Error) -> bool {
    match e {
        Error::Network(_) => true,
        Error::AllResolversFailed(failures) => failures.iter().all(|(_, e)| is_network_failure(e)),
        _ => false,
    }
}

#[tokio::test]
async fn test_default_and_custom_resolvers_reuse_one_client() {
    for client in [Client::default(), Client::new(CUSTOM_RESOLVERS)] {
        for domain in ["github.com", "quad9.net"] {
            let ips = client.lookup(domain).await.unwrap();
            println!("{domain} => {ips:?}");
            assert!(!ips.is_empty());
        }
    }
}

#[tokio::test]
async fn test_every_default_resolver_individually() {
    for resolver in DEFAULT_RESOLVERS {
        let client = Client::new(vec![resolver.clone()]);
        for domain in ["github.com", "google.com", "proton.me", "mullvad.net"] {
            match client.lookup(domain).await {
                Ok(ips) => println!("{} {domain} => {ips:?}", resolver.addr),
                Err(e) if is_network_failure(&e) => {
                    println!("skipping {} (unreachable): {e}", resolver.addr);
                    break;
                }
                Err(e) => panic!("{} failed to resolve {domain}: {e}", resolver.addr),
            }
        }
    }
}

#[cfg(feature = "reqwest")]
#[tokio::test]
async fn test_reqwest_resolver() {
    for client in [Client::default(), Client::new(CUSTOM_RESOLVERS)] {
        let http = reqwest::Client::builder()
            .dns_resolver(client)
            .build()
            .unwrap();
        match http.get("http://www.github.com").send().await {
            Ok(r) => assert!(r.status().is_success() || r.status().is_redirection()),
            Err(e) => println!("request failed (expected if outbound HTTP is limited): {e:?}"),
        }
    }
}

#[tokio::test]
async fn test_query_https_records_with_dnssec_verdict() {
    let client = Client::default();
    let https = client
        .query("cloudflare.com", RecordType::HTTPS)
        .await
        .unwrap();
    assert!(https.records().any(|r| r.rtype == RecordType::HTTPS));
    assert!(
        https.authenticated_data(),
        "cloudflare.com is DNSSEC-signed"
    );

    let nx = client
        .query("nx.invalid-tld-zzz", RecordType::A)
        .await
        .unwrap();
    assert_eq!(nx.rcode(), 3);
}

#[tokio::test]
async fn test_lookup_through_anonymizing_relays() {
    let client = Client::builder()
        .resolvers(vec![Resolver::from_stamp(OPENDNS_STAMP).unwrap()])
        .relays(
            RELAY_STAMPS
                .iter()
                .map(|s| Relay::from_stamp(s).unwrap())
                .collect::<Vec<_>>(),
        )
        .build();
    match client.lookup("github.com").await {
        Ok(ips) => assert!(!ips.is_empty()),
        Err(e) if is_network_failure(&e) => println!("skipping (relay unreachable): {e}"),
        Err(e) => panic!("relayed lookup failed: {e}"),
    }
}
