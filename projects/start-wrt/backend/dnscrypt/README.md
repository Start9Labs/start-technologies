# dnscrypt

[![Crates.io](https://img.shields.io/crates/v/dnscrypt.svg)](https://crates.io/crates/dnscrypt)
[![Documentation](https://docs.rs/dnscrypt/badge.svg)](https://docs.rs/dnscrypt)
[![License](https://img.shields.io/crates/l/dnscrypt.svg)](https://github.com/hacer-bark/dnscrypt#license)

A high-assurance implementation of the **DNSCrypt v2 client protocol**. Built on an asynchronous, Tokio-backed API, this crate provides transport-level encryption and cryptographic authentication for all your DNS queries.

No unsafe code.

## Features

- **Pure-Rust Cryptography**: X25519 and Ed25519 come from `x25519-dalek`/`ed25519-dalek`, constant-time comparison from `subtle`, and randomness from the OS via `getrandom`. The certificate's ES version selects between `XChaCha20-Poly1305` and `XSalsa20-Poly1305`, provided by the `chacha20`/`salsa20`/`poly1305` crates. No C toolchain is needed.
- **MITM Resistance**: Every resolver's Ed25519 provider public key is pinned, preventing CA-level compromise/spoofing.
- **One `Client`**: Owns its sessions and timeouts. Sessions are established concurrently and shared by all clones. A failing resolver is skipped until the next refresh, which happens on expiry or once every session has failed, with a single handshake.
- **TCP Fallback**: Retries over TCP, with a freshly encrypted query, if UDP fails or the decrypted response is truncated.
- **Anonymized DNSCrypt**: Optionally route every query through relays, so resolvers never see your IP address.
- **DNS Stamps**: Parse `sdns://` stamps for resolvers and relays straight from the public lists.
- **Whole Messages**: `Client::exchange` sends a complete DNS query unchanged and returns the response, for use in a DNS forwarder.
- **Certificate Rotation**: Certificates are re-fetched every 4 hours by default, not only on expiry.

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
`Resolver`s to bypass the defaults entirely.

### Stamps and Relays

Resolvers and [Anonymized DNSCrypt](https://github.com/DNSCrypt/dnscrypt-protocol/blob/master/ANONYMIZED-DNSCRYPT.txt)
relays can be taken as stamps from the
[public resolver](https://github.com/DNSCrypt/dnscrypt-resolvers/blob/master/v3/public-resolvers.md) and
[relay](https://github.com/DNSCrypt/dnscrypt-resolvers/blob/master/v3/relays.md) lists. Pick relays run
by a different operator than your resolvers.

```rust,no_run
use dnscrypt::{Client, Error, Relay, Resolver};

#[tokio::main]
async fn main() -> Result<(), Error> {
    // `query` is a complete DNS query in wire format.
    let query: &[u8] = &[];
    let client = Client::builder()
        .resolvers(vec![Resolver::from_stamp(
            "sdns://AQMAAAAAAAAADDkuOS45Ljk6ODQ0MyBnyEe4yHWM0SAkVUO-dWdG3zTfHYTAC4xHA2jfgh2GPhkyLmRuc2NyeXB0LWNlcnQucXVhZDkubmV0",
        )?])
        .relays(vec![Relay::from_stamp("sdns://gQ4xMzcuNzQuMjIzLjIzNA")?])
        .build();

    println!("{:02x?}", client.exchange(query).await?.as_bytes());
    Ok(())
}
```

## License

Licensed under the [0BSD license](LICENSE).

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
this crate shall be licensed as above, without any additional terms or conditions.
