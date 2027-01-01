use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::Arc;
use std::time::Duration;

use hickory_server::net::runtime::Time;
use hickory_server::net::xfer::Protocol;
use hickory_server::proto::op::{Message, ResponseCode};
use hickory_server::proto::rr::{DNSClass, LowerName, Record, RecordType};
use hickory_server::resolver as hickory_resolver;
use hickory_server::resolver::config::ResolverConfig;
use hickory_server::server::{Request, RequestHandler, ResponseHandler, ResponseInfo, Server};
use hickory_server::zone_handler::{Catalog, MessageResponseBuilder};
use ipnet::Ipv4Net;
use patch_db::TypedPatchDb;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};
use tokio_util::sync::CancellationToken;

use crate::net::dns::{
    DNS_RESPONSE_BUFFER_SIZE, name_server_socket_addr, parse_resolv_conf, servfail,
};
use crate::net::dns_update::rfc2136::{
    DnsInjector, InjectedRecord, InjectingHandler, RecordStore, UpdateAuth, fallback_info, refuse,
};
use crate::net::dns_update::{derive_tsig_key, forwarding_catalog};
use crate::net::transparent::{
    DivertRepairLog, ensure_udp_divert_infra, transparent_connect, transparent_udp,
};
use crate::prelude::*;
use crate::tunnel::db::{DnsRecordEntry, DnsRecords, TunnelDatabase};
use crate::tunnel::wg::{DnsConfig, WgServer};
use crate::tunnel::wg6;
use crate::util::future::NonDetachingJoinHandle;
use crate::util::io::read_file_to_string;
use crate::util::sync::SyncMutex;

const DNS_PORT: u16 = 53;
const FORWARD_TIMEOUT: Duration = Duration::from_secs(30);
const RELAY_TIMEOUT: Duration = Duration::from_secs(5);
const DIVERT_REPAIR_INTERVAL: Duration = Duration::from_secs(30);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// A running per-subnet proxy: the hickory server's cancellation token plus the
/// task driving it. Shutdown must go through the token — aborting the task only
/// schedules the abort of hickory's internal socket tasks, so the sockets can
/// still be open when the caller rebinds the same address (EADDRINUSE).
struct ProxyHandle {
    shutdown: CancellationToken,
    task: NonDetachingJoinHandle<()>,
}

/// A device holding the DNS-injection permission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Injector {
    subnet: Ipv4Net,
    device: Ipv4Addr,
    key: [u8; 32],
}

/// Permitted device addresses with unambiguous subnet ownership.
fn injectors(server: &WgServer, ipv6_hosts: &wg6::SubnetIpv6Hosts) -> BTreeMap<IpAddr, Injector> {
    let mut out = BTreeMap::new();
    for (subnet, config) in &server.subnets.0 {
        for (ip, client) in &config.clients.0 {
            if !client.allow_dns_injection {
                continue;
            }
            let injector = Injector {
                subnet: *subnet,
                device: *ip,
                key: derive_tsig_key(&client.psk.0),
            };
            out.insert(IpAddr::V4(*ip), injector);
            if let Some(prefix) = config.ipv6 {
                let addr = wg6::host_v6(prefix, *ip);
                if ipv6_hosts
                    .get(subnet)
                    .is_some_and(|hosts| hosts.contains(&addr))
                {
                    out.insert(IpAddr::V6(addr), injector);
                }
            }
        }
    }
    out
}

/// Whether the record survives a permission change: manual, or injected from
/// an address still permitted on its subnet.
fn still_permitted(
    injectors: &BTreeMap<IpAddr, Injector>,
    subnet: Ipv4Net,
    record: &InjectedRecord,
) -> bool {
    record.source.is_unspecified()
        || injectors
            .get(&record.source)
            .is_some_and(|i| i.subnet == subnet)
}

/// StartTunnel's UPDATE policy for one subnet's catalog. A signed UPDATE from a
/// permitted device may change only rrsets holding no other device's or manual
/// records.
fn policy(
    injectors: &BTreeMap<IpAddr, Injector>,
    subnet: Ipv4Net,
    src: IpAddr,
    updates: &[Record],
    auth: UpdateAuth,
    store: &RecordStore,
) -> ResponseCode {
    if !auth.tsig {
        return ResponseCode::Refused;
    }
    let Some(sender) = injectors.get(&src).filter(|i| i.subnet == subnet) else {
        return ResponseCode::Refused;
    };
    let foreign = |r: &InjectedRecord| {
        injectors
            .get(&r.source)
            .is_none_or(|i| i.subnet != subnet || i.device != sender.device)
    };
    for rec in updates {
        let name = LowerName::from(&rec.name);
        let rtype = rec.record_type();
        let whole_name = rec.dns_class == DNSClass::ANY && rtype == RecordType::ANY;
        if store
            .at(&name)
            .iter()
            .any(|r| foreign(r) && (whole_name || r.rtype == rtype))
        {
            return ResponseCode::Refused;
        }
    }
    ResponseCode::NoError
}

/// The persisted view of a catalog's records.
fn persisted(records: &[InjectedRecord]) -> DnsRecords {
    DnsRecords(records.iter().map(DnsRecordEntry::from).collect())
}

/// A catalog's records as last persisted, dropping any that no longer parse.
fn seed(records: &DnsRecords) -> Vec<InjectedRecord> {
    records
        .0
        .iter()
        .filter_map(|e| {
            let src = e
                .source
                .as_deref()
                .and_then(|s| s.parse().ok())
                .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
            InjectedRecord::from_parts(&e.name, &e.rtype, &e.value, e.ttl, src).ok()
        })
        .collect()
}

