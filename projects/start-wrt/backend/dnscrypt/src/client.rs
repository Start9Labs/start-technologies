//! The [`Client`]: session lifecycle, failover, caching and local names.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Mutex;

use crate::builder::ClientBuilder;
use crate::cache::Cache;
use crate::local::{self, Local};
use crate::packet::{DomainName, build_query};
use crate::session::{self, Session};
use crate::{Error, RecordType, Resolver, Response};

/// Network timeouts used by a [`Client`].
///
/// ```
/// use dnscrypt::{Client, Timeouts};
/// use std::time::Duration;
///
/// let mut timeouts = Timeouts::default();
/// timeouts.udp = Duration::from_millis(500);
/// let client = Client::builder().timeouts(timeouts).build();
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Timeouts {
    /// Timeout for each of the two UDP attempts made before falling back to
    /// TCP. Default: 1 second.
    pub udp: Duration,
    /// Timeout for a whole TCP exchange (connect, send and receive).
    /// Default: 5 seconds.
    pub tcp: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            udp: Duration::from_secs(1),
            tcp: Duration::from_secs(5),
        }
    }
}

/// A `DNSCrypt` client.
///
/// Sessions are established lazily on the first query and shared by all
/// clones. They are renewed periodically (see
/// [`ClientBuilder::cert_refresh`]), once any certificate expires, or once
/// every session has failed, with concurrent queries waiting on a single
/// refresh. A failed session is skipped until then.
/// Responses are cached per client for their lowest answer TTL, capped at 30
/// seconds.
///
/// `localhost` resolves to loopback, and special-use names such as `.local`,
/// `.onion` or `.home.arpa` are refused with [`Error::LocalName`] instead of
/// leaking to a public resolver. Configure with [`Client::builder`].
///
/// With the `reqwest` feature, `Client` also implements
/// `reqwest::dns::Resolve`.
///
/// # Example
///
/// ```no_run
/// use dnscrypt::{Client, Error};
///
/// # async fn run() -> Result<(), Error> {
/// let client = Client::default();
/// let ips = client.lookup("github.com").await?;
/// println!("github.com => {ips:?}");
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct Client {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    config: ClientBuilder,
    sessions: Mutex<Option<Sessions>>,
    cache: Cache,
}

#[derive(Debug)]
struct Sessions {
    list: Vec<Arc<Session>>,
    /// `None` when the refresh interval overflows, i.e. never.
    refresh_at: Option<Instant>,
}

impl Default for Client {
    /// A client using [`DEFAULT_RESOLVERS`](crate::DEFAULT_RESOLVERS).
    fn default() -> Self {
        Self::builder().build()
    }
}

impl Client {
    /// Create a client for `resolvers` with default settings.
    ///
    /// Accepts a `&'static [Resolver]`, a `Vec<Resolver>`, an array, or an
    /// `Arc<[Resolver]>`. No network traffic happens until the first query.
    pub fn new(resolvers: impl Into<Arc<[Resolver]>>) -> Self {
        Self::builder().resolvers(resolvers).build()
    }

    /// Start configuring a client, beginning from the defaults.
    pub fn builder() -> ClientBuilder {
        ClientBuilder::default()
    }

    pub(crate) fn from_builder(config: ClientBuilder) -> Self {
        Self {
            inner: Arc::new(Inner {
                config,
                sessions: Mutex::new(None),
                cache: Cache::default(),
            }),
        }
    }

    /// Resolve `domain` to its IPv4 and IPv6 addresses.
    ///
    /// Names set with [`ClientBuilder::host`] and `localhost` are answered
    /// locally. Special-use names and dotless names (which never have public
    /// addresses) are refused without contacting any resolver.
    ///
    /// # Errors
    ///
    /// - [`Error::InvalidDomain`] if `domain` is not a valid DNS name.
    /// - [`Error::LocalName`] if `domain` is refused locally.
    /// - [`Error::NoRecord`] if the name has no A or AAAA record.
    /// - Otherwise as [`Client::query`].
    pub async fn lookup(&self, domain: &str) -> Result<Vec<IpAddr>, Error> {
        let name = DomainName::new(domain)?;
        match local::classify(&name, &self.inner.config.hosts) {
            Some(Local::Addresses(ips)) => return Ok(ips),
            Some(Local::Refused) => return Err(Error::LocalName),
            // ICANN forbids address records on dotless names (SAC053).
            None if name.is_single_label() => return Err(Error::LocalName),
            None => {}
        }
        let cache = &self.inner.cache;
        if cache.get(&name, RecordType::A).is_none() || cache.get(&name, RecordType::AAAA).is_none()
        {
            // Otherwise both queries would retry a failed handshake in turn.
            self.sessions().await?;
        }
        addresses(
            tokio::join!(
                self.resolve(&name, RecordType::A),
                self.resolve(&name, RecordType::AAAA)
            )
            .into(),
        )
    }

