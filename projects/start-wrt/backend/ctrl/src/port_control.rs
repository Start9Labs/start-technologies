//! PCP + UPnP IGD port-control server ("automatic port forwarding").
//!
//! Implements the server half of automatic gateway configuration (the shared
//! protocol cores in start-core's `net::port_map::server`): a LAN device whose
//! per-device toggle is on may create port forwards *to itself* via PCP or UPnP
//! IGD, instead of the user configuring a published port by hand. Authorization
//! is default-off and per-device: `is_known_client` requires the requesting
//! MAC's `_allow_pcp` grant to name the profile the request arrives on, and that
//! profile to have WAN Access. A MAC identifies a device only within a profile.
//!
//! Forwards are ordinary UCI `redirect` DNAT sections tagged with
//! `_apf_label`/`_apf_mac` (options fw4 ignores), named `apf_<mac>_<extport>`
//! — keyed by *external* port, matching UPnP's mapping identity, so one device
//! can hold several external ports to the same internal port. They persist
//! across reboots — a router reboot must not break an auto-mapped device — and
//! are invisible to manual published-ports (`published-ports set` only
//! replaces `pp_*`/`_pp_id` sections), though a manual rule claiming an
//! auto-held external port wins: `set` removes the overlapping auto forward.
//!
//! Lease bookkeeping is deliberately in-memory: clients refresh mappings every
//! few minutes, and rewriting flash-backed /etc/config on every renewal would
//! wear the overlay filesystem. UCI is written (and the firewall restarted)
//! only when a forward is created, changed, or removed; a renewal of an
//! unchanged forward just bumps the in-memory expiry to the lifetime the
//! protocol layer granted (and reported) to the client. A section with no
//! lease entry (daemon restart, external edit) is granted one [`GRACE_LEASE`]
//! by the sweep, then collected if never renewed. All lease/UCI mutations
//! serialize on one internal lock, so the sweep can never collect a forward
//! concurrently with its own renewal.
//!
//! A forward is also bound to the *address assignment* behind it, not just to a
//! clock: the sweep drops one whose owning MAC no longer holds the address it
//! points at (RFC 6887 §15, and the RFC 6970 §5.10 requirement to discard
//! mappings when an internal address is released). A renewing client re-resolves
//! its own address anyway — the section is keyed by MAC and external port, so a
//! renumbered device rewrites its own `dest_ip` — but a client that asked for a
//! permanent mapping never renews, and without this its forward would keep
//! pointing at an address DHCP is free to hand to someone else. A static
//! reservation pins the forward regardless, since nobody else can be given that
//! address.
//!
//! # SNI hostname routes
//!
//! Hostname routes live in [`SniDemux`] memory and share one IPv4 WAN admission
//! rule per port. The sweep reconciles those rules and re-keys routes when the
//! WAN address changes. Protocol leases bound every device-created route.
//!
//! # LAN source-address spoofing: cross-segment closed, same-segment open
//!
//! PCP rides on unauthenticated UDP, and authorization resolves the *claimed*
//! source address through the neighbor table — nothing in the datagram itself
//! proves which host really sent it. Two cases, handled differently:
//!
//! - **Across LAN segments (closed).** A host on one bridge presenting a
//!   *different* bridge's device address is rejected by the arrival-interface
//!   check: [`serve_pcp`] reads the receiving interface from `IP_PKTINFO` and
//!   [`arrival_matches`] requires it to be the interface the neighbor table
//!   places the claimed source on. A datagram that arrived on `br-lan` cannot
//!   act as a device the neighbor table locates on `br-lan.101`. UPnP needs no
//!   such check — it is TCP, so the handshake already proves the address.
//! - **Within one segment (open).** Two hosts on the same bridge share an L2
//!   broadcast domain, so a spoofed source is indistinguishable from the real
//!   one — `IP_PKTINFO` reports the same interface for both. A same-bridge host
//!   can therefore still open an authorized neighbor's ports on its behalf
//!   (exposing *that* device, never itself — the shared cores force the DNAT
//!   target to the claimed address) or tear its mappings down with
//!   `lifetime = 0`. Closing this needs L2 source guard (DHCP-snooping-backed
//!   ip↔mac↔port binding), which the K1's single wired bridge can't provide; the
//!   honest boundary is to isolate untrusted devices in their own profile.
//!
//! StartTunnel does not share even the residual exposure: its sockets are
//! `SO_BINDTODEVICE`-bound to the WireGuard interface, which ties a packet's
//! source address to the peer key that decrypted it, so one peer cannot present
//! as another. A LAN bridge offers no equivalent within a segment.
//!
//! RFC 6887 assumes a trusted internal network, and its optional authentication
//! (RFC 7652) is unimplemented in practice, so there is no protocol-layer answer
//! to copy for the same-segment case. The per-device default-off permission
//! bounds the residual blast radius to devices a user explicitly trusted and
//! placed on a shared segment with an attacker.

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use imbl_value::Value;
use nix::net::if_::if_nametoindex;
use nix::sys::socket::sockopt::Ipv4PacketInfo;
use nix::sys::socket::{recvmsg, setsockopt, ControlMessageOwned, MsgFlags, SockaddrIn};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use startos::net::port_map::pcp::hostname::RESULT_HOSTNAME_TAKEN;
use startos::net::port_map::pcp::RESULT_NO_RESOURCES;
use startos::net::port_map::server::igd::{
    format_uuid, handle_control, header_value, render_root_desc, serve_static, ssdp_response,
    st_matches, CIF_SCPD, CIF_SCPD_PATH, CONTROL_PATH, IGD_HTTP_PORT, ROOT_DESC_PATH, SCPD,
    SCPD_PATH, SSDP_MULTICAST, SSDP_PORT,
};
use startos::net::port_map::server::{handle, GatewayBackend, MappingEntry, PCP_PORT};
use startos::net::transport::{Transport, TransportProtocol};
use startos::net::web_server::{AcceptStream, TcpMetadata};
use startos::tunnel::forward::sni::{FallbackSource, LocalHandoff, LocalSink, SniDemux, SniRoute};
use tokio::io::Interest;
use tokio::net::UdpSocket;
use uciedit::openwrt::{DhcpHost, FirewallRedirect, FirewallRule, FirewallTarget};
use uciedit::{dump_all, parse_all, Arena};

use crate::invoke::Invoke;
use crate::permissions::{self, Permission};
use crate::prelude::*;
use crate::recent::Recent;
use crate::utils::DeserializeStdin;
use crate::{CtrlContext, ServerContext};

/// Lease granted to a section the daemon isn't tracking yet (boot, external
/// edit) — one shared-server `MAX_LIFETIME_SECONDS`, so a surviving client's
/// next refresh lands well within it. Granted mappings otherwise expire on the
/// lifetime the protocol layer reported to the client.
const GRACE_LEASE: Duration = Duration::from_secs(3600);
/// Longest lease we'll track regardless of what a client asks for, and what a
/// request for a *permanent* mapping (`lifetime = None`, i.e. UPnP
/// `NewLeaseDuration = 0`) is granted instead — this gateway has no way to hold
/// a WAN port open safely forever.
const MAX_LEASE: Duration = Duration::from_secs(604_800);
const SWEEP_INTERVAL: Duration = Duration::from_secs(60);
const CLIENT_CACHE_TTL: Duration = Duration::from_secs(10);
/// Port ranges remembered per device that asked without the permission.
const MAX_REQUESTED_RANGES: usize = 8;
const WAN_CACHE_TTL: Duration = Duration::from_secs(30);
const LAN_CACHE_TTL: Duration = Duration::from_secs(30);
const UI_FALLBACK_BACKLOG: usize = 128;
pub(crate) const UCI_RETRIES: usize = 4;

pub const KIND_PCP: &str = "PCP";
pub const KIND_UPNP: &str = "UPnP";
pub const KIND_SNI: &str = "SNI";

// UPnP IGD error codes, reused verbatim by the shared PCP core.
const IGD_ACTION_FAILED: u16 = 501;
const IGD_CONFLICT: u16 = 718;

/// The daemon's port-control instance. RPC handlers use it for lease expiry
/// display and to invalidate the authorization cache when a toggle changes.
/// Unset in CLI/configs-only mode.
pub static PORT_CONTROL: OnceLock<Arc<PortControl>> = OnceLock::new();

pub struct PortControl {
    uci_root: PathBuf,
    /// PCP epoch origin (seconds-since-start in every response).
    started: Instant,
    /// Serializes every lease/UCI mutation (create/renew, remove, sweep), so a
    /// renewal can't be granted while the sweep is collecting its section.
    write_serial: tokio::sync::Mutex<()>,
    /// Auto-forward section name → lease expiry. In-memory only; see module doc.
    leases: Mutex<HashMap<String, Instant>>,
    wan_cache: Mutex<Option<(Instant, Option<Ipv4Addr>)>>,
    lan_cache: Mutex<Option<(Instant, Arc<Vec<LanAddr>>)>>,
    /// Requesting IP → its neighbor entry and what that device may do there
    /// (None = no neighbor entry).
    client_cache: Mutex<HashMap<Ipv4Addr, (Instant, Option<(Client, Standing)>)>>,
    /// Uppercase MAC → port ranges it asked to open without the permission,
    /// each range stamped on its own.
    requests: Mutex<Recent<String, Recent<(u16, u16), (), MAX_REQUESTED_RANGES>>>,
    sni: Arc<SniDemux>,
    /// Hands unmatched WAN 443 connections to the HTTPS listener.
    ui: LocalSink,
    ui_handoff: Mutex<Option<LocalHandoff>>,
}

#[derive(Clone, Debug)]
struct Client {
    /// Uppercase MAC (the devices convention).
    mac: String,
    /// Neighbor-table interface (e.g. "br-lan.101"), for zone resolution.
    iface: String,
}

/// What a device may do on the profile it asks from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Standing {
    Authorized,
    /// It holds no permission naming the profile.
    NotGranted,
    /// The profile's WAN Access is None.
    WanBlocked,
}

/// Who may open forwards, read from one UCI pass.
struct PortPolicy {
    grants: HashMap<String, String>,
    networks: Vec<crate::reservations::ProfileNetwork>,
    wan_blocked: std::collections::HashSet<String>,
}

impl PortPolicy {
    /// `cfgs` must contain "dhcp", "network" and "startwrt".
    fn read(cfgs: &uciedit::Configs) -> Result<Self, Error> {
        let lookup = crate::profiles::Lookup::parse(crate::ServerContext::default(), cfgs)?;
        Ok(Self {
            grants: permissions::grants(&cfgs["dhcp"], Permission::AutoForward),
            networks: crate::reservations::profile_networks(cfgs, &lookup),
            wan_blocked: crate::profiles::without_wan_access(&cfgs["startwrt"]),
        })
    }

    /// The interface of the profile whose L3 device is `device`.
    fn profile_on(&self, device: &str) -> Option<&str> {
        self.networks
            .iter()
            .find(|p| p.device == device)
            .map(|p| p.interface.as_str())
    }

    /// The interface of the profile whose subnet holds `ip`.
    fn profile_of(&self, ip: Ipv4Addr) -> Option<&str> {
        crate::reservations::profile_of(&self.networks, ip).map(|p| p.interface.as_str())
    }

    /// The profile whose bridge is `device` and whose subnet holds `ip`. A
    /// neighbor entry elsewhere was learned from a forged source address.
    fn profile_holding(&self, device: &str, ip: Ipv4Addr) -> Option<&str> {
        self.profile_on(device)
            .filter(|profile| self.profile_of(ip) == Some(*profile))
    }

    /// The device the neighbor table places at `ip` on its own profile's
    /// bridge, and what it may do there. Neighbors are `(MAC, L3 device)`.
    fn client_at(
        &self,
        ip: Ipv4Addr,
        neighbors: Vec<(String, String)>,
    ) -> Option<(Client, Standing)> {
        neighbors.into_iter().find_map(|(mac, iface)| {
            let profile = self.profile_holding(&iface, ip)?;
            let standing = self.standing(&mac, Some(profile));
            Some((Client { mac, iface }, standing))
        })
    }

    fn standing(&self, mac: &str, profile: Option<&str>) -> Standing {
        let Some(profile) = profile else {
            return Standing::NotGranted;
        };
        if self.wan_blocked.contains(profile) {
            Standing::WanBlocked
        } else if self.grants.get(&mac.to_uppercase()).map(String::as_str) == Some(profile) {
            Standing::Authorized
        } else {
            Standing::NotGranted
        }
    }
}

#[derive(Clone, Debug)]
struct LanAddr {
    addr: Ipv4Addr,
    prefix: u8,
}

impl LanAddr {
    fn contains(&self, ip: Ipv4Addr) -> bool {
        let mask = prefix_mask(self.prefix);
        u32::from(self.addr) & mask == u32::from(ip) & mask
    }
}

fn ui_fallback_admits(peer: Ipv4Addr, bridges: &[LanAddr], admin: Option<Ipv4Addr>) -> bool {
    match bridges.iter().find(|bridge| bridge.contains(peer)) {
        None => true,
        Some(bridge) => admin == Some(bridge.addr),
    }
}

/// Passes on the Remote Access fallback connections the web interface admits.
async fn screen_ui_fallback(
    pc: std::sync::Weak<PortControl>,
    mut incoming: tokio::sync::mpsc::Receiver<(TcpMetadata, AcceptStream)>,
    ui: LocalSink,
) {
    while let Some((meta, stream)) = incoming.recv().await {
        let Some(pc) = pc.upgrade() else {
            return;
        };
        let admitted = match meta.peer_addr.ip().to_canonical() {
            IpAddr::V4(peer) => pc.admits_ui_fallback(peer).await.unwrap_or_else(|e| {
                tracing::warn!("port-control: reading the UI fallback policy failed: {e}");
                false
            }),
            IpAddr::V6(_) => true,
        };
        drop(pc);
        if admitted && ui.send((meta, stream)).await.is_err() {
            return;
        }
    }
}

impl PortControl {
    /// Requires a tokio runtime: the demux's constructor spawns its prune task,
    /// and the Remote Access fallback is screened on a task of its own.
    pub fn new(uci_root: PathBuf) -> Arc<Self> {
        let (screened, ui_handoff) = LocalHandoff::channel();
        let (ui, fallback) = tokio::sync::mpsc::channel(UI_FALLBACK_BACKLOG);
        let pc = Arc::new_cyclic(|weak: &std::sync::Weak<Self>| {
            let hairpin_weak = weak.clone();
            let weak = weak.clone();
            Self {
                uci_root,
                started: Instant::now(),
                write_serial: tokio::sync::Mutex::new(()),
                leases: Mutex::new(HashMap::new()),
                wan_cache: Mutex::new(None),
                lan_cache: Mutex::new(None),
                client_cache: Mutex::new(HashMap::new()),
                requests: Mutex::new(Recent::default()),
                ui,
                ui_handoff: Mutex::new(Some(ui_handoff)),
                // Reconcile all live ports because callbacks may arrive out of order.
                sni: SniDemux::with_on_change(
                    move |port, active| {
                        if let Some(pc) = weak.upgrade() {
                            tokio::spawn(on_sni_change(pc, port, active));
                        }
                    },
                    Some(Arc::new(move |ip| {
                        let weak = hairpin_weak.clone();
                        Box::pin(async move { weak.upgrade()?.lan_prefix_for(ip).await })
                    })),
                ),
            }
        });
        tokio::spawn(screen_ui_fallback(Arc::downgrade(&pc), fallback, screened));
        pc
    }

    /// Non-Admin profiles stay blocked while their bridges are recreated.
    async fn admits_ui_fallback(&self, peer: Ipv4Addr) -> Result<bool, Error> {
        let uci_root = self.uci_root.clone();
        let (configured, admin) = uci_task(move || async move {
            let arena = Arena::new();
            let cfgs = parse_all(&uci_root, &arena, &["network", "startwrt"]).await?;
            let lookup = crate::profiles::Lookup::parse(ServerContext::default(), &cfgs)?;
            let bridges: Vec<_> = crate::reservations::profile_networks(&cfgs, &lookup)
                .into_iter()
                .filter_map(|profile| profile.address)
                .map(|net| LanAddr {
                    addr: net.addr(),
                    prefix: net.prefix_len(),
                })
                .collect();
            Ok((bridges, crate::profiles::get_lan_ip(&cfgs)))
        })
        .await?;
        if configured.iter().any(|bridge| bridge.contains(peer)) {
            return Ok(ui_fallback_admits(peer, &configured, admin));
        }
        let live = read_lan_addrs().await?;
        Ok(ui_fallback_admits(peer, &live, admin))
    }

    /// Seconds remaining on a section's lease, if the daemon is tracking one.
    pub fn lease_remaining(&self, section: &str) -> Option<u64> {
        let leases = self.leases.lock().unwrap();
        leases
            .get(section)
            .map(|t| t.saturating_duration_since(Instant::now()).as_secs())
    }

    /// Drop cached authorization results so a toggle change applies immediately.
    pub fn invalidate_clients(&self) {
        self.client_cache.lock().unwrap().clear();
    }

    /// Stop tracking leases for sections removed outside port control.
    pub fn forget_leases(&self, sections: &[String]) {
        let mut leases = self.leases.lock().unwrap();
        for section in sections {
            leases.remove(section);
        }
    }

    fn epoch(&self) -> u32 {
        self.started.elapsed().as_secs() as u32
    }

    fn bump_lease(&self, section: String, lease: Duration) {
        self.leases
            .lock()
            .unwrap()
            .insert(section, Instant::now() + lease);
    }

    fn reload_firewall(&self) {
        crate::published_ports::reload_firewall();
    }

    async fn reload_firewall_wait(&self) -> Result<(), Error> {
        #[cfg(test)]
        return Ok(());
        #[cfg(not(test))]
        crate::published_ports::reload_firewall_wait().await
    }

    async fn prepare_sni(&self) -> Result<(), u8> {
        #[cfg(test)]
        return Ok(());
        #[cfg(not(test))]
        self.sni.prepare().await
    }

    pub(crate) async fn lock_writes(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.write_serial.lock().await
    }

    /// Resolve the requesting IP to an authorized device: a neighbor-table
    /// entry on a LAN bridge, whose MAC holds the permission on that bridge's
    /// profile. `None` = unknown or not authorized.
    async fn authorized_client(&self, peer: Ipv4Addr) -> Option<Client> {
        let (client, standing) = self.client(peer).await?;
        (standing == Standing::Authorized).then_some(client)
    }

    /// The requesting IP's neighbor entry, and what its device may do there.
    /// Both outcomes are cached briefly (PCP clients probe several times per
    /// handshake).
    async fn client(&self, peer: Ipv4Addr) -> Option<(Client, Standing)> {
        {
            let cache = self.client_cache.lock().unwrap();
            if let Some((at, client)) = cache.get(&peer) {
                if at.elapsed() < CLIENT_CACHE_TTL {
                    return client.clone();
                }
            }
        }
        let client = self.resolve_client(peer).await;
        let mut cache = self.client_cache.lock().unwrap();
        // Evict expired entries so spoofed-source floods can't grow the map
        // without bound; live LAN peers re-enter on their next request.
        cache.retain(|_, (at, _)| at.elapsed() < CLIENT_CACHE_TTL);
        cache.insert(peer, (Instant::now(), client.clone()));
        client
    }

    /// Remembers ports a device lacking the permission asked to open.
    fn note_request(&self, mac: String, range: (u16, u16), now: Instant) {
        self.requests
            .lock()
            .unwrap()
            .touch(mac, now)
            .touch(range, now);
    }

