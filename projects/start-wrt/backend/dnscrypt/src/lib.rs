//! `dnscrypt` — an asynchronous (Tokio-backed) `DNSCrypt` v2 client library.
//!
//! # Overview
//!
//! This library implements the [DNSCrypt v2 protocol] for encrypted, authenticated
//! DNS resolution, in pure Rust. X25519 and Ed25519 are provided by
//! `x25519-dalek` and `ed25519-dalek`; the certificate's ES version selects
//! between `XChaCha20-Poly1305` and `XSalsa20-Poly1305`, provided by the
//! `chacha20`/`salsa20`/`poly1305` crates. Randomness comes from the OS via
//! `getrandom`.
//!
//! Everything goes through a [`Client`], which owns its sessions and response
//! cache:
//!
//! - [`Client::lookup`] resolves a host name to its addresses, answering
//!   `localhost` locally and never leaking special-use names such as `.local`.
//! - [`Client::query`] fetches any [`RecordType`] (TXT, MX, HTTPS, …) as a
//!   [`Response`], including the resolver's DNSSEC verdict.
//! - [`Client::exchange`] forwards a complete DNS query unchanged, for use in
//!   a DNS forwarder.
//! - [`Client::builder`] configures resolvers, [Anonymized DNSCrypt] relays,
//!   certificate refresh, timeouts, local host entries and how [`Sockets`]
//!   are opened.
//!
//! [`DEFAULT_RESOLVERS`] are used unless you supply your own. Resolvers and
//! relays can be written out by hand or parsed from `sdns://` stamps with
//! [`Resolver::from_stamp`] and [`Relay::from_stamp`].
//!
//! With the `reqwest` feature, a `Client` can also be plugged into
//! `reqwest::ClientBuilder::dns_resolver` to route every hostname lookup
//! through `DNSCrypt`.
//!
//! # Cryptography
//!
//! | Primitive | Purpose |
//! |-----------|---------|
//! | X25519 DH | Per-session key agreement with the resolver |
//! | `HChaCha20` / `HSalsa20` | Key derivation from the raw DH shared secret |
//! | XChaCha20-Poly1305 / XSalsa20-Poly1305 | Authenticated encryption of DNS queries/responses |
//! | Ed25519 | Resolver certificate signature verification |
//!
//! Every resolver's Ed25519 provider key is pinned, preventing MITM via CA
//! compromise. Session keys are wiped from memory on drop.
//!
//! # Quick Start
//!
//! ```no_run
//! use dnscrypt::{Client, Error};
//! # async fn run() -> Result<(), Error> {
//! let client = Client::default();
//! let ips = client.lookup("github.com").await?;
//! println!("github.com => {ips:?}");
//! # Ok(())
//! # }
//! ```
//!
//! ## Reqwest integration
//!
//! ```no_run
//! # #[cfg(feature = "reqwest")]
//! # {
//! let http = reqwest::Client::builder()
//!     .dns_resolver(dnscrypt::Client::default())
//!     .build()
//!     .unwrap();
//! # }
//! ```
//!
//! [DNSCrypt v2 protocol]: https://dnscrypt.info/protocol
//! [Anonymized DNSCrypt]: https://github.com/DNSCrypt/dnscrypt-protocol/blob/master/ANONYMIZED-DNSCRYPT.txt

#![forbid(unsafe_code, elided_lifetimes_in_paths)]
#![allow(clippy::multiple_crate_versions)]
// Conflicts with the denied `unreachable_pub`, which requires `pub(crate)` in private modules.
#![allow(clippy::redundant_pub_crate)]

#[cfg(all(doctest, feature = "reqwest"))]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;

mod builder;
mod cache;
mod cert;
mod client;
mod crypto;
mod error;
mod local;
mod net;
mod packet;
#[cfg(feature = "reqwest")]
mod reqwest_resolver;
mod resolver;
mod response;
mod session;
mod sockets;
mod stamp;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]
mod testutil;

pub use builder::ClientBuilder;
pub use client::{Client, Timeouts};
pub use error::Error;
pub use resolver::{DEFAULT_RESOLVERS, Relay, Resolver};
pub use response::{Record, RecordType, Response};
pub use sockets::Sockets;

/// Fill and return a fresh array of cryptographically secure random bytes.
///
/// # Panics
///
/// Panics if the OS random number generator is unavailable. Continuing
/// without a working CSPRNG would mean predictable keys and nonces.
#[allow(clippy::expect_used)]
pub(crate) fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    getrandom::fill(&mut buf).expect("no OS CSPRNG available");
    buf
}

/// A uniformly random index below `len`, or 0 if `len` is 0.
pub(crate) fn random_index(len: usize) -> usize {
    let rand = u64::from_ne_bytes(random_bytes());
    usize::try_from(
        rand.checked_rem(u64::try_from(len).unwrap_or(u64::MAX))
            .unwrap_or(0),
    )
    .unwrap_or(0)
}

/// Seconds since the Unix epoch, or 0 if the clock is before it.
pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
