use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4};
use std::ops::Deref;
use std::panic::UnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use clap::Parser;
use http::HeaderMap;
use http::header::AUTHORIZATION;
use imbl::OrdMap;
use imbl_value::InternedString;
use include_dir::Dir;
use ipnet::{IpNet, Ipv4Net, Ipv6Net};
use patch_db::PatchDb;
use patch_db::json_ptr::ROOT;
use rpc_toolkit::yajrc::RpcError;
use rpc_toolkit::{CallRemote, Context, Empty, ParentHandler};
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::sync::broadcast::Sender;
use tracing::instrument;

use crate::GatewayId;
use crate::context::CliContext;
use crate::context::config::ContextConfig;
use crate::db::model::public::{NetworkInterfaceInfo, NetworkInterfaceType};
use crate::middleware::auth::Auth;
use crate::middleware::auth::local::{LocalAuthContext, dial_addr, local_auth_header};
use crate::middleware::auth::signature::{NonceCache, url_host_str};
use crate::middleware::db::SyncDb;
use crate::net::dns_update::rfc2136::{DnsInjector, InjectedRecord, UpdateAuth};
use crate::net::forward::{PortForwardController, nft_comments_with_prefix, nft_rule, nft_rule_v6};
use crate::net::static_server::{EMPTY_DIR, UiContext};
use crate::prelude::*;
use crate::rpc_continuations::{OpenAuthedContinuations, RpcContinuations};
use crate::tunnel::TUNNEL_DEFAULT_LISTEN;

/// Legacy HTTP RPC version a tunnel serves.
const TUNNEL_HTTP_RPC_VERSION: u8 = 0;
use crate::tunnel::api::tunnel_api;
use crate::tunnel::db::{DnsRecordEntry, DnsRecords, PortForward, PortForwards, TunnelDatabase};
use crate::tunnel::dns::DnsProxyController;
use crate::tunnel::forward::address::ForwardAddress;
use crate::tunnel::migrations::run_migrations;
use crate::tunnel::wg::{WIREGUARD_INTERFACE_NAME, WgServer, WgSubnetMap, current_ifindex};
use crate::util::Invoke;
use crate::util::collections::OrdMapIterMut;
use crate::util::sync::{SyncMutex, Watch};

#[derive(Debug, Clone, Default, Deserialize, Serialize, Parser)]
#[group(skip)]
#[serde(rename_all = "kebab-case")]
#[command(rename_all = "kebab-case")]
pub struct TunnelConfig {
    #[arg(short = 'c', long = "config", help = "help.arg.config-file-path")]
    pub config: Option<PathBuf>,
    #[arg(short = 'l', long = "listen", help = "help.arg.tunnel-listen-address")]
    pub tunnel_listen: Option<SocketAddr>,
    #[arg(short = 'd', long = "datadir", help = "help.arg.data-directory")]
    pub datadir: Option<PathBuf>,
}
impl ContextConfig for TunnelConfig {
    fn next(&mut self) -> Option<PathBuf> {
        self.config.take()
    }
    fn merge_with(&mut self, other: Self) {
        self.tunnel_listen = self.tunnel_listen.take().or(other.tunnel_listen);
        self.datadir = self.datadir.take().or(other.datadir);
    }
}

impl TunnelConfig {
    pub fn load(mut self) -> Result<Self, Error> {
        let path = self.next();
        self.load_path_rec(path)?;
        self.load_path_rec(Some("/etc/start-tunneld"))?;
        Ok(self)
    }
}

/// IPv4 and IPv6 addresses of authorized injectors share each peer's TSIG key.
fn injector_keys(server: &WgServer) -> BTreeMap<IpAddr, [u8; 32]> {
    let mut out = BTreeMap::new();
    for (_, subnet) in &server.subnets.0 {
        for (ip, client) in &subnet.clients.0 {
            if client.allow_dns_injection {
                let key = crate::net::dns_update::derive_tsig_key(&client.psk.0);
                out.insert(IpAddr::V4(*ip), key);
                if let Some(prefix) = subnet.ipv6 {
                    out.insert(IpAddr::V6(crate::tunnel::wg6::host_v6(prefix, *ip)), key);
                }
            }
        }
    }
    out
}