/// Each subnet's DNS catalog and forward-only proxy. A subnet's proxy binds its
/// in-tunnel server address (`.1:53`, UDP + TCP, never `0.0.0.0`), answers only
/// that subnet's devices, serves that subnet's catalog and forwards every other
/// query to the subnet's upstreams. A subnet's catalog accepts UPDATEs only
/// from its own permitted devices.
pub struct DnsProxyController {
    db: TypedPatchDb<TunnelDatabase, Error>,
    injection_sync: tokio::sync::Mutex<()>,
    listeners: SyncMutex<BTreeMap<Ipv4Net, ProxyHandle>>,
    /// Read live by every catalog.
    injectors: Arc<SyncMutex<BTreeMap<IpAddr, Injector>>>,
    ipv6_hosts: Arc<SyncMutex<wg6::SubnetIpv6Hosts>>,
    catalogs: SyncMutex<BTreeMap<Ipv4Net, Arc<DnsInjector>>>,
    divert_repair: SyncMutex<Option<NonDetachingJoinHandle<()>>>,
}
impl DnsProxyController {
    pub fn new(db: TypedPatchDb<TunnelDatabase, Error>) -> Self {
        Self {
            db,
            injection_sync: tokio::sync::Mutex::new(()),
            listeners: SyncMutex::new(BTreeMap::new()),
            injectors: Arc::new(SyncMutex::new(BTreeMap::new())),
            ipv6_hosts: Arc::new(SyncMutex::new(BTreeMap::new())),
            catalogs: SyncMutex::new(BTreeMap::new()),
            divert_repair: SyncMutex::new(None),
        }
    }

    /// The subnet's catalog.
    pub fn catalog(&self, subnet: Ipv4Net) -> Result<Arc<DnsInjector>, Error> {
        self.catalogs
            .peek(|c| c.get(&subnet).cloned())
            .or_not_found(subnet)
    }

    fn new_catalog(&self, subnet: Ipv4Net, records: &DnsRecords) -> Arc<DnsInjector> {
        let allowed = self.injectors.clone();
        let keys = self.injectors.clone();
        let policy_injectors = self.injectors.clone();
        let db = self.db.clone();
        DnsInjector::new(
            seed(records),
            move |src| allowed.peek(|m| m.get(&src).is_some_and(|i| i.subnet == subnet)),
            move |src| keys.peek(|m| m.get(&src).filter(|i| i.subnet == subnet).map(|i| i.key)),
            move |records| {
                let db = db.clone();
                let records = persisted(&records);
                tokio::spawn(async move {
                    db.mutate(
                        |d| match d.as_wg_mut().as_subnets_mut().as_idx_mut(&subnet) {
                            Some(s) => s.as_dns_records_mut().ser(&records),
                            None => Ok(()),
                        },
                    )
                    .await
                    .result
                    .log_err();
                });
            },
            move |src, updates, auth, store| {
                policy_injectors.peek(|m| policy(m, subnet, src, updates, auth, store))
            },
        )
    }

    /// Reconciles DNS access from the latest database, purging revoked records.
    /// Older callers cannot restore a completed revocation.
    pub async fn sync_injection(&self) -> Result<(), Error> {
        let _guard = self.injection_sync.lock().await;
        let server = self.db.peek().await.as_wg().de()?;
        let ipv6_hosts = wg6::exclusive_subnet_hosts(&server.subnets);
        let injectors = injectors(&server, &ipv6_hosts);
        self.ipv6_hosts.replace(ipv6_hosts);
        self.injectors.mutate(|m| *m = injectors.clone());
        let catalogs = self.catalogs.mutate(|catalogs| {
            catalogs.retain(|subnet, _| server.subnets.0.contains_key(subnet));
            for (subnet, config) in &server.subnets.0 {
                catalogs
                    .entry(*subnet)
                    .or_insert_with(|| self.new_catalog(*subnet, &config.dns_records));
            }
            catalogs.clone()
        });
        for (subnet, catalog) in catalogs {
            catalog.retain(|r| still_permitted(&injectors, subnet, r));
        }
        Ok(())
    }

    /// Brings the catalogs in line with the subnets, then tears down every
    /// listener and rebinds one proxy per current subnet. Full rebuild keeps
    /// this race-free against the `wg-quick` down/up cycle that re-creates the
    /// interface addresses; callers MUST invoke this *after* `WgServer::sync()`
    /// so the `.1` addresses exist to bind to.
    pub async fn sync(&self, server: &WgServer) -> Result<(), Error> {
        self.sync_injection().await?;

        // Shut the old listeners down gracefully and wait, so the sockets are
        // actually closed before we rebind the same addresses.
        let old = self.listeners.mutate(std::mem::take);
        for (subnet, proxy) in old {
            proxy.shutdown.cancel();
            if tokio::time::timeout(SHUTDOWN_TIMEOUT, proxy.task)
                .await
                .is_err()
            {
                tracing::warn!("DNS proxy for {subnet} did not shut down in time; aborting it");
            }
        }

        let mut relaying = false;
        let mut listeners = BTreeMap::new();
        for (subnet, config) in &server.subnets.0 {
            let upstreams = match resolve_upstreams(&config.dns).await {
                Ok(u) => u,
                Err(e) => {
                    tracing::error!("failed to resolve DNS upstreams for {subnet}: {e}");
                    tracing::debug!("{e:?}");
                    continue;
                }
            };
            if upstreams.is_empty() {
                tracing::warn!("no DNS upstreams for subnet {subnet}; proxy not started");
                continue;
            }
            let devices = if config.dns_preserve_source {
                origin_devices(*subnet, &upstreams)
            } else {
                Vec::new()
            };
            if !devices.is_empty() && !relaying {
                relaying = true;
                install_divert().await;
            }
            let fallback = match forwarding_catalog(upstreams, FORWARD_TIMEOUT) {
                Ok(f) => f,
                Err(e) => {
                    tracing::error!("failed to start DNS proxy for subnet {subnet}: {e}");
                    tracing::debug!("{e:?}");
                    continue;
                }
            };
            let handler = SubnetHandler::new(
                *subnet,
                self.ipv6_hosts.clone(),
                InjectingHandler::new(
                    self.catalog(*subnet)?,
                    OriginForwarder {
                        subnet: *subnet,
                        devices,
                        fallback,
                    },
                ),
            );
            // The server's v6 on the subnet's delegated prefix, so v6-sourced
            // queries and RFC 2136 UPDATEs are served too. Best-effort: a v6
            // bind failure degrades to v4-only rather than killing the proxy.
            let server_v6 = config
                .ipv6
                .map(|prefix| crate::tunnel::wg6::host_v6(prefix, subnet.addr()));
            match bind_proxy(subnet.addr(), server_v6, handler).await {
                Ok(handle) => {
                    listeners.insert(*subnet, handle);
                }
                Err(e) => {
                    tracing::error!("failed to start DNS proxy for subnet {subnet}: {e}");
                    tracing::debug!("{e:?}");
                }
            }
        }
        self.listeners.mutate(|l| *l = listeners);
        let repair = relaying.then(spawn_divert_repair);
        self.divert_repair.mutate(|r| *r = repair);
        Ok(())
    }
}