    /// Ports each device recently asked to open while lacking the permission,
    /// by uppercase MAC, as sorted port strings.
    pub fn requested_ports(&self, now: Instant) -> HashMap<String, Vec<String>> {
        let requests = self.requests.lock().unwrap();
        requests
            .recent(now)
            .map(|(mac, ranges)| {
                let mut ranges: Vec<_> = ranges.recent(now).map(|(range, _)| *range).collect();
                ranges.sort();
                let ports = ranges
                    .into_iter()
                    .map(|(first, last)| {
                        if first == last {
                            first.to_string()
                        } else {
                            format!("{first}-{last}")
                        }
                    })
                    .collect();
                (mac.clone(), ports)
            })
            .collect()
    }

    pub fn forget_requests(&self, mac: &str) {
        self.requests.lock().unwrap().forget(&mac.to_uppercase());
    }

    async fn resolve_client(&self, peer: Ipv4Addr) -> Option<(Client, Standing)> {
        let neigh = tokio::process::Command::new("ip")
            .args(["neigh", "show"])
            .invoke(ErrorKind::Network.into())
            .await
            .ok()
            .and_then(|out| String::from_utf8(out).ok())?;
        let neighbors = neighbors_of(&neigh, peer);
        if neighbors.is_empty() {
            return None;
        }
        let uci_root = self.uci_root.clone();
        uci_task(move || async move {
            let arena = Arena::new();
            let cfgs = parse_all(&uci_root, &arena, &["dhcp", "network", "startwrt"]).await?;
            Ok(PortPolicy::read(&cfgs)?.client_at(peer, neighbors))
        })
        .await
        .unwrap_or(None)
    }

    /// Drops hostname routes attributed to unauthorized devices.
    /// Unattributed routes expire with their leases.
    pub(crate) async fn reap_unauthorized_sni_routes(&self) {
        let routes = self.sni.snapshot();
        if routes.is_empty() {
            return;
        }
        let uci_root = self.uci_root.clone();
        let lookup = uci_task(move || async move {
            let arena = Arena::new();
            let cfgs = parse_all(&uci_root, &arena, &["dhcp", "network", "startwrt"]).await?;
            let ip_to_mac = ip_to_mac_map(&cfgs["dhcp"]).await?;
            Ok((ip_to_mac, PortPolicy::read(&cfgs)?))
        })
        .await;
        let (ip_to_mac, policy) = match lookup {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("port-control: SNI route ownership lookup failed: {e}");
                return;
            }
        };
        let neighbors = tokio::process::Command::new("ip")
            .args(["neigh", "show"])
            .invoke(ErrorKind::Network.into())
            .await
            .ok()
            .and_then(|out| String::from_utf8(out).ok())
            .map(|neigh| crate::devices::parse_neigh_output(&neigh))
            .unwrap_or_default();
        let owners = route_owners(ip_to_mac, neighbors, &policy);
        let doomed = unauthorized_sni_routes(routes, &owners, &policy);
        if doomed.is_empty() {
            return;
        }
        for route in &doomed {
            tracing::warn!(
                "port-control: dropping SNI route {} on {}:{} -> {}: its device is no longer \
                 authorized",
                route.hostname,
                route.ext_ip,
                route.ext_port,
                route.target
            );
            self.sni.unregister(
                route.ext_ip,
                route.ext_port,
                std::slice::from_ref(&route.hostname),
                route.target,
            );
        }
        {
            let _serial = self.write_serial.lock().await;
            if let Err(e) = self.sync_sni_rules().await {
                tracing::warn!("port-control: reconciling SNI admission failed: {e}");
            }
        }
        let wans: std::collections::BTreeSet<Ipv4Addr> = doomed.iter().map(|r| r.ext_ip).collect();
        for wan in wans {
            self.sync_sni_fallback(wan).await;
        }
    }

    /// The router's WAN IPv4 (via ubus), cached briefly.
    async fn wan_ipv4(&self) -> Option<Ipv4Addr> {
        {
            let cache = self.wan_cache.lock().unwrap();
            if let Some((at, ip)) = *cache {
                if at.elapsed() < WAN_CACHE_TTL {
                    return ip;
                }
            }
        }
        let ip = crate::system::get_wan_ipv4().await.ok().flatten();
        *self.wan_cache.lock().unwrap() = Some((Instant::now(), ip));
        ip
    }

    /// Forces the next WAN lookup to bypass the cache.
    pub fn invalidate_wan(&self) {
        *self.wan_cache.lock().unwrap() = None;
    }

    /// The router's own IPv4 addresses on LAN bridges (`br-*`), cached briefly.
    async fn lan_addrs(&self) -> Arc<Vec<LanAddr>> {
        {
            let cache = self.lan_cache.lock().unwrap();
            if let Some((at, addrs)) = cache.as_ref() {
                if at.elapsed() < LAN_CACHE_TTL {
                    return addrs.clone();
                }
            }
        }
        let addrs = Arc::new(read_lan_addrs().await.unwrap_or_default());
        *self.lan_cache.lock().unwrap() = Some((Instant::now(), addrs.clone()));
        addrs
    }

    /// The router address on the matching bridged subnet.
    async fn lan_addr_for(&self, ip: Ipv4Addr) -> Option<LanAddr> {
        self.lan_addrs()
            .await
            .iter()
            .find(|a| a.contains(ip))
            .cloned()
    }

    /// The IGD address advertised to the peer.
    async fn lan_ip_for(&self, peer: Ipv4Addr) -> Option<Ipv4Addr> {
        self.lan_addr_for(peer).await.map(|a| a.addr)
    }

    /// The prefix length of the matching bridged subnet.
    async fn lan_prefix_for(&self, ip: Ipv4Addr) -> Option<u8> {
        self.lan_addr_for(ip).await.map(|a| a.prefix)
    }

    async fn add_forward_for_kind(
        &self,
        source: SocketAddrV4,
        target: SocketAddrV4,
        count: u16,
        peer: Ipv4Addr,
        lifetime: Option<u32>,
        kind: &'static str,
        transport: TransportProtocol,
    ) -> Result<(), u16> {
        if count == 0
            || source.port().checked_add(count - 1).is_none()
            || target.port().checked_add(count - 1).is_none()
        {
            return Err(IGD_ACTION_FAILED);
        }
        // The forwarding target must be the requesting peer.
        if *target.ip() != peer {
            return Err(IGD_ACTION_FAILED);
        }
        let Some(client) = self.authorized_client(peer).await else {
            return Err(IGD_ACTION_FAILED);
        };
        let _serial = self.write_serial.lock().await;
        let section = section_name(&client.mac, source.port(), transport.into());
        let uci_root = self.uci_root.clone();
        let section_task = section.clone();
        let outcome = uci_task(move || async move {
            apply_forward_uci(
                &uci_root,
                &section_task,
                kind,
                &client.mac,
                Some(&client.iface),
                source,
                target,
                count,
                transport.into(),
            )
            .await
        })
        .await
        .map_err(|e| {
            tracing::warn!("port-control: applying forward failed: {e}");
            IGD_ACTION_FAILED
        })?;
        let lease = lease_for(lifetime);
        match outcome {
            ApplyOutcome::Conflict => Err(IGD_CONFLICT),
            ApplyOutcome::Unchanged => {
                self.bump_lease(section, lease);
                Ok(())
            }
            ApplyOutcome::Written => {
                tracing::info!(
                    "port-control: {kind} forward {}#{count} -> {target} ({section})",
                    source
                );
                self.bump_lease(section, lease);
                self.reload_firewall();
                Ok(())
            }
        }
    }

    /// Remove the client's forwards to `internal_port` (PCP identifies a
    /// mapping by its target; several external ports may forward to it).
    async fn remove_forward_for(
        &self,
        peer: Ipv4Addr,
        internal_port: u16,
        transport: TransportProtocol,
    ) {
        let Some(client) = self.authorized_client(peer).await else {
            return;
        };
        self.remove_client_forwards(&client.mac, Some(client.iface), move |r| {
            if !uci_protocols(&r.proto).contains(&transport) {
                return false;
            }
            r.dest_port
                .as_deref()
                .and_then(parse_port_range)
                .is_some_and(|range| range.0 == internal_port)
        })
        .await;
    }

    /// Remove the client's forward at external port `source` (UPnP identifies
    /// a mapping by its external port). Returns whether one was removed.
    async fn remove_by_source(
        &self,
        source: SocketAddrV4,
        peer: Ipv4Addr,
        transport: TransportProtocol,
    ) -> bool {
        let Some(client) = self.authorized_client(peer).await else {
            return false;
        };
        let external_port = source.port();
        self.remove_client_forwards(&client.mac, Some(client.iface), move |r| {
            if !uci_protocols(&r.proto).contains(&transport) {
                return false;
            }
            r.src_dport
                .as_deref()
                .and_then(parse_port_range)
                .is_some_and(|range| range.0 == external_port)
        })
        .await
            > 0
    }

    /// Remove the auto-forward sections owned by `mac` whose redirect matches
    /// `matches`, dropping their leases. With a requesting device's L3 device,
    /// only its own profile's sections; an unresolvable one removes none.
    /// Returns how many were removed.
    async fn remove_client_forwards(
        &self,
        mac: &str,
        on: Option<String>,
        matches: impl Fn(&FirewallRedirect) -> bool + Send + 'static,
    ) -> usize {
        let _serial = self.write_serial.lock().await;
        let uci_root = self.uci_root.clone();
        let mac = mac.to_string();
        let removed: Vec<String> = uci_task(move || async move {
            let arena = Arena::new();
            let cfgs = parse_all(&uci_root, &arena, &["firewall", "startwrt"]).await?;
            let zone = match on {
                Some(device) => match crate::published_ports::zone_for_arp_iface(&cfgs, &device) {
                    Some(zone) => Some(zone),
                    None => return Ok(Vec::new()),
                },
                None => None,
            };
            let names: Vec<String> = cfgs["firewall"]
                .sections
                .iter()
                .filter_map(|sec| {
                    let r = sec.get::<FirewallRedirect>().ok()?;
                    r._apf_label.as_ref()?;
                    if !r
                        ._apf_mac
                        .as_deref()
                        .is_some_and(|m| m.eq_ignore_ascii_case(&mac))
                    {
                        return None;
                    }
                    if zone
                        .as_ref()
                        .is_some_and(|zone| r.dest.as_ref() != Some(zone))
                    {
                        return None;
                    }
                    if !matches(&r) {
                        return None;
                    }
                    sec.name().map(|n| n.to_string())
                })
                .collect();
            if names.is_empty() {
                return Ok(names);
            }
            remove_auto_sections(&uci_root, &names).await?;
            Ok(names)
        })
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("port-control: removing forward failed: {e}");
            Vec::new()
        });
        if !removed.is_empty() {
            tracing::info!("port-control: removed forward(s) {removed:?}");
            self.forget_leases(&removed);
            self.reload_firewall();
        }
        removed.len()
    }

    /// One sweep: grant a grace lease to any auto section the daemon isn't
    /// tracking yet (boot, external edit), drop lease entries for vanished
    /// sections, and collect sections whose lease has expired. Holds the write
    /// lock throughout, so a renewal either lands before the expiry decision or
    /// re-creates its section afterwards — it can never be granted and then
    /// collected by the same sweep.
    /// The auto forwards pointing at `peer`, as IGD mapping entries. Each
    /// forward opens both transports, so it reports as one TCP and one UDP
    /// entry — a client asks about a single protocol at a time and must find
    /// the mapping it just made.
    async fn forwards_for(&self, peer: Ipv4Addr) -> Vec<MappingEntry> {
        let uci_root = self.uci_root.clone();
        let target = peer.to_string();
        let found: Vec<(String, u16, u16, u16, String, Vec<TransportProtocol>)> =
            uci_task(move || async move {
                let arena = Arena::new();
                let cfgs = parse_all(&uci_root, &arena, &["firewall"]).await?;
                Ok(cfgs["firewall"]
                    .sections
                    .iter()
                    .filter_map(|sec| {
                        let r = sec.get::<FirewallRedirect>().ok()?;
                        let kind = r._apf_label?;
                        if r.dest_ip.as_deref() != Some(target.as_str()) {
                            return None;
                        }
                        let (external, external_end) =
                            r.src_dport.as_deref().and_then(parse_port_range)?;
                        let internal = r.dest_port.as_deref().and_then(parse_port_range)?.0;
                        Some((
                            sec.name()?.to_string(),
                            external,
                            external_end,
                            internal,
                            kind,
                            uci_protocols(&r.proto),
                        ))
                    })
                    .collect())
            })
            .await
            .unwrap_or_else(|e| {
                tracing::warn!("port-control: listing forwards failed: {e}");
                Vec::new()
            });

        let now = Instant::now();
        let leases = self.leases.lock().unwrap();
        found
            .into_iter()
            .flat_map(
                |(section, external_port, external_end, internal_port, kind, protocols)| {
                    // An untracked section (fresh boot) reports 0 = permanent
                    // rather than "already expired".
                    let lease_seconds = leases
                        .get(&section)
                        .map(|t| t.saturating_duration_since(now).as_secs() as u32)
                        .unwrap_or(0);
                    (external_port..=external_end).flat_map(move |port| {
                        let protocols = protocols.clone();
                        let kind = kind.clone();
                        protocols.into_iter().map(move |protocol| MappingEntry {
                            external_port: port,
                            internal: SocketAddrV4::new(
                                peer,
                                internal_port + (port - external_port),
                            ),
                            protocol: protocol.igd_name(),
                            description: format!("Automatic port use ({kind})"),
                            lease_seconds,
                        })
                    })
                },
            )
            .collect()
    }

    async fn sweep(&self) -> Result<(), Error> {
        let _serial = self.write_serial.lock().await;
        let uci_root = self.uci_root.clone();
        let (sections, reserved, policy) = uci_task(move || async move {
            let arena = Arena::new();
            let cfgs = parse_all(
                &uci_root,
                &arena,
                &["firewall", "dhcp", "network", "startwrt"],
            )
            .await?;
            let sections: Vec<AutoSection> = cfgs["firewall"]
                .sections
                .iter()
                .filter_map(|sec| {
                    let r = sec.get::<FirewallRedirect>().ok()?;
                    r._apf_label.as_ref()?;
                    Some(AutoSection {
                        name: sec.name().map(|n| n.to_string())?,
                        mac: r._apf_mac.map(|m| m.to_uppercase()),
                        dest_ip: r.dest_ip,
                    })
                })
                .collect();
            // Statically reserved addresses can't be handed to anyone else, so
            // they pin a forward even with no lease on file.
            let reserved: HashMap<String, Vec<String>> =
                crate::reservations::reservations_by_mac(&cfgs["dhcp"])
                    .into_iter()
                    .map(|(mac, ips)| (mac, ips.iter().map(|ip| ip.to_string()).collect()))
                    .collect();
            let policy = PortPolicy::read(&cfgs)
                .inspect_err(|e| {
                    tracing::warn!("port-control: reading forward permissions failed: {e}")
                })
                .ok();
            Ok((sections, reserved, policy))
        })
        .await?;

        let now = Instant::now();
        let expired: Vec<String> = {
            let mut leases = self.leases.lock().unwrap();
            leases.retain(|k, _| sections.iter().any(|s| &s.name == k));
            let mut expired = Vec::new();
            for section in &sections {
                match leases.get(&section.name) {
                    None => {
                        leases.insert(section.name.clone(), now + GRACE_LEASE);
                    }
                    Some(t) if *t <= now => expired.push(section.name.clone()),
                    Some(_) => {}
                }
            }
            expired
        };

        // A forward is only meaningful while the device still holds the address
        // it points at. Renewals re-resolve that address, but a client that
        // asked for a permanent mapping never renews — so bind the forward to
        // the DHCP assignment directly, per RFC 6887 §15 and the RFC 6970 §5.10
        // requirement to drop mappings when an internal address is released.
        // Without lease files we can't tell "no lease" from "unreadable", so we
        // leave every forward alone rather than guess.
        let mut unbound: Vec<String> = Vec::new();
        if let Some(policy) = &policy {
            if let Some(leases) = crate::devices::current_leases().await {
                unbound = unbound_sections(&sections, &reserved, &leases, &policy.networks);
            }
            unbound.extend(unauthorized_sections(&sections, policy));
        }
        unbound.sort();
        unbound.dedup();
        unbound.retain(|name| !expired.contains(name));

        if expired.is_empty() && unbound.is_empty() {
            return Ok(());
        }
        if !expired.is_empty() {
            tracing::info!("port-control: expiring stale auto forward(s): {expired:?}");
        }
        if !unbound.is_empty() {
            tracing::info!(
                "port-control: removing auto forward(s) whose device no longer holds the \
                 address or the permission on that address's profile: {unbound:?}"
            );
        }

        let doomed: Vec<String> = expired.into_iter().chain(unbound).collect();
        let uci_root = self.uci_root.clone();
        let names = doomed.clone();
        let removed =
            uci_task(move || async move { remove_auto_sections(&uci_root, &names).await }).await?;
        self.forget_leases(&doomed);
        if removed > 0 {
            self.reload_firewall();
        }
        Ok(())
    }

    /// Refuses a grant unless its listener and WAN admission both succeed.
    async fn add_sni_route(
        &self,
        source: SocketAddrV4,
        target: SocketAddrV4,
        hostnames: &[String],
        lifetime: Option<u32>,
    ) -> Result<(), u8> {
        let _serial = self.write_serial.lock().await;
        self.prepare_sni().await?;
        let source =
            SocketAddrV4::new(self.wan_ipv4().await.unwrap_or(*source.ip()), source.port());
        let port = source.port();
        let uci_root = self.uci_root.clone();
        let conflicts = uci_task(move || async move {
            let arena = Arena::new();
            let cfgs = parse_all(&uci_root, &arena, &["firewall"]).await?;
            Ok(sni_port_conflicts(&cfgs["firewall"], port))
        })
        .await
        .map_err(|e| {
            tracing::warn!("port-control: SNI conflict scan failed: {e}");
            RESULT_NO_RESOURCES
        })?;
        if conflicts {
            return Err(RESULT_HOSTNAME_TAKEN);
        }

        let registration =
            self.sni
                .register_transaction(*source.ip(), port, hostnames, target, lifetime)?;

        if let Err(e) = self.sync_sni_rules().await {
            self.sni.rollback(registration);
            if let Err(rollback) = self.sync_sni_rules().await {
                tracing::warn!("port-control: rolling back SNI admission failed: {rollback}");
            }
            tracing::warn!("port-control: SNI admission failed: {e}");
            return Err(RESULT_NO_RESOURCES);
        }

        tracing::info!(
            "port-control: SNI route(s) {hostnames:?} on {source} -> {target} \
             (lease {lifetime:?}s)"
        );
        self.sync_sni_fallback(*source.ip()).await;
        Ok(())
    }

    async fn remove_sni_route(
        &self,
        source: SocketAddrV4,
        target: SocketAddrV4,
        hostnames: &[String],
    ) {
        let _serial = self.write_serial.lock().await;
        let routes: Vec<_> = self
            .sni
            .snapshot()
            .into_iter()
            .filter(|route| {
                route.ext_port == source.port()
                    && route.target == target
                    && hostnames.contains(&route.hostname)
            })
            .collect();
        for route in routes {
            self.sni.unregister(
                route.ext_ip,
                route.ext_port,
                std::slice::from_ref(&route.hostname),
                target,
            );
        }
        if let Err(e) = self.sync_sni_rules().await {
            tracing::warn!("port-control: reconciling SNI admission failed: {e}");
        }
        self.sync_sni_fallback(*source.ip()).await;
    }

    async fn remove_sni_routes_for_ips(&self, ips: &[String]) {
        if ips.is_empty() {
            return;
        }
        let routes: Vec<SniRoute> = self
            .sni
            .snapshot()
            .into_iter()
            .filter(|route| ips.iter().any(|ip| ip == &route.target.ip().to_string()))
            .collect();
        if routes.is_empty() {
            return;
        }
        let _serial = self.write_serial.lock().await;
        for route in &routes {
            self.sni.unregister(
                route.ext_ip,
                route.ext_port,
                std::slice::from_ref(&route.hostname),
                route.target,
            );
        }
        if let Err(e) = self.sync_sni_rules().await {
            tracing::warn!("port-control: reconciling SNI admission failed: {e}");
        }
        let wans: std::collections::BTreeSet<Ipv4Addr> =
            routes.iter().map(|route| route.ext_ip).collect();
        for wan in wans {
            self.sync_sni_fallback(wan).await;
        }
    }

    pub(crate) async fn displace_sni_routes(&self, ranges: &[(u16, u16)]) {
        let routes: Vec<SniRoute> = self
            .sni
            .snapshot()
            .into_iter()
            .filter(|route| {
                ranges
                    .iter()
                    .any(|range| ranges_overlap(*range, (route.ext_port, route.ext_port)))
            })
            .collect();
        if routes.is_empty() {
            return;
        }
        let _serial = self.write_serial.lock().await;
        for route in &routes {
            self.sni.unregister(
                route.ext_ip,
                route.ext_port,
                std::slice::from_ref(&route.hostname),
                route.target,
            );
        }
        if let Err(e) = self.sync_sni_rules().await {
            tracing::warn!("port-control: reconciling SNI admission failed: {e}");
        }
        let wans: std::collections::BTreeSet<Ipv4Addr> =
            routes.iter().map(|route| route.ext_ip).collect();
        for wan in wans {
            self.sync_sni_fallback(wan).await;
        }
    }

    /// The receiving end of the Remote Access fallback; yields it once.
    pub fn take_ui_handoff(&self) -> Option<LocalHandoff> {
        self.ui_handoff.lock().unwrap().take()
    }

    /// Mirrors Remote Access source policy for unknown SNI on port 443.
    pub(crate) async fn sync_sni_fallback(&self, wan: Ipv4Addr) {
        let has_443 = self
            .sni
            .snapshot()
            .iter()
            .any(|r| r.ext_port == 443 && r.ext_ip == wan);
        let mode = {
            let uci_root = self.uci_root.clone();
            uci_task(move || async move {
                let arena = Arena::new();
                let cfgs = parse_all(&uci_root, &arena, &["startwrt"]).await?;
                Ok(crate::system::preferences(&cfgs["startwrt"])?.remote_access)
            })
            .await
        };
        let source = match mode.as_ref() {
            Ok(mode) => remote_access_fallback_source(Ok(mode), wan),
            Err(e) => {
                tracing::warn!("port-control: reading Remote Access preference failed: {e}");
                remote_access_fallback_source(Err(()), wan)
            }
        };
        match (has_443, source) {
            (true, Some(source)) => {
                if let Err(code) =
                    self.sni
                        .register_local_fallback(wan, 443, self.ui.clone(), source)
                {
                    tracing::warn!("port-control: remote-access fallback on 443 refused ({code})");
                }
            }
            _ => self.sni.unregister_local_fallback(wan, 443, &self.ui),
        }
    }

    /// Reconciles WAN admission against the demux's live ports and the redirect.
    async fn sync_sni_rules(&self) -> Result<(), Error> {
        self.sync_sni_rules_inner(true).await
    }

    /// Assumes `write_serial` is held.
    async fn sync_sni_rules_inner(&self, reload: bool) -> Result<(), Error> {
        let routes = self.sni.snapshot();
        let mut want = std::collections::BTreeMap::new();
        for route in &routes {
            want.entry(route.ext_port).or_insert(route.ext_ip);
        }
        let uci_root = self.uci_root.clone();
        let redirect = uci_task(move || async move {
            let arena = Arena::new();
            let cfgs = parse_all(&uci_root, &arena, &["firewall"]).await?;
            Ok(crate::http_redirect::desired(&cfgs["firewall"], &routes))
        })
        .await?;
        let scope = if redirect {
            self.wan_ipv4().await
        } else {
            None
        };
        // The gate opens before the rule is written.
        if redirect {
            crate::http_redirect::set_admitted(true);
        }
        if let Some(wan) = scope {
            want.insert(crate::http_redirect::HTTP_PORT, wan);
        }
        self.sync_sni_rules_to(want, scope.is_some(), reload)
            .await?;
        // The gate shuts after the reload that removes the rule.
        if !redirect && reload {
            crate::http_redirect::set_admitted(false);
        }
        Ok(())
    }

    /// The caller reloads the firewall.
    pub(crate) async fn sync_sni_rules_before_reload(&self) {
        let _serial = self.write_serial.lock().await;
        if let Err(e) = self.sync_sni_rules_inner(false).await {
            tracing::warn!("port-control: reconciling SNI admission failed: {e}");
        }
    }

    async fn sync_sni_rules_to(
        &self,
        want: std::collections::BTreeMap<u16, Ipv4Addr>,
        redirect: bool,
        reload: bool,
    ) -> Result<(), Error> {
        let uci_root = self.uci_root.clone();
        if uci_task(move || async move { reconcile_sni_rules_uci(&uci_root, want, redirect).await })
            .await?
            && reload
        {
            self.reload_firewall_wait().await?;
        }
        Ok(())
    }

    /// Re-keys routes and reconciles WAN admission.
    async fn sni_maintain(&self) {
        crate::http_redirect::refresh_addrs().await;
        self.reap_unauthorized_sni_routes().await;
        let wan = self.wan_ipv4().await;
        let _serial = self.write_serial.lock().await;
        if let Some(ip) = wan {
            if self.sni.snapshot().iter().any(|r| r.ext_ip != ip) {
                tracing::info!("port-control: re-keying SNI routes onto WAN address {ip}");
                self.sni.rekey_ipv4(ip);
            }
        }
        if let Err(e) = self.sync_sni_rules().await {
            tracing::warn!("port-control: reconciling SNI admission failed: {e}");
        }
        if let Some(ip) = wan {
            self.sync_sni_fallback(ip).await;
        }
    }
}

