//! [`ClientBuilder`]: every [`Client`] setting in one place.

use std::collections::HashMap;
use std::fmt;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use crate::packet::DomainName;
use crate::sockets::SystemSockets;
use crate::{Client, DEFAULT_RESOLVERS, Error, Relay, Resolver, Sockets, Timeouts};

/// How often certificates are re-fetched by default, as in `dnscrypt-proxy`.
const DEFAULT_CERT_REFRESH: Duration = Duration::from_secs(4 * 60 * 60);

/// Whether the system clock can be trusted, asked before each certificate check.
#[derive(Clone)]
pub(crate) struct ClockTrusted(pub(crate) Arc<dyn Fn() -> bool + Send + Sync>);

impl fmt::Debug for ClockTrusted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ClockTrusted")
    }
}

/// Configures a [`Client`]. Created with [`Client::builder`].
///
/// ```
/// use dnscrypt::{Client, Relay, Resolver, Timeouts};
/// use std::time::Duration;
///
/// # fn main() -> Result<(), dnscrypt::Error> {
/// let client = Client::builder()
///     .resolvers(vec![Resolver::from_stamp(
///         "sdns://AQMAAAAAAAAADDkuOS45Ljk6ODQ0MyBnyEe4yHWM0SAkVUO-dWdG3zTfHYTAC4xHA2jfgh2GPhkyLmRuc2NyeXB0LWNlcnQucXVhZDkubmV0",
///     )?])
///     .relays(vec![Relay::from_stamp("sdns://gQ4xMzcuNzQuMjIzLjIzNA")?])
///     .cert_refresh(Duration::from_secs(3600))
///     .host("nas.lan", ["192.168.1.10".parse().unwrap()])?
///     .build();
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug)]
#[must_use]
pub struct ClientBuilder {
    pub(crate) resolvers: Arc<[Resolver]>,
    pub(crate) relays: Arc<[Relay]>,
    pub(crate) timeouts: Timeouts,
    pub(crate) cert_refresh: Duration,
    pub(crate) hosts: HashMap<DomainName, Vec<IpAddr>>,
    pub(crate) sockets: Arc<dyn Sockets>,
    pub(crate) clock_trusted: ClockTrusted,
}

impl Default for ClientBuilder {
    fn default() -> Self {
        Self {
            resolvers: DEFAULT_RESOLVERS.into(),
            relays: Arc::new([]),
            timeouts: Timeouts::default(),
            cert_refresh: DEFAULT_CERT_REFRESH,
            hosts: HashMap::new(),
            sockets: Arc::new(SystemSockets),
            clock_trusted: ClockTrusted(Arc::new(|| true)),
        }
    }
}

impl ClientBuilder {
    /// Resolvers to use instead of [`DEFAULT_RESOLVERS`].
    ///
    /// Accepts a `&'static [Resolver]`, a `Vec<Resolver>`, an array, or an
    /// `Arc<[Resolver]>`.
    pub fn resolvers(mut self, resolvers: impl Into<Arc<[Resolver]>>) -> Self {
        self.resolvers = resolvers.into();
        self
    }

    /// Route all traffic through Anonymized `DNSCrypt` relays. Default: none.
    ///
    /// Each session uses a random relay whose IP differs from its resolver's.
    /// Once relays are set, resolvers are never contacted directly: a
    /// resolver with no usable relay fails instead.
    pub fn relays(mut self, relays: impl Into<Arc<[Relay]>>) -> Self {
        self.relays = relays.into();
        self
    }

    /// Network timeouts. Default: [`Timeouts::default`].
    pub const fn timeouts(mut self, timeouts: Timeouts) -> Self {
        self.timeouts = timeouts;
        self
    }

    /// Re-fetch certificates and renew session keys at least this often, so
    /// that rotated or revoked resolver keys are picked up before they
    /// expire. Default: 4 hours.
    ///
    /// If a refresh fails while the current certificates are still valid,
    /// they keep being used until the next attempt.
    pub const fn cert_refresh(mut self, interval: Duration) -> Self {
        self.cert_refresh = interval;
        self
    }

    /// Answer [`Client::lookup`] for exactly `name` with `ips`, like an
    /// `/etc/hosts` entry. The name is never sent to a resolver, and
    /// [`Client::query`] refuses it with [`Error::LocalName`].
    ///
    /// # Errors
    ///
    /// [`Error::InvalidDomain`] if `name` is not a valid DNS name.
    pub fn host(
        mut self,
        name: &str,
        ips: impl IntoIterator<Item = IpAddr>,
    ) -> Result<Self, Error> {
        self.hosts
            .insert(DomainName::new(name)?, ips.into_iter().collect());
        Ok(self)
    }

    /// Open every socket through `sockets`, for example to bind them to a
    /// network interface. Default: an ephemeral port on the wildcard address.
    pub fn sockets(mut self, sockets: Arc<dyn Sockets>) -> Self {
        self.sockets = sockets;
        self
    }

    /// Whether the system clock can be trusted. While `trusted` returns false,
    /// certificates are accepted outside their validity window and sessions
    /// do not expire; signatures are always checked. Default: always trusted.
    ///
    /// For a device whose clock is set from the network, so that `DNSCrypt`
    /// can resolve the time servers before the first synchronization.
    pub fn clock_trusted(mut self, trusted: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.clock_trusted = ClockTrusted(Arc::new(trusted));
        self
    }

    /// Build the client. No network traffic happens until the first query.
    #[must_use]
    pub fn build(self) -> Client {
        Client::from_builder(self)
    }
}