/// The upstream resolvers a subnet's proxy should forward to, per its mode.
async fn resolve_upstreams(config: &DnsConfig) -> Result<Vec<SocketAddr>, Error> {
    match config {
        DnsConfig::Default => default_upstreams().await,
        DnsConfig::Device { ip } => Ok(vec![SocketAddr::new(IpAddr::V4(*ip), DNS_PORT)]),
        DnsConfig::Custom { servers } => Ok(servers.clone()),
    }
}

/// Installs reply diversion for relayed queries. Relays fail while it is missing.
async fn install_divert() {
    if let Err(e) = ensure_udp_divert_infra().await {
        tracing::warn!("DNS relay reply-path diversion failed: {e}");
        tracing::debug!("{e:?}");
    }
}

/// Installs the relay reply path whenever it is missing while a subnet relays.
fn spawn_divert_repair() -> NonDetachingJoinHandle<()> {
    tokio::spawn(async {
        let mut divert = DivertRepairLog::new("DNS relay");
        loop {
            tokio::time::sleep(DIVERT_REPAIR_INTERVAL).await;
            divert.record(ensure_udp_divert_infra().await);
        }
    })
    .into()
}

/// An address on the subnet other than the proxy's own.
fn is_peer(subnet: Ipv4Net, ip: Ipv4Addr) -> bool {
    subnet.contains(&ip) && ip != subnet.addr()
}

/// The upstreams that are devices on the subnet, or none unless every upstream is one.
fn origin_devices(subnet: Ipv4Net, upstreams: &[SocketAddr]) -> Vec<SocketAddrV4> {
    let devices: Vec<SocketAddrV4> = upstreams
        .iter()
        .filter_map(|upstream| match upstream {
            SocketAddr::V4(upstream) if is_peer(subnet, *upstream.ip()) => Some(*upstream),
            _ => None,
        })
        .collect();
    if devices.len() == upstreams.len() {
        devices
    } else {
        Vec::new()
    }
}

/// Forwards a subnet's queries. A peer's query is relayed from the peer's own
/// address to the first of the other `devices` that answers; a query with no
/// such device goes to `fallback`.
struct OriginForwarder {
    subnet: Ipv4Net,
    devices: Vec<SocketAddrV4>,
    fallback: Catalog,
}

impl OriginForwarder {
    /// (sender, device) pairs to relay a query through, in order.
    fn relay_targets(
        &self,
        src: SocketAddr,
    ) -> impl Iterator<Item = (Ipv4Addr, SocketAddrV4)> + Send + '_ {
        let origin = match src {
            SocketAddr::V4(src) if is_peer(self.subnet, *src.ip()) => Some(*src.ip()),
            _ => None,
        };
        // A device drops packets that carry its own address as their source.
        origin.into_iter().flat_map(move |origin| {
            self.devices
                .iter()
                .filter(move |device| *device.ip() != origin)
                .map(move |device| (origin, *device))
        })
    }
}

#[async_trait::async_trait]
impl RequestHandler for OriginForwarder {
    async fn handle_request<R: ResponseHandler, T: Time>(
        &self,
        request: &Request,
        response_handle: R,
    ) -> ResponseInfo {
        let mut targets = self.relay_targets(request.src()).peekable();
        if targets.peek().is_none() {
            return self
                .fallback
                .handle_request::<R, T>(request, response_handle)
                .await;
        }
        for (origin, device) in targets {
            match relay(origin, device, request).await {
                Ok(reply) => return send_reply(request, response_handle, reply).await,
                Err(e) => tracing::debug!("DNS relay from {origin} to {device} failed: {e}"),
            }
        }
        // A failed relay must not fall back to the proxy's source.
        servfail(request, response_handle).await
    }
}

/// Sends the request's raw query to `device` from `origin`, over the request's protocol.
async fn relay(origin: Ipv4Addr, device: SocketAddrV4, request: &Request) -> io::Result<Message> {
    let query = request.as_slice();
    let id = request.metadata.id.to_be_bytes();
    let exchange = async {
        if request.protocol() == Protocol::Udp {
            let socket = transparent_udp(SocketAddrV4::new(origin, 0), device)?;
            socket.send(query).await?;
            let mut buf = vec![0; usize::from(u16::MAX)];
            loop {
                let len = socket.recv(&mut buf).await?;
                if buf[..len].starts_with(&id) {
                    buf.truncate(len);
                    return Ok(buf);
                }
            }
        } else {
            let len = u16::try_from(query.len())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "query exceeds 64 KiB"))?;
            let mut stream =
                transparent_connect(SocketAddr::from((origin, 0)), SocketAddr::V4(device)).await?;
            stream
                .write_all(&[&len.to_be_bytes()[..], query].concat())
                .await?;
            let mut buf = vec![0; usize::from(stream.read_u16().await?)];
            stream.read_exact(&mut buf).await?;
            Ok::<_, io::Error>(buf)
        }
    };
    let reply = tokio::time::timeout(RELAY_TIMEOUT, exchange)
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    let reply = Message::from_vec(&reply)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    if reply.metadata.id != request.metadata.id {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "reply ID does not match the query",
        ));
    }
    Ok(reply)
}