/// Reconciles live ports so reordered callbacks remain idempotent.
async fn on_sni_change(pc: Arc<PortControl>, port: u16, active: bool) {
    tracing::debug!(
        "port-control: SNI listener on port {port} {}",
        if active { "started" } else { "stopped" }
    );
    let _serial = pc.write_serial.lock().await;
    if let Err(e) = pc.sync_sni_rules().await {
        tracing::warn!("port-control: reconciling SNI admission failed: {e}");
    }
}

/// Which interface a request physically arrived on, for the arrival-interface
/// (reverse-path) check. PCP rides unauthenticated UDP, so a device on one LAN
/// bridge can present a *different* bridge's device address as its source and
/// open that device's ports (a cross-segment spoof). Requiring the datagram to
/// have arrived on the same interface the neighbor table places the claimed
/// source on closes that case. UPnP is TCP — the handshake already proves the
/// source — so it is [`Arrival::Unchecked`]. The same-segment case (attacker and
/// victim on one bridge) is unaffected and unsolvable without L2 source guard.
#[derive(Clone, Copy)]
enum Arrival {
    /// TCP-proven (UPnP): no L2 check applies.
    Unchecked,
    /// PCP: the datagram arrived on this interface index (`IP_PKTINFO`).
    On(u32),
    /// PCP: the arrival interface could not be resolved — fail closed.
    Indeterminate,
}

/// Whether a request that arrived as `arrival` may act as a device the neighbor
/// table currently places on `neigh_iface`. A PCP datagram must have arrived on
/// that same interface; anything else is a cross-segment source spoof and is
/// rejected. Fails closed when either the arrival interface or the neighbor's
/// can't be resolved.
fn arrival_matches(arrival: Arrival, neigh_iface: &str) -> bool {
    match arrival {
        Arrival::Unchecked => true,
        Arrival::On(arrival_idx) => match if_nametoindex(neigh_iface) {
            Ok(idx) if idx == arrival_idx => true,
            Ok(_) => {
                tracing::debug!(
                    "PCP: request arrived on ifindex {arrival_idx} but the claimed device is on \
                     {neigh_iface}; rejecting cross-segment spoof"
                );
                false
            }
            // The neighbor's interface vanished between resolution and now:
            // nothing to validate against, so fail closed.
            Err(e) => {
                tracing::warn!("PCP: cannot resolve ifindex for {neigh_iface} ({e}); rejecting");
                false
            }
        },
        Arrival::Indeterminate => {
            tracing::warn!("PCP: arrival interface undetermined; rejecting (fail-closed)");
            false
        }
    }
}

/// Labels forwards by which listener they arrived through — the trait itself
/// can't distinguish a PCP MAP from a UPnP AddPortMapping.
struct Via {
    pc: Arc<PortControl>,
    kind: &'static str,
    /// Interface the request arrived on, for the PCP arrival-interface check.
    arrival: Arrival,
}

impl GatewayBackend for Via {
    async fn add_forward(
        &self,
        source: SocketAddrV4,
        target: SocketAddrV4,
        count: u16,
        peer: Ipv4Addr,
        lifetime: Option<u32>,
        transport: TransportProtocol,
    ) -> Result<(), u16> {
        self.pc
            .add_forward_for_kind(source, target, count, peer, lifetime, self.kind, transport)
            .await
    }

    async fn remove_forward(
        &self,
        peer: Ipv4Addr,
        internal_port: u16,
        transport: TransportProtocol,
    ) {
        self.pc
            .remove_forward_for(peer, internal_port, transport)
            .await
    }

    async fn remove_forward_by_source(
        &self,
        source: SocketAddrV4,
        peer: Ipv4Addr,
        transport: TransportProtocol,
    ) -> bool {
        self.pc.remove_by_source(source, peer, transport).await
    }

    async fn external_ipv4(&self, _peer: Ipv4Addr) -> Option<Ipv4Addr> {
        self.pc.wan_ipv4().await
    }

    async fn is_known_client(&self, peer: Ipv4Addr) -> bool {
        let Some(client) = self.pc.authorized_client(peer).await else {
            return false;
        };
        // A PCP request must have arrived on the interface the neighbor table
        // places its claimed source on; a UPnP request is TCP-proven and skips
        // the check. Gating here means a mismatch falls through the shared
        // core's `handle` as NOT_AUTHORIZED, covering both MAP and lifetime-0
        // delete — nothing reaches `add_forward`/`remove_forward` without it.
        arrival_matches(self.arrival, &client.iface)
    }

    async fn refused_mapping(&self, peer: Ipv4Addr, external_port: u16, count: u16) {
        let Some((client, standing)) = self.pc.client(peer).await else {
            return;
        };
        // A PCP request from off the device's segment is forged.
        if standing != Standing::NotGranted || !arrival_matches(self.arrival, &client.iface) {
            return;
        }
        let last = external_port.saturating_add(count.max(1) - 1);
        self.pc
            .note_request(client.mac, (external_port, last), Instant::now());
    }

    async fn list_forwards(&self, peer: Ipv4Addr) -> Vec<MappingEntry> {
        self.pc.forwards_for(peer).await
    }

    fn sni(&self) -> Option<&Arc<SniDemux>> {
        Some(&self.pc.sni)
    }

    async fn add_sni_forward(
        &self,
        source: SocketAddrV4,
        target: SocketAddrV4,
        hostnames: &[String],
        lifetime: Option<u32>,
    ) -> Result<(), u8> {
        self.pc
            .add_sni_route(source, target, hostnames, lifetime)
            .await
    }

    async fn remove_sni_forward(
        &self,
        source: SocketAddrV4,
        target: SocketAddrV4,
        hostnames: &[String],
    ) {
        self.pc.remove_sni_route(source, target, hostnames).await
    }
}

/// Runs !Send uciedit work on a dedicated current-thread runtime.
pub(crate) async fn uci_task<T, F, Fut>(f: F) -> Result<T, Error>
where
    T: Send + 'static,
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, Error>>,
{
    tokio::task::spawn_blocking(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| Error::new(eyre!("uci runtime: {e}"), ErrorKind::Filesystem))?
            .block_on(f())
    })
    .await
    .map_err(|e| Error::new(eyre!("uci task panicked: {e}"), ErrorKind::Filesystem))?
}

/// fw4 defaults an empty `proto` list to TCP and UDP.
fn uci_protocols(protocols: &[String]) -> Vec<TransportProtocol> {
    if protocols.is_empty()
        || protocols
            .iter()
            .any(|p| p.eq_ignore_ascii_case("all") || p.eq_ignore_ascii_case("tcpudp"))
    {
        return Transport::default().protocols().iter().copied().collect();
    }
    Transport::default()
        .protocols()
        .iter()
        .copied()
        .filter(|p| {
            protocols
                .iter()
                .any(|name| name.eq_ignore_ascii_case(p.as_str()))
        })
        .collect()
}

pub(crate) async fn split_legacy_forwards_uci(
    root: &Path,
) -> Result<Vec<(String, Vec<String>)>, Error> {
    let mut retries = UCI_RETRIES;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(root, &arena, &["firewall"]).await?;
        let mut split = Vec::new();
        let mut redirects = Vec::new();
        for sec in &cfgs["firewall"].sections {
            let Ok(r) = sec.get::<FirewallRedirect>() else {
                continue;
            };
            if r._apf_label.is_none() || uci_protocols(&r.proto).len() != 2 {
                continue;
            }
            let Some(name) = sec.name() else {
                continue;
            };
            let mut names = Vec::new();
            for protocol in Transport::default().protocols() {
                let mut entry = sec.get::<FirewallRedirect>()?;
                let protocol = protocol.as_str();
                entry.proto = vec![protocol.to_string()];
                let key = format!("{name}_{protocol}");
                names.push(key.clone());
                redirects.push((key, entry));
            }
            split.push((name.to_string(), names));
        }
        if split.is_empty() {
            return Ok(split);
        }
        cfgs["firewall"].sections.retain(|s| {
            !split
                .iter()
                .any(|(name, _)| s.name().as_deref() == Some(name.as_str()))
        });
        for (name, redirect) in redirects {
            cfgs["firewall"].append(&redirect, Some(&name))?;
        }
        match dump_all(root, cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
            }
            Err(e) => return Err(e.into()),
            Ok(()) => return Ok(split),
        }
    }
}

/// Stable section key scoped by device, external port, and transport.
fn section_name(mac: &str, external_port: u16, transport: Transport) -> String {
    let base = format!(
        "apf_{}_{}",
        mac.replace(':', "").to_lowercase(),
        external_port
    );
    if transport == Transport::default() {
        base
    } else {
        format!("{base}_{transport}")
    }
}

/// Clamps permanent and short requests to a sweepable finite lease.
fn lease_for(lifetime: Option<u32>) -> Duration {
    lifetime
        .map(|s| Duration::from_secs(u64::from(s)))
        .unwrap_or(MAX_LEASE)
        .max(SWEEP_INTERVAL)
        .min(MAX_LEASE)
}

struct AutoSection {
    name: String,
    mac: Option<String>,
    dest_ip: Option<String>,
}

/// Sections whose tagged owner no longer holds the destination address: its
/// newest lease on the profile of that address, or without one, any of its
/// reservations. A lease on another profile says nothing about this one.
/// Untagged sections are ignored.
fn unbound_sections(
    sections: &[AutoSection],
    reserved: &HashMap<String, Vec<String>>,
    leases: &[crate::devices::DhcpLease],
    networks: &[crate::reservations::ProfileNetwork],
) -> Vec<String> {
    sections
        .iter()
        .filter(|section| {
            let (Some(mac), Some(dest_ip)) = (&section.mac, &section.dest_ip) else {
                return false;
            };
            let Ok(dest) = dest_ip.parse::<Ipv4Addr>() else {
                return true;
            };
            let newest = leases
                .iter()
                .filter(|l| l.mac.eq_ignore_ascii_case(mac))
                .filter(|l| {
                    l.ip.parse()
                        .is_ok_and(|ip| crate::reservations::same_profile(networks, ip, dest))
                })
                .max_by_key(|l| crate::devices::lease_rank(l));
            match newest {
                Some(lease) => lease.ip != *dest_ip,
                None => !reserved.get(mac).is_some_and(|ips| ips.contains(dest_ip)),
            }
        })
        .map(|section| section.name.clone())
        .collect()
}

/// Sections whose tagged owner no longer holds the permission on the profile
/// of the destination address. Untagged sections are ignored.
fn unauthorized_sections(sections: &[AutoSection], policy: &PortPolicy) -> Vec<String> {
    sections
        .iter()
        .filter(|section| {
            let Some(mac) = &section.mac else {
                return false;
            };
            let profile = section
                .dest_ip
                .as_deref()
                .and_then(|ip| ip.parse().ok())
                .and_then(|ip| policy.profile_of(ip));
            policy.standing(mac, profile) != Standing::Authorized
        })
        .map(|section| section.name.clone())
        .collect()
}

enum ApplyOutcome {
    Conflict,
    Unchanged,
    Written,
}