    /// Query `domain` for records of type `rtype`.
    ///
    /// Sessions are tried in turn from a random starting point. A negative
    /// answer (NXDOMAIN, or NOERROR without records) is final and is returned
    /// as a [`Response`], not retried against other resolvers.
    ///
    /// # Errors
    ///
    /// - [`Error::InvalidDomain`] if `domain` is not a valid DNS name.
    /// - [`Error::LocalName`] if `domain` is `localhost`, a special-use name
    ///   or a [`ClientBuilder::host`] entry.
    /// - [`Error::AllResolversFailed`] if no session could be established.
    /// - [`Error::ServerFailure`], [`Error::AuthenticationFailure`],
    ///   [`Error::Protocol`] or [`Error::Network`] from the last session tried
    ///   if all of them failed.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use dnscrypt::{Client, RecordType};
    ///
    /// # async fn run() -> Result<(), dnscrypt::Error> {
    /// let response = Client::default().query("cloudflare.com", RecordType::HTTPS).await?;
    /// for record in response.records() {
    ///     println!("{:?}, TTL {}: {:02x?}", record.rtype, record.ttl, record.rdata);
    /// }
    /// println!("DNSSEC-validated by the resolver: {}", response.authenticated_data());
    /// # Ok(())
    /// # }
    /// ```
    pub async fn query(&self, domain: &str, rtype: RecordType) -> Result<Response, Error> {
        let name = DomainName::new(domain)?;
        if local::classify(&name, &self.inner.config.hosts).is_some() {
            return Err(Error::LocalName);
        }
        self.resolve(&name, rtype).await
    }

    /// Send `message`, a complete DNS query in wire format, and return the
    /// resolver's response.
    ///
    /// The message reaches the resolver as given, so the caller controls the
    /// transaction ID, the header flags and every EDNS0 option, such as the
    /// DO bit that asks for DNSSEC records. This suits a DNS forwarder.
    /// Unlike [`Client::query`], the response is not cached and local names
    /// are not refused. Sessions are tried in turn as for [`Client::query`].
    ///
    /// # Errors
    ///
    /// - [`Error::Protocol`] if `message` is shorter than a DNS header or is
    ///   a response (QR bit set).
    /// - Otherwise as [`Client::query`].
    ///
    /// # Example
    ///
    /// ```no_run
    /// # async fn run(client: dnscrypt::Client, query: &[u8]) -> Result<(), dnscrypt::Error> {
    /// let response = client.exchange(query).await?;
    /// let reply_to_client: &[u8] = response.as_bytes();
    /// # Ok(())
    /// # }
    /// ```
    pub async fn exchange(&self, message: &[u8]) -> Result<Response, Error> {
        match message.get(..12) {
            None => Err(Error::Protocol("query shorter than a DNS header")),
            Some(header) if header.get(2).is_some_and(|flags| flags & 0x80 != 0) => {
                Err(Error::Protocol("message is a response, not a query"))
            }
            Some(_) => self.send(message).await,
        }
    }

    async fn resolve(&self, name: &DomainName, rtype: RecordType) -> Result<Response, Error> {
        if let Some(response) = self.inner.cache.get(name, rtype) {
            return Ok(response);
        }
        let response = self
            .send(&build_query(name, rtype, crate::random_bytes(), 0))
            .await?;
        self.inner.cache.put(name.clone(), rtype, &response);
        Ok(response)
    }