/// Seed the injector from persisted records, dropping any that no longer parse.
fn seed_records(records: &DnsRecords) -> Vec<InjectedRecord> {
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

fn dns_entry(r: &InjectedRecord) -> DnsRecordEntry {
    let (name, rtype, value, ttl, source) = r.to_parts();
    DnsRecordEntry {
        name,
        rtype,
        value,
        ttl,
        source: source.map(|s| s.to_string()),
    }
}

/// Install a client's /128 host route over the wg interface. Best-effort like
/// [`neigh_proxy`]. `replace`-ing every client is a full reconcile — the
/// `wg-quick` bounce preceding every resync cleared the interface's routes.
async fn client_route(addr: Ipv6Addr) {
    Command::new("ip")
        .arg("-6")
        .arg("route")
        .arg("replace")
        .arg(format!("{addr}/128"))
        .arg("dev")
        .arg(WIREGUARD_INTERFACE_NAME)
        .invoke(ErrorKind::Network)
        .await
        .log_err();
}

/// Add or remove a proxy-NDP entry so the tunnel host answers Neighbor
/// Discovery for a client's on-link IPv6 on the WAN interface. Best-effort:
/// failures are logged, not fatal (reconciled on the next resync).
async fn neigh_proxy(add: bool, addr: Ipv6Addr, iface: &str) {
    Command::new("ip")
        .arg("-6")
        .arg("neigh")
        .arg(if add { "replace" } else { "del" })
        .arg("proxy")
        .arg(addr.to_string())
        .arg("dev")
        .arg(iface)
        .invoke(ErrorKind::Network)
        .await
        .log_err();
}

pub struct TunnelContextSeed {
    pub listen: SocketAddr,
    pub db: TypedPatchDb<TunnelDatabase>,
    pub datadir: PathBuf,
    pub rpc_continuations: RpcContinuations,
    pub open_authed_continuations: OpenAuthedContinuations<Option<InternedString>>,
    pub auth_sig_nonce_cache: SyncMutex<NonceCache>,
    pub server_identity: crate::sign::Signer,
    pub net_iface: Watch<OrdMap<GatewayId, NetworkInterfaceInfo>>,
    pub forward: PortForwardController,
    dns_proxy: DnsProxyController,
    pub sni: Arc<crate::tunnel::forward::sni::SniDemux>,
    pub dns_injector: Arc<DnsInjector>,
    dns_keys: Arc<SyncMutex<BTreeMap<IpAddr, [u8; 32]>>>,
    /// WireGuard and DNS edits serialize persistence and live application.
    wireguard_write_lock: Arc<tokio::sync::Mutex<()>>,
    pub active_forwards: SyncMutex<BTreeMap<ForwardAddress, Arc<()>>>,
    /// Label edits must serialize with staged-forward rollback.
    pub forward_write_lock: tokio::sync::Mutex<()>,
    /// In-memory leases for auto (PCP-created) forwards/pinholes/SNI routes,
    /// reaped by [`crate::tunnel::forward::lease`] when a client stops renewing.
    pub leases: SyncMutex<crate::tunnel::forward::lease::Leases>,
    /// Wakes the lease reaper when a stamp may have moved the soonest expiry
    /// earlier, so it can pull its next wake-up forward.
    pub lease_wake: tokio::sync::Notify,
    /// Current WireGuard ifindex; listeners rebind after interface recreation.
    pub forward_ifindex: tokio::sync::watch::Sender<u32>,
    /// Serializes read/install/prune reconciliations against stale-snapshot rule deletion.
    pub egress_lock: tokio::sync::Mutex<()>,
    /// Proxy-NDP entries we've installed (client GUA -> WAN interface), so a
    /// resync can withdraw the ones that no longer apply. Only populated when a
    /// client's /128 sits inside an on-link /64 (the shared-prefix case).
    pub v6_proxy: SyncMutex<BTreeMap<Ipv6Addr, GatewayId>>,
    /// Serializes `resync_v6` — same non-atomic read → diff → apply → overwrite
    /// pattern as `egress_lock` guards for `resync_egress`, so two concurrent
    /// config changes can't leave the tracked proxy map out of sync with the
    /// kernel's neighbor table.
    pub v6_lock: tokio::sync::Mutex<()>,
    pub shutdown: Sender<Option<bool>>,
}

const INTRA_SUBNET_TAG: &str = "tunnel-intra-";

fn intra_subnet_v6_hosts(subnets: &WgSubnetMap) -> BTreeMap<Ipv4Net, BTreeSet<Ipv6Addr>> {
    let mut hosts = BTreeMap::new();
    let mut owners = BTreeMap::<Ipv6Addr, usize>::new();
    for (subnet, cfg) in &subnets.0 {
        let Some(prefix) = cfg.ipv6 else {
            continue;
        };
        let addresses: BTreeSet<_> = std::iter::once(subnet.addr())
            .chain(cfg.clients.0.keys().copied())
            .map(|ip| crate::tunnel::wg6::host_v6(prefix, ip))
            .collect();
        for addr in &addresses {
            *owners.entry(*addr).or_default() += 1;
        }
        hosts.insert(*subnet, addresses);
    }
    for addresses in hosts.values_mut() {
        addresses.retain(|addr| owners[addr] == 1);
    }
    hosts
}

/// Overlapping IPv6 prefixes must not grant private cross-subnet access.
fn intra_subnet_rules(
    subnets: &WgSubnetMap,
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let wg =
        format!("iifname \"{WIREGUARD_INTERFACE_NAME}\" oifname \"{WIREGUARD_INTERFACE_NAME}\"");
    let mut v4 = BTreeMap::new();
    let mut v6 = BTreeMap::new();
    let v6_hosts = intra_subnet_v6_hosts(subnets);
    for subnet in subnets.0.keys() {
        let net = subnet.trunc();
        let comment = format!("{INTRA_SUBNET_TAG}{net}");
        if let Some(addresses) = v6_hosts.get(subnet).filter(|a| !a.is_empty()) {
            let addresses: Vec<_> = addresses.iter().map(ToString::to_string).collect();
            let hosts = if addresses.len() == 1 {
                addresses[0].clone()
            } else {
                format!("{{ {} }}", addresses.join(", "))
            };
            v6.insert(
                comment.clone(),
                format!("{wg} ip6 saddr {hosts} ip6 daddr {hosts} ct state new accept"),
            );
        }
        v4.insert(
            comment,
            format!("{wg} ip saddr {net} ip daddr {net} ct state new accept"),
        );
    }
    (v4, v6)
}

/// Also tightens the files an earlier release left world-readable.
async fn restrict_datadir(datadir: &Path) -> Result<(), Error> {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;

    tokio::fs::create_dir_all(datadir).await?;
    tokio::fs::set_permissions(datadir, Permissions::from_mode(0o700)).await?;
    for name in ["tunnel.db", "tunnel.bak", "tunnel.bak.tmp", "tunnel.failed"] {
        match tokio::fs::set_permissions(datadir.join(name), Permissions::from_mode(0o600)).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => (),
        }
    }
    Ok(())
}

#[derive(Clone)]
pub struct TunnelContext(
    Arc<TunnelContextSeed>,
    Option<Arc<crate::middleware::auth::session::SecureSession>>,
);