/// Answers the request with a relayed reply, within the sender's UDP payload size.
async fn send_reply<R: ResponseHandler>(
    request: &Request,
    mut response_handle: R,
    mut reply: Message,
) -> ResponseInfo {
    if let (Some(edns), Some(asked)) = (reply.edns.as_mut(), request.edns.as_ref()) {
        edns.set_max_payload(edns.max_payload().min(asked.max_payload()));
    }
    let metadata = reply.metadata;
    let mut builder = MessageResponseBuilder::from_message_request(request);
    if let Some(edns) = &reply.edns {
        builder.edns(edns);
    }
    response_handle
        .send_response(builder.build(
            metadata,
            &reply.answers,
            &reply.authorities,
            [],
            &reply.additionals,
        ))
        .await
        .unwrap_or_else(|_| fallback_info(metadata))
}

/// The VPS's own system resolvers. Prefer systemd-resolved's upstream list
/// (`/run/systemd/resolve/resolv.conf`, which holds the real upstreams rather
/// than the `127.0.0.53` stub), falling back to `/etc/resolv.conf` on systems
/// that don't run systemd-resolved. Loopback entries are dropped so the proxy
/// never forwards to itself / the stub (which would loop).
async fn default_upstreams() -> Result<Vec<SocketAddr>, Error> {
    let from_systemd = systemd_resolved_upstreams().await;
    if !from_systemd.is_empty() {
        return Ok(from_systemd);
    }
    let (config, _) =
        hickory_resolver::system_conf::read_system_conf().with_kind(ErrorKind::ParseSysInfo)?;
    Ok(resolv_conf_upstreams(&config))
}

/// systemd-resolved's upstream resolvers, or empty if the file is absent,
/// unreadable, or unparseable (e.g. the system doesn't run systemd-resolved).
async fn systemd_resolved_upstreams() -> Vec<SocketAddr> {
    let Ok(contents) = read_file_to_string("/run/systemd/resolve/resolv.conf").await else {
        return Vec::new();
    };
    match parse_resolv_conf(contents) {
        Ok((config, _)) => resolv_conf_upstreams(&config),
        Err(_) => Vec::new(),
    }
}

/// Non-loopback nameservers from a parsed resolv.conf, de-duplicated.
fn resolv_conf_upstreams(config: &ResolverConfig) -> Vec<SocketAddr> {
    let mut seen = BTreeSet::new();
    config
        .name_servers()
        .iter()
        .map(name_server_socket_addr)
        .filter(|addr| !addr.ip().is_loopback())
        .filter(|addr| seen.insert(*addr))
        .collect()
}

/// Refuses every request from outside its subnet.
struct SubnetHandler {
    subnet: Ipv4Net,
    ipv6_hosts: Arc<SyncMutex<wg6::SubnetIpv6Hosts>>,
    inner: InjectingHandler<OriginForwarder>,
}

impl SubnetHandler {
    fn new(
        subnet: Ipv4Net,
        ipv6_hosts: Arc<SyncMutex<wg6::SubnetIpv6Hosts>>,
        inner: InjectingHandler<OriginForwarder>,
    ) -> Self {
        Self {
            subnet,
            ipv6_hosts,
            inner,
        }
    }

    fn admits(&self, src: IpAddr) -> bool {
        match src {
            IpAddr::V4(v4) => self.subnet.contains(&v4),
            IpAddr::V6(v6) => self.ipv6_hosts.peek(|subnets| {
                subnets
                    .get(&self.subnet)
                    .is_some_and(|hosts| hosts.contains(&v6))
            }),
        }
    }
}

#[async_trait::async_trait]
impl RequestHandler for SubnetHandler {
    async fn handle_request<R: ResponseHandler, T: Time>(
        &self,
        request: &Request,
        response_handle: R,
    ) -> ResponseInfo {
        if self.admits(request.src().ip()) {
            self.inner
                .handle_request::<R, T>(request, response_handle)
                .await
        } else {
            refuse(request, response_handle).await
        }
    }
}

/// Bind UDP + TCP on `addr:53` (and `addr_v6:53` when the subnet carries a
/// prefix) and spawn a `ServerFuture` serving `handler`. Binds before spawning
/// so bind failures surface to the caller.
async fn bind_proxy(
    addr: Ipv4Addr,
    addr_v6: Option<Ipv6Addr>,
    handler: SubnetHandler,
) -> Result<ProxyHandle, Error> {
    let listen = SocketAddrV4::new(addr, DNS_PORT);
    let udp = UdpSocket::bind(listen)
        .await
        .with_kind(ErrorKind::Network)?;
    let tcp = TcpListener::bind(listen)
        .await
        .with_kind(ErrorKind::Network)?;

    let mut server = Server::new(handler);
    server.register_socket(udp);
    server.register_listener(tcp, FORWARD_TIMEOUT, DNS_RESPONSE_BUFFER_SIZE);

    if let Some(v6) = addr_v6 {
        let listen_v6 = SocketAddrV6::new(v6, DNS_PORT, 0, 0);
        match UdpSocket::bind(listen_v6).await {
            Ok(udp_v6) => match TcpListener::bind(listen_v6).await {
                Ok(tcp_v6) => {
                    server.register_socket(udp_v6);
                    server.register_listener(tcp_v6, FORWARD_TIMEOUT, DNS_RESPONSE_BUFFER_SIZE);
                }
                Err(e) => {
                    tracing::warn!("DNS proxy v6 TCP bind on {listen_v6} failed (v4-only): {e}")
                }
            },
            Err(e) => tracing::warn!("DNS proxy v6 UDP bind on {listen_v6} failed (v4-only): {e}"),
        }
    }

    let shutdown = server.shutdown_token().clone();
    let task = tokio::spawn(async move {
        server
            .block_until_done()
            .await
            .map_err(|e| Error::new(eyre!("{e}"), ErrorKind::Network))
            .log_err();
    })
    .into();
    Ok(ProxyHandle { shutdown, task })
}

#[cfg(test)]
mod tests {
    use hickory_server::net::NetError;
    use hickory_server::net::runtime::TokioTime;
    use hickory_server::proto::op::Query;
    use hickory_server::proto::op::update_message::{append, delete_all, delete_rrset};
    use hickory_server::proto::rr::rdata::A;
    use hickory_server::proto::rr::{Name, RData, RecordSet};
    use hickory_server::zone_handler::MessageResponse;
    use imbl_value::InternedString;