    async fn send(&self, query: &[u8]) -> Result<Response, Error> {
        let config = &self.inner.config;
        let sessions = self.sessions().await?;
        let start = crate::random_index(sessions.len());
        let mut result = Err(Error::Protocol("no sessions available"));
        let mut failed = Vec::new();
        for session in sessions.iter().cycle().skip(start).take(sessions.len()) {
            result = session
                .query(query, config.timeouts, &*config.sockets)
                .await;
            match result {
                Ok(_) => break,
                // The session itself is healthy; only this answer failed.
                Err(Error::ServerFailure(_)) => {}
                Err(_) => failed.push(session),
            }
        }
        if !failed.is_empty() {
            self.drop_sessions(&failed).await;
        }
        result
    }

    /// The current sessions, establishing new ones if any has expired or the
    /// refresh interval has passed.
    ///
    /// The lock is held while establishing, so concurrent queries share a
    /// single handshake.
    async fn sessions(&self) -> Result<Vec<Arc<Session>>, Error> {
        let config = &self.inner.config;
        let mut current = self.inner.sessions.lock().await;
        let now = crate::unix_now();
        let clock_trusted = (config.clock_trusted.0)();
        let valid = current
            .as_ref()
            .filter(|s| !clock_trusted || s.list.iter().all(|session| session.is_valid_at(now)));
        if let Some(sessions) = valid
            && sessions.refresh_at.is_none_or(|at| Instant::now() < at)
        {
            return Ok(sessions.list.clone());
        }

        let stale = valid.map(|s| s.list.clone());
        let list: Vec<_> = match session::establish(
            &config.resolvers,
            &config.relays,
            config.timeouts,
            &config.sockets,
            clock_trusted,
        )
        .await
        {
            Ok(fresh) => fresh.into_iter().map(Arc::new).collect(),
            Err(e) => stale.ok_or(e)?,
        };
        *current = Some(Sessions {
            list: list.clone(),
            refresh_at: Instant::now().checked_add(config.cert_refresh),
        });
        drop(current);
        Ok(list)
    }

    /// Drop the `failed` sessions still in use; once none is left, the next
    /// query re-establishes.
    async fn drop_sessions(&self, failed: &[&Arc<Session>]) {
        let mut current = self.inner.sessions.lock().await;
        if let Some(sessions) = current.as_mut() {
            sessions
                .list
                .retain(|s| !failed.iter().any(|f| Arc::ptr_eq(s, f)));
        }
        if current.as_ref().is_some_and(|s| s.list.is_empty()) {
            *current = None;
        }
    }
}