impl SessionContext for TunnelContext {
    fn secure_session(&self) -> Option<&crate::middleware::auth::session::SecureSession> {
        self.1.as_deref()
    }
}
impl TunnelContext {
    pub(crate) fn replay_check(&self) -> crate::middleware::auth::signature::RequestReplayCheck {
        crate::middleware::auth::signature::RequestReplayCheck::new(&self.0, |seed| {
            Some(Self(seed, None))
        })
    }
    pub(crate) fn server_identity(&self) -> Result<crate::sign::Signer, Error> {
        Ok(self.server_identity.clone())
    }
    pub(crate) fn with_secure_session(
        mut self,
        session: crate::middleware::auth::session::SecureSession,
    ) -> Self {
        self.1 = Some(Arc::new(session));
        self
    }
    #[cfg(test)]
    pub(in crate::tunnel) async fn for_test(initial: TunnelDatabase) -> (tempfile::TempDir, Self) {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("tunnel.db");
        let db =
            TypedPatchDb::<TunnelDatabase>::load_unchecked(PatchDb::open(&db_path).await.unwrap());
        db.put(&ROOT, &initial).await.unwrap();
        let (shutdown, _) = tokio::sync::broadcast::channel(1);
        let ctx = Self(
            Arc::new(TunnelContextSeed {
                listen: SocketAddr::from(([127, 0, 0, 1], 0)),
                db,
                datadir: dir.path().to_path_buf(),
                rpc_continuations: RpcContinuations::new(),
                open_authed_continuations: OpenAuthedContinuations::new(),
                auth_sig_nonce_cache: SyncMutex::new(Default::default()),
                server_identity: crate::sign::AnySigningKey::generate().into(),
                net_iface: Watch::new(OrdMap::new()),
                forward: PortForwardController::failing_for_test(),
                dns_proxy: DnsProxyController::new(),
                sni: crate::tunnel::forward::sni::SniDemux::new(),
                dns_injector: DnsInjector::new(
                    Vec::new(),
                    |_| false,
                    |_| None,
                    |_| {},
                    |_, _, _| async { hickory_server::proto::op::ResponseCode::Refused },
                ),
                dns_keys: Arc::new(SyncMutex::new(injector_keys(&initial.wg))),
                wireguard_write_lock: Arc::default(),
                active_forwards: SyncMutex::new(BTreeMap::new()),
                forward_write_lock: tokio::sync::Mutex::new(()),
                leases: SyncMutex::new(BTreeMap::new()),
                lease_wake: tokio::sync::Notify::new(),
                forward_ifindex: tokio::sync::watch::channel(0).0,
                egress_lock: tokio::sync::Mutex::new(()),
                v6_proxy: SyncMutex::new(BTreeMap::new()),
                v6_lock: tokio::sync::Mutex::new(()),
                shutdown,
            }),
            None,
        );
        (dir, ctx)
    }
}
impl TunnelContext {
    #[instrument(skip_all)]
    pub async fn init(config: &TunnelConfig) -> Result<Self, Error> {
        Self::init_auth_cookie().await?;
        let (shutdown, _) = tokio::sync::broadcast::channel(1);
        let datadir = config
            .datadir
            .as_deref()
            .unwrap_or_else(|| Path::new("/var/lib/start-tunnel"))
            .to_owned();
        restrict_datadir(&datadir).await?;
        let db_path = datadir.join("tunnel.db");
        let db = TypedPatchDb::<TunnelDatabase>::load_unchecked(PatchDb::open(&db_path).await?);
        if db.dump(&ROOT).await.value.is_null() {
            db.put(&ROOT, &TunnelDatabase::init()).await?;
        }
        db.mutate(|db| run_migrations(db)).await.result?;
        let server_identity = crate::sign::instance::load(&db).await?;
        let listen = config.tunnel_listen.unwrap_or(TUNNEL_DEFAULT_LISTEN);
        let ip_info = crate::net::utils::load_ip_info().await?;
        let net_iface = db
            .mutate(|db| {
                db.as_gateways_mut().mutate(|g| {
                    for (_, v) in OrdMapIterMut::from(&mut *g) {
                        v.ip_info = None;
                    }
                    for (id, info) in ip_info {
                        if id.as_str() != WIREGUARD_INTERFACE_NAME {
                            g.entry(id).or_default().ip_info = Some(Arc::new(info));
                        }
                    }
                    Ok(g.clone())
                })
            })
            .await
            .result?;
        let net_iface = Watch::new(net_iface);
        let forward = PortForwardController::new();
        nft_rule(
            "forward",
            "wg-forward",
            false,
            false,
            &format!(
                "iifname \"{WIREGUARD_INTERFACE_NAME}\" oifname != \"{WIREGUARD_INTERFACE_NAME}\" ct state new accept"
            ),
        )
        .await?;
        // The ct rule loads conntrack before its sysctls are accessed.
        crate::tunnel::conntrack::configure().await.log_err();
        // Inbound IPv6 to a client requires a firewall pinhole.
        nft_rule_v6(
            "forward",
            "wg-forward",
            false,
            false,
            &format!(
                "iifname \"{WIREGUARD_INTERFACE_NAME}\" oifname != \"{WIREGUARD_INTERFACE_NAME}\" ct state new accept"
            ),
        )
        .await?;
        // Large TLS ClientHellos must fit the WireGuard path MTU.
        nft_rule(
            "mangle_forward",
            "wg-mss-clamp",
            false,
            false,
            "tcp flags syn / syn,rst tcp option maxseg size set rt mtu",
        )
        .await?;

        let dns_proxy = DnsProxyController::new();
        let peek = db.peek().await;
        let wg = peek.as_wg().de()?;
        let dns_keys = Arc::new(SyncMutex::new(injector_keys(&wg)));
        let dns_injector = {
            let seed = seed_records(&peek.as_dns_records().de()?);
            let allowed = dns_keys.clone();
            let keys = dns_keys.clone();
            let persist_db = db.clone();
            DnsInjector::new(
                seed,
                move |src| allowed.peek(|keys| keys.contains_key(&src)),
                move |src| keys.peek(|m| m.get(&src).copied()),
                move |records| {
                    let db = persist_db.clone();
                    let entries: Vec<_> = records.iter().map(dns_entry).collect();
                    tokio::spawn(async move {
                        db.mutate(|d| d.as_dns_records_mut().ser(&DnsRecords(entries)))
                            .await
                            .result
                            .log_err();
                    });
                },
                // Every tunnel client holds a PSK; an unsigned UPDATE is refused.
                |_, _, auth: UpdateAuth| async move {
                    if auth.tsig {
                        hickory_server::proto::op::ResponseCode::NoError
                    } else {
                        hickory_server::proto::op::ResponseCode::Refused
                    }
                },
            )
        };
        wg.sync().await?;
        dns_proxy.sync(&wg, dns_injector.clone()).await?;

        let sni = crate::tunnel::forward::sni::SniDemux::new();
        let mut active_forwards = BTreeMap::new();
        for (from, entry) in peek.as_port_forwards().de()?.0 {
            match entry {
                PortForward::Dnat {
                    target,
                    enabled,
                    count,
                    ..
                } => {
                    if !enabled {
                        continue;
                    }
                    let to = target;
                    let prefix = net_iface
                        .peek(|i| {
                            i.iter()
                                .find_map(|(_, i)| {
                                    i.ip_info.as_ref().and_then(|i| {
                                        i.subnets
                                            .iter()
                                            .find(|s| s.contains(&IpAddr::from(*to.ip())))
                                    })
                                })
                                .cloned()
                        })
                        .map(|s| s.prefix_len())
                        .unwrap_or(32);
                    active_forwards.insert(
                        from.clone(),
                        forward
                            .add_forward_range(
                                from.address,
                                to,
                                count,
                                prefix,
                                None,
                                from.transport,
                            )
                            .await?,
                    );
                }
                PortForward::Sni { routes, fallback } => {
                    for (hostname, route) in routes {
                        if !route.enabled {
                            continue;
                        }
                        if let Err(code) = sni.register(
                            *from.ip(),
                            from.port(),
                            &[hostname.clone()],
                            route.target,
                            None,
                        ) {
                            tracing::warn!(
                                "failed to restore SNI route {hostname} on {from}: code {code}"
                            );
                        }
                    }
                    if let Some(f) = fallback.filter(|f| f.enabled) {
                        if let Err(code) = sni.register_fallback(*from.ip(), from.port(), f.target)
                        {
                            tracing::warn!("failed to restore SNI fallback on {from}: code {code}");
                        }
                    }
                }
            }
        }

        let ctx = Self(
            Arc::new(TunnelContextSeed {
                listen,
                db,
                datadir,
                rpc_continuations: RpcContinuations::new(),
                open_authed_continuations: OpenAuthedContinuations::new(),
                auth_sig_nonce_cache: SyncMutex::new(Default::default()),
                server_identity,
                net_iface,
                forward,
                dns_proxy,
                sni,
                dns_injector,
                dns_keys,
                wireguard_write_lock: Arc::default(),
                active_forwards: SyncMutex::new(active_forwards),
                forward_write_lock: tokio::sync::Mutex::new(()),
                leases: SyncMutex::new(BTreeMap::new()),
                lease_wake: tokio::sync::Notify::new(),
                forward_ifindex: tokio::sync::watch::channel(current_ifindex()).0,
                egress_lock: tokio::sync::Mutex::new(()),
                v6_proxy: SyncMutex::new(BTreeMap::new()),
                v6_lock: tokio::sync::Mutex::new(()),
                shutdown,
            }),
            None,
        );

        ctx.resync_egress().await?;
        ctx.resync_subnet_forward().await?;
        ctx.resync_v6().await?;
        crate::tunnel::forward::pinhole::seed_pinholes(&ctx).await?;
        // Grant every restored auto entry a fresh lease so a client that never
        // reconnects is reaped rather than lingering forever.
        crate::tunnel::forward::lease::seed_from_db(&ctx).await?;

        // PCP (preferred) + UPnP IGD (fallback) let connected clients open their
        // public ports automatically; the reaper expires auto mappings whose
        // client stops renewing.
        tokio::spawn(crate::tunnel::forward::pcp::run(ctx.clone()));
        tokio::spawn(crate::tunnel::forward::igd::run(ctx.clone()));
        tokio::spawn(crate::tunnel::forward::lease::run(ctx.clone()));

        Ok(ctx)
    }