    use super::*;
    use crate::tunnel::wg::{WgClientKind, WgConfig, WgSubnetConfig};

    const SUBNET_A: &str = "10.59.0.1/24";
    const SUBNET_B: &str = "10.59.1.1/24";
    const PREFIX_A: &str = "2001:db8::/64";

    fn net(s: &str) -> Ipv4Net {
        s.parse().unwrap()
    }

    fn v4(s: &str) -> IpAddr {
        IpAddr::V4(s.parse().unwrap())
    }

    fn fqdn(s: &str) -> Name {
        let mut n = Name::from_utf8(s).unwrap();
        n.set_fqdn(true);
        n
    }

    /// Subnet A (with an IPv6 prefix) holds servers .2 and .3; subnet B holds
    /// server .2. Every device may inject.
    fn server() -> WgServer {
        let mut server = WgServer::default();
        for (subnet, ipv6, devices) in [
            (SUBNET_A, Some(PREFIX_A), &["10.59.0.2", "10.59.0.3"][..]),
            (SUBNET_B, None, &["10.59.1.2"][..]),
        ] {
            let mut config = WgSubnetConfig::new(InternedString::intern(subnet));
            config.ipv6 = ipv6.map(|p| p.parse().unwrap());
            for ip in devices {
                config.clients.0.insert(
                    ip.parse().unwrap(),
                    WgConfig::generate(InternedString::intern(*ip), WgClientKind::Server),
                );
            }
            server.subnets.0.insert(net(subnet), config);
        }
        server
    }

