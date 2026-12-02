use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::Arc;
use std::time::Duration;

use hickory_server::net::runtime::Time;
use hickory_server::proto::op::ResponseCode;
use hickory_server::proto::rr::{DNSClass, LowerName, Record, RecordType};
use hickory_server::resolver as hickory_resolver;
use hickory_server::resolver::config::ResolverConfig;
use hickory_server::server::{Request, RequestHandler, ResponseHandler, ResponseInfo, Server};
use ipnet::Ipv4Net;
use patch_db::TypedPatchDb;
use tokio::net::{TcpListener, UdpSocket};
use tokio_util::sync::CancellationToken;

use crate::net::dns::{DNS_RESPONSE_BUFFER_SIZE, name_server_socket_addr, parse_resolv_conf};
use crate::net::dns_update::rfc2136::{
    DnsInjector, InjectedRecord, InjectingHandler, RecordStore, UpdateAuth, refuse,
};
use crate::net::dns_update::{derive_tsig_key, forwarding_catalog};
use crate::prelude::*;
use crate::tunnel::db::{DnsRecordEntry, DnsRecords, TunnelDatabase};
use crate::tunnel::wg::{DnsConfig, WgServer};
use crate::tunnel::wg6;
use crate::util::future::NonDetachingJoinHandle;
use crate::util::io::read_file_to_string;
use crate::util::sync::SyncMutex;

const DNS_PORT: u16 = 53;
const FORWARD_TIMEOUT: Duration = Duration::from_secs(30);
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
            let forwarder = match forwarding_catalog(upstreams, FORWARD_TIMEOUT) {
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
                InjectingHandler::new(self.catalog(*subnet)?, forwarder),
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
    inner: InjectingHandler,
}

impl SubnetHandler {
    fn new(
        subnet: Ipv4Net,
        ipv6_hosts: Arc<SyncMutex<wg6::SubnetIpv6Hosts>>,
        inner: InjectingHandler,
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
    use hickory_server::proto::op::Message;
    use hickory_server::proto::op::update_message::{append, delete_all, delete_rrset};
    use hickory_server::proto::rr::rdata::A;
    use hickory_server::proto::rr::{Name, RData, RecordSet};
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
                forwarding_catalog(Vec::new(), FORWARD_TIMEOUT).unwrap(),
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
}