    pub async fn gc_forwards(
        &self,
        keep: &BTreeSet<ForwardAddress>,
        dropped_sni: &[(SocketAddrV4, String, SocketAddrV4)],
        dropped_fallbacks: &[(SocketAddrV4, SocketAddrV4)],
    ) -> Result<(), Error> {
        for (source, hostname, target) in dropped_sni {
            self.sni.unregister(
                *source.ip(),
                source.port(),
                std::slice::from_ref(hostname),
                *target,
            );
        }
        for (source, target) in dropped_fallbacks {
            self.sni
                .unregister_fallback(*source.ip(), source.port(), *target);
        }
        self.active_forwards
            .mutate(|pf| pf.retain(|k, _| keep.contains(k)));
        // Drop leases for forwards whose target is no longer a known client.
        use crate::tunnel::forward::lease::LeaseKey;
        self.leases.mutate(|l| {
            l.retain(|k, _| match k {
                LeaseKey::Dnat(s) => keep.contains(s),
                LeaseKey::Sni { source: s, .. } | LeaseKey::SniFallback(s) => {
                    keep.contains(&(*s).into())
                }
                LeaseKey::Pinhole(_) => true,
            })
        });
        self.forward.gc().await
    }

    /// Accepted edits finish applying if the RPC connection closes.
    pub(super) async fn update_wireguard<T, F>(&self, edit: F) -> Result<T, Error>
    where
        T: UnwindSafe + Send + 'static,
        F: FnOnce(&mut Model<TunnelDatabase>) -> Result<T, Error> + UnwindSafe + Send + 'static,
    {
        let guard = self.wireguard_write_lock.clone().lock_owned().await;
        let ctx = self.clone();
        tokio::spawn(async move {
            let _guard = guard;
            let (server, output) = ctx.persist_wireguard(edit).await?;
            let applied = ctx.sync_network(&server).await;
            if let Err(error) = &applied {
                tracing::error!(%error, "Failed to apply saved WireGuard configuration");
            }
            applied.with_ctx(|error| (error.kind, t!("tunnel.api.wireguard-apply-failed")))?;
            Ok(output)
        })
        .await
        .with_kind(ErrorKind::Unknown)?
    }

    pub(super) async fn update_dns_injectors(
        &self,
        edit: impl FnOnce(&mut Model<TunnelDatabase>) -> Result<(), Error> + UnwindSafe + Send,
    ) -> Result<(), Error> {
        let _guard = self.wireguard_write_lock.lock().await;
        let (server, ()) = self.persist_wireguard(edit).await?;
        self.refresh_injector_keys(&server);
        Ok(())
    }

    pub(super) async fn update_dns_proxies(
        &self,
        edit: impl FnOnce(&mut Model<TunnelDatabase>) -> Result<(), Error> + UnwindSafe + Send,
    ) -> Result<(), Error> {
        let _guard = self.wireguard_write_lock.lock().await;
        let (server, ()) = self.persist_wireguard(edit).await?;
        self.dns_proxy
            .sync(&server, self.dns_injector.clone())
            .await
    }

    async fn persist_wireguard<T: UnwindSafe + Send>(
        &self,
        edit: impl FnOnce(&mut Model<TunnelDatabase>) -> Result<T, Error> + UnwindSafe + Send,
    ) -> Result<(WgServer, T), Error> {
        self.db
            .mutate(|db| {
                let output = edit(db)?;
                Ok((db.as_wg().de()?, output))
            })
            .await
            .result
    }

    fn refresh_injector_keys(&self, server: &WgServer) {
        self.dns_keys.mutate(|keys| *keys = injector_keys(server));
    }

    /// DNS proxies bind after the WireGuard interface addresses come up.
    async fn sync_network(&self, server: &WgServer) -> Result<(), Error> {
        server.sync().await?;
        let ifindex = current_ifindex();
        self.forward_ifindex.send_if_modified(|cur| {
            let changed = *cur != ifindex;
            *cur = ifindex;
            changed
        });
        self.refresh_injector_keys(server);
        self.dns_proxy
            .sync(server, self.dns_injector.clone())
            .await?;
        self.resync_egress().await?;
        self.resync_subnet_forward().await?;
        self.resync_v6().await
    }

