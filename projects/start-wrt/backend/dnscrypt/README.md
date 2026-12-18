# dnscrypt

[![Crates.io](https://img.shields.io/crates/v/dnscrypt.svg)](https://crates.io/crates/dnscrypt)
[![Documentation](https://docs.rs/dnscrypt/badge.svg)](https://docs.rs/dnscrypt)
[![License](https://img.shields.io/crates/l/dnscrypt.svg)](https://github.com/hacer-bark/dnscrypt#license)

A high-assurance implementation of the **DNSCrypt v2 client protocol**. Built on an asynchronous, Tokio-backed API, this crate provides transport-level encryption and cryptographic authentication for all your DNS queries.

No unsafe code.

## Features

- **Pure-Rust Cryptography**: X25519 and Ed25519 come from `x25519-dalek`/`ed25519-dalek`, constant-time comparison from `subtle`, and randomness from the OS via `getrandom`. The certificate's ES version selects between `XChaCha20-Poly1305` and `XSalsa20-Poly1305`, provided by the `chacha20`/`salsa20`/`poly1305` crates. No C toolchain is needed.
- **MITM Resistance**: Every resolver's Ed25519 provider public key is pinned, preventing CA-level compromise/spoofing.
- **One `Client`**: Owns its sessions, answer cache and timeouts. Sessions are established concurrently and shared by all clones. A failing resolver is skipped until the next refresh, which happens on expiry or once every session has failed, with a single handshake.
- **TCP Fallback**: Retries over TCP, with a freshly encrypted query, if UDP fails or the decrypted response is truncated.
- **Anonymized DNSCrypt**: Optionally route every query through relays, so resolvers never see your IP address.
- **DNS Stamps**: Parse `sdns://` stamps for resolvers and relays straight from the public lists.
- **Any Record Type**: `Client::query` fetches TXT, MX, HTTPS/SVCB and any other type, with EDNS0 and the resolver's DNSSEC verdict (AD bit).
- **Certificate Rotation**: Certificates are re-fetched every 4 hours by default, not only on expiry.
- **No Local Leaks**: `localhost` resolves to loopback; `.local`, `.onion`, `.home.arpa`, `.internal` and `.invalid` never reach a public resolver; custom host entries are supported.
- **Reqwest Integration**: `Client` implements `reqwest::dns::Resolve`, so it plugs straight into `reqwest::ClientBuilder::dns_resolver`.

## Feature Flags

| Feature   | Description                                      | Default |
| --------- | ------------------------------------------------ | ------- |
| `reqwest` | Implements `reqwest::dns::Resolve` for `Client`. | Yes     |

## Cryptographic Specification

| Primitive                                      | Protocol Role                                     | Crate                               |
| ---------------------------------------------- | ------------------------------------------------- | ----------------------------------- |
| **X25519 DH**                                  | Per-session key agreement with the resolver       | `x25519-dalek`                      |
| **HChaCha20** / **HSalsa20**                   | Key derivation from the raw Diffie-Hellman secret | `chacha20` / `salsa20`              |
| **XChaCha20-Poly1305** / **XSalsa20-Poly1305** | Authenticated encryption of queries/responses     | `chacha20` / `salsa20` / `poly1305` |
| **Ed25519**                                    | Resolver certificate signature verification       | `ed25519-dalek`                     |

The AEAD construction used per-session is whichever ES version (`0x0001` or `0x0002`) the
resolver's certificate advertises — not a client-side choice. When a provider serves several
certificates with the same serial, `XChaCha20-Poly1305` is preferred.

## Default Resolvers

`DEFAULT_RESOLVERS` ships 5 endpoints across 2 independently operated providers, each with its
Ed25519 provider public key pinned at compile time:

| Provider                              | Endpoints                                                    |
| ------------------------------------- | ------------------------------------------------------------ |
| [Quad9](https://quad9.net)            | `9.9.9.9:8443`, `149.112.112.112:8443`, `149.112.112.9:8443` |
| [AdGuard DNS](https://adguard-dns.io) | `94.140.14.14:5443`, `94.140.15.15:5443`                     |

All endpoints are contacted concurrently, and one session is kept per provider (at most 3), so
queries can fail over to the other provider. Supply your own list of
[`Resolver`s](#5-custom-dnscrypt-resolvers) to bypass the defaults entirely.

### 1. Simple Resolution

```rust,no_run
use dnscrypt::{Client, Error};

#[tokio::main]
async fn main() -> Result<(), Error> {
    // Keep the client around: it reuses sessions and caches answers.
    let client = Client::default();
    let ips = client.lookup("github.com").await?;
    println!("github.com => {:?}", ips);
    Ok(())
}
```

### 2. Reqwest Client Integration

Enable the `reqwest` feature flag (on by default):

```rust,no_run
#[tokio::main]
async fn main() {
    let http = reqwest::Client::builder()
        .dns_resolver(dnscrypt::Client::default())
        .build()
        .unwrap();

    let res = http.get("https://github.com")
        .send()
        .await
        .unwrap();

    println!("Status: {}", res.status());
}
```

### 3. Any Record Type

```rust,no_run
use dnscrypt::{Client, Error, RecordType};

#[tokio::main]
async fn main() -> Result<(), Error> {
    let response = Client::default().query("cloudflare.com", RecordType::HTTPS).await?;
    for record in response.records() {
        println!("{:?} (TTL {}): {:02x?}", record.rtype, record.ttl, record.rdata);
    }
    println!("DNSSEC-validated by the resolver: {}", response.authenticated_data());
    Ok(())
}
```

### 4. Stamps, Relays and Local Hosts

Resolvers and [Anonymized DNSCrypt](https://github.com/DNSCrypt/dnscrypt-protocol/blob/master/ANONYMIZED-DNSCRYPT.txt)
relays can be taken as stamps from the
[public resolver](https://github.com/DNSCrypt/dnscrypt-resolvers/blob/master/v3/public-resolvers.md) and
[relay](https://github.com/DNSCrypt/dnscrypt-resolvers/blob/master/v3/relays.md) lists. Pick relays run
by a different operator than your resolvers.

```rust,no_run
use dnscrypt::{Client, Error, Relay, Resolver};

#[tokio::main]
async fn main() -> Result<(), Error> {
    let client = Client::builder()
        .resolvers(vec![Resolver::from_stamp(
            "sdns://AQMAAAAAAAAADDkuOS45Ljk6ODQ0MyBnyEe4yHWM0SAkVUO-dWdG3zTfHYTAC4xHA2jfgh2GPhkyLmRuc2NyeXB0LWNlcnQucXVhZDkubmV0",
        )?])
        .relays(vec![Relay::from_stamp("sdns://gQ4xMzcuNzQuMjIzLjIzNA")?])
        .host("nas.lan", ["192.168.1.10".parse().unwrap()])?
        .build();

    println!("{:?}", client.lookup("github.com").await?);
    Ok(())
}
```

### 5. Custom DNSCrypt Resolvers

Bypass the default list of resolvers by supplying your own, either as a `const` list or built at
runtime (e.g. from a config file) with an owned `provider_name`:

```rust,no_run
use dnscrypt::{Client, Resolver, Timeouts};
use std::net::{SocketAddr, IpAddr, Ipv4Addr};
use std::time::Duration;

const MY_RESOLVERS: &[Resolver] = &[Resolver::new(
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9)), 8443),
    "2.dnscrypt-cert.quad9.net",
    [
        // Insert your resolver's Ed25519 public key bytes here
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77,
        0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77,
        0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
    ],
)];

#[tokio::main]
async fn main() {
    let mut timeouts = Timeouts::default();
    timeouts.udp = Duration::from_millis(500);

    let client = Client::builder()
        .resolvers(MY_RESOLVERS)
        .timeouts(timeouts)
        .build();
    let ips = client.lookup("github.com").await.unwrap();
    println!("Resolved: {:?}", ips);
}
```

## License

Licensed under the [0BSD license](LICENSE).

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
this crate shall be licensed as above, without any additional terms or conditions.