/// Merge the A and AAAA results. An authentication failure on either wins,
/// as it signals an attack; otherwise any address is a success.
fn addresses(results: [Result<Response, Error>; 2]) -> Result<Vec<IpAddr>, Error> {
    if results
        .iter()
        .any(|r| matches!(r, Err(Error::AuthenticationFailure)))
    {
        return Err(Error::AuthenticationFailure);
    }

    let mut ips = Vec::new();
    let mut error = None;
    for result in results {
        match result {
            Ok(response) => ips.extend(response.records().filter_map(|r| r.ip())),
            Err(e) => error = error.or(Some(e)),
        }
    }
    if ips.is_empty() {
        Err(error.unwrap_or(Error::NoRecord))
    } else {
        Ok(ips)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use std::io;
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::net::{TcpSocket, UdpSocket};

    use super::*;
    use crate::crypto::CipherSuite;
    use crate::packet::build_query;
    use crate::sockets::SystemSockets;
    use crate::testutil::{Behavior, MockServer, build_response, spawn_relay};
    use crate::{Relay, Sockets};

    /// A corrupt resolver is only given up on once every UDP attempt times out.
    const FAST: Timeouts = Timeouts {
        udp: Duration::from_millis(100),
        tcp: Duration::from_secs(1),
    };

    #[test]
    fn test_addresses_prioritizes_auth_failure_then_addresses() {
        let ip: [u8; 4] = rand::random();
        let query = build_query(
            &DomainName::new("a.example").unwrap(),
            RecordType::A,
            [0; 2],
            0,
        );
        let with_ip = || {
            Ok(Response::new(build_response(
                &query,
                &[(RecordType::A, 1, ip.to_vec())],
            )))
        };
        let empty = || Ok(Response::new(build_response(&query, &[])));
        let auth = || Err(Error::AuthenticationFailure);
        let net = || Err(Error::Network(std::io::ErrorKind::TimedOut.into()));

        assert!(matches!(
            addresses([with_ip(), auth()]),
            Err(Error::AuthenticationFailure)
        ));
        assert!(matches!(
            addresses([net(), auth()]),
            Err(Error::AuthenticationFailure)
        ));
        assert_eq!(addresses([net(), with_ip()]).unwrap(), [IpAddr::from(ip)]);
        assert!(matches!(
            addresses([empty(), net()]),
            Err(Error::Network(_))
        ));
        assert!(matches!(
            addresses([empty(), empty()]),
            Err(Error::NoRecord)
        ));
    }

    #[tokio::test]
    async fn test_lookup_and_query_reuse_sessions_and_cache() {
        for suite in [
            CipherSuite::XSalsa20Poly1305,
            CipherSuite::XChaCha20Poly1305,
        ] {
            let mock = MockServer::spawn(Behavior {
                suite,
                ..Behavior::default()
            })
            .await;
            let client = Client::new(vec![mock.resolver.clone()]);

            assert_eq!(client.lookup(&mock.domain).await.unwrap(), mock.ips);
            let queries = mock.log().query_nonces.len();

            let variant = format!("{}.", mock.domain.to_uppercase());
            assert_eq!(client.lookup(&variant).await.unwrap(), mock.ips);
            let aaaa = client.query(&variant, RecordType::AAAA).await.unwrap();
            assert!(aaaa.authenticated_data());
            assert!(aaaa.records().all(|r| r.rtype == RecordType::AAAA));
            assert_eq!(mock.log().query_nonces.len(), queries, "served from cache");

            let mx = client.query(&mock.domain, RecordType::MX).await.unwrap();
            assert_eq!((mx.rcode(), mx.records().count()), (0, 0));
            assert!(matches!(
                client.lookup("nx.example").await,
                Err(Error::NoRecord)
            ));
            assert_eq!(mock.log().cert_fetches, 1, "session reused");
        }
    }

    #[tokio::test]
    async fn test_local_names_never_reach_the_resolver() {
        let mock = MockServer::spawn(Behavior::default()).await;
        let pinned = IpAddr::from(rand::random::<[u8; 4]>());
        let client = Client::builder()
            .resolvers(vec![mock.resolver.clone()])
            .host(&mock.domain, [pinned])
            .unwrap()
            .build();

        assert_eq!(client.lookup(&mock.domain).await.unwrap(), [pinned]);
        assert_eq!(
            client.lookup("localhost").await.unwrap(),
            [
                IpAddr::from(Ipv4Addr::LOCALHOST),
                Ipv6Addr::LOCALHOST.into()
            ]
        );
        for name in ["printer.local", "router", "x.onion"] {
            assert!(
                matches!(client.lookup(name).await, Err(Error::LocalName)),
                "{name}"
            );
        }
        for name in [mock.domain.as_str(), "localhost", "x.home.arpa"] {
            assert!(
                matches!(
                    client.query(name, RecordType::A).await,
                    Err(Error::LocalName)
                ),
                "{name}"
            );
        }
        assert!(
            client.query("com", RecordType::NS).await.is_ok(),
            "dotless names can be queried"
        );
        assert!(matches!(
            Client::builder().host("a..b", []),
            Err(Error::InvalidDomain(_))
        ));
    }

    #[tokio::test]
    async fn test_relays_carry_all_traffic_but_never_to_their_own_ip() {
        let mock = MockServer::spawn(Behavior::default()).await;
        // A different loopback IP, so the relay is not on the resolver's IP.
        let relay = spawn_relay("127.0.0.2:0").await;
        let client = Client::builder()
            .resolvers(vec![mock.resolver.clone()])
            .relays(vec![Relay::new(relay.addr)])
            .timeouts(Timeouts::default())
            .build();
        assert_eq!(client.lookup(&mock.domain).await.unwrap(), mock.ips);
        assert_eq!(relay.forwarded(), 3, "certificate, A and AAAA");

        let same_ip = Relay::new(SocketAddr::new(mock.resolver.addr.ip(), 1));
        let client = Client::builder()
            .resolvers(vec![mock.resolver.clone()])
            .relays(vec![same_ip])
            .build();
        assert!(matches!(
            client.lookup(&mock.domain).await,
            Err(Error::AllResolversFailed(f)) if matches!(f.as_slice(), [(_, Error::Protocol(m))] if m.contains("relay"))
        ));
    }

    #[tokio::test]
    async fn test_cert_refresh_renews_and_survives_failed_refresh() {
        let mock = MockServer::spawn(Behavior::default()).await;
        let client = Client::builder()
            .resolvers(vec![mock.resolver.clone()])
            .cert_refresh(Duration::ZERO)
            .build();
        let nx = format!("nx.{}", mock.domain);

        assert!(matches!(client.lookup(&nx).await, Err(Error::NoRecord)));
        let fetches = mock.log().cert_fetches;
        assert!(matches!(client.lookup(&nx).await, Err(Error::NoRecord)));
        assert!(mock.log().cert_fetches > fetches, "refreshed");

        mock.refuse_certs();
        assert!(matches!(client.lookup(&nx).await, Err(Error::NoRecord)));
    }

    #[tokio::test]
    async fn test_concurrent_lookups_share_one_handshake() {
        let mock = MockServer::spawn(Behavior::default()).await;
        let client = Client::new(vec![mock.resolver.clone()]);
        let mut lookups = tokio::task::JoinSet::new();
        for i in 0..rand::random_range(2..8) {
            let client = client.clone();
            let domain = format!("{i}.{}", mock.domain);
            lookups.spawn(async move { client.lookup(&domain).await });
        }
        while let Some(result) = lookups.join_next().await {
            assert!(matches!(result.unwrap(), Err(Error::NoRecord)));
        }
        assert_eq!(mock.log().cert_fetches, 1);
    }

    #[tokio::test]
    async fn test_failure_is_reported_and_invalidates_sessions() {
        let mock = MockServer::spawn(Behavior {
            corrupt: true,
            ..Behavior::default()
        })
        .await;
        let client = Client::builder()
            .resolvers(vec![mock.resolver.clone()])
            .timeouts(FAST)
            .build();
        for _ in 0..2 {
            assert!(matches!(
                client.lookup(&mock.domain).await,
                Err(Error::AuthenticationFailure)
            ));
        }
        assert_eq!(mock.log().cert_fetches, 2);
    }

    #[tokio::test]
    async fn test_failover_drops_only_the_failed_session() {
        let good = MockServer::spawn(Behavior::default()).await;
        let bad = MockServer::spawn(Behavior {
            corrupt: true,
            domain: Some(good.domain.clone()),
            ..Behavior::default()
        })
        .await;
        let client = Client::builder()
            .resolvers(vec![bad.resolver.clone(), good.resolver.clone()])
            .timeouts(FAST)
            .build();
        assert_eq!(client.lookup(&good.domain).await.unwrap(), good.ips);

        // Sessions are tried from a random start, so `bad` may not be hit yet.
        while bad.log().query_nonces.is_empty() {
            client.query(&good.domain, RecordType::MX).await.unwrap();
        }
        let tried = bad.log().query_nonces.len();
        for _ in 0..rand::random_range(2..6) {
            client.query(&good.domain, RecordType::MX).await.unwrap();
        }
        assert_eq!(
            bad.log().query_nonces.len(),
            tried,
            "failed session skipped"
        );
        assert_eq!(good.log().cert_fetches, 1, "healthy session kept");
    }

    #[tokio::test]
    async fn test_server_failure_fails_over_without_invalidating() {
        let good = MockServer::spawn(Behavior::default()).await;
        let rcode = *[1, 2, 4, 5].get(rand::random_range(0..4)).unwrap();
        let bad = MockServer::spawn(Behavior {
            rcode,
            domain: Some(good.domain.clone()),
            ..Behavior::default()
        })
        .await;

        let alone = Client::new(vec![bad.resolver.clone()]);
        for _ in 0..2 {
            assert!(matches!(
                alone.lookup(&good.domain).await,
                Err(Error::ServerFailure(code)) if code == rcode
            ));
        }
        assert_eq!(bad.log().cert_fetches, 1, "session kept");

        let both = Client::new(vec![bad.resolver.clone(), good.resolver.clone()]);
        assert_eq!(both.lookup(&good.domain).await.unwrap(), good.ips);
    }

    #[tokio::test]
    async fn test_exchange_sends_the_query_unchanged_and_skips_the_cache() {
        let mock = MockServer::spawn(Behavior::default()).await;
        let client = Client::new(vec![mock.resolver.clone()]);
        let mut query = build_query(&mock.name(), RecordType::A, rand::random(), 0);
        // Set the DO bit in the OPT record's flags, before its empty RDLENGTH.
        let do_flag = query.len() - 4;
        query[do_flag] |= 0x80;

        for round in 1..=2 {
            let response = client.exchange(&query).await.unwrap();
            assert_eq!(response.as_bytes()[..2], query[..2], "transaction ID kept");
            let ips: Vec<_> = response.records().filter_map(|r| r.ip()).collect();
            assert_eq!(
                ips,
                mock.ips
                    .iter()
                    .copied()
                    .filter(IpAddr::is_ipv4)
                    .collect::<Vec<_>>()
            );
            let log = mock.log();
            assert_eq!(log.queries.len(), round, "never served from cache");
            assert_eq!(log.queries.last().unwrap(), &query);
        }

        let mut reply = query.clone();
        reply[2] |= 0x80;
        for bad in [&query[..11], &reply] {
            assert!(matches!(
                client.exchange(bad).await,
                Err(Error::Protocol(_))
            ));
        }
    }

    #[derive(Debug, Default)]
    struct Counting {
        udp: AtomicUsize,
        tcp: AtomicUsize,
        refuse: bool,
    }

    impl Counting {
        fn open(&self, count: &AtomicUsize) -> io::Result<()> {
            count.fetch_add(1, Ordering::SeqCst);
            if self.refuse {
                Err(io::ErrorKind::PermissionDenied.into())
            } else {
                Ok(())
            }
        }
    }

    impl Sockets for Counting {
        fn udp(&self, peer: SocketAddr) -> io::Result<UdpSocket> {
            self.open(&self.udp)?;
            SystemSockets.udp(peer)
        }

        fn tcp(&self, peer: SocketAddr) -> io::Result<TcpSocket> {
            self.open(&self.tcp)?;
            SystemSockets.tcp(peer)
        }
    }

    #[tokio::test]
    async fn test_every_socket_comes_from_the_sockets_hook() {
        let mock = MockServer::spawn(Behavior {
            truncate: &[crate::net::Transport::Udp],
            ..Behavior::default()
        })
        .await;
        let counting = Arc::new(Counting::default());
        let client = Client::builder()
            .resolvers(vec![mock.resolver.clone()])
            .sockets(counting.clone())
            .build();
        assert_eq!(client.lookup(&mock.domain).await.unwrap(), mock.ips);
        // The certificate fetch, then A and AAAA, each over UDP; both
        // truncated answers are retried over TCP.
        assert_eq!(counting.udp.load(Ordering::SeqCst), 3);
        assert_eq!(counting.tcp.load(Ordering::SeqCst), 2);

        let refusing = Arc::new(Counting {
            refuse: true,
            ..Counting::default()
        });
        let client = Client::builder()
            .resolvers(vec![mock.resolver.clone()])
            .sockets(refusing.clone())
            .build();
        assert!(matches!(
            client.lookup(&mock.domain).await,
            Err(Error::AllResolversFailed(f)) if matches!(f.as_slice(), [(_, Error::Network(_))])
        ));
        assert_eq!(mock.log().cert_fetches, 1, "nothing reached the resolver");
    }

    #[tokio::test]
    async fn test_establish_and_input_errors() {
        // Bind then drop to get a port with nothing listening.
        let dead = tokio::net::UdpSocket::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap();
        let mock = MockServer::spawn(Behavior::default()).await;
        let dead_resolver = Resolver {
            addr: dead,
            ..mock.resolver.clone()
        };

        let result = Client::new([dead_resolver]).lookup(&mock.domain).await;
        assert!(matches!(
            result,
            Err(Error::AllResolversFailed(f)) if matches!(f.as_slice(), [(addr, Error::Network(_))] if *addr == dead)
        ));

        let result = Client::new(Vec::new()).lookup(&mock.domain).await;
        assert!(matches!(result, Err(Error::AllResolversFailed(f)) if f.is_empty()));

        let result = Client::default().lookup("a..b").await;
        assert!(matches!(result, Err(Error::InvalidDomain(_))));
    }
}