    /// Reconcile IPv6 delivery for client addresses. Every client /128 gets an
    /// explicit route over the wg interface: wg-quick installs none (its
    /// Address-derived route covers them), and that interface route ties with —
    /// and loses to — a WAN that holds the delegated prefix on-link at the same
    /// length (DigitalOcean configures its /124 this way), sending return
    /// traffic out the WAN. Clients inside an on-link prefix additionally get
    /// proxy-NDP on the WAN (Hetzner, Vultr, DO) so the VPS gateway's Neighbor
    /// Discovery resolves them here; a routed prefix needs no proxy entry.
    pub async fn resync_v6(&self) -> Result<(), Error> {
        let _guard = self.v6_lock.lock().await;
        let server = self.db.peek().await.as_wg().de()?;
        let any_v6 = server.subnets.0.values().any(|c| c.ipv6.is_some());
        let mut desired: BTreeMap<Ipv6Addr, GatewayId> = BTreeMap::new();
        if any_v6 {
            Command::new("sysctl")
                .arg("-w")
                .arg("net.ipv6.conf.all.proxy_ndp=1")
                .invoke(ErrorKind::Network)
                .await
                .log_err();
            let onlink: Vec<(GatewayId, Ipv6Net)> = self.net_iface.peek(|ifaces| {
                let mut v = Vec::new();
                for (id, info) in ifaces.iter() {
                    if id.as_str() == WIREGUARD_INTERFACE_NAME {
                        continue;
                    }
                    let Some(ip) = info.ip_info.as_ref() else {
                        continue;
                    };
                    if ip.device_type == Some(NetworkInterfaceType::Loopback) {
                        continue;
                    }
                    for net in ip.subnets.iter() {
                        if let IpNet::V6(n) = net {
                            v.push((id.clone(), n.trunc()));
                        }
                    }
                }
                v
            });
            // For each subnet with a prefix: route every client's /128 over wg,
            // and proxy-NDP those inside a WAN interface's on-link prefix (the
            // delivery path for an on-link prefix; a routed one needs no ND).
            for (_, cfg) in &server.subnets.0 {
                let Some(prefix) = cfg.ipv6 else {
                    continue;
                };
                for (client_v4, _) in &cfg.clients.0 {
                    let addr = crate::tunnel::wg6::host_v6(prefix, *client_v4);
                    client_route(addr).await;
                    if let Some((iface, _)) = onlink.iter().find(|(_, n)| n.contains(&addr)) {
                        desired.insert(addr, iface.clone());
                    }
                }
            }
        }
        let current = self.v6_proxy.peek(|m| m.clone());
        for (addr, iface) in &current {
            if desired.get(addr) != Some(iface) {
                neigh_proxy(false, *addr, iface.as_str()).await;
            }
        }
        for (addr, iface) in &desired {
            if current.get(addr) != Some(iface) {
                neigh_proxy(true, *addr, iface.as_str()).await;
            }
        }
        self.v6_proxy.mutate(|m| *m = desired);
        Ok(())
    }

    /// Reconcile per-subnet and per-device egress NAT rules in `postrouting`:
    /// `wan_ip` SNATs, else masquerade; a device `/32` rule outranks its subnet.
    /// Comment tags are stable per (subnet/device, iface) so each re-run replaces
    /// in place rather than leaving stale duplicates.
    pub async fn resync_egress(&self) -> Result<(), Error> {
        let _guard = self.egress_lock.lock().await;
        let ifaces: Vec<GatewayId> = self.net_iface.peek(|i| {
            i.iter()
                .filter(|(_, info)| {
                    info.ip_info.as_ref().map_or(false, |i| {
                        i.device_type != Some(NetworkInterfaceType::Loopback)
                    })
                })
                .map(|(name, _)| name)
                .filter(|id| id.as_str() != WIREGUARD_INTERFACE_NAME)
                .cloned()
                .collect()
        });
        let subnets = self.db.peek().await.as_wg().as_subnets().de()?;
        let mut want_dev: BTreeSet<String> = BTreeSet::new();
        for iface in &ifaces {
            for (subnet, cfg) in &subnets.0 {
                let net = subnet.trunc();
                let subnet_rule = match cfg.wan_ip {
                    Some(wan) => format!("ip saddr {net} oifname \"{iface}\" snat to {wan}"),
                    None => format!("ip saddr {net} oifname \"{iface}\" masquerade"),
                };
                nft_rule(
                    "postrouting",
                    &format!("tunnel-masq-{net}-{iface}"),
                    false,
                    false,
                    &subnet_rule,
                )
                .await?;

                for (client_ip, client) in &cfg.clients.0 {
                    if let Some(wan) = client.wan_ip {
                        let comment = format!("tunnel-snat-dev-{client_ip}-{iface}");
                        nft_rule(
                            "postrouting",
                            &comment,
                            false,
                            true,
                            &format!("ip saddr {client_ip}/32 oifname \"{iface}\" snat to {wan}"),
                        )
                        .await?;
                        want_dev.insert(comment);
                    }
                }
            }
        }
        // Prune device-override rules whose device was removed or cleared its `wan_ip`.
        for comment in nft_comments_with_prefix("ip", "postrouting", "tunnel-snat-dev-").await {
            if !want_dev.contains(&comment) {
                nft_rule("postrouting", &comment, true, false, "").await?;
            }
        }
        Ok(())
    }

    /// Reconciles private intra-subnet access; published ports retain their separate accepts.
    pub async fn resync_subnet_forward(&self) -> Result<(), Error> {
        let _guard = self.egress_lock.lock().await;
        let (v4, v6) = intra_subnet_rules(&self.db.peek().await.as_wg().as_subnets().de()?);
        for (comment, rule) in &v4 {
            nft_rule("forward", comment, false, false, rule).await?;
        }
        for (comment, rule) in &v6 {
            nft_rule_v6("forward", comment, false, false, rule).await?;
        }
        for comment in nft_comments_with_prefix("ip", "forward", INTRA_SUBNET_TAG).await {
            if !v4.contains_key(&comment) {
                nft_rule("forward", &comment, true, false, "").await?;
            }
        }
        for comment in nft_comments_with_prefix("ip6", "forward", INTRA_SUBNET_TAG).await {
            if !v6.contains_key(&comment) {
                nft_rule_v6("forward", &comment, true, false, "").await?;
            }
        }
        Ok(())
    }