fn desired_redirect(
    kind: &str,
    mac: &str,
    zone: String,
    source: SocketAddrV4,
    target: SocketAddrV4,
    count: u16,
    transport: &Transport,
) -> FirewallRedirect {
    FirewallRedirect {
        name: format!("Automatic port use ({kind})"),
        src: "wan".into(),
        dest: Some(zone),
        target: "DNAT".into(),
        proto: transport
            .protocols()
            .iter()
            .map(|p| p.as_str().to_string())
            .collect(),
        src_dport: Some(range_string(source.port(), count)),
        src_ip: None,
        dest_ip: Some(target.ip().to_string()),
        dest_port: Some(range_string(target.port(), count)),
        enabled: Some("1".into()),
        reflection: None,
        reflection_zone: Vec::new(),
        _pp_id: None,
        _pp_mac: None,
        _apf_label: Some(kind.into()),
        _apf_mac: Some(mac.into()),
        _pp_wan_override: None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ReservedOverlap {
    pub ports: String,
    pub held_by_sni: bool,
}

/// Enabled IPv4 WAN-input rules overlapping the requested ports and transports.
pub(crate) fn wan_reserved_overlaps(
    firewall: &uciedit::Config<'_>,
    want: (u16, u16),
    tcp: bool,
    udp: bool,
) -> Vec<ReservedOverlap> {
    let mut overlaps: Vec<ReservedOverlap> = Vec::new();
    for sec in &firewall.sections {
        let Ok(rule) = sec.get::<FirewallRule>() else {
            continue;
        };
        if rule.target != FirewallTarget::ACCEPT || rule.enabled.as_deref() == Some("0") {
            continue;
        }
        if rule.src != "wan" || rule.dest.is_some() || rule.family.as_deref() == Some("ipv6") {
            continue;
        }
        let protocols = uci_protocols(&rule.proto);
        if !((tcp && protocols.contains(&TransportProtocol::Tcp))
            || (udp && protocols.contains(&TransportProtocol::Udp)))
        {
            continue;
        }
        let Some(spec) = rule.dest_port.as_deref() else {
            continue;
        };
        // The redirect's rule shares the label but is a router service.
        let held_by_sni = rule._apf_label.as_deref() == Some(KIND_SNI)
            && rule.name != crate::http_redirect::RULE_NAME;
        if parse_port_range(spec).is_some_and(|range| ranges_overlap(want, range))
            && !overlaps
                .iter()
                .any(|p| p.ports == spec && p.held_by_sni == held_by_sni)
        {
            overlaps.push(ReservedOverlap {
                ports: spec.to_string(),
                held_by_sni,
            });
        }
    }
    overlaps
}

/// Matches renewals across PCP and UPnP.
fn redirect_matches(existing: &FirewallRedirect, desired: &FirewallRedirect) -> bool {
    existing.proto == desired.proto
        && existing.src_dport == desired.src_dport
        && existing.dest_port == desired.dest_port
        && existing.dest_ip == desired.dest_ip
        && existing.dest == desired.dest
        && existing.enabled == desired.enabled
        && existing._apf_mac.as_deref().map(str::to_uppercase)
            == desired._apf_mac.as_deref().map(str::to_uppercase)
}

#[allow(clippy::too_many_arguments)]
async fn apply_forward_uci(
    uci_root: &Path,
    section: &str,
    kind: &str,
    mac: &str,
    arp_iface: Option<&str>,
    source: SocketAddrV4,
    target: SocketAddrV4,
    count: u16,
    transport: Transport,
) -> Result<ApplyOutcome, Error> {
    let want = (source.port(), source.port() + (count - 1));
    let mut retries = UCI_RETRIES;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(uci_root, &arena, &["firewall", "startwrt"]).await?;
        let zone = arp_iface
            .and_then(|iface| crate::published_ports::zone_for_arp_iface(&cfgs, iface))
            .unwrap_or_else(|| "lan".into());
        let desired = desired_redirect(kind, mac, zone, source, target, count, &transport);

        // Any *other* enabled WAN-ingress DNAT redirect overlapping the
        // requested external range blocks the mapping — manual published ports
        // included. LAN-side DNAT (e.g. the profiles' DNS-Override hijack on
        // port 53) shares no external port space and must not conflict.
        let mut ours: Option<FirewallRedirect> = None;
        for sec in &cfgs["firewall"].sections {
            let Ok(r) = sec.get::<FirewallRedirect>() else {
                continue;
            };
            if r.target != "DNAT" || r.enabled.as_deref() == Some("0") {
                continue;
            }
            if sec.name().as_deref() == Some(section) {
                ours = Some(r);
                continue;
            }
            if r.src != "wan" {
                continue;
            }
            let Some(range) = r.src_dport.as_deref().and_then(parse_port_range) else {
                continue;
            };
            if ranges_overlap(want, range)
                && uci_protocols(&r.proto)
                    .iter()
                    .any(|p| transport.protocols().contains(p))
            {
                return Ok(ApplyOutcome::Conflict);
            }
        }
        // Ports the router answers on itself from the WAN — Remote Access
        // (80/443/22) and the VPN server's listen port — are input-chain
        // ACCEPT *rules*, invisible to the redirect scan above. nftables
        // applies prerouting DNAT before the routing decision, so granting one
        // of these would silently divert the router's own web UI, SSH, or
        // inbound VPN to the requesting device (issue #3451; the manual path
        // surfaces the same collision as a confirmation dialog the user can
        // override — see `published_ports::set`). A protocol client can't be
        // asked, so refuse, as StartTunnel reserves the port its HTTP→HTTPS
        // redirect owns.
        if !wan_reserved_overlaps(
            &cfgs["firewall"],
            want,
            transport.protocols().contains(&TransportProtocol::Tcp),
            transport.protocols().contains(&TransportProtocol::Udp),
        )
        .is_empty()
        {
            return Ok(ApplyOutcome::Conflict);
        }
        if let Some(ours) = &ours {
            // The same device's forward on another profile is not its to take.
            if ours.dest != desired.dest {
                return Ok(ApplyOutcome::Conflict);
            }
            if redirect_matches(ours, &desired) {
                return Ok(ApplyOutcome::Unchanged);
            }
        }

        cfgs["firewall"]
            .sections
            .retain(|s| s.name().as_deref() != Some(section));
        cfgs["firewall"].append(&desired, Some(section))?;
        // Scope this forward's hairpin exactly like a manual published port —
        // and refresh every other projection while the file is open.
        crate::published_ports::sync_hairpin(
            &mut cfgs["firewall"],
            &crate::system::wan_ipv4_addrs(),
        )?;
        match dump_all(uci_root, cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(e) => return Err(e.into()),
            Ok(()) => return Ok(ApplyOutcome::Written),
        }
    }
}

/// Remove the named sections, but only ones actually tagged as auto forwards.
/// Returns how many were removed.
async fn remove_auto_sections(uci_root: &Path, names: &[String]) -> Result<usize, Error> {
    let mut retries = UCI_RETRIES;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(uci_root, &arena, &["firewall"]).await?;
        let mut removed = 0usize;
        cfgs["firewall"].sections.retain(|sec| {
            let is_target = sec
                .name()
                .as_deref()
                .is_some_and(|n| names.iter().any(|x| x == n))
                && sec
                    .get::<FirewallRedirect>()
                    .ok()
                    .is_some_and(|r| r._apf_label.is_some());
            if is_target {
                removed += 1;
            }
            !is_target
        });
        if removed == 0 {
            return Ok(0);
        }
        match dump_all(uci_root, cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(e) => return Err(e.into()),
            Ok(()) => return Ok(removed),
        }
    }
}

fn sni_section_name(port: u16) -> String {
    format!("apf_sni_{port}")
}

/// Admits only the address the port's listener holds. The `SNI` label lets a build
/// without the redirect purge its rule.
fn desired_sni_rule(port: u16, dest: Ipv4Addr, redirect: bool) -> FirewallRule {
    let redirect = redirect && port == crate::http_redirect::HTTP_PORT;
    FirewallRule {
        name: if redirect {
            crate::http_redirect::RULE_NAME.into()
        } else {
            "SNI demux (hostname routes)".into()
        },
        src: "wan".into(),
        proto: vec!["tcp".into()],
        dest_ip: Some(dest.to_string()),
        dest_port: Some(port.to_string()),
        target: FirewallTarget::ACCEPT,
        family: Some("ipv4".into()),
        enabled: Some("1".into()),
        _apf_label: Some(KIND_SNI.into()),
        ..Default::default()
    }
}

/// Mirrors Remote Access firewall source policy.
fn remote_access_fallback_source(mode: Result<&str, ()>, wan: Ipv4Addr) -> Option<FallbackSource> {
    match mode {
        Ok("always") => Some(FallbackSource::Any),
        Ok("behind-nat") if wan.is_private() => Some(FallbackSource::PrivateOnly),
        _ => None,
    }
}

fn protocols_include_tcp(protocols: &[String]) -> bool {
    protocols.is_empty()
        || protocols.iter().any(|protocol| {
            protocol.eq_ignore_ascii_case("tcp")
                || protocol.eq_ignore_ascii_case("all")
                || protocol.eq_ignore_ascii_case("tcpudp")
        })
}

/// An enabled WAN DNAT covering the external TCP port.
pub(crate) fn wan_dnat_covers(firewall: &uciedit::Config<'_>, port: u16) -> bool {
    let want = (port, port);
    firewall
        .sections
        .iter()
        .filter_map(|sec| sec.get::<FirewallRedirect>().ok())
        .any(|r| {
            r.target == "DNAT"
                && r.enabled.as_deref() != Some("0")
                && r.src == "wan"
                && protocols_include_tcp(&r.proto)
                && r.src_dport
                    .as_deref()
                    .and_then(parse_port_range)
                    .is_some_and(|range| ranges_overlap(want, range))
        })
}

/// Whether the TCP port is held by a DNAT or incompatible router service.
fn sni_port_conflicts(firewall: &uciedit::Config<'_>, port: u16) -> bool {
    if port == crate::http_redirect::HTTP_PORT && crate::http_redirect::admission_present(firewall)
    {
        return true;
    }
    if wan_dnat_covers(firewall, port) {
        return true;
    }
    let want = (port, port);
    for sec in &firewall.sections {
        if sec.get::<FirewallRedirect>().is_ok() {
            continue;
        }
        let Ok(rule) = sec.get::<FirewallRule>() else {
            continue;
        };
        if rule._apf_label.as_deref() == Some(KIND_SNI) {
            continue;
        }
        // Remote Access on 443 is served through the SNI fallback.
        if port == 443
            && (rule.name.starts_with(crate::system::REMOTE_RULE_PREFIX)
                || sec
                    .name()
                    .is_some_and(|n| n.starts_with(crate::system::REMOTE_RULE_PREFIX)))
        {
            continue;
        }
        if rule.target != FirewallTarget::ACCEPT || rule.enabled.as_deref() == Some("0") {
            continue;
        }
        if rule.src != "wan" || rule.dest.is_some() || rule.family.as_deref() == Some("ipv6") {
            continue;
        }
        if !protocols_include_tcp(&rule.proto) {
            continue;
        }
        if rule
            .dest_port
            .as_deref()
            .and_then(parse_port_range)
            .is_some_and(|range| ranges_overlap(want, range))
        {
            return true;
        }
    }
    false
}

/// Replaces SNI admission rules with one per requested port and listening address.
/// Returns whether UCI changed.
async fn reconcile_sni_rules_uci(
    uci_root: &Path,
    want: std::collections::BTreeMap<u16, Ipv4Addr>,
    redirect: bool,
) -> Result<bool, Error> {
    let mut retries = UCI_RETRIES;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(uci_root, &arena, &["firewall"]).await?;
        let mut seen: std::collections::BTreeSet<u16> = std::collections::BTreeSet::new();
        let mut changed = false;
        cfgs["firewall"].sections.retain(|sec| {
            let Ok(rule) = sec.get::<FirewallRule>() else {
                return true;
            };
            if rule._apf_label.as_deref() != Some(KIND_SNI) {
                return true;
            }
            let port = rule
                .dest_port
                .as_deref()
                .and_then(parse_port_range)
                .map(|r| r.0);
            let keep = port.is_some_and(|p| {
                want.get(&p).is_some_and(|&dest| {
                    let desired = desired_sni_rule(p, dest, redirect);
                    rule.name == desired.name && rule.dest_ip == desired.dest_ip && seen.insert(p)
                })
            });
            if !keep {
                changed = true;
            }
            keep
        });
        for (&port, &dest) in want.iter().filter(|(p, _)| !seen.contains(p)) {
            cfgs["firewall"].append(
                &desired_sni_rule(port, dest, redirect),
                Some(&sni_section_name(port)),
            )?;
            changed = true;
        }
        changed |= crate::published_ports::sync_hairpin_rules(&mut cfgs["firewall"])?;
        if !changed {
            return Ok(false);
        }
        match dump_all(uci_root, cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(e) => return Err(e.into()),
            Ok(()) => return Ok(true),
        }
    }
}

/// "443" → (443, 443); "1000-1009" → (1000, 1009). None on garbage.
pub(crate) fn parse_port_range(s: &str) -> Option<(u16, u16)> {
    match s.split_once('-') {
        Some((a, b)) => {
            let a: u16 = a.trim().parse().ok()?;
            let b: u16 = b.trim().parse().ok()?;
            (a <= b).then_some((a, b))
        }
        None => {
            let p: u16 = s.trim().parse().ok()?;
            Some((p, p))
        }
    }
}

pub(crate) fn ranges_overlap(a: (u16, u16), b: (u16, u16)) -> bool {
    a.0 <= b.1 && b.0 <= a.1
}

fn range_string(start: u16, count: u16) -> String {
    if count <= 1 {
        start.to_string()
    } else {
        format!("{}-{}", start, start as u32 + count as u32 - 1)
    }
}

fn prefix_mask(prefix: u8) -> u32 {
    if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix.min(32) as u32)
    }
}

/// `(MAC, L3 device)` of every bridge neighbor entry for `peer`.
fn neighbors_of(neigh: &str, peer: Ipv4Addr) -> Vec<(String, String)> {
    let peer = peer.to_string();
    crate::devices::parse_neigh_output(neigh)
        .into_iter()
        .filter(|e| e.ip == peer && e.interface.starts_with("br-"))
        .map(|e| (e.mac, e.interface))
        .collect()
}

/// Address → uppercase MAC of its device: a neighbor entry on the bridge of the
/// profile holding the address, else a lease or reservation.
fn route_owners(
    ip_to_mac: HashMap<String, String>,
    neighbors: Vec<crate::devices::ArpEntry>,
    policy: &PortPolicy,
) -> HashMap<String, String> {
    let mut owners = ip_to_mac;
    for e in neighbors {
        let placed =
            e.ip.parse()
                .is_ok_and(|ip| policy.profile_holding(&e.interface, ip).is_some());
        if placed {
            owners.insert(e.ip, e.mac);
        }
    }
    owners
}

/// Unauthorized routes with identifiable owners, judged on the profile of the
/// target's subnet. Unattributed routes are retained.
fn unauthorized_sni_routes(
    routes: Vec<SniRoute>,
    owners: &HashMap<String, String>,
    policy: &PortPolicy,
) -> Vec<SniRoute> {
    routes
        .into_iter()
        .filter(|route| {
            owners
                .get(&route.target.ip().to_string())
                .is_some_and(|mac| {
                    let profile = policy.profile_of(*route.target.ip());
                    policy.standing(mac, profile) != Standing::Authorized
                })
        })
        .collect()
}

async fn read_lan_addrs() -> Result<Vec<LanAddr>, Error> {
    let out = tokio::process::Command::new("ip")
        .args(["-j", "addr", "show"])
        .invoke(ErrorKind::Network.into())
        .await?;
    parse_lan_addrs(&String::from_utf8_lossy(&out))
}

fn parse_lan_addrs(json: &str) -> Result<Vec<LanAddr>, Error> {
    let parsed = serde_json::from_str::<serde_json::Value>(json)
        .map_err(|e| Error::new(e, ErrorKind::Network))?;
    let interfaces = parsed
        .as_array()
        .ok_or_else(|| Error::new(eyre!("expected an interface list"), ErrorKind::Network))?;
    let mut out = Vec::new();
    for iface in interfaces {
        let Some(name) = iface.get("ifname").and_then(|v| v.as_str()) else {
            continue;
        };
        if !name.starts_with("br-") {
            continue;
        }
        for info in iface
            .get("addr_info")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            if info.get("family").and_then(|v| v.as_str()) != Some("inet") {
                continue;
            }
            let Some(addr) = info
                .get("local")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse().ok())
            else {
                continue;
            };
            let prefix = info.get("prefixlen").and_then(|v| v.as_u64()).unwrap_or(24) as u8;
            out.push(LanAddr { addr, prefix });
        }
    }
    Ok(out)
}

/// Stable UPnP device UDN, derived from the router's root CA (generated once
/// at first boot).
fn device_uuid() -> String {
    let seed = crate::ssl::read_root_ca_pem().unwrap_or_else(|_| "startwrt".into());
    format_uuid(&Sha256::digest(seed.as_bytes()))
}

/// Run all port-control servers for the life of the daemon. Each half
/// self-restarts on error, and each runs in its own supervised task.
pub async fn run(pc: Arc<PortControl>) {
    crate::http_redirect::refresh_addrs().await;
    // In-memory routes do not survive restart.
    {
        let _serial = pc.write_serial.lock().await;
        if let Err(e) = pc.sync_sni_rules().await {
            tracing::warn!("port-control: purging SNI admission failed: {e}");
        }
    }
    tokio::join!(
        supervise("PCP", pc.clone(), run_pcp),
        supervise("IGD", pc.clone(), run_igd),
        supervise("SSDP", pc.clone(), run_ssdp),
        supervise("sweep", pc, run_sweep),
    );
}

/// Run one server for the life of the daemon. Each already retries its own
/// errors internally, so the only way out is a panic — and sharing one task
/// would let that panic take the others with it. Losing the sweep is the
/// case that matters: forwards would stay open with nothing left to close them.
pub(crate) async fn supervise<S, F, Fut>(name: &'static str, state: S, start: F)
where
    S: Clone,
    F: Fn(S) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    loop {
        match tokio::spawn(start(state.clone())).await {
            Ok(()) => return,
            Err(e) => {
                tracing::error!("{name} server panicked ({e}); restarting");
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }
}

async fn run_pcp(pc: Arc<PortControl>) {
    loop {
        if let Err(e) = serve_pcp(&pc).await {
            tracing::warn!("PCP server failed, retrying: {e}");
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }
}

/// Receive one PCP datagram, returning its bytes, sender, and the interface it
/// arrived on (from `IP_PKTINFO`). `Arrival::Indeterminate` when the kernel gave
/// us no usable ifindex, so the caller fails closed rather than skip the check.
async fn recv_pcp(
    socket: &UdpSocket,
    buf: &mut [u8],
) -> std::io::Result<(usize, SocketAddrV4, Arrival)> {
    socket
        .async_io(Interest::READABLE, || {
            let mut iov = [std::io::IoSliceMut::new(&mut *buf)];
            let mut cmsg = nix::cmsg_space!(libc::in_pktinfo);
            let msg = recvmsg::<SockaddrIn>(
                socket.as_raw_fd(),
                &mut iov,
                Some(&mut cmsg),
                MsgFlags::empty(),
            )
            .map_err(std::io::Error::from)?;
            let mut arrival = Arrival::Indeterminate;
            for c in msg.cmsgs()? {
                if let ControlMessageOwned::Ipv4PacketInfo(info) = c {
                    if info.ipi_ifindex != 0 {
                        arrival = Arrival::On(info.ipi_ifindex as u32);
                    }
                }
            }
            let from = msg
                .address
                .map(|a: SockaddrIn| SocketAddrV4::new(a.ip(), a.port()))
                .ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "PCP recvmsg: no source address",
                    )
                })?;
            Ok((msg.bytes, from, arrival))
        })
        .await
}

async fn serve_pcp(pc: &Arc<PortControl>) -> Result<(), Error> {
    let socket = Arc::new(
        UdpSocket::bind((Ipv4Addr::UNSPECIFIED, PCP_PORT))
            .await
            .with_kind(ErrorKind::Network)?,
    );
    // Ask the kernel to attach IP_PKTINFO to each datagram, so `recv_pcp` learns
    // the interface it arrived on — the input to the cross-segment spoof check.
    setsockopt(&*socket, Ipv4PacketInfo, &true)
        .map_err(|e| Error::new(eyre!("IP_PKTINFO: {e}"), ErrorKind::Network))?;
    tracing::info!("PCP server listening on 0.0.0.0:{PCP_PORT}");
    let mut buf = [0u8; 1100];
    loop {
        let (n, from, arrival) = recv_pcp(&socket, &mut buf)
            .await
            .with_kind(ErrorKind::Network)?;
        let peer = *from.ip();
        // The WAN firewall zone already rejects unsolicited input; this guard
        // is defense in depth for the unspecified bind.
        if !peer.is_private() {
            continue;
        }
        // Handle each datagram off the recv loop: a MAP that writes UCI (flash
        // I/O + conflict retries) must not stall every other client's probes.
        // Writers serialize on the PortControl write lock, not the socket.
        let req = buf[..n].to_vec();
        let socket = socket.clone();
        let via = Via {
            pc: pc.clone(),
            kind: KIND_PCP,
            arrival,
        };
        tokio::spawn(async move {
            if let Some(resp) = handle(&via, peer, &req, via.pc.epoch()).await {
                socket.send_to(&resp, from).await.ok();
            }
        });
    }
}