    fn device<'a>(server: &'a WgServer, subnet: &str, ip: &str) -> &'a WgConfig {
        &server.subnets.0[&net(subnet)].clients.0[&ip.parse().unwrap()]
    }

    fn device_v6(ip: &str) -> IpAddr {
        IpAddr::V6(crate::tunnel::wg6::host_v6(
            PREFIX_A.parse().unwrap(),
            ip.parse().unwrap(),
        ))
    }

    fn sign(mut msg: Message, psk: &[u8; 32]) -> Vec<u8> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        msg.finalize(
            &crate::net::dns_update::tsig_signer(derive_tsig_key(psk)),
            now,
        )
        .unwrap();
        msg.to_vec().unwrap()
    }

    fn add(name: &str, addr: [u8; 4]) -> Message {
        let mut rrset = RecordSet::new(fqdn(name), RecordType::A, 0);
        rrset.insert(
            Record::from_rdata(fqdn(name), 300, RData::A(A::from(Ipv4Addr::from(addr)))),
            0,
        );
        append(rrset, fqdn(name).base_name(), false, false)
    }

    fn delete_type(name: &str) -> Message {
        delete_rrset(
            Record::from_rdata(fqdn(name), 0, RData::A(A::from(Ipv4Addr::UNSPECIFIED))),
            fqdn(name).base_name(),
            false,
        )
    }

    fn delete_name(name: &str) -> Message {
        delete_all(fqdn(name), fqdn(name).base_name(), DNSClass::IN, false)
    }

    async fn update(
        dns: &DnsProxyController,
        subnet: &str,
        src: IpAddr,
        msg: Message,
        psk: &[u8; 32],
    ) -> ResponseCode {
        let reply = dns
            .catalog(net(subnet))
            .unwrap()
            .answer_update(src, &sign(msg, psk), false)
            .await
            .unwrap();
        Message::from_vec(&reply).unwrap().metadata.response_code
    }

    async fn controller(server: &WgServer) -> (tempfile::TempDir, DnsProxyController) {
        let (dir, ctx) = crate::tunnel::context::TunnelContext::for_test(Default::default()).await;
        let dns = DnsProxyController::new(ctx.db.clone());
        set_server(&dns, server).await;
        (dir, dns)
    }

    async fn set_server(dns: &DnsProxyController, server: &WgServer) {
        dns.db
            .mutate(|db| db.as_wg_mut().ser(server))
            .await
            .result
            .unwrap();
        dns.sync_injection().await.unwrap();
    }

    fn names(dns: &DnsProxyController, subnet: &str) -> Vec<String> {
        dns.catalog(net(subnet))
            .unwrap()
            .list()
            .iter()
            .map(|r| r.to_parts().0)
            .collect()
    }

    #[tokio::test]
    async fn records_stay_in_their_subnets_catalog() {
        let server = server();
        let (_dir, dns) = controller(&server).await;
        let psk_a = device(&server, SUBNET_A, "10.59.0.2").psk.0;
        let psk_b = device(&server, SUBNET_B, "10.59.1.2").psk.0;

        assert_eq!(
            update(
                &dns,
                SUBNET_A,
                v4("10.59.0.2"),
                add("svc.example.com", [10, 59, 0, 2]),
                &psk_a
            )
            .await,
            ResponseCode::NoError
        );
        assert_eq!(names(&dns, SUBNET_A), ["svc.example.com"]);
        assert!(names(&dns, SUBNET_B).is_empty(), "other subnet unaffected");

        assert_eq!(
            update(
                &dns,
                SUBNET_A,
                v4("10.59.1.2"),
                add("bank.example.com", [10, 59, 1, 2]),
                &psk_b
            )
            .await,
            ResponseCode::Refused,
            "a device cannot update another subnet's catalog"
        );
        assert_eq!(names(&dns, SUBNET_A), ["svc.example.com"]);
    }

    #[tokio::test]
    async fn devices_cannot_touch_records_they_do_not_own() {
        let server = server();
        let (_dir, dns) = controller(&server).await;
        let owner = device(&server, SUBNET_A, "10.59.0.2").psk.0;
        let other = device(&server, SUBNET_A, "10.59.0.3").psk.0;
        let catalog = dns.catalog(net(SUBNET_A)).unwrap();
        catalog.upsert(
            InjectedRecord::from_parts("git.lan", "A", "10.59.0.9", 300, v4("0.0.0.0")).unwrap(),
        );
        assert_eq!(
            update(
                &dns,
                SUBNET_A,
                v4("10.59.0.2"),
                add("svc.example.com", [10, 59, 0, 2]),
                &owner
            )
            .await,
            ResponseCode::NoError
        );

        for msg in [
            add("svc.example.com", [10, 59, 0, 3]),
            delete_type("svc.example.com"),
            delete_name("svc.example.com"),
            add("git.lan", [10, 59, 0, 3]),
            delete_name("git.lan"),
        ] {
            assert_eq!(
                update(&dns, SUBNET_A, v4("10.59.0.3"), msg, &other).await,
                ResponseCode::Refused
            );
        }
        assert_eq!(
            update(
                &dns,
                SUBNET_A,
                v4("10.59.0.2"),
                delete_name("git.lan"),
                &owner
            )
            .await,
            ResponseCode::Refused,
            "manual records are the admin's"
        );
        assert_eq!(catalog.list().len(), 2, "nothing changed");

        assert_eq!(
            update(
                &dns,
                SUBNET_A,
                device_v6("10.59.0.2"),
                delete_type("svc.example.com"),
                &owner
            )
            .await,
            ResponseCode::NoError,
            "the owner's IPv6 address is the same device"
        );
        assert_eq!(names(&dns, SUBNET_A), ["git.lan"]);
    }

    #[tokio::test]
    async fn revoking_injection_closes_both_addresses_and_purges_records() {
        let mut server = server();
        let (_dir, dns) = controller(&server).await;
        let psk = device(&server, SUBNET_A, "10.59.0.2").psk.0;
        dns.catalog(net(SUBNET_A)).unwrap().upsert(
            InjectedRecord::from_parts("git.lan", "A", "10.59.0.9", 300, v4("0.0.0.0")).unwrap(),
        );
        assert_eq!(
            update(
                &dns,
                SUBNET_A,
                v4("10.59.0.2"),
                add("v4.example.com", [10, 59, 0, 2]),
                &psk
            )
            .await,
            ResponseCode::NoError
        );
        assert_eq!(
            update(
                &dns,
                SUBNET_A,
                device_v6("10.59.0.2"),
                add("v6.example.com", [10, 59, 0, 2]),
                &psk
            )
            .await,
            ResponseCode::NoError
        );

        server
            .subnets
            .0
            .get_mut(&net(SUBNET_A))
            .unwrap()
            .clients
            .0
            .get_mut(&"10.59.0.2".parse().unwrap())
            .unwrap()
            .allow_dns_injection = false;
        set_server(&dns, &server).await;
        assert_eq!(
            names(&dns, SUBNET_A),
            ["git.lan"],
            "injected records purged"
        );
        for src in [v4("10.59.0.2"), device_v6("10.59.0.2")] {
            assert_eq!(
                update(
                    &dns,
                    SUBNET_A,
                    src,
                    add("back.example.com", [10, 59, 0, 2]),
                    &psk
                )
                .await,
                ResponseCode::Refused
            );
        }
    }

    #[tokio::test]
    async fn a_queued_reconcile_reads_permissions_after_the_previous_one() {
        let mut server = server();
        let (_dir, dns) = controller(&server).await;
        let psk = device(&server, SUBNET_A, "10.59.0.2").psk.0;
        let guard = dns.injection_sync.lock().await;
        let pending = dns.sync_injection();
        tokio::pin!(pending);
        assert!(futures::poll!(pending.as_mut()).is_pending());

        server
            .subnets
            .0
            .get_mut(&net(SUBNET_A))
            .unwrap()
            .clients
            .0
            .get_mut(&"10.59.0.2".parse().unwrap())
            .unwrap()
            .allow_dns_injection = false;
        dns.db
            .mutate(|db| db.as_wg_mut().ser(&server))
            .await
            .result
            .unwrap();
        drop(guard);
        pending.await.unwrap();

        for src in [v4("10.59.0.2"), device_v6("10.59.0.2")] {
            assert_eq!(
                update(
                    &dns,
                    SUBNET_A,
                    src,
                    add("back.example.com", [10, 59, 0, 2]),
                    &psk
                )
                .await,
                ResponseCode::Refused
            );
        }
    }

    #[tokio::test]
    async fn removing_a_subnet_drops_its_catalog() {
        let mut server = server();
        let (_dir, dns) = controller(&server).await;
        server.subnets.0.remove(&net(SUBNET_B));
        set_server(&dns, &server).await;
        assert!(dns.catalog(net(SUBNET_B)).is_err());
        assert!(dns.catalog(net(SUBNET_A)).is_ok());
    }

    #[test]
    fn a_devices_ipv6_address_is_the_same_injector() {
        let server = server();
        let all = injectors(&server, &wg6::exclusive_subnet_hosts(&server.subnets));
        assert_eq!(all[&v4("10.59.0.2")], all[&device_v6("10.59.0.2")]);
        assert_eq!(all.len(), 5, "two addresses per device on A, one on B");
    }

    fn subnet_handler(dns: &DnsProxyController, subnet: Ipv4Net) -> SubnetHandler {
        SubnetHandler::new(
            subnet,
            dns.ipv6_hosts.clone(),
            InjectingHandler::new(
                dns.catalog(subnet).unwrap(),
                OriginForwarder {
                    subnet,
                    devices: Vec::new(),
                    fallback: forwarding_catalog(Vec::new(), FORWARD_TIMEOUT).unwrap(),
                },
            ),
        )
    }

    #[tokio::test]
    async fn proxy_admits_only_its_subnet_even_with_a_shared_ipv6_prefix() {
        let mut server = server();
        server.subnets.0.get_mut(&net(SUBNET_B)).unwrap().ipv6 = Some(PREFIX_A.parse().unwrap());
        let (_dir, dns) = controller(&server).await;
        let handler = subnet_handler(&dns, net(SUBNET_A));
        assert!(handler.admits(v4("10.59.0.7")));
        assert!(handler.admits(device_v6("10.59.0.2")));
        assert!(!handler.admits(v4("10.59.1.2")));
        assert!(!handler.admits(device_v6("10.59.1.2")));
        assert!(!handler.admits("2001:db8:1::2".parse().unwrap()));
    }

    #[tokio::test]
    async fn ambiguous_ipv6_assignments_grant_no_dns_access() {
        let mut server = server();
        let a = server.subnets.0.get_mut(&net(SUBNET_A)).unwrap();
        a.ipv6 = Some("2001:db8::/120".parse().unwrap());
        a.clients.0.remove(&"10.59.0.3".parse().unwrap());
        let psk = device(&server, SUBNET_A, "10.59.0.2").psk.0;
        let shared: IpAddr = "2001:db8::2".parse().unwrap();
        let (_dir, dns) = controller(&server).await;
        let handler_a = subnet_handler(&dns, net(SUBNET_A));
        assert!(handler_a.admits(shared));

        let b = server.subnets.0.get_mut(&net(SUBNET_B)).unwrap();
        b.ipv6 = Some("2001:db8::2/127".parse().unwrap());
        b.clients
            .0
            .get_mut(&"10.59.1.2".parse().unwrap())
            .unwrap()
            .allow_dns_injection = false;
        set_server(&dns, &server).await;
        let handler_b = subnet_handler(&dns, net(SUBNET_B));

        assert!(!handler_a.admits(shared));
        assert!(!handler_b.admits(shared));
        assert!(handler_a.admits("2001:db8::1".parse().unwrap()));
        assert!(handler_b.admits("2001:db8::3".parse().unwrap()));
        assert!(handler_a.admits(v4("10.59.0.2")));
        assert!(handler_b.admits(v4("10.59.1.2")));
        assert_eq!(
            update(
                &dns,
                SUBNET_A,
                shared,
                add("ambiguous.example.com", [10, 59, 0, 2]),
                &psk
            )
            .await,
            ResponseCode::Refused
        );

        server.subnets.0.get_mut(&net(SUBNET_B)).unwrap().ipv6 = None;
        set_server(&dns, &server).await;
        assert!(handler_a.admits(shared));
        assert_eq!(
            update(
                &dns,
                SUBNET_A,
                shared,
                add("unique.example.com", [10, 59, 0, 2]),
                &psk
            )
            .await,
            ResponseCode::NoError
        );
    }

    fn subnet() -> Ipv4Net {
        "10.59.0.1/24".parse().unwrap()
    }

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    #[test]
    fn origin_devices_requires_every_upstream_on_the_subnet() {
        let device = addr("10.59.0.13:5300");
        assert_eq!(
            origin_devices(subnet(), &[device]),
            vec!["10.59.0.13:5300".parse::<SocketAddrV4>().unwrap()]
        );
        for upstreams in [
            vec![device, addr("1.1.1.1:53")],
            vec![addr("10.59.0.1:53")],
            vec![addr("10.59.1.13:53")],
            vec![addr("[fd00::13]:53")],
            vec![],
        ] {
            assert!(
                origin_devices(subnet(), &upstreams).is_empty(),
                "{upstreams:?}"
            );
        }
    }

    #[test]
    fn relays_peer_queries_to_other_devices() {
        let first = "10.59.0.13:5300".parse::<SocketAddrV4>().unwrap();
        let second = "10.59.0.14:53".parse::<SocketAddrV4>().unwrap();
        let forwarder = OriginForwarder {
            subnet: subnet(),
            devices: vec![first, second],
            fallback: Catalog::new(),
        };
        let targets = |src: &str| forwarder.relay_targets(addr(src)).collect::<Vec<_>>();
        let peer = Ipv4Addr::new(10, 59, 0, 3);
        assert_eq!(
            targets("10.59.0.3:4000"),
            vec![(peer, first), (peer, second)]
        );
        assert_eq!(targets("10.59.0.13:4000"), vec![(*first.ip(), second)]);
        for src in ["10.59.0.1:4000", "10.59.1.3:4000", "[fd00::3]:4000"] {
            assert!(targets(src).is_empty(), "{src}");
        }
    }

    #[derive(Clone)]
    struct HeaderOnly;

    #[async_trait::async_trait]
    impl ResponseHandler for HeaderOnly {
        async fn send_response<'a>(
            &mut self,
            response: MessageResponse<
                '_,
                'a,
                impl Iterator<Item = &'a Record> + Send + 'a,
                impl Iterator<Item = &'a Record> + Send + 'a,
                impl Iterator<Item = &'a Record> + Send + 'a,
                impl Iterator<Item = &'a Record> + Send + 'a,
            >,
        ) -> Result<ResponseInfo, NetError> {
            Ok(fallback_info(*response.metadata()))
        }
    }

    #[tokio::test]
    async fn failed_relays_do_not_fall_back_to_the_proxy_source() {
        let forwarder = OriginForwarder {
            subnet: "127.0.0.1/8".parse().unwrap(),
            devices: vec!["127.0.0.13:9".parse().unwrap()],
            fallback: Catalog::new(),
        };
        let mut query = Message::query();
        query.add_query(Query::query(
            Name::from_ascii("example.test.").unwrap(),
            RecordType::A,
        ));
        let query = query.to_vec().unwrap();
        for (src, code) in [
            ("127.0.0.3:4000", ResponseCode::ServFail),
            ("127.0.0.1:4000", ResponseCode::Refused),
        ] {
            let request = Request::from_bytes(query.clone(), addr(src), Protocol::Udp).unwrap();
            let info = forwarder
                .handle_request::<_, TokioTime>(&request, HeaderOnly)
                .await;
            assert_eq!(info.response_code, code, "{src}");
        }
    }

    #[cfg(target_os = "linux")]
    mod relay {
        use hickory_server::proto::op::OpCode;

        use super::*;

        const TEST: &str = "tunnel::dns::tests::relay::relays_queries_from_the_sender_address";
        const ROLE: &str = "STARTTUNNEL_DNS_RELAY_ROLE";

        /// Forwards from the proxy's address by default. With `dns_preserve_source`,
        /// relays a peer's query from the peer's address over UDP and TCP, and
        /// forwards a device's own query from the proxy's address.
        #[test]
        fn relays_queries_from_the_sender_address() {
            use std::process::Command;

            let Ok(role) = std::env::var(ROLE) else {
                let probe = "command -v ip && command -v nft \
                    && mount --make-rprivate / && mount -t tmpfs tmpfs /run && ip netns add probe \
                    && nft add table ip probe \
                    && nft add chain ip probe c '{ type filter hook prerouting priority mangle; }' \
                    && nft add rule ip probe c meta l4proto '{ tcp, udp }' socket transparent 1 accept";
                if !Command::new("unshare")
                    .args(["-rnm", "bash", "-c", probe])
                    .output()
                    .is_ok_and(|o| o.status.success())
                {
                    eprintln!(
                        "skipped: the DNS relay test needs user/network/mount namespaces, iproute2, and nftables socket matching"
                    );
                    return;
                }
                let output = Command::new("unshare")
                    .args([
                        "-rnm",
                        "bash",
                        "-c",
                        include_str!("dns_relay_test.sh"),
                        "dns-relay",
                    ])
                    .arg(std::env::current_exe().unwrap())
                    .arg(TEST)
                    .env("ROLE_VAR", ROLE)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                return;
            };
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                match role.as_str() {
                    "device" => serve_whoami(addr("10.59.0.13:5300")).await,
                    "proxy" => run_proxy(false).await,
                    "proxy-preserve" => run_proxy(true).await,
                    "client" => assert_eq!(whoami(false).await, subnet().addr()),
                    "client-preserve" => {
                        for tcp in [false, true] {
                            assert_eq!(
                                whoami(tcp).await,
                                Ipv4Addr::new(10, 59, 0, 3),
                                "tcp: {tcp}"
                            );
                        }
                    }
                    "device-self" => assert_eq!(whoami(false).await, subnet().addr()),
                    role => panic!("unknown role {role}"),
                }
            });
        }

        async fn run_proxy(preserve_source: bool) {
            crate::net::forward::nft_ensure_base().await.unwrap();
            let mut server = WgServer::default();
            server.subnets.0.insert(
                subnet(),
                WgSubnetConfig {
                    name: "net".into(),
                    dns: DnsConfig::Custom {
                        servers: vec![addr("10.59.0.13:5300")],
                    },
                    dns_preserve_source: preserve_source,
                    ..Default::default()
                },
            );
            let (_dir, proxy) = controller(&server).await;
            proxy.sync(&server).await.unwrap();
            std::future::pending::<()>().await;
        }

        /// Answers every query with an A record holding the asker's address.
        async fn serve_whoami(addr: SocketAddr) {
            let udp = UdpSocket::bind(addr).await.unwrap();
            let tcp = TcpListener::bind(addr).await.unwrap();
            let udp_loop = async {
                let mut buf = vec![0; 512];
                while let Ok((len, peer)) = udp.recv_from(&mut buf).await {
                    udp.send_to(&whoami_reply(&buf[..len], peer.ip()), peer)
                        .await
                        .unwrap();
                }
            };
            let tcp_loop = async {
                while let Ok((mut stream, peer)) = tcp.accept().await {
                    let mut query = vec![0; usize::from(stream.read_u16().await.unwrap())];
                    stream.read_exact(&mut query).await.unwrap();
                    let reply = whoami_reply(&query, peer.ip());
                    let len = u16::try_from(reply.len()).unwrap().to_be_bytes();
                    stream
                        .write_all(&[&len[..], &reply].concat())
                        .await
                        .unwrap();
                }
            };
            tokio::join!(udp_loop, tcp_loop);
        }

        fn whoami_reply(query: &[u8], peer: IpAddr) -> Vec<u8> {
            let IpAddr::V4(peer) = peer else {
                panic!("IPv6 asker {peer}");
            };
            let query = Message::from_vec(query).unwrap();
            let mut reply = Message::response(query.metadata.id, OpCode::Query);
            reply.metadata.recursion_desired = query.metadata.recursion_desired;
            reply.metadata.recursion_available = true;
            for q in &query.queries {
                reply.add_answer(Record::from_rdata(q.name().clone(), 60, RData::A(A(peer))));
            }
            reply.queries = query.queries;
            reply.edns = query.edns;
            reply.to_vec().unwrap()
        }

        /// Asks the proxy for an A record until it answers, and returns the address.
        async fn whoami(tcp: bool) -> Ipv4Addr {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            loop {
                match tokio::time::timeout(Duration::from_secs(2), ask_whoami(tcp)).await {
                    Ok(Ok(ip)) => return ip,
                    result if tokio::time::Instant::now() > deadline => {
                        panic!("no whoami answer (tcp: {tcp}): {result:?}")
                    }
                    _ => tokio::time::sleep(Duration::from_millis(200)).await,
                }
            }
        }

        async fn ask_whoami(tcp: bool) -> io::Result<Ipv4Addr> {
            let proxy = SocketAddr::from((subnet().addr(), DNS_PORT));
            let mut query = Message::query();
            query.metadata.recursion_desired = true;
            query.add_query(Query::query(
                Name::from_ascii("whoami.test.").unwrap(),
                RecordType::A,
            ));
            let query = query.to_vec().map_err(io::Error::other)?;
            let reply = if tcp {
                let mut stream = tokio::net::TcpStream::connect(proxy).await?;
                let len = u16::try_from(query.len()).unwrap().to_be_bytes();
                stream.write_all(&[&len[..], &query].concat()).await?;
                let mut buf = vec![0; usize::from(stream.read_u16().await?)];
                stream.read_exact(&mut buf).await?;
                buf
            } else {
                let socket = UdpSocket::bind("0.0.0.0:0").await?;
                socket.connect(proxy).await?;
                socket.send(&query).await?;
                let mut buf = vec![0; 4096];
                let len = socket.recv(&mut buf).await?;
                buf.truncate(len);
                buf
            };
            let reply = Message::from_vec(&reply).map_err(io::Error::other)?;
            match reply.answers.first().map(|answer| &answer.data) {
                Some(RData::A(A(ip))) => Ok(*ip),
                other => Err(io::Error::other(format!("unexpected answer {other:?}"))),
            }
        }
    }
}