    /// Moves forwards to each target's active WAN address.
    pub async fn resync_forward_keys(&self) -> Result<(), Error> {
        let _guard = self.forward_write_lock.lock().await;
        let old = self.db.peek().await.as_port_forwards().de()?.0;

        let mut want: BTreeMap<ForwardAddress, PortForward> = BTreeMap::new();
        for (src, entry) in &old {
            match entry {
                PortForward::Dnat {
                    target,
                    label,
                    enabled,
                    count,
                    auto,
                } => {
                    let ip = crate::tunnel::forward::igd::external_ipv4(self, *target.ip())
                        .await
                        .unwrap_or(*src.ip());
                    want.insert(
                        ForwardAddress::new(
                            SocketAddrV4::new(ip, src.port()),
                            src.transport.clone(),
                        ),
                        PortForward::Dnat {
                            target: *target,
                            label: label.clone(),
                            enabled: *enabled,
                            count: *count,
                            auto: *auto,
                        },
                    );
                }
                PortForward::Sni { routes, fallback } => {
                    for (host, route) in routes {
                        let ip =
                            crate::tunnel::forward::igd::external_ipv4(self, *route.target.ip())
                                .await
                                .unwrap_or(*src.ip());
                        let key = ForwardAddress::from(SocketAddrV4::new(ip, src.port()));
                        match want.entry(key.clone()).or_insert_with(|| PortForward::Sni {
                            routes: BTreeMap::new(),
                            fallback: None,
                        }) {
                            PortForward::Sni { routes, .. } => {
                                routes.insert(host.clone(), route.clone());
                            }
                            PortForward::Dnat { .. } => {
                                tracing::warn!(
                                    "dropping SNI route {host} on {key}: external IP now collides with a DNAT forward"
                                );
                            }
                        }
                    }
                    if let Some(f) = fallback {
                        let ip = crate::tunnel::forward::igd::external_ipv4(self, *f.target.ip())
                            .await
                            .unwrap_or(*src.ip());
                        let key = ForwardAddress::from(SocketAddrV4::new(ip, src.port()));
                        match want.entry(key.clone()).or_insert_with(|| PortForward::Sni {
                            routes: BTreeMap::new(),
                            fallback: None,
                        }) {
                            PortForward::Sni { fallback: fb, .. } => {
                                *fb = Some(f.clone());
                            }
                            PortForward::Dnat { .. } => {
                                tracing::warn!(
                                    "dropping SNI fallback on {key}: external IP now collides with a DNAT forward"
                                );
                            }
                        }
                    }
                }
            }
        }

        reconcile_sni_demux(&self.sni, &old, &want);

        let old_dnat: BTreeSet<ForwardAddress> = old
            .iter()
            .filter_map(|(src, e)| matches!(e, PortForward::Dnat { .. }).then_some(src.clone()))
            .collect();
        let new_dnat: BTreeMap<ForwardAddress, (SocketAddrV4, u16, bool)> = want
            .iter()
            .filter_map(|(src, e)| match e {
                PortForward::Dnat {
                    target,
                    enabled,
                    count,
                    ..
                } => Some((src.clone(), (*target, *count, *enabled))),
                _ => None,
            })
            .collect();
        for src in &old_dnat {
            if !new_dnat.contains_key(src) {
                if let Some(rc) = self.active_forwards.mutate(|m| m.remove(src)) {
                    drop(rc);
                }
            }
        }
        for (src, (target, count, enabled)) in &new_dnat {
            if !enabled {
                continue;
            }
            if self.active_forwards.peek(|m| m.contains_key(src)) {
                continue;
            }
            let prefix = crate::tunnel::forward::igd::prefix_for(self, target.ip()).await;
            let rc = self
                .forward
                .add_forward_range(
                    src.address,
                    *target,
                    *count,
                    prefix,
                    None,
                    src.transport.clone(),
                )
                .await?;
            self.active_forwards.mutate(|m| {
                m.insert(src.clone(), rc);
            });
        }
        self.forward.gc().await.log_err();

        self.db
            .mutate(|db| db.as_port_forwards_mut().ser(&PortForwards(want)))
            .await
            .result?;
        Ok(())
    }
}
fn reconcile_sni_demux(
    sni: &Arc<crate::tunnel::forward::sni::SniDemux>,
    old: &BTreeMap<ForwardAddress, PortForward>,
    want: &BTreeMap<ForwardAddress, PortForward>,
) {
    let routes = |map: &BTreeMap<ForwardAddress, PortForward>, enabled_only: bool| {
        let mut out: BTreeMap<(SocketAddrV4, String), SocketAddrV4> = BTreeMap::new();
        for (source, entry) in map {
            if let PortForward::Sni { routes, .. } = entry {
                for (hostname, route) in routes {
                    if !enabled_only || route.enabled {
                        out.insert((source.address, hostname.clone()), route.target);
                    }
                }
            }
        }
        out
    };
    let old_routes = routes(old, false);
    let desired_routes = routes(want, true);
    for ((source, hostname), target) in &old_routes {
        if desired_routes.get(&(*source, hostname.clone())) != Some(target) {
            sni.unregister(
                *source.ip(),
                source.port(),
                std::slice::from_ref(hostname),
                *target,
            );
        }
    }
    for ((source, hostname), target) in &desired_routes {
        if let Err(code) = sni.register(
            *source.ip(),
            source.port(),
            std::slice::from_ref(hostname),
            *target,
            None,
        ) {
            tracing::warn!("failed to register SNI route {hostname} on {source}: code {code}");
        }
    }

    let fallbacks = |map: &BTreeMap<ForwardAddress, PortForward>, enabled_only: bool| {
        let mut out = BTreeMap::new();
        for (source, entry) in map {
            if let PortForward::Sni {
                fallback: Some(fallback),
                ..
            } = entry
            {
                if !enabled_only || fallback.enabled {
                    out.insert(source.clone(), fallback.target);
                }
            }
        }
        out
    };
    let old_fallbacks = fallbacks(old, false);
    let desired_fallbacks = fallbacks(want, true);
    for (source, target) in &old_fallbacks {
        if desired_fallbacks.get(source) != Some(target) {
            sni.unregister_fallback(*source.ip(), source.port(), *target);
        }
    }
    for (source, target) in &desired_fallbacks {
        if let Err(code) = sni.register_fallback(*source.ip(), source.port(), *target) {
            tracing::warn!("failed to register SNI fallback on {source}: code {code}");
        }
    }
}

impl AsRef<RpcContinuations> for TunnelContext {
    fn as_ref(&self) -> &RpcContinuations {
        &self.rpc_continuations
    }
}

impl AsRef<OpenAuthedContinuations<Option<InternedString>>> for TunnelContext {
    fn as_ref(&self) -> &OpenAuthedContinuations<Option<InternedString>> {
        &self.open_authed_continuations
    }
}

impl Context for TunnelContext {}
impl Deref for TunnelContext {
    type Target = TunnelContextSeed;
    fn deref(&self) -> &Self::Target {
        &*self.0
    }
}