async fn run_igd(pc: Arc<PortControl>) {
    let root_desc: Arc<str> = Arc::from(render_root_desc("StartWRT", &device_uuid()));
    let app = Router::new()
        .route(ROOT_DESC_PATH, {
            let root_desc = root_desc.clone();
            get(move |headers: HeaderMap| serve_static(headers, root_desc.clone(), "text/xml"))
        })
        .route(
            SCPD_PATH,
            get(|headers: HeaderMap| serve_static(headers, Arc::from(SCPD), "text/xml")),
        )
        .route(
            CIF_SCPD_PATH,
            get(|headers: HeaderMap| serve_static(headers, Arc::from(CIF_SCPD), "text/xml")),
        )
        .route(CONTROL_PATH, post(igd_control))
        .with_state(pc);
    loop {
        match tokio::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, IGD_HTTP_PORT)).await {
            Ok(listener) => {
                tracing::info!("UPnP IGD control server listening on 0.0.0.0:{IGD_HTTP_PORT}");
                if let Err(e) = axum::serve(
                    listener,
                    app.clone()
                        .into_make_service_with_connect_info::<SocketAddr>(),
                )
                .await
                {
                    tracing::warn!("UPnP IGD control server exited, retrying: {e}");
                }
            }
            Err(e) => tracing::warn!("UPnP IGD control server bind failed, retrying: {e}"),
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn igd_control(
    State(pc): State<Arc<PortControl>>,
    ConnectInfo(from): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let IpAddr::V4(peer) = from.ip() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !peer.is_private() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let via = Via {
        pc,
        kind: KIND_UPNP,
        // UPnP is TCP: the handshake proves the source address.
        arrival: Arrival::Unchecked,
    };
    handle_control(&via, peer, &headers, &body).await
}

async fn run_ssdp(pc: Arc<PortControl>) {
    loop {
        if let Err(e) = serve_ssdp(&pc).await {
            tracing::warn!("UPnP IGD SSDP responder failed, retrying: {e}");
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }
}

async fn serve_ssdp(pc: &Arc<PortControl>) -> Result<(), Error> {
    let socket = {
        use socket2::{Domain, Protocol, Socket, Type};
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
            .with_kind(ErrorKind::Network)?;
        socket
            .set_reuse_address(true)
            .with_kind(ErrorKind::Network)?;
        socket
            .bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, SSDP_PORT).into())
            .with_kind(ErrorKind::Network)?;
        socket.set_nonblocking(true).with_kind(ErrorKind::Network)?;
        UdpSocket::from_std(socket.into()).with_kind(ErrorKind::Network)?
    };
    tracing::info!("UPnP IGD SSDP responder listening on 0.0.0.0:{SSDP_PORT}");
    let uuid = device_uuid();
    // (Re-)join the SSDP multicast group on every LAN bridge periodically, so
    // bridges created after startup (new profiles/VLANs) are picked up.
    let mut join_tick = tokio::time::interval(Duration::from_secs(60));
    let mut buf = [0u8; 2048];
    loop {
        tokio::select! {
            _ = join_tick.tick() => {
                for a in pc.lan_addrs().await.iter() {
                    // Already-joined groups error; that's fine.
                    let _ = socket.join_multicast_v4(SSDP_MULTICAST, a.addr);
                }
            }
            r = socket.recv_from(&mut buf) => {
                let (n, from) = r.with_kind(ErrorKind::Network)?;
                let Ok(text) = std::str::from_utf8(&buf[..n]) else {
                    continue;
                };
                if !text.starts_with("M-SEARCH") {
                    continue;
                }
                let Some(st) = header_value(text, "st") else {
                    continue;
                };
                if !st_matches(&st) {
                    continue;
                }
                let IpAddr::V4(peer) = from.ip() else {
                    continue;
                };
                if !peer.is_private() {
                    continue;
                }
                // Only announce to authorized devices; everything else sees no
                // IGD on this network.
                if pc.authorized_client(peer).await.is_none() {
                    continue;
                }
                let Some(server_ip) = pc.lan_ip_for(peer).await else {
                    continue;
                };
                let resp = ssdp_response(server_ip, &uuid);
                if let Err(e) = socket.send_to(resp.as_bytes(), from).await {
                    tracing::debug!("UPnP IGD: failed to answer M-SEARCH from {from}: {e}");
                }
            }
        }
    }
}

async fn run_sweep(pc: Arc<PortControl>) {
    let mut tick = tokio::time::interval(SWEEP_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await; // consume the immediate first tick
    loop {
        tick.tick().await;
        if let Err(e) = pc.sweep().await {
            tracing::warn!("port-control sweep failed: {e}");
        }
        pc.sni_maintain().await;
    }
}

/// One automatic port use for the published-ports UI.
#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct AutomaticPortUse {
    /// UCI section name (`apf_<mac>_<extport>`).
    pub id: String,
    /// Which mechanism created it ("PCP", "UPnP", or "SNI").
    pub kind: String,
    pub device_mac: String,
    pub device_name: Option<String>,
    /// Forward target address on the LAN.
    pub internal_ip: Option<String>,
    /// Internal port (or range).
    pub ports: String,
    /// External port (or range) on the WAN.
    pub public_ports: String,
    /// Seconds until the lease expires if not renewed (None when the daemon
    /// isn't tracking it yet, e.g. right after boot).
    pub expires_secs: Option<u64>,
    /// Hostname for an SNI route; absent for plain forwards.
    pub hostname: Option<String>,
}
rpc_toolkit::reflect_ts!(AutomaticPortUse);

/// Display names keyed by uppercase MAC; static UCI names take precedence.
pub(crate) fn device_display_names(
    dhcp: &uciedit::Config<'_>,
) -> Result<HashMap<String, String>, Error> {
    let mut names: HashMap<String, String> = crate::device_names::load_all()
        .into_iter()
        .filter_map(|(mac, cached)| cached.hostname.map(|name| (mac, name)))
        .collect();
    dhcp.each::<DhcpHost, Error>(|_, host| {
        if let Some(name) = host.name.as_ref().filter(|n| !n.is_empty()) {
            names.insert(host.mac.to_uppercase(), name.clone());
        }
    })?;
    Ok(names)
}

/// LAN IPv4 to uppercase MAC; static reservations override live leases.
pub(crate) async fn ip_to_mac_map(
    dhcp: &uciedit::Config<'_>,
) -> Result<HashMap<String, String>, Error> {
    let mut ip_to_mac: HashMap<String, String> = HashMap::new();
    for lease in crate::devices::current_leases().await.unwrap_or_default() {
        ip_to_mac.insert(lease.ip, lease.mac);
    }
    dhcp.each::<DhcpHost, Error>(|_, host| {
        if let Some(ip) = host.ip.clone().filter(|ip| !ip.is_empty()) {
            ip_to_mac.insert(ip, host.mac.to_uppercase());
        }
    })?;
    Ok(ip_to_mac)
}

/// Sorted hostname and device labels for routes overlapping the requested range.
/// Lookup failures produce empty labels.
pub(crate) async fn sni_route_holders(
    dhcp: &uciedit::Config<'_>,
    want: (u16, u16),
) -> (Vec<String>, Vec<String>) {
    let Some(pc) = PORT_CONTROL.get() else {
        return (Vec::new(), Vec::new());
    };
    let names = device_display_names(dhcp).unwrap_or_default();
    let ip_to_mac = ip_to_mac_map(dhcp).await.unwrap_or_default();
    let mut hostnames = Vec::new();
    let mut devices = Vec::new();
    for route in pc.sni.snapshot() {
        if !ranges_overlap(want, (route.ext_port, route.ext_port)) {
            continue;
        }
        if !hostnames.contains(&route.hostname) {
            hostnames.push(route.hostname.clone());
        }
        if let Some(mac) = ip_to_mac.get(&route.target.ip().to_string()) {
            let display = names.get(mac).cloned().unwrap_or_else(|| mac.clone());
            if !devices.contains(&display) {
                devices.push(display);
            }
        }
    }
    hostnames.sort();
    devices.sort();
    (hostnames, devices)
}

#[instrument(skip_all)]
pub async fn auto_list(ctx: ServerContext) -> Result<Vec<AutomaticPortUse>, Error> {
    let uci_root = ctx.uci_root();
    let arena = Arena::new();
    let cfgs = parse_all(&uci_root, &arena, &["firewall", "dhcp"]).await?;

    let names = device_display_names(&cfgs["dhcp"])?;

    let mut out = Vec::new();
    for sec in &cfgs["firewall"].sections {
        let Ok(r) = sec.get::<FirewallRedirect>() else {
            continue;
        };
        let Some(kind) = r._apf_label.clone() else {
            continue;
        };
        let id = sec.name().unwrap_or_default().to_string();
        let device_mac = r._apf_mac.clone().unwrap_or_default().to_uppercase();
        out.push(AutomaticPortUse {
            expires_secs: PORT_CONTROL.get().and_then(|pc| pc.lease_remaining(&id)),
            device_name: names.get(&device_mac).cloned(),
            id,
            kind,
            device_mac,
            internal_ip: r.dest_ip.clone(),
            ports: r.dest_port.clone().unwrap_or_default(),
            public_ports: r.src_dport.clone().unwrap_or_default(),
            hostname: None,
        });
    }

    if let Some(pc) = PORT_CONTROL.get() {
        let ip_to_mac = ip_to_mac_map(&cfgs["dhcp"]).await?;
        for route in pc.sni.snapshot() {
            let target_ip = route.target.ip().to_string();
            let device_mac = ip_to_mac.get(&target_ip).cloned().unwrap_or_default();
            out.push(AutomaticPortUse {
                id: format!("sni_{}_{}", route.ext_port, route.hostname),
                kind: KIND_SNI.into(),
                device_name: names.get(&device_mac).cloned(),
                device_mac,
                internal_ip: Some(target_ip),
                ports: route.target.port().to_string(),
                public_ports: route.ext_port.to_string(),
                expires_secs: route.remaining_secs,
                hostname: Some(route.hostname),
            });
        }
    }
    Ok(out)
}

/// Re-keys live SNI routes after a WAN address change.
#[instrument(skip_all)]
pub async fn wan_changed(ctx: ServerContext) -> Result<Value, Error> {
    if !ctx.effectful() {
        return Ok(Value::Null);
    }
    if let Some(pc) = PORT_CONTROL.get() {
        pc.invalidate_wan();
        pc.sni_maintain().await;
    }
    Ok(Value::Null)
}

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct SetAutoForwardRequest {
    pub mac: String,
    pub allow: bool,
}
rpc_toolkit::reflect_ts!(SetAutoForwardRequest);

/// Changes a device's default-off automatic port-use permission.
#[instrument(skip_all)]
pub async fn set_auto_forward<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(req): DeserializeStdin<SetAutoForwardRequest>,
) -> Result<(), Error> {
    let mac_upper = req.mac.to_uppercase();
    let outcome = permissions::set(&ctx, &req.mac, Permission::AutoForward, req.allow)
        .await
        .inspect_err(|err| {
            crate::activity::log(
                "device",
                "auto-forward",
                false,
                &format!("Failed to update automatic port forwarding for {mac_upper}"),
                Some(&err.to_string()),
            );
        })?;
    let summary = match &outcome {
        permissions::Outcome::Unchanged => return Ok(()),
        permissions::Outcome::Granted(profile) => {
            format!("Enabled automatic port forwarding for {mac_upper} on {profile}")
        }
        permissions::Outcome::Revoked => {
            format!("Disabled automatic port forwarding for {mac_upper}")
        }
    };
    crate::activity::log("device", "auto-forward", true, &summary, None);
    // The write may create a host section that dnsmasq must reload.
    if ctx.effectful() {
        crate::devices::reload_dnsmasq();
    }
    // Forwards opened on a profile the permission no longer names close.
    close_device_forwards(&req.mac, &[]).await;
    if matches!(outcome, permissions::Outcome::Granted(_)) {
        if let Some(pc) = PORT_CONTROL.get() {
            pc.forget_requests(&mac_upper);
        }
    }
    Ok(())
}

