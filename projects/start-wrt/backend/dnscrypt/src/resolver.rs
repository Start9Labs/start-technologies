//! Resolver configuration and the built-in resolver list.

use std::borrow::Cow;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

/// A `DNSCrypt` resolver endpoint with its Ed25519 provider public key pinned.
///
/// Build one at compile time with [`Resolver::new`], or at runtime (e.g. from
/// a config file) with an owned provider name:
///
/// ```
/// use dnscrypt::{Client, Resolver};
///
/// let provider_name = String::from("2.dnscrypt-cert.example.net");
/// let resolver = Resolver {
///     addr: "192.0.2.1:443".parse().unwrap(),
///     provider_name: provider_name.into(),
///     provider_pk: [0x42; 32],
/// };
/// let client = Client::new(vec![resolver]);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolver {
    /// Address and port for `DNSCrypt` traffic.
    pub addr: SocketAddr,
    /// Provider name whose TXT record holds the resolver certificate.
    pub provider_name: Cow<'static, str>,
    /// Pinned Ed25519 provider public key used to verify the certificate.
    pub provider_pk: [u8; 32],
}

impl Resolver {
    /// Create a resolver entry usable in `const` and `static` lists.
    ///
    /// ```
    /// use dnscrypt::Resolver;
    /// use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    ///
    /// const MINE: &[Resolver] = &[Resolver::new(
    ///     SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 443),
    ///     "2.dnscrypt-cert.example.net",
    ///     [0x42; 32],
    /// )];
    /// ```
    #[must_use]
    pub const fn new(addr: SocketAddr, provider_name: &'static str, provider_pk: [u8; 32]) -> Self {
        Self {
            addr,
            provider_name: Cow::Borrowed(provider_name),
            provider_pk,
        }
    }
}

/// An Anonymized `DNSCrypt` relay: it forwards encrypted queries so that
/// resolvers see the relay's address instead of yours, and cannot read them.
///
/// Pick relays run by a different operator (and ideally network) than your
/// resolvers, or the relay adds nothing. Public relays are listed as stamps;
/// see [`Relay::from_stamp`].
///
/// ```
/// use dnscrypt::{Client, Relay};
///
/// let relay = Relay::new("192.0.2.7:443".parse().unwrap());
/// let client = Client::builder().relays(vec![relay]).build();
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Relay {
    /// Address and port the relay listens on.
    pub addr: SocketAddr,
}

impl Relay {
    /// Create a relay entry usable in `const` and `static` lists.
    #[must_use]
    pub const fn new(addr: SocketAddr) -> Self {
        Self { addr }
    }
}

const fn v4(a: u8, b: u8, c: u8, d: u8, port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(a, b, c, d)), port)
}

const QUAD9_NAME: &str = "2.dnscrypt-cert.quad9.net";
const QUAD9_PK: [u8; 32] = [
    0x67, 0xc8, 0x47, 0xb8, 0xc8, 0x75, 0x8c, 0xd1, 0x20, 0x24, 0x55, 0x43, 0xbe, 0x75, 0x67, 0x46,
    0xdf, 0x34, 0xdf, 0x1d, 0x84, 0xc0, 0x0b, 0x8c, 0x47, 0x03, 0x68, 0xdf, 0x82, 0x1d, 0x86, 0x3e,
];

const ADGUARD_NAME: &str = "2.dnscrypt.default.ns1.adguard.com";
const ADGUARD_PK: [u8; 32] = [
    0xd1, 0x2b, 0x47, 0xf2, 0x52, 0xdc, 0xf2, 0xc2, 0xbb, 0xf8, 0x99, 0x10, 0x86, 0xea, 0xf7, 0x9c,
    0xe4, 0x49, 0x5d, 0x8b, 0x16, 0xc8, 0xa0, 0xc4, 0x32, 0x2e, 0x52, 0xca, 0x3f, 0x39, 0x08, 0x73,
];

/// The built-in resolvers: three Quad9 and two `AdGuard` DNS endpoints.
pub const DEFAULT_RESOLVERS: &[Resolver] = &[
    Resolver::new(v4(9, 9, 9, 9, 8443), QUAD9_NAME, QUAD9_PK),
    Resolver::new(v4(149, 112, 112, 112, 8443), QUAD9_NAME, QUAD9_PK),
    Resolver::new(v4(149, 112, 112, 9, 8443), QUAD9_NAME, QUAD9_PK),
    Resolver::new(v4(94, 140, 14, 14, 5443), ADGUARD_NAME, ADGUARD_PK),
    Resolver::new(v4(94, 140, 15, 15, 5443), ADGUARD_NAME, ADGUARD_PK),
];