#[derive(Debug, Deserialize, Serialize, Parser)]
#[group(skip)]
pub struct TunnelAddrParams {
    #[arg(help = "help.arg.tunnel-ip-address")]
    pub tunnel: IpAddr,
}

impl CallRemote<TunnelContext> for CliContext {
    async fn call_remote(
        &self,
        mut method: &str,

        _: OrdMap<&'static str, Value>,
        params: Value,
        _: Empty,
    ) -> Result<Value, RpcError> {
        let (tunnel_addr, addr_from_config) = if let Some(addr) = self.tunnel_addr {
            (addr, true)
        } else if let Some(addr) = self.tunnel_listen {
            (dial_addr(addr), true)
        } else {
            (TUNNEL_DEFAULT_LISTEN, false)
        };

        let local_auth = if tunnel_addr.ip().is_loopback() {
            local_auth_header::<TunnelContext>().await
        } else {
            None
        };

        let mut headers = HeaderMap::new();
        let (scheme, sig_ctx) = if let Some(auth) = local_auth {
            headers.insert(AUTHORIZATION, auth);
            ("http", None)
        } else if addr_from_config {
            ("https", Some(url_host_str(tunnel_addr.ip())))
        } else {
            return Err(Error::new(eyre!("`--tunnel` required"), ErrorKind::InvalidRequest).into());
        };

        let base: url::Url = format!("{scheme}://{tunnel_addr}").parse()?;
        method = method.strip_prefix("tunnel.").unwrap_or(method);

        self.call_rpc(
            &base,
            TUNNEL_HTTP_RPC_VERSION,
            headers,
            sig_ctx.as_deref().unwrap_or_default(),
            method,
            params,
        )
        .await
    }
}

pub static TUNNEL_UI_CELL: OnceLock<Dir<'static>> = OnceLock::new();