/// Revokes a device's automatic forwards and cached authorization.
/// No-op outside daemon mode.
pub(crate) async fn close_device_forwards(mac: &str, known_ips: &[String]) {
    let Some(pc) = PORT_CONTROL.get() else {
        return;
    };
    pc.invalidate_clients();
    pc.remove_client_forwards(mac, None, |_| true).await;
    pc.remove_sni_routes_for_ips(known_ips).await;
    pc.reap_unauthorized_sni_routes().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uci_protocol_lists_share_fw4_defaults_and_normalization() {
        use TransportProtocol::{Tcp, Udp};
        for (raw, expected) in [
            (vec![], vec![Tcp, Udp]),
            (vec!["tcp"], vec![Tcp]),
            (vec!["udp"], vec![Udp]),
            (vec!["uDp", "TcP"], vec![Tcp, Udp]),
            (vec!["ALL"], vec![Tcp, Udp]),
            (vec!["TcpUdp"], vec![Tcp, Udp]),
            (vec!["tcp", "tcp"], vec![Tcp]),
            (vec!["icmp"], vec![]),
        ] {
            let raw: Vec<_> = raw.into_iter().map(str::to_owned).collect();
            assert_eq!(uci_protocols(&raw), expected, "{raw:?}");
        }
    }

    #[tokio::test]
    async fn protocol_mappings_coexist_and_remove_independently() {
        let dir = temp_root("");
        let mac = "AA:BB:CC:DD:EE:FF";
        let source = "203.0.113.7:9100".parse().unwrap();
        let target = "192.168.1.50:9200".parse().unwrap();
        for transport in [Transport::tcp(), Transport::udp()] {
            let outcome = apply_forward_uci(
                dir.path(),
                &section_name(mac, 9100, transport.clone()),
                KIND_PCP,
                mac,
                Some("br-lan"),
                source,
                target,
                2,
                transport,
            )
            .await
            .unwrap();
            assert!(matches!(outcome, ApplyOutcome::Written));
        }
        let pc = PortControl::new(dir.path().to_path_buf());
        let tcp_key = section_name(mac, 9100, Transport::tcp());
        let udp_key = section_name(mac, 9100, Transport::udp());
        pc.bump_lease(tcp_key.clone(), MAX_LEASE);
        pc.bump_lease(udp_key.clone(), MAX_LEASE);
        let udp_expiry = pc.leases.lock().unwrap()[&udp_key];
        pc.bump_lease(tcp_key.clone(), Duration::from_secs(60));
        assert_eq!(pc.leases.lock().unwrap()[&udp_key], udp_expiry);
        let removed = pc
            .remove_client_forwards(mac, None, |r| {
                uci_protocols(&r.proto).contains(&TransportProtocol::Tcp)
            })
            .await;
        assert_eq!(removed, 1);
        assert!(!pc.leases.lock().unwrap().contains_key(&tcp_key));
        assert_eq!(pc.leases.lock().unwrap()[&udp_key], udp_expiry);
        let entries = pc.forwards_for(*target.ip()).await;
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().all(|entry| entry.protocol == "UDP"));
        assert_eq!(entries[1].internal.port(), 9201);
    }

    #[tokio::test]
    async fn legacy_dual_transport_sections_migrate_idempotently() {
        let dir = temp_root("");
        let mac = "AA:BB:CC:DD:EE:FF";
        let source = "203.0.113.7:9100".parse().unwrap();
        let target = "192.168.1.50:9200".parse().unwrap();
        apply_forward_uci(
            dir.path(),
            &section_name(mac, 9100, Transport::default()),
            KIND_PCP,
            mac,
            Some("br-lan"),
            source,
            target,
            2,
            Transport::default(),
        )
        .await
        .unwrap();
        assert_eq!(
            split_legacy_forwards_uci(dir.path()).await.unwrap().len(),
            1
        );
        assert!(split_legacy_forwards_uci(dir.path())
            .await
            .unwrap()
            .is_empty());
        let pc = PortControl::new(dir.path().to_path_buf());
        let entries = pc.forwards_for(*target.ip()).await;
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry.protocol == "TCP")
                .count(),
            2
        );
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry.protocol == "UDP")
                .count(),
            2
        );
    }

    const ADMISSION_80: &str = "option _apf_label 'SNI'";

    fn admitted(firewall: &str) -> bool {
        firewall
            .split("config ")
            .any(|sec| sec.contains("apf_sni_80") && sec.contains(ADMISSION_80))
    }

    const WAN: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 7);

    fn with_wan(pc: Arc<PortControl>, wan: Option<Ipv4Addr>) -> Arc<PortControl> {
        *pc.wan_cache.lock().unwrap() = Some((Instant::now(), wan));
        pc
    }

    #[tokio::test]
    async fn the_redirect_follows_wan_443() {
        let dir = temp_root("");
        let pc = with_wan(PortControl::new(dir.path().to_path_buf()), Some(WAN));
        let firewall = || std::fs::read_to_string(dir.path().join("firewall")).unwrap();

        pc.sync_sni_rules().await.unwrap();
        assert!(!admitted(&firewall()), "nothing published on 443");

        std::fs::write(dir.path().join("firewall"), MANUAL_FW).unwrap();
        pc.sync_sni_rules().await.unwrap();
        let written = firewall();
        assert!(admitted(&written), "manual 443 forward: {written}");
        assert!(
            written.contains("option dest_ip '203.0.113.7'"),
            "{written}"
        );
        assert!(written.contains("config redirect 'pp_a'"), "{written}");

        pc.sync_sni_rules().await.unwrap();
        assert_eq!(firewall(), written, "a settled rule rewrites nothing");

        // 443 unpublished, the rule still on disk.
        std::fs::write(
            dir.path().join("firewall"),
            written.replace("option src_dport '443'", "option src_dport '8443'"),
        )
        .unwrap();
        pc.sync_sni_rules().await.unwrap();
        let cleared = firewall();
        assert!(
            !admitted(&cleared),
            "withdrawn once 443 returns to the router"
        );
        assert!(cleared.contains("config redirect 'pp_a'"), "{cleared}");
    }

    #[tokio::test]
    async fn the_redirects_rule_follows_the_wan_address() {
        let dir = temp_root(MANUAL_FW);
        let pc = with_wan(PortControl::new(dir.path().to_path_buf()), Some(WAN));
        let firewall = || std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        pc.sync_sni_rules().await.unwrap();
        assert!(firewall().contains("option dest_ip '203.0.113.7'"));

        *pc.wan_cache.lock().unwrap() =
            Some((Instant::now(), Some(Ipv4Addr::new(198, 51, 100, 4))));
        pc.sync_sni_rules().await.unwrap();
        let written = firewall();
        assert!(
            written.contains("option dest_ip '198.51.100.4'"),
            "{written}"
        );
        assert!(!written.contains("203.0.113.7"), "{written}");
        assert_eq!(written.matches("apf_sni_80").count(), 1);

        *pc.wan_cache.lock().unwrap() = Some((Instant::now(), None));
        pc.sync_sni_rules().await.unwrap();
        assert!(!admitted(&firewall()), "no WAN address, no rule");
    }

    #[tokio::test]
    async fn the_redirect_yields_to_a_manual_80_rule() {
        let on_80 = MANUAL_FW.replace("pp_a", "pp_b").replace("'443'", "'80'");
        let dir = temp_root(&format!("{MANUAL_FW}\n{on_80}"));
        let pc = with_wan(PortControl::new(dir.path().to_path_buf()), Some(WAN));
        pc.sync_sni_rules().await.unwrap();
        let written = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(!admitted(&written), "{written}");
        assert!(written.contains("'pp_b'"), "{written}");
    }

    #[tokio::test]
    async fn sni_maintain_leaves_a_settled_rule_alone() {
        let dir = temp_root(MANUAL_FW);
        let pc = PortControl::new(dir.path().to_path_buf());
        *pc.wan_cache.lock().unwrap() = Some((Instant::now(), Some(Ipv4Addr::new(203, 0, 113, 7))));
        pc.sni_maintain().await;
        let written = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(admitted(&written), "{written}");
        pc.sni_maintain().await;
        assert_eq!(
            std::fs::read_to_string(dir.path().join("firewall")).unwrap(),
            written,
            "maintenance must not rewrite a settled rule"
        );
    }

    #[tokio::test]
    async fn a_build_without_the_redirect_purges_its_rule() {
        let dir = temp_root(MANUAL_FW);
        let pc = with_wan(PortControl::new(dir.path().to_path_buf()), Some(WAN));
        pc.sync_sni_rules().await.unwrap();
        assert!(admitted(
            &std::fs::read_to_string(dir.path().join("firewall")).unwrap()
        ));

        // What an older `sync_sni_rules` asks for: the demux's ports alone.
        let _serial = pc.write_serial.lock().await;
        pc.sync_sni_rules_to(Default::default(), false, false)
            .await
            .unwrap();
        let written = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(!written.contains("apf_sni_80"), "{written}");
    }

    #[tokio::test]
    async fn the_redirect_reserves_port_80() {
        let dir = temp_root(MANUAL_FW);
        let pc = with_wan(PortControl::new(dir.path().to_path_buf()), Some(WAN));
        pc.sync_sni_rules().await.unwrap();
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["firewall"]).await.unwrap();
        assert!(sni_port_conflicts(&cfgs["firewall"], 80));
        // Reported as a router service.
        assert!(
            wan_reserved_overlaps(&cfgs["firewall"], (80, 80), true, false)
                .iter()
                .all(|overlap| !overlap.held_by_sni)
        );
    }

    #[tokio::test]
    async fn the_redirects_rule_is_a_router_service() {
        let dir = temp_root("");
        reconcile_sni_rules_uci(
            dir.path(),
            [(crate::http_redirect::HTTP_PORT, WAN), (443, WAN)]
                .into_iter()
                .collect(),
            true,
        )
        .await
        .unwrap();
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["firewall"]).await.unwrap();
        assert!(
            wan_reserved_overlaps(&cfgs["firewall"], (80, 80), true, false)
                .iter()
                .all(|overlap| !overlap.held_by_sni)
        );
        assert!(
            wan_reserved_overlaps(&cfgs["firewall"], (443, 443), true, false)
                .iter()
                .any(|overlap| overlap.held_by_sni)
        );
    }

    #[tokio::test]
    async fn a_hostname_route_on_80_keeps_its_port() {
        let dir = temp_root("");
        reconcile_sni_rules_uci(
            dir.path(),
            [(crate::http_redirect::HTTP_PORT, WAN)]
                .into_iter()
                .collect(),
            false,
        )
        .await
        .unwrap();
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["firewall"]).await.unwrap();
        assert!(!sni_port_conflicts(&cfgs["firewall"], 80));
        assert!(
            wan_reserved_overlaps(&cfgs["firewall"], (80, 80), true, false)
                .iter()
                .all(|overlap| overlap.held_by_sni)
        );
    }

    #[tokio::test]
    async fn port_80_changing_hands_rewrites_its_rule() {
        let dir = temp_root("");
        let want: std::collections::BTreeMap<u16, Ipv4Addr> =
            [(crate::http_redirect::HTTP_PORT, WAN)]
                .into_iter()
                .collect();
        let firewall = || std::fs::read_to_string(dir.path().join("firewall")).unwrap();

        assert!(reconcile_sni_rules_uci(dir.path(), want.clone(), false)
            .await
            .unwrap());
        assert!(!firewall().contains(crate::http_redirect::RULE_NAME));
        assert!(reconcile_sni_rules_uci(dir.path(), want.clone(), true)
            .await
            .unwrap());
        assert!(firewall().contains(crate::http_redirect::RULE_NAME));
        assert_eq!(firewall().matches("apf_sni_80").count(), 1);
        assert!(!reconcile_sni_rules_uci(dir.path(), want, true)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn a_hostname_routes_rule_admits_only_its_listening_address() {
        let dir = temp_root(
            "config rule 'apf_sni_443'\n\
             \toption name 'SNI demux (hostname routes)'\n\
             \toption src 'wan'\n\
             \tlist proto 'tcp'\n\
             \toption dest_port '443'\n\
             \toption target 'ACCEPT'\n\
             \toption family 'ipv4'\n\
             \toption enabled '1'\n\
             \toption _apf_label 'SNI'\n",
        );
        let firewall = || std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        let want = |listening: Ipv4Addr| -> std::collections::BTreeMap<u16, Ipv4Addr> {
            [(443, listening)].into_iter().collect()
        };

        assert!(reconcile_sni_rules_uci(dir.path(), want(WAN), false)
            .await
            .unwrap());
        assert!(
            firewall().contains("option dest_ip '203.0.113.7'"),
            "{}",
            firewall()
        );
        assert_eq!(firewall().matches("apf_sni_443").count(), 1);

        let renumbered = Ipv4Addr::new(198, 51, 100, 9);
        assert!(reconcile_sni_rules_uci(dir.path(), want(renumbered), false)
            .await
            .unwrap());
        assert!(
            firewall().contains("option dest_ip '198.51.100.9'"),
            "{}",
            firewall()
        );
        assert!(
            !reconcile_sni_rules_uci(dir.path(), want(renumbered), false)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn auto_forward_on_80_conflicts_while_the_redirect_is_active() {
        let dir = temp_root(MANUAL_FW);
        let pc = with_wan(PortControl::new(dir.path().to_path_buf()), Some(WAN));
        pc.sync_sni_rules().await.unwrap();
        let source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 80);
        let target = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 60), 80);
        let outcome = apply_forward_uci(
            dir.path(),
            "apf_112233445566_80",
            KIND_UPNP,
            "11:22:33:44:55:66",
            Some("br-lan"),
            source,
            target,
            1,
            Transport::default(),
        )
        .await
        .unwrap();
        assert!(matches!(outcome, ApplyOutcome::Conflict));
        let written = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(!written.contains("apf_112233445566_80"), "{written}");
    }

    fn temp_root(firewall: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("firewall"), firewall).unwrap();
        std::fs::write(dir.path().join("startwrt"), "").unwrap();
        dir
    }

    /// Admin on `br-lan.1` (192.168.1.0/24), Guest on `br-lan.20`
    /// (192.168.20.0/24) and IoT on `br-lan.30` (192.168.30.0/24) without
    /// WAN Access, each in its own zone.
    fn profile_root(firewall: &str, dhcp: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let mut zones = String::new();
        let mut network = String::new();
        let mut startwrt = String::new();
        for (iface, zone, vlan, device, wan) in [
            ("lan", "lan", 1, "br-lan.1", "all"),
            ("guest", "vlan_guest", 20, "br-lan.20", "all"),
            ("iot", "vlan_iot", 30, "br-lan.30", "none"),
        ] {
            let net = if vlan == 1 { 1 } else { vlan };
            zones.push_str(&format!(
                "config zone\n\toption name '{zone}'\n\toption input 'ACCEPT'\n\toption output \
                 'ACCEPT'\n\toption forward 'ACCEPT'\n\tlist network '{iface}'\n\n"
            ));
            network.push_str(&format!(
                "config interface '{iface}'\n\toption device '{device}'\n\toption proto \
                 'static'\n\toption ipaddr '192.168.{net}.1'\n\toption netmask \
                 '255.255.255.0'\n\n"
            ));
            startwrt.push_str(&format!(
                "config profile '{iface}'\n\toption fullname '{iface}'\n\toption interface \
                 '{iface}'\n\toption vlan_tag '{vlan}'\n\toption wan_access '{wan}'\n\n"
            ));
        }
        std::fs::write(dir.path().join("firewall"), format!("{zones}{firewall}")).unwrap();
        std::fs::write(dir.path().join("network"), network).unwrap();
        std::fs::write(dir.path().join("startwrt"), startwrt).unwrap();
        std::fs::write(dir.path().join("dhcp"), dhcp).unwrap();
        dir
    }

    async fn policy_of(dir: &Path) -> PortPolicy {
        let arena = Arena::new();
        let cfgs = parse_all(dir, &arena, &["dhcp", "network", "startwrt"])
            .await
            .unwrap();
        PortPolicy::read(&cfgs).unwrap()
    }

    const GRANTS: &str = "\
config host
\toption mac 'AA:AA:AA:AA:AA:AA'
\toption _allow_pcp 'lan'

config host
\toption mac 'BB:BB:BB:BB:BB:BB'
\toption _allow_pcp 'iot'

config host
\toption mac 'CC:CC:CC:CC:CC:CC'
\toption _allow_pcp '1'
";

    #[tokio::test]
    async fn a_grant_authorizes_only_on_its_profile() {
        let dir = profile_root("", GRANTS);
        let policy = policy_of(dir.path()).await;
        let standing = |mac: &str, device: &str| policy.standing(mac, policy.profile_on(device));
        assert_eq!(
            standing("aa:aa:aa:aa:aa:aa", "br-lan.1"),
            Standing::Authorized
        );
        // The same MAC presented from another profile's bridge.
        assert_eq!(
            standing("AA:AA:AA:AA:AA:AA", "br-lan.20"),
            Standing::NotGranted
        );
        assert_eq!(
            standing("AA:AA:AA:AA:AA:AA", "br-lan.99"),
            Standing::NotGranted
        );
        // A profile without WAN Access refuses even a device granted there.
        assert_eq!(
            standing("BB:BB:BB:BB:BB:BB", "br-lan.30"),
            Standing::WanBlocked
        );
        assert_eq!(
            standing("CC:CC:CC:CC:CC:CC", "br-lan.1"),
            Standing::NotGranted
        );
        assert_eq!(
            standing("DD:DD:DD:DD:DD:DD", "br-lan.1"),
            Standing::NotGranted
        );
    }

    #[tokio::test]
    async fn a_device_cannot_take_its_forward_on_another_profile() {
        let dir = profile_root("", GRANTS);
        let section = section_name("AA:AA:AA:AA:AA:AA", 8443, Transport::default());
        let source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 8443);
        let apply = |device: &'static str, target: [u8; 4]| {
            let dir = dir.path().to_path_buf();
            let section = section.clone();
            async move {
                apply_forward_uci(
                    &dir,
                    &section,
                    KIND_PCP,
                    "AA:AA:AA:AA:AA:AA",
                    Some(device),
                    source,
                    SocketAddrV4::new(Ipv4Addr::from(target), 8443),
                    1,
                    Transport::default(),
                )
                .await
                .unwrap()
            }
        };
        assert!(matches!(
            apply("br-lan.1", [192, 168, 1, 50]).await,
            ApplyOutcome::Written
        ));
        let before = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(matches!(
            apply("br-lan.20", [192, 168, 20, 50]).await,
            ApplyOutcome::Conflict
        ));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("firewall")).unwrap(),
            before
        );
    }

    #[tokio::test]
    async fn a_device_removes_only_its_own_profiles_forwards() {
        let dir = profile_root("", GRANTS);
        apply_forward_uci(
            dir.path(),
            &section_name("AA:AA:AA:AA:AA:AA", 8443, Transport::default()),
            KIND_PCP,
            "AA:AA:AA:AA:AA:AA",
            Some("br-lan.1"),
            SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 8443),
            SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), 8443),
            1,
            Transport::default(),
        )
        .await
        .unwrap();
        let pc = PortControl::new(dir.path().to_path_buf());
        for device in ["br-lan.20", "br-lan.99"] {
            let removed = pc
                .remove_client_forwards("AA:AA:AA:AA:AA:AA", Some(device.into()), |_| true)
                .await;
            assert_eq!(removed, 0, "{device}");
        }
        let removed = pc
            .remove_client_forwards("AA:AA:AA:AA:AA:AA", Some("br-lan.1".into()), |_| true)
            .await;
        assert_eq!(removed, 1);
    }

    #[tokio::test]
    async fn forwards_follow_the_permission_on_their_profile() {
        let dir = profile_root("", GRANTS);
        let policy = policy_of(dir.path()).await;
        let section = |name: &str, mac: &str, ip: &str| AutoSection {
            name: name.into(),
            mac: Some(mac.into()),
            dest_ip: Some(ip.into()),
        };
        let sections = vec![
            section("granted", "AA:AA:AA:AA:AA:AA", "192.168.1.50"),
            section("elsewhere", "AA:AA:AA:AA:AA:AA", "192.168.20.50"),
            section("no_wan", "BB:BB:BB:BB:BB:BB", "192.168.30.50"),
            section("unbound", "CC:CC:CC:CC:CC:CC", "192.168.1.52"),
            section("revoked", "DD:DD:DD:DD:DD:DD", "192.168.1.53"),
            AutoSection {
                name: "untagged".into(),
                mac: None,
                dest_ip: Some("192.168.1.54".into()),
            },
        ];
        let mut doomed = unauthorized_sections(&sections, &policy);
        doomed.sort();
        assert_eq!(doomed, vec!["elsewhere", "no_wan", "revoked", "unbound"]);
    }

    const MANUAL_FW: &str = "\
config redirect 'pp_a'
\toption name 'NAS'
\toption src 'wan'
\toption dest 'lan'
\toption target 'DNAT'
\tlist proto 'tcp'
\toption src_dport '443'
\toption dest_port '443'
\toption dest_ip '192.168.1.50'
\toption enabled '1'
\toption _pp_id 'a'
\toption _pp_mac 'AA:AA:AA:AA:AA:AA'
";

    #[test]
    fn section_names_are_stable_and_uci_safe() {
        assert_eq!(
            section_name("AA:BB:CC:DD:EE:FF", 8443, Transport::default()),
            "apf_aabbccddeeff_8443"
        );
    }

    #[test]
    fn port_range_parsing() {
        assert_eq!(parse_port_range("443"), Some((443, 443)));
        assert_eq!(parse_port_range("1000-1009"), Some((1000, 1009)));
        assert_eq!(parse_port_range("9-1"), None);
        assert_eq!(parse_port_range("nope"), None);
        assert!(ranges_overlap((100, 200), (200, 300)));
        assert!(ranges_overlap((200, 300), (100, 200)));
        assert!(!ranges_overlap((100, 199), (200, 300)));
        assert_eq!(range_string(443, 1), "443");
        assert_eq!(range_string(1000, 10), "1000-1009");
        // The top of the u16 range must not overflow.
        assert_eq!(range_string(65535, 1), "65535");
    }

    #[test]
    fn neigh_parsing_only_accepts_lan_bridges() {
        let neigh = "\
192.168.1.50 dev br-lan lladdr aa:bb:cc:dd:ee:ff REACHABLE
192.168.2.7 dev br-lan.101 lladdr 11:22:33:44:55:66 STALE
203.0.113.1 dev eth1 lladdr de:ad:be:ef:00:01 REACHABLE
192.168.1.66 dev br-lan  FAILED
";
        assert_eq!(
            neighbors_of(neigh, Ipv4Addr::new(192, 168, 1, 50)),
            vec![("AA:BB:CC:DD:EE:FF".into(), "br-lan".into())]
        );
        assert_eq!(
            neighbors_of(neigh, Ipv4Addr::new(192, 168, 2, 7)),
            vec![("11:22:33:44:55:66".into(), "br-lan.101".into())]
        );
        // WAN-side neighbor: never authorized.
        assert!(neighbors_of(neigh, Ipv4Addr::new(203, 0, 113, 1)).is_empty());
        // FAILED entry has no lladdr.
        assert!(neighbors_of(neigh, Ipv4Addr::new(192, 168, 1, 66)).is_empty());
    }

    #[tokio::test]
    async fn a_forged_source_address_places_no_client() {
        let guest_grant = "\
config host
\toption mac 'DD:DD:DD:DD:DD:DD'
\toption _allow_pcp 'guest'
";
        let dir = profile_root("", &format!("{GRANTS}\n{guest_grant}"));
        let policy = policy_of(dir.path()).await;
        let admin_ip = Ipv4Addr::new(192, 168, 1, 50);
        // The Guest device answering for an Admin address.
        let forged = ("DD:DD:DD:DD:DD:DD".to_string(), "br-lan.20".to_string());
        let real = ("AA:AA:AA:AA:AA:AA".to_string(), "br-lan.1".to_string());
        assert!(policy.client_at(admin_ip, vec![forged.clone()]).is_none());
        let (client, standing) = policy
            .client_at(admin_ip, vec![forged.clone(), real])
            .unwrap();
        assert_eq!(
            (client.mac.as_str(), client.iface.as_str(), standing),
            ("AA:AA:AA:AA:AA:AA", "br-lan.1", Standing::Authorized)
        );
        let (client, standing) = policy
            .client_at(Ipv4Addr::new(192, 168, 20, 9), vec![forged])
            .unwrap();
        assert_eq!(
            (client.mac.as_str(), standing),
            ("DD:DD:DD:DD:DD:DD", Standing::Authorized)
        );
    }

    #[test]
    fn lan_addr_parsing_and_subnet_match() {
        let json = r#"[
            {"ifname":"lo","addr_info":[{"family":"inet","local":"127.0.0.1","prefixlen":8}]},
            {"ifname":"br-lan","addr_info":[
                {"family":"inet","local":"192.168.1.1","prefixlen":24},
                {"family":"inet6","local":"fd00::1","prefixlen":64}
            ]},
            {"ifname":"eth1","addr_info":[{"family":"inet","local":"203.0.113.7","prefixlen":24}]}
        ]"#;
        let addrs = parse_lan_addrs(json).unwrap();
        assert_eq!(addrs.len(), 1);
        assert_eq!(addrs[0].addr, Ipv4Addr::new(192, 168, 1, 1));
        assert_eq!(addrs[0].prefix, 24);
        let mask = prefix_mask(24);
        assert_eq!(
            u32::from(Ipv4Addr::new(192, 168, 1, 50)) & mask,
            u32::from(addrs[0].addr) & mask
        );
    }

    #[tokio::test]
    async fn apply_creates_then_renews_without_rewrite() {
        let dir = temp_root("");
        let source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 8443);
        let target = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), 8443);
        let outcome = apply_forward_uci(
            dir.path(),
            "apf_aabbccddeeff_8443",
            KIND_PCP,
            "AA:BB:CC:DD:EE:FF",
            Some("br-lan"),
            source,
            target,
            1,
            Transport::default(),
        )
        .await
        .unwrap();
        assert!(matches!(outcome, ApplyOutcome::Written));
        let written = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(written.contains("apf_aabbccddeeff_8443"));
        assert!(written.contains("option _apf_label 'PCP'"));
        assert!(written.contains("option _apf_mac 'AA:BB:CC:DD:EE:FF'"));
        assert!(written.contains("option dest_ip '192.168.1.50'"));

        // An identical re-assert (the client's periodic refresh) is a no-op.
        let before = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        let outcome = apply_forward_uci(
            dir.path(),
            "apf_aabbccddeeff_8443",
            KIND_PCP,
            "AA:BB:CC:DD:EE:FF",
            Some("br-lan"),
            source,
            target,
            1,
            Transport::default(),
        )
        .await
        .unwrap();
        assert!(matches!(outcome, ApplyOutcome::Unchanged));
        let after = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert_eq!(before, after, "renewal must not rewrite flash");

        // The device re-addressed: same section is replaced, not conflicted.
        let target2 = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 51), 8443);
        let outcome = apply_forward_uci(
            dir.path(),
            "apf_aabbccddeeff_8443",
            KIND_PCP,
            "AA:BB:CC:DD:EE:FF",
            Some("br-lan"),
            source,
            target2,
            1,
            Transport::default(),
        )
        .await
        .unwrap();
        assert!(matches!(outcome, ApplyOutcome::Written));
        let written = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(written.contains("option dest_ip '192.168.1.51'"));
        assert!(!written.contains("option dest_ip '192.168.1.50'"));
    }

    /// An automatic forward's hairpin is scoped exactly like a manual
    /// published port: the dest zone plus every zone with Access to it or
    /// with Internet access — and the write refreshes stale lists on other
    /// tagged redirects in the same transaction.
    #[tokio::test]
    async fn apply_scopes_reflection_like_published_ports() {
        let dir = temp_root(
            "\
config zone 'z_lan'
\toption name 'lan'
\tlist network 'lan'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config zone 'z_guest'
\toption name 'lan_guest'
\tlist network 'guest'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config zone 'z_wan'
\toption name 'wan'
\tlist network 'wan'
\toption input 'REJECT'
\toption output 'ACCEPT'
\toption forward 'REJECT'
\toption masq '1'

config forwarding
\toption src 'lan_guest'
\toption dest 'lan'

config redirect 'pp_stale'
\toption name 'NAS'
\toption src 'wan'
\toption dest 'lan'
\toption target 'DNAT'
\tlist proto 'tcp'
\toption src_dport '443'
\toption dest_port '443'
\toption dest_ip '192.168.1.50'
\toption enabled '1'
\toption _pp_id 'a'
\toption _pp_mac 'AA:AA:AA:AA:AA:AA'
\tlist reflection_zone 'lan'
\tlist reflection_zone 'vlan_gone'
",
        );
        let source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 8443);
        let target = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), 8443);
        let outcome = apply_forward_uci(
            dir.path(),
            "apf_aabbccddeeff_8443",
            KIND_PCP,
            "AA:BB:CC:DD:EE:FF",
            Some("br-lan"),
            source,
            target,
            1,
            Transport::default(),
        )
        .await
        .unwrap();
        assert!(matches!(outcome, ApplyOutcome::Written));
        let written = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        let apf = written.split("config redirect").last().unwrap();
        assert!(
            apf.contains("list reflection_zone 'lan'")
                && apf.contains("list reflection_zone 'lan_guest'"),
            "auto forward must carry the scoped list:\n{written}"
        );
        // The stale manual list was healed in the same write: the deleted
        // zone name would have made fw4 drop that whole redirect.
        assert!(
            !written.contains("vlan_gone"),
            "stale zone must be dropped:\n{written}"
        );
    }

    #[tokio::test]
    async fn apply_conflicts_with_manual_published_port() {
        let dir = temp_root(MANUAL_FW);
        let source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 443);
        let target = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 60), 443);
        let outcome = apply_forward_uci(
            dir.path(),
            "apf_112233445566_443",
            KIND_UPNP,
            "11:22:33:44:55:66",
            Some("br-lan"),
            source,
            target,
            1,
            Transport::default(),
        )
        .await
        .unwrap();
        assert!(matches!(outcome, ApplyOutcome::Conflict));
        // Nothing was written.
        let written = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(!written.contains("apf_"));
    }

    /// Input-chain ACCEPTs for services the router answers on itself: Remote
    /// Access (`system.rs`) and a VPN server's listen port (`vpn_server.rs`),
    /// plus three that must *not* reserve anything.
    const ROUTER_FW: &str = "\
config rule 'startwrt_remote_443'
\toption name 'Remote access 443'
\toption src 'wan'
\toption dest_port '443'
\tlist proto 'tcp'
\toption target 'ACCEPT'