impl UiContext for TunnelContext {
    fn ui_dir() -> &'static Dir<'static> {
        TUNNEL_UI_CELL.get().unwrap_or(&EMPTY_DIR)
    }
    fn api() -> ParentHandler<Self> {
        tracing::info!("loading tunnel api...");
        tunnel_api()
    }
    fn middleware(server: rpc_toolkit::Server<Self>) -> rpc_toolkit::HttpServer<Self> {
        server
            .middleware(Auth::new().with_local_auth().with_signature_auth())
            .middleware(SyncDb::new())
    }
    fn rpc_server_routes(self, server: rpc_toolkit::HttpServer<Self>) -> axum::Router {
        crate::net::static_server::session_rpc_router(
            self,
            server.clone(),
            axum::routing::any(server).layer(crate::middleware::cors::layer()),
        )
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn restrict_datadir_tightens_an_existing_install() {
        use std::os::unix::fs::PermissionsExt;

        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let temp = tempfile::tempdir().unwrap();
        let datadir = temp.path().join("nested/start-tunnel");
        std::fs::create_dir_all(&datadir).unwrap();
        let db = datadir.join("tunnel.db");
        let failed = datadir.join("tunnel.failed");
        let unrelated = datadir.join("unrelated");
        for file in [&db, &failed, &unrelated] {
            std::fs::write(file, b"").unwrap();
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        std::fs::set_permissions(&datadir, std::fs::Permissions::from_mode(0o755)).unwrap();

        super::restrict_datadir(&datadir).await.unwrap();

        assert_eq!(mode(&datadir), 0o700);
        assert_eq!(mode(&db), 0o600);
        assert_eq!(mode(&failed), 0o600);
        assert_eq!(mode(&unrelated), 0o644);
    }

    #[tokio::test]
    async fn restrict_datadir_creates_a_missing_directory() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let datadir = temp.path().join("nested/start-tunnel");

        super::restrict_datadir(&datadir).await.unwrap();

        let mode = std::fs::metadata(&datadir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    use super::*;
    use crate::tunnel::wg::{WgClientKind, WgConfig, WgSubnetClients, WgSubnetConfig};

    fn server_with_client(ipv6: Option<Ipv6Net>) -> WgServer {
        let mut server = WgServer::default();
        server.subnets = WgSubnetMap::default();
        server.subnets.0.insert(
            "10.59.0.1/24".parse().unwrap(),
            WgSubnetConfig {
                name: "net".into(),
                clients: {
                    let mut c = WgSubnetClients::default();
                    // A Server-kind client gets gateway-autoconfig (incl. DNS
                    // injection) on by default.
                    c.0.insert(
                        "10.59.0.2".parse().unwrap(),
                        WgConfig::generate("box".into(), WgClientKind::Server),
                    );
                    c
                },
                ipv6,
                ..Default::default()
            },
        );
        server
    }

    #[test]
    fn v6_injector_shares_the_clients_authorization_and_key() {
        let server = server_with_client(Some("2001:db8:abcd::/64".parse().unwrap()));
        let v4 = IpAddr::V4(Ipv4Addr::new(10, 59, 0, 2));
        let v6 = IpAddr::V6("2001:db8:abcd::a3b:2".parse().unwrap());

        let keys = injector_keys(&server);
        assert!(keys.contains_key(&v4));
        assert_eq!(keys.get(&v4), keys.get(&v6), "same device, same TSIG key");
    }

    #[tokio::test]
    async fn dns_injection_toggle_updates_both_address_families() {
        let wg = server_with_client(Some("2001:db8:abcd::/64".parse().unwrap()));
        let initial_keys = injector_keys(&wg);
        let (_temp, ctx) = TunnelContext::for_test(TunnelDatabase {
            wg,
            ..Default::default()
        })
        .await;
        for enabled in [false, true] {
            let params = serde_json::from_value(serde_json::json!({
                "subnet": "10.59.0.1/24",
                "ip": "10.59.0.2",
                "enabled": enabled,
            }))
            .unwrap();
            crate::tunnel::api::set_dns_injection(ctx.clone(), params)
                .await
                .unwrap();
            ctx.dns_keys.peek(|keys| {
                if enabled {
                    assert!(*keys == initial_keys);
                } else {
                    assert!(keys.is_empty());
                }
            });
        }
    }

    #[test]
    fn subnet_forward_rules_admit_only_flows_within_a_subnet() {
        let prefix: Ipv6Net = "2001:db8:abcd::/64".parse().unwrap();
        let mut subnets = WgSubnetMap::default();
        for (net, ipv6) in [
            ("10.59.0.1/24", Some(prefix)),
            ("10.59.1.1/24", Some(prefix)),
            ("10.60.0.1/24", None),
        ] {
            subnets.0.insert(
                net.parse().unwrap(),
                WgSubnetConfig {
                    ipv6,
                    clients: WgSubnetClients(BTreeMap::from([(
                        net.parse::<Ipv4Net>().unwrap().hosts().nth(1).unwrap(),
                        WgConfig::generate("client".into(), WgClientKind::Client),
                    )])),
                    ..Default::default()
                },
            );
        }
        let (v4, v6) = intra_subnet_rules(&subnets);
        let wg = "iifname \"wg-start-tunnel\" oifname \"wg-start-tunnel\"";
        assert_eq!(
            v4.into_iter().collect::<Vec<_>>(),
            [
                (
                    "tunnel-intra-10.59.0.0/24".to_owned(),
                    format!("{wg} ip saddr 10.59.0.0/24 ip daddr 10.59.0.0/24 ct state new accept")
                ),
                (
                    "tunnel-intra-10.59.1.0/24".to_owned(),
                    format!("{wg} ip saddr 10.59.1.0/24 ip daddr 10.59.1.0/24 ct state new accept")
                ),
                (
                    "tunnel-intra-10.60.0.0/24".to_owned(),
                    format!("{wg} ip saddr 10.60.0.0/24 ip daddr 10.60.0.0/24 ct state new accept")
                ),
            ]
        );
        assert_eq!(
            v6.into_iter().collect::<Vec<_>>(),
            [
                (
                    "tunnel-intra-10.59.0.0/24".to_owned(),
                    format!(
                        "{wg} ip6 saddr {{ 2001:db8:abcd::a3b:1, 2001:db8:abcd::a3b:2 }} ip6 daddr {{ 2001:db8:abcd::a3b:1, 2001:db8:abcd::a3b:2 }} ct state new accept"
                    )
                ),
                (
                    "tunnel-intra-10.59.1.0/24".to_owned(),
                    format!(
                        "{wg} ip6 saddr {{ 2001:db8:abcd::a3b:101, 2001:db8:abcd::a3b:102 }} ip6 daddr {{ 2001:db8:abcd::a3b:101, 2001:db8:abcd::a3b:102 }} ct state new accept"
                    )
                ),
            ]
        );
    }

    fn isolation_subnets(prefix_b: &str, client_b: &str) -> WgSubnetMap {
        let mut subnets = WgSubnetMap::default();
        for (net, prefix, client) in [
            ("10.59.0.1/24", "2001:db8:abcd::/64", "10.59.0.2"),
            ("10.59.1.1/24", prefix_b, client_b),
        ] {
            subnets.0.insert(
                net.parse().unwrap(),
                WgSubnetConfig {
                    ipv6: Some(prefix.parse().unwrap()),
                    clients: WgSubnetClients(BTreeMap::from([(
                        client.parse().unwrap(),
                        WgConfig::generate("client".into(), WgClientKind::Client),
                    )])),
                    ..Default::default()
                },
            );
        }
        subnets
    }

    #[test]
    fn overlapping_v6_prefixes_do_not_share_private_access() {
        let mut subnets = isolation_subnets("2001:db8:abcd::a3b:f0/124", "10.59.1.3");
        let subnet_a = "10.59.0.1/24".parse().unwrap();
        let subnet_b = "10.59.1.1/24".parse().unwrap();
        let hosts = intra_subnet_v6_hosts(&subnets);
        assert_eq!(
            hosts[&subnet_a],
            BTreeSet::from([
                "2001:db8:abcd::a3b:1".parse().unwrap(),
                "2001:db8:abcd::a3b:2".parse().unwrap(),
            ])
        );
        assert_eq!(
            hosts[&subnet_b],
            BTreeSet::from([
                "2001:db8:abcd::a3b:f1".parse().unwrap(),
                "2001:db8:abcd::a3b:f3".parse().unwrap(),
            ])
        );
        let (_, rules) = intra_subnet_rules(&subnets);
        assert!(!rules["tunnel-intra-10.59.0.0/24"].contains("a3b:f3"));
        assert!(!rules["tunnel-intra-10.59.1.0/24"].contains("a3b:2"));

        subnets.0.remove(&subnet_b);
        assert_eq!(intra_subnet_rules(&subnets).1.len(), 1);
        subnets.0.get_mut(&subnet_a).unwrap().ipv6 = None;
        assert!(intra_subnet_rules(&subnets).1.is_empty());
    }

    #[test]
    fn v6_addresses_shared_between_subnets_get_no_private_accept() {
        let subnets = isolation_subnets("2001:db8:abcd::a3b:0/120", "10.59.1.3");
        let hosts = intra_subnet_v6_hosts(&subnets);
        let shared = "2001:db8:abcd::a3b:1".parse().unwrap();
        assert!(hosts.values().all(|addresses| !addresses.contains(&shared)));
        assert!(
            hosts[&"10.59.0.1/24".parse().unwrap()]
                .contains(&"2001:db8:abcd::a3b:2".parse().unwrap())
        );
        assert!(
            hosts[&"10.59.1.1/24".parse().unwrap()]
                .contains(&"2001:db8:abcd::a3b:3".parse().unwrap())
        );

        let colliding = isolation_subnets("2001:db8:abcd::a3b:0/120", "10.59.1.2");
        assert!(intra_subnet_rules(&colliding).1.is_empty());
    }

    #[test]
    fn no_delegated_prefix_means_no_v6_injector() {
        let server = server_with_client(None);
        assert_eq!(injector_keys(&server).len(), 1);
    }

    #[tokio::test]
    async fn unchanged_sni_route_retries_after_bind_failure() {
        let blocked = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let source = match blocked.local_addr().unwrap() {
            SocketAddr::V4(source) => source,
            SocketAddr::V6(_) => unreachable!(),
        };
        let target = "10.59.0.2:443".parse().unwrap();
        let hostname = "retry.example.com".to_string();
        let mut routes = BTreeMap::new();
        routes.insert(
            hostname.clone(),
            crate::tunnel::db::SniRoute {
                target,
                label: None,
                enabled: true,
                auto: false,
            },
        );
        let forwards = BTreeMap::from([(
            source.into(),
            PortForward::Sni {
                routes,
                fallback: None,
            },
        )]);
        let sni = crate::tunnel::forward::sni::SniDemux::new();

        reconcile_sni_demux(&sni, &forwards, &forwards);
        assert!(sni.snapshot().is_empty());

        drop(blocked);
        reconcile_sni_demux(&sni, &forwards, &forwards);
        assert_eq!(sni.snapshot().len(), 1);
        assert_eq!(sni.snapshot()[0].hostname, hostname);
    }
}