config rule 'startwrt_remote_22'
\toption name 'Remote access 22'
\toption src 'wan'
\toption dest_port '22'
\tlist proto 'tcp'
\toption target 'ACCEPT'

config rule 'wg_listen'
\toption name 'VPN server'
\toption src 'wan'
\toption dest_port '51820'
\tlist proto 'udp'
\toption target 'ACCEPT'

config rule 'remote_v6_only'
\toption name 'Remote access over IPv6'
\toption src 'wan'
\toption dest_port '8443'
\toption family 'ipv6'
\tlist proto 'tcp'
\toption target 'ACCEPT'

config rule 'turned_off'
\toption name 'Disabled service'
\toption src 'wan'
\toption dest_port '9443'
\tlist proto 'tcp'
\toption target 'ACCEPT'
\toption enabled '0'

config rule 'wan_to_lan'
\toption name 'Forwarded, not delivered locally'
\toption src 'wan'
\toption dest 'lan'
\toption dest_port '7443'
\tlist proto 'tcp'
\toption target 'ACCEPT'
";

    /// Request `count` external ports from `port` against a fresh `ROUTER_FW`.
    async fn apply_at(port: u16, count: u16) -> ApplyOutcome {
        let dir = temp_root(ROUTER_FW);
        apply_forward_uci(
            dir.path(),
            &section_name("11:22:33:44:55:66", port, Transport::default()),
            KIND_PCP,
            "11:22:33:44:55:66",
            Some("br-lan"),
            SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), port),
            SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 60), port),
            count,
            Transport::default(),
        )
        .await
        .unwrap()
    }

    // A prerouting DNAT beats an input-chain ACCEPT, so granting one of these
    // would divert the router's own web UI, SSH, or inbound VPN to the
    // requesting device.
    #[tokio::test]
    async fn apply_refuses_ports_the_router_answers_on() {
        assert!(matches!(apply_at(443, 1).await, ApplyOutcome::Conflict));
        assert!(matches!(apply_at(51820, 1).await, ApplyOutcome::Conflict));
        // A range that merely covers one of them is refused as a whole.
        assert!(matches!(apply_at(20, 6).await, ApplyOutcome::Conflict));
    }

    // ...but the reservation is read from the live rules, so it's exactly as
    // wide as what the router is actually listening for.
    #[tokio::test]
    async fn router_port_reservation_is_narrowly_scoped() {
        // IPv6-only rule: shares no port space with an IPv4 redirect.
        assert!(matches!(apply_at(8443, 1).await, ApplyOutcome::Written));
        // Disabled rule: the feature is off, so the port is free.
        assert!(matches!(apply_at(9443, 1).await, ApplyOutcome::Written));
        // `dest` set = forwarded through the router, not delivered to it.
        assert!(matches!(apply_at(7443, 1).await, ApplyOutcome::Written));
        // Nothing claims this one at all.
        assert!(matches!(apply_at(8080, 1).await, ApplyOutcome::Written));
    }

    #[test]
    fn forwards_are_bound_to_the_address_assignment() {
        let section = |name: &str, mac: &str, ip: &str| AutoSection {
            name: name.into(),
            mac: Some(mac.into()),
            dest_ip: Some(ip.into()),
        };
        let sections = vec![
            section("current", "AA:AA:AA:AA:AA:AA", "192.168.1.50"),
            section("renumbered", "BB:BB:BB:BB:BB:BB", "192.168.1.60"),
            section("no_lease", "CC:CC:CC:CC:CC:CC", "192.168.1.70"),
            section("reserved", "DD:DD:DD:DD:DD:DD", "192.168.1.80"),
            section("moved", "EE:EE:EE:EE:EE:EE", "192.168.1.90"),
            section("spoofed", "FF:FF:FF:FF:FF:FF", "192.168.1.95"),
            section("left", "99:99:99:99:99:99", "192.168.1.97"),
            AutoSection {
                name: "untagged".into(),
                mac: None,
                dest_ip: Some("192.168.1.90".into()),
            },
        ];
        let lease = |mac: &str, ip: &str, expires: u64| crate::devices::DhcpLease {
            mac: mac.into(),
            ip: ip.into(),
            hostname: "*".into(),
            expires,
            instance: None,
        };
        let leases = vec![
            lease("AA:AA:AA:AA:AA:AA", "192.168.1.50", 100),
            // The device is still on the network, but at a different address —
            // the forward now points at whoever holds .60.
            lease("BB:BB:BB:BB:BB:BB", "192.168.1.61", 100),
            // Renumbered on its own profile, and also on another one since.
            lease("EE:EE:EE:EE:EE:EE", "192.168.1.91", 100),
            lease("EE:EE:EE:EE:EE:EE", "192.168.20.90", 200),
            // A device on another profile presenting this one's MAC.
            lease("FF:FF:FF:FF:FF:FF", "192.168.1.95", 100),
            lease("FF:FF:FF:FF:FF:FF", "192.168.20.95", 200),
            // Gone from this profile; only another one's lease remains.
            lease("99:99:99:99:99:99", "192.168.20.97", 200),
        ];
        // A static reservation survives having no lease on file.
        let reserved = HashMap::from([
            (
                "DD:DD:DD:DD:DD:DD".to_string(),
                vec!["192.168.1.80".to_string()],
            ),
            (
                "EE:EE:EE:EE:EE:EE".to_string(),
                vec!["192.168.1.90".to_string(), "192.168.20.90".to_string()],
            ),
        ]);

        let networks = [
            ("lan", 1, "br-lan", "192.168.1.1/24"),
            ("guest", 20, "br-lan.20", "192.168.20.1/24"),
        ]
        .map(
            |(interface, vlan, device, address)| crate::reservations::ProfileNetwork {
                vlan,
                interface: interface.into(),
                device: device.into(),
                name: interface.into(),
                address: Some(address.parse().unwrap()),
            },
        );
        let mut unbound = unbound_sections(&sections, &reserved, &leases, &networks);
        unbound.sort();
        assert_eq!(unbound, vec!["left", "moved", "no_lease", "renumbered"]);
    }

    #[tokio::test]
    async fn apply_range_conflicts_on_overlap_only() {
        let dir = temp_root(MANUAL_FW); // holds external 443
        let source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 440);
        let target = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 60), 8440);
        // 440-449 overlaps 443 → conflict.
        let outcome = apply_forward_uci(
            dir.path(),
            "apf_112233445566_440",
            KIND_PCP,
            "11:22:33:44:55:66",
            Some("br-lan"),
            source,
            target,
            10,
            Transport::default(),
        )
        .await
        .unwrap();
        assert!(matches!(outcome, ApplyOutcome::Conflict));
        // 450-459 doesn't → written.
        let source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 450);
        let target = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 60), 8450);
        let outcome = apply_forward_uci(
            dir.path(),
            "apf_112233445566_450",
            KIND_PCP,
            "11:22:33:44:55:66",
            Some("br-lan"),
            source,
            target,
            10,
            Transport::default(),
        )
        .await
        .unwrap();
        assert!(matches!(outcome, ApplyOutcome::Written));
        let written = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(written.contains("option src_dport '450-459'"));
        assert!(written.contains("option dest_port '8450-8459'"));
    }

    // Mappings are keyed by external port (UPnP's mapping identity): a second
    // external port to the same internal port is a second forward, not a
    // silent replacement of the first.
    #[tokio::test]
    async fn same_internal_port_two_external_ports_coexist() {
        let dir = temp_root("");
        let target = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), 5080);
        for ext in [80u16, 8080] {
            let source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), ext);
            let outcome = apply_forward_uci(
                dir.path(),
                &section_name("AA:BB:CC:DD:EE:FF", ext, Transport::default()),
                KIND_UPNP,
                "AA:BB:CC:DD:EE:FF",
                Some("br-lan"),
                source,
                target,
                1,
                Transport::default(),
            )
            .await
            .unwrap();
            assert!(matches!(outcome, ApplyOutcome::Written));
        }
        let written = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(written.contains("apf_aabbccddeeff_80"));
        assert!(written.contains("apf_aabbccddeeff_8080"));
        assert_eq!(written.matches("option dest_port '5080'").count(), 2);
    }

    // LAN-ingress DNAT (the profiles' DNS-Override hijack) shares no external
    // port space with WAN forwards and must not block a mapping.
    #[tokio::test]
    async fn lan_side_dnat_does_not_conflict() {
        const LAN_DNS_FW: &str = "\
config redirect 'dns_override_lan'
\toption name 'DNS-Override-lan'
\toption src 'lan'
\toption src_dport '53'
\toption dest_ip '192.168.1.1'
\toption dest_port '53'
\toption target 'DNAT'
\tlist proto 'tcp'
\tlist proto 'udp'
";
        let dir = temp_root(LAN_DNS_FW);
        let source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 53);
        let target = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), 53);
        let outcome = apply_forward_uci(
            dir.path(),
            &section_name("AA:BB:CC:DD:EE:FF", 53, Transport::default()),
            KIND_PCP,
            "AA:BB:CC:DD:EE:FF",
            Some("br-lan"),
            source,
            target,
            1,
            Transport::default(),
        )
        .await
        .unwrap();
        assert!(matches!(outcome, ApplyOutcome::Written));
    }

    #[tokio::test]
    async fn remove_only_touches_auto_sections() {
        let dir = temp_root(MANUAL_FW);
        let source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 8443);
        let target = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), 8443);
        apply_forward_uci(
            dir.path(),
            "apf_aabbccddeeff_8443",
            KIND_PCP,
            "AA:BB:CC:DD:EE:FF",
            Some("br-lan"),
            source,
            target,
            1,
            Transport::default(),
        )
        .await
        .unwrap();
        // Asking to remove both names only removes the tagged one.
        let removed = remove_auto_sections(
            dir.path(),
            &["pp_a".to_string(), "apf_aabbccddeeff_8443".to_string()],
        )
        .await
        .unwrap();
        assert_eq!(removed, 1);
        let written = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(written.contains("pp_a"), "manual port survives");
        assert!(!written.contains("apf_"), "auto forward removed");
    }

    // A client asking for a permanent mapping (UPnP NewLeaseDuration = 0, which
    // reaches us as None) gets our maximum lease, never an unbounded one — the
    // sweep must always have a date on which it can close the port.
    #[test]
    fn permanent_request_is_capped_not_forever() {
        assert_eq!(lease_for(None), MAX_LEASE);
        assert_eq!(lease_for(Some(3600)), Duration::from_secs(3600));
        // Longer than we allow: capped.
        assert_eq!(lease_for(Some(31_536_000)), MAX_LEASE);
        // Shorter than a sweep: raised, so it can't expire unseen.
        assert_eq!(lease_for(Some(1)), SWEEP_INTERVAL);
    }

    // Revoking a device's permission closes the ports it opened, and only its
    // own: another device's auto forward and the user's manual rules survive.
    #[tokio::test]
    async fn revoking_a_device_removes_only_its_forwards() {
        let dir = temp_root(MANUAL_FW);
        let source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 8443);
        let target = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), 8443);
        apply_forward_uci(
            dir.path(),
            "apf_aabbccddeeff_8443",
            KIND_PCP,
            "AA:BB:CC:DD:EE:FF",
            Some("br-lan"),
            source,
            target,
            1,
            Transport::default(),
        )
        .await
        .unwrap();
        let other_source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 9000);
        let other_target = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 51), 9000);
        apply_forward_uci(
            dir.path(),
            "apf_112233445566_9000",
            KIND_UPNP,
            "11:22:33:44:55:66",
            Some("br-lan"),
            other_source,
            other_target,
            1,
            Transport::default(),
        )
        .await
        .unwrap();

        let pc = PortControl::new(dir.path().to_path_buf());
        pc.bump_lease("apf_aabbccddeeff_8443".to_string(), MAX_LEASE);
        let removed = pc
            .remove_client_forwards("AA:BB:CC:DD:EE:FF", None, |_| true)
            .await;

        assert_eq!(removed, 1);
        let written = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(
            !written.contains("apf_aabbccddeeff_8443"),
            "revoked device's forward removed"
        );
        assert!(
            written.contains("apf_112233445566_9000"),
            "another device's forward survives"
        );
        assert!(written.contains("pp_a"), "manual port survives");
        assert_eq!(
            pc.lease_remaining("apf_aabbccddeeff_8443"),
            None,
            "its lease is dropped too, so the sweep won't re-grace it"
        );
    }

    // The arrival-interface check: a PCP datagram is honored only if it arrived
    // on the interface the neighbor table places its claimed source on, closing
    // cross-segment source spoofing. UPnP (TCP-proven) always passes.
    #[test]
    fn arrival_interface_check_rejects_cross_segment() {
        let lo = if_nametoindex("lo").expect("loopback resolvable");

        // UPnP: no L2 check, always allowed for an authorized client.
        assert!(arrival_matches(Arrival::Unchecked, "lo"));

        // PCP arriving on the same interface the device lives on: allowed.
        assert!(arrival_matches(Arrival::On(lo), "lo"));

        // PCP claiming a device on a *different* interface than it arrived on:
        // rejected (the cross-segment spoof).
        assert!(!arrival_matches(Arrival::On(lo.wrapping_add(9999)), "lo"));

        // Fail closed when the neighbor's interface can't be resolved...
        assert!(!arrival_matches(
            Arrival::On(lo),
            "definitely-not-an-interface"
        ));
        // ...and when the arrival interface itself was indeterminate.
        assert!(!arrival_matches(Arrival::Indeterminate, "lo"));
    }

    fn known_neighbor(pc: &PortControl, peer: Ipv4Addr, mac: &str, standing: Standing) {
        let client = Client {
            mac: mac.into(),
            iface: "lo".into(),
        };
        pc.client_cache
            .lock()
            .unwrap()
            .insert(peer, (Instant::now(), Some((client, standing))));
    }

    #[tokio::test]
    async fn a_refused_device_is_noted_only_from_its_own_segment() {
        let dir = temp_root("");
        let pc = PortControl::new(dir.path().to_path_buf());
        let lo = if_nametoindex("lo").expect("loopback resolvable");
        let via = |arrival| Via {
            pc: pc.clone(),
            kind: KIND_PCP,
            arrival,
        };
        let refused = Ipv4Addr::new(192, 168, 1, 50);
        let permitted = Ipv4Addr::new(192, 168, 1, 51);
        let blocked = Ipv4Addr::new(192, 168, 1, 53);
        known_neighbor(&pc, refused, "AA:00:00:00:00:50", Standing::NotGranted);
        known_neighbor(&pc, permitted, "AA:00:00:00:00:51", Standing::Authorized);
        known_neighbor(&pc, blocked, "AA:00:00:00:00:53", Standing::WanBlocked);

        via(Arrival::On(lo.wrapping_add(9999)))
            .refused_mapping(refused, 443, 1)
            .await;
        assert!(
            pc.requested_ports(Instant::now()).is_empty(),
            "forged from elsewhere"
        );

        via(Arrival::On(lo))
            .refused_mapping(permitted, 443, 1)
            .await;
        assert!(
            pc.requested_ports(Instant::now()).is_empty(),
            "already permitted"
        );

        via(Arrival::On(lo)).refused_mapping(refused, 443, 1).await;
        via(Arrival::Unchecked)
            .refused_mapping(refused, 5000, 10)
            .await;
        via(Arrival::On(lo))
            .refused_mapping(Ipv4Addr::new(192, 168, 1, 52), 22, 1)
            .await;
        // Granting cannot help a device whose profile has no WAN Access.
        via(Arrival::On(lo)).refused_mapping(blocked, 80, 1).await;
        assert_eq!(
            pc.requested_ports(Instant::now()),
            HashMap::from([(
                "AA:00:00:00:00:50".to_string(),
                vec!["443".to_string(), "5000-5009".to_string()]
            )])
        );

        pc.forget_requests("aa:00:00:00:00:50");
        assert!(pc.requested_ports(Instant::now()).is_empty());
    }

    #[tokio::test]
    async fn a_device_keeps_its_latest_requests() {
        let dir = temp_root("");
        let pc = PortControl::new(dir.path().to_path_buf());
        let mac = "AA:00:00:00:00:50";
        let now = Instant::now();
        for port in 1..=MAX_REQUESTED_RANGES as u16 {
            pc.note_request(
                mac.into(),
                (port, port),
                now + Duration::from_secs(port as u64),
            );
        }
        let later = now + Duration::from_secs(100);
        pc.note_request(mac.into(), (1, 1), later);
        pc.note_request(mac.into(), (100, 100), later);
        let ports = pc.requested_ports(later).remove(mac).unwrap();
        assert_eq!(ports.len(), MAX_REQUESTED_RANGES);
        assert!(ports.contains(&"1".to_string()), "a repeat is refreshed");
        assert!(!ports.contains(&"2".to_string()), "the oldest is dropped");
    }

    #[tokio::test]
    async fn requested_ranges_expire_independently_and_do_not_revive() {
        let dir = temp_root("");
        let pc = PortControl::new(dir.path().to_path_buf());
        let mac = "AA:00:00:00:00:50";
        let now = Instant::now();
        let later = now + crate::recent::REQUEST_MEMORY;
        pc.note_request(mac.into(), (443, 443), now);
        pc.note_request(mac.into(), (5000, 5009), now + Duration::from_secs(1));
        pc.note_request(mac.into(), (8443, 8443), later);
        assert_eq!(
            pc.requested_ports(later).remove(mac).unwrap(),
            vec!["5000-5009".to_string(), "8443".to_string()]
        );

        let expired = later + crate::recent::REQUEST_MEMORY;
        assert!(pc.requested_ports(expired).is_empty());
        pc.note_request(mac.into(), (18080, 18080), expired);
        assert_eq!(
            pc.requested_ports(expired).remove(mac).unwrap(),
            vec!["18080".to_string()]
        );
    }

    #[tokio::test]
    async fn sni_route_registers_and_admits_inline() {
        let dir = temp_root("");
        let pc = PortControl::new(dir.path().to_path_buf());
        let source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 8443);
        let target = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), 443);
        pc.add_sni_route(source, target, &["nas.example.com".to_string()], Some(3600))
            .await
            .unwrap();

        let snap = pc.sni.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].hostname, "nas.example.com");
        assert_eq!(snap[0].target, target);

        let written = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(written.contains("config rule apf_sni_8443"));
        assert!(written.contains("option _apf_label 'SNI'"));
        assert!(written.contains("option dest_port '8443'"));
        assert!(written.contains("option target 'ACCEPT'"));
        assert!(written.contains("option family 'ipv4'"));
        assert!(written.contains("list proto 'tcp'"));

        let target2 = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 51), 443);
        pc.add_sni_route(
            source,
            target2,
            &["cloud.example.com".to_string()],
            Some(3600),
        )
        .await
        .unwrap();
        assert_eq!(pc.sni.snapshot().len(), 2);
        let written = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert_eq!(written.matches("apf_sni_8443").count(), 1);
    }

    #[tokio::test]
    async fn sni_routes_follow_the_permission() {
        let dir = profile_root(
            "",
            "\
config host
\toption mac 'AA:AA:AA:AA:AA:AA'
\toption ip '192.168.1.50'
\toption _allow_pcp 'lan'

config host
\toption mac 'BB:BB:BB:BB:BB:BB'
\toption ip '192.168.1.51'
\toption _allow_pcp 'lan'
",
        );
        let pc = PortControl::new(dir.path().to_path_buf());
        let source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 8443);
        let a = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), 443);
        let b = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 51), 443);
        let stray = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 52), 443);
        for (target, host) in [
            (a, "a.example.com"),
            (b, "b.example.com"),
            (stray, "c.example.com"),
        ] {
            pc.add_sni_route(source, target, &[host.to_string()], Some(3600))
                .await
                .unwrap();
        }
        assert_eq!(pc.sni.snapshot().len(), 3);

        pc.reap_unauthorized_sni_routes().await;
        assert_eq!(pc.sni.snapshot().len(), 3);

        std::fs::write(
            dir.path().join("dhcp"),
            "\
config host
\toption mac 'AA:AA:AA:AA:AA:AA'
\toption ip '192.168.1.50'

config host
\toption mac 'BB:BB:BB:BB:BB:BB'
\toption ip '192.168.1.51'
\toption _allow_pcp 'lan'
",
        )
        .unwrap();
        pc.reap_unauthorized_sni_routes().await;
        let left: Vec<String> = pc.sni.snapshot().into_iter().map(|r| r.hostname).collect();
        assert_eq!(left, vec!["b.example.com", "c.example.com"]);

        let written = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(written.contains("config rule apf_sni_8443"));

        std::fs::write(
            dir.path().join("dhcp"),
            "\
config host
\toption mac 'AA:AA:AA:AA:AA:AA'
\toption ip '192.168.1.50'
",
        )
        .unwrap();
        pc.reap_unauthorized_sni_routes().await;
        let left: Vec<String> = pc.sni.snapshot().into_iter().map(|r| r.hostname).collect();
        assert_eq!(left, vec!["b.example.com", "c.example.com"]);
    }

    #[tokio::test]
    async fn unauthorized_routes_need_a_resolved_owner() {
        let route = |ip: [u8; 4], host: &str| SniRoute {
            ext_ip: Ipv4Addr::new(203, 0, 113, 7),
            ext_port: 443,
            hostname: host.to_string(),
            target: SocketAddrV4::new(Ipv4Addr::from(ip), 443),
            remaining_secs: Some(60),
        };
        let dir = profile_root(
            "",
            "\
config host
\toption mac 'BB:BB:BB:BB:BB:BB'
\toption _allow_pcp 'lan'
",
        );
        let policy = policy_of(dir.path()).await;
        let neighbor = |ip: &str, mac: &str, interface: &str| crate::devices::ArpEntry {
            ip: ip.into(),
            mac: mac.into(),
            interface: interface.into(),
            state: "REACHABLE".into(),
        };
        let leased = HashMap::from([
            ("192.168.1.50".to_string(), "AA:AA:AA:AA:AA:AA".to_string()),
            ("192.168.1.51".to_string(), "BB:BB:BB:BB:BB:BB".to_string()),
            ("192.168.1.53".to_string(), "BB:BB:BB:BB:BB:BB".to_string()),
            ("192.168.20.54".to_string(), "BB:BB:BB:BB:BB:BB".to_string()),
        ]);
        let owners = route_owners(
            leased,
            vec![
                // Learned from a forged source on another profile's bridge.
                neighbor("192.168.1.51", "CC:CC:CC:CC:CC:CC", "br-lan.20"),
                neighbor("192.168.1.55", "CC:CC:CC:CC:CC:CC", "br-lan.20"),
                // A live neighbor overrides the lease.
                neighbor("192.168.1.53", "CC:CC:CC:CC:CC:CC", "br-lan.1"),
            ],
            &policy,
        );
        assert_eq!(owners["192.168.1.51"], "BB:BB:BB:BB:BB:BB");
        assert!(!owners.contains_key("192.168.1.55"));
        let routes = vec![
            route([192, 168, 1, 50], "revoked"),
            route([192, 168, 1, 51], "kept"),
            route([192, 168, 1, 52], "unknown"),
            route([192, 168, 1, 53], "live neighbor"),
            route([192, 168, 1, 55], "forged neighbor"),
            route([192, 168, 20, 54], "other subnet"),
        ];
        let doomed: Vec<String> = unauthorized_sni_routes(routes, &owners, &policy)
            .into_iter()
            .map(|r| r.hostname)
            .collect();
        assert_eq!(doomed, vec!["revoked", "live neighbor", "other subnet"]);
    }

    #[tokio::test]
    async fn sni_route_refused_on_owned_ports() {
        let dir = temp_root(MANUAL_FW);
        let pc = PortControl::new(dir.path().to_path_buf());
        let source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 443);
        let target = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 60), 443);
        let err = pc
            .add_sni_route(source, target, &["a.example.com".to_string()], Some(3600))
            .await
            .unwrap_err();
        assert_eq!(err, RESULT_HOSTNAME_TAKEN);
        assert!(
            pc.sni.snapshot().is_empty(),
            "nothing registered on refusal"
        );

        let dir = temp_root(ROUTER_FW);
        let pc = PortControl::new(dir.path().to_path_buf());
        let ssh = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 22);
        let err = pc
            .add_sni_route(
                ssh,
                SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 60), 22),
                &["a.example.com".to_string()],
                Some(3600),
            )
            .await
            .unwrap_err();
        assert_eq!(err, RESULT_HOSTNAME_TAKEN);

        let wg = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 51820);
        pc.add_sni_route(
            wg,
            SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 60), 51820),
            &["b.example.com".to_string()],
            Some(3600),
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn remote_access_coexists_on_443_only() {
        let dir = temp_root(ROUTER_FW);
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["firewall"]).await.unwrap();
        let fw = &cfgs["firewall"];
        assert!(
            !sni_port_conflicts(fw, 443),
            "RA's 443 rides the UI fallback"
        );
        assert!(sni_port_conflicts(fw, 22), "RA's SSH keeps its refusal");

        let dir = temp_root(MANUAL_FW);
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["firewall"]).await.unwrap();
        assert!(
            sni_port_conflicts(&cfgs["firewall"], 443),
            "a manual DNAT on 443 is not Remote Access"
        );
    }

    #[tokio::test]
    async fn udp_dnat_does_not_block_sni() {
        let dir = temp_root(
            "config redirect\n\
             \toption src 'wan'\n\
             \toption target 'DNAT'\n\
             \tlist proto 'udp'\n\
             \toption src_dport '8443'\n\
             \toption dest_port '8443'\n\
             \toption dest_ip '192.168.1.50'\n",
        );
        let pc = PortControl::new(dir.path().to_path_buf());
        pc.add_sni_route(
            SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 8443),
            SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 60), 8443),
            &["tcp.example.com".to_string()],
            Some(3600),
        )
        .await
        .unwrap();
    }

    #[test]
    fn fallback_source_mirrors_remote_access_modes() {
        let private_wan = Ipv4Addr::new(192, 168, 10, 92);
        let public_wan = Ipv4Addr::new(203, 0, 113, 7);
        assert_eq!(
            remote_access_fallback_source(Ok("behind-nat"), private_wan),
            Some(FallbackSource::PrivateOnly)
        );
        assert_eq!(
            remote_access_fallback_source(Ok("behind-nat"), public_wan),
            None
        );
        assert_eq!(
            remote_access_fallback_source(Ok("always"), public_wan),
            Some(FallbackSource::Any)
        );
        assert_eq!(
            remote_access_fallback_source(Ok("never"), private_wan),
            None
        );
        assert_eq!(remote_access_fallback_source(Err(()), private_wan), None);
    }

    #[test]
    fn ui_fallback_admits_peers_off_the_lan_and_on_admin() {
        let bridges = [
            LanAddr {
                addr: Ipv4Addr::new(192, 168, 0, 1),
                prefix: 24,
            },
            LanAddr {
                addr: Ipv4Addr::new(192, 168, 1, 1),
                prefix: 24,
            },
        ];
        let admin = Some(Ipv4Addr::new(192, 168, 0, 1));
        assert!(ui_fallback_admits(
            Ipv4Addr::new(192, 168, 2, 20),
            &bridges,
            admin
        ));
        assert!(ui_fallback_admits(
            Ipv4Addr::new(192, 168, 0, 50),
            &bridges,
            admin
        ));
        assert!(!ui_fallback_admits(
            Ipv4Addr::new(192, 168, 1, 50),
            &bridges,
            admin
        ));
        assert!(!ui_fallback_admits(
            Ipv4Addr::new(192, 168, 0, 50),
            &bridges,
            None
        ));
    }

    #[tokio::test]
    async fn ui_fallback_blocks_configured_profiles_missing_from_the_bridge_cache() {
        let dir = temp_root("");
        let profiles = "\
config profile 'lan'
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '1'
";
        let admin_network = "\
config interface 'lan'
\toption device 'br-lan'
\toption proto 'static'
\toption ipaddr '192.168.0.1'
\toption netmask '255.255.255.0'
";
        std::fs::write(dir.path().join("startwrt"), profiles).unwrap();
        std::fs::write(dir.path().join("network"), admin_network).unwrap();
        let pc = PortControl::new(dir.path().to_path_buf());
        *pc.lan_cache.lock().unwrap() = Some((
            Instant::now(),
            Arc::new(vec![LanAddr {
                addr: Ipv4Addr::new(192, 168, 0, 1),
                prefix: 24,
            }]),
        ));
        assert!(pc
            .admits_ui_fallback(Ipv4Addr::new(192, 168, 0, 50))
            .await
            .unwrap());

        std::fs::write(
            dir.path().join("startwrt"),
            format!(
                "{profiles}
config profile 'guest'
\toption fullname 'Guest'
\toption interface 'guest'
\toption vlan_tag '101'
"
            ),
        )
        .unwrap();
        for subnet in [101, 102] {
            std::fs::write(
                dir.path().join("network"),
                format!(
                    "{admin_network}
config interface 'guest'
\toption device 'br-lan.101'
\toption proto 'static'
\toption ipaddr '192.168.{subnet}.1'
\toption netmask '255.255.255.0'
"
                ),
            )
            .unwrap();
            assert!(!pc
                .admits_ui_fallback(Ipv4Addr::new(192, 168, subnet, 50))
                .await
                .unwrap());
        }
    }

    #[tokio::test]
    async fn ui_fallback_rejects_an_unreadable_profile_policy() {
        let dir = temp_root("");
        std::fs::create_dir(dir.path().join("network")).unwrap();
        let pc = PortControl::new(dir.path().to_path_buf());
        assert!(pc
            .admits_ui_fallback(Ipv4Addr::new(192, 168, 101, 50))
            .await
            .is_err());
        assert!(parse_lan_addrs("invalid").is_err());
        assert!(parse_lan_addrs("{}").is_err());
    }

    #[tokio::test]
    async fn sni_admit_rule_reserves_the_port() {
        let dir = temp_root("");
        let pc = PortControl::new(dir.path().to_path_buf());
        let source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 8443);
        let target = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), 443);
        pc.add_sni_route(source, target, &["nas.example.com".to_string()], Some(3600))
            .await
            .unwrap();

        let outcome = apply_forward_uci(
            dir.path(),
            &section_name("11:22:33:44:55:66", 8443, Transport::default()),
            KIND_PCP,
            "11:22:33:44:55:66",
            Some("br-lan"),
            source,
            SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 60), 8443),
            1,
            Transport::default(),
        )
        .await
        .unwrap();
        assert!(matches!(outcome, ApplyOutcome::Conflict));
    }

    #[tokio::test]
    async fn sni_teardown_removes_the_admit_rule_inline() {
        let dir = temp_root("");
        let pc = PortControl::new(dir.path().to_path_buf());
        let source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 8443);
        let target = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), 443);
        let hostnames = vec!["nas.example.com".to_string()];
        pc.add_sni_route(source, target, &hostnames, Some(3600))
            .await
            .unwrap();

        let via = Via {
            pc: pc.clone(),
            kind: KIND_PCP,
            arrival: Arrival::Unchecked,
        };
        via.remove_sni_forward(source, target, &hostnames).await;

        let written = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(!written.contains("apf_sni_8443"));
    }

    #[tokio::test]
    async fn failed_sni_admission_preserves_an_existing_binding() {
        let dir = temp_root("");
        let pc = PortControl::new(dir.path().to_path_buf());
        let source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 8443);
        let target = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), 443);
        let hostnames = vec!["nas.example.com".to_string()];
        pc.add_sni_route(source, target, &hostnames, Some(3600))
            .await
            .unwrap();
        std::fs::remove_file(dir.path().join("firewall")).unwrap();
        std::fs::create_dir(dir.path().join("firewall")).unwrap();

        assert!(pc
            .add_sni_route(source, target, &hostnames, Some(3600))
            .await
            .is_err());
        assert_eq!(pc.sni.snapshot().len(), 1);

        let missing = temp_root("");
        std::fs::remove_file(missing.path().join("firewall")).unwrap();
        std::fs::create_dir(missing.path().join("firewall")).unwrap();
        let fresh = PortControl::new(missing.path().to_path_buf());
        assert!(fresh
            .add_sni_route(source, target, &hostnames, Some(3600))
            .await
            .is_err());
        assert!(fresh.sni.snapshot().is_empty());
    }

    #[tokio::test]
    async fn manual_port_use_displaces_sni_routes() {
        let dir = temp_root("");
        let pc = PortControl::new(dir.path().to_path_buf());
        let source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 8443);
        let target = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), 443);
        pc.add_sni_route(source, target, &["nas.example.com".to_string()], Some(3600))
            .await
            .unwrap();

        pc.displace_sni_routes(&[(8443, 8443)]).await;

        assert!(pc.sni.snapshot().is_empty());
        let written = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(!written.contains("apf_sni_8443"));
    }

    #[tokio::test]
    async fn removed_static_ip_identifies_offline_sni_routes() {
        let dir = temp_root("");
        let pc = PortControl::new(dir.path().to_path_buf());
        let source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 8443);
        let target = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), 443);
        pc.add_sni_route(source, target, &["nas.example.com".to_string()], Some(3600))
            .await
            .unwrap();

        pc.remove_sni_routes_for_ips(&["192.168.1.50".to_string()])
            .await;

        assert!(pc.sni.snapshot().is_empty());
        let written = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(!written.contains("apf_sni_8443"));
    }

    #[tokio::test]
    async fn sni_maintain_purges_strays_and_heals_missing() {
        let dir = temp_root("");
        let pc = PortControl::new(dir.path().to_path_buf());

        std::fs::write(
            dir.path().join("firewall"),
            "config rule 'apf_sni_9443'\n\
             \toption name 'SNI demux (hostname routes)'\n\
             \toption src 'wan'\n\
             \tlist proto 'tcp'\n\
             \toption dest_port '9443'\n\
             \toption target 'ACCEPT'\n\
             \toption enabled '1'\n\
             \toption _apf_label 'SNI'\n\
             \n\
             config rule 'startwrt_remote_80'\n\
             \toption name 'Remote access 80'\n\
             \toption src 'wan'\n\
             \tlist proto 'tcp'\n\
             \toption dest_port '80'\n\
             \toption target 'ACCEPT'\n",
        )
        .unwrap();
        pc.sni_maintain().await;
        let written = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(!written.contains("apf_sni_9443"), "stray rule purged");
        assert!(
            written.contains("startwrt_remote_80"),
            "non-SNI rules survive the purge"
        );

        let source = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 7), 8443);
        let target = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), 443);
        pc.add_sni_route(source, target, &["nas.example.com".to_string()], Some(3600))
            .await
            .unwrap();
        std::fs::write(dir.path().join("firewall"), "").unwrap();
        pc.sni_maintain().await;
        let written = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(written.contains("apf_sni_8443"), "rule healed");
        assert!(
            written.contains("option dest_ip '203.0.113.7'"),
            "rule admits only the listening address: {written}"
        );
    }
}
