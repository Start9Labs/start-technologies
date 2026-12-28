//! DNS injection: RFC 2136 UPDATE ingress for the router's resolver.
//!
//! The nft include `13-startwrt-dns-update-divert.nft` diverts UDP UPDATE
//! packets and every TCP connection arriving on a gateway's port 53 to the
//! listener here, on `DNS_UPDATE_ADDR`, and drops any other outside arrival
//! at that address. UDP queries stay with dnsmasq; a TCP connection's queries
//! pass through to its source's profile dnsmasq. Accepted records are rendered
//! into per-profile addn-hosts files that dnsmasq re-reads on SIGHUP.
//!
//! Only a LAN device or an inbound WireGuard peer holding the permission may
//! publish. `policy` decides two tiers. A TSIG-signed UPDATE (a peer, key
//! derived from its PSK) may publish any A/AAAA/CNAME/TXT record. An unsigned
//! one (a LAN device) must arrive over TCP and may publish A/AAAA records.
//! Both are refused a name under `lan.`. A name belongs to the first owner
//! that claims it.
//!
//! Records, ownership and the directory live in memory; clients re-assert
//! within 180 s of a restart.
//!
//! DHCPv6 names come from odhcpd's bound leases. Its hosts files outlive
//! expired leases and only wake the refresher.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures::StreamExt;
use hickory_server::proto::op::ResponseCode;
use hickory_server::proto::rr::{DNSClass, LowerName, Name, RData, Record, RecordType};
use hickory_server::server::Server;
use hickory_server::zone_handler::Catalog;
use inotify::{EventMask, EventStream, Inotify, WatchMask};
use rpc_toolkit::{from_fn_async_local, HandlerExt as _, ParentHandler};
use serde::{Deserialize, Serialize};
use startos::net::dns_update::derive_tsig_key;
use startos::net::dns_update::rfc2136::{
    DnsInjector, InjectedRecord, InjectingHandler, RecordStore, UpdateAuth,
};
use startos::util::future::NonDetachingJoinHandle;
use startos::util::sync::SyncMutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uciedit::openwrt::{DhcpHost, FirewallForwarding, FirewallZone, NetworkInterface, Odhcpd};
use uciedit::{parse_all, Arena, Configs, Line, LineComment, Section, Token};

use crate::device_names::{CachedName, LeaseName, Observation};
use crate::devices::{get_bridge_fdb, learned_bridge, lease_rank, ArpEntry, DhcpLease};
use crate::error::ErrorKind;
use crate::invoke::Invoke;
use crate::permissions::{self, Permission};
use crate::port_control::{supervise, uci_task};
use crate::prelude::*;
use crate::recent::Recent;
use crate::utils::{DeserializeStdin, HandlerExtSerde};
use crate::{CliContext, CtrlContext, Error, ServerContext};

/// The divert target, provisioned by netifd on `lo` outside profile subnets.
pub(crate) const DNS_UPDATE_ADDR: Ipv4Addr = Ipv4Addr::new(169, 254, 53, 53);
/// Above SmartDNS's 5300–9394 range.
const DNS_UPDATE_PORT: u16 = 9553;

/// Directory rebuild and sweep cadence.
const REFRESH_INTERVAL: Duration = Duration::from_secs(60);
/// Idle limit on a TCP client, and on each exchange with dnsmasq.
const TCP_IDLE_TIMEOUT: Duration = Duration::from_secs(10);
/// Concurrent TCP clients per profile; more are closed on accept.
const TCP_MAX_CLIENTS: usize = 16;
/// Refusal log lines per second, box-wide.
const REFUSAL_LOG_RATE: u32 = 20;
const INJECT_FILE_PREFIX: &str = "startwrt-dns-inject.dns_";
/// The domain every profile instance serves its devices under.
const LAN_DOMAIN: &str = "lan";
/// Followed by the interface, names odhcpd's hosts file for it.
const ODHCPD_HOSTS_PREFIX: &str = "odhcpd.hosts.";
/// How long a refresh waits for the rest of odhcpd's rewrite.
const ODHCPD_SETTLE: Duration = Duration::from_secs(1);
/// dnsmasq's list of the names a DHCP client may not take.
const BOGUS_HOSTNAME_FILE: &str = "/usr/share/dnsmasq/dhcpbogushostname.conf";
const BOGUS_HOSTNAME_TAG: &str = "dhcp_bogus_hostname";
const ETC_HOSTS: &str = "/etc/hosts";

/// The daemon's DNS-injection service; unset in CLI / `--configs-only` mode.
pub static DNS_INJECT: OnceLock<Arc<DnsInject>> = OnceLock::new();

/// The tmpfs addn-hosts file of a profile's dnsmasq instance. dnsmasq's ujail
/// bind-mounts it at instance start, so it must exist before dnsmasq starts
/// (the `startwrt-dnsinject` init script and profile creation create it) and
/// is only ever rewritten in place.
pub(crate) fn inject_hosts_path(interface: &str) -> String {
    format!("/tmp/{INJECT_FILE_PREFIX}{interface}")
}

/// Creates the profile's addn-hosts file if it is missing. An instance never
/// sees a file created after it started.
pub(crate) async fn ensure_hosts_file(interface: &str) {
    let path = inject_hosts_path(interface);
    if let Err(e) = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .await
    {
        tracing::warn!("creating {path}: {e}");
    }
}

const ALLOW_OPTION: &str = "_allow_dns_inject";

/// The value UCI reads for an option: its last.
fn option_value(section: &Section, name: &str) -> Option<String> {
    section.lines.iter().rev().find_map(|line| match line {
        Line::Option { option, value, .. } if option.as_str() == name => {
            Some(value.as_str().into_owned())
        }
        _ => None,
    })
}

pub(crate) fn peer_allows_dns_inject(section: &Section) -> bool {
    section.lines.iter().any(|line| {
        matches!(line, Line::Option { option, value, .. }
            if option.as_str() == ALLOW_OPTION && value.as_str() == "1")
    })
}

pub(crate) fn set_peer_dns_inject(section: &mut Section, allow: bool) {
    section.lines.retain(
        |line| !matches!(line, Line::Option { option, .. } if option.as_str() == ALLOW_OPTION),
    );
    if allow {
        let arena = section.arena;
        section.lines.push(Line::Option {
            option: Token::from_str(ALLOW_OPTION, arena),
            value: Token::from_str("1", arena),
            comment: LineComment::None,
        });
    }
}

/// Who injected a record: a LAN device on the profile it published from, or an
/// inbound WireGuard peer's public key.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Owner {
    Device {
        /// Uppercase.
        mac: String,
        profile: String,
    },
    WgPeer(String),
}

/// An address currently allowed to inject, resolved by the refresher.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Injector {
    owner: Owner,
    /// Profile interface (e.g. "lan") whose subnet holds this address.
    profile: String,
}

/// One profile's network identity, as the listener and renderer need it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ProfileNet {
    /// UCI interface name, e.g. "lan" / "guest".
    interface: String,
    /// L3 device, e.g. "br-lan.20".
    device: String,
    gateway: Ipv4Addr,
    /// Firewall zone, for the `lan_access` visibility relation.
    zone: String,
    /// The inbound-VPN device (`wg_<interface>`), when one is configured.
    wg_device: Option<String>,
}

/// State the injector's synchronous hooks read. A refresher task rebuilds it
/// from UCI, the DHCP leases and the neighbor table.
#[derive(Default)]
struct Directory {
    by_ip: BTreeMap<IpAddr, Injector>,
    /// Derived TSIG keys for inbound WireGuard peers, by tunnel address.
    wg_keys: BTreeMap<IpAddr, [u8; 32]>,
    /// First-come name ownership.
    owners: BTreeMap<(LowerName, RecordType), Owner>,
    profiles: Vec<ProfileNet>,
    /// `(viewer zone, source zone)` pairs the firewall forwards. A record is
    /// served only to zones that can reach its source.
    reach: BTreeSet<(String, String)>,
    hosts: HostNames,
    refusals: Refusals,
}

/// A device's name under `lan.`, placed in the profile whose subnet holds its
/// address.
#[derive(Clone, Debug, PartialEq, Eq)]
struct HostName {
    /// Lowercase.
    name: String,
    ip: Ipv4Addr,
    profile: String,
    audience: HostNameAudience,
    /// Orders devices claiming one name: a name set on the device, then the
    /// later lease expiry.
    rank: (bool, u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostNameAudience {
    Reachable,
    SourceOnly,
    OtherProfiles,
}

/// Profile → lowercase name → the addresses DHCPv6 leased under it there.
type Dhcpv6Names = BTreeMap<String, BTreeMap<String, BTreeSet<Ipv6Addr>>>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct HostNames {
    entries: Vec<HostName>,
    /// Profile → lowercase name → the addresses its own leases carry under
    /// it, counting only each device's newest lease. That profile's instance
    /// serves them itself and refuses a lease a name it already has at another
    /// address.
    leased: BTreeMap<String, BTreeMap<String, BTreeSet<Ipv4Addr>>>,
    v6: Dhcpv6Names,
    /// Profile → offline names learned from DHCPv4 leases.
    remembered: BTreeMap<String, BTreeSet<String>>,
}

impl HostNames {
    fn leases(&self, profile: &str, name: &str) -> bool {
        self.leased
            .get(profile)
            .is_some_and(|names| names.contains_key(name))
    }

    /// Device-specific name exceptions require a same-link neighbor binding.
    fn add_dhcpv6(
        &mut self,
        snapshot: &NetSnapshot,
        active: &Dhcpv6Leases,
        v4_leases: &NewestLeases<'_>,
        neighbors: &[crate::devices::ArpEntry],
        bogus: &[String],
        claims: &Claims,
    ) {
        let neighbors: HashMap<(&str, IpAddr), &crate::devices::ArpEntry> = neighbors
            .iter()
            .filter(|n| n.state != "FAILED")
            .filter_map(|n| Some(((n.interface.as_str(), n.ip.parse().ok()?), n)))
            .collect();
        let bound_clients = active.bound_clients();
        let v4_binding = |mac: &str| {
            let current = v4_leases.get(mac)?;
            Some((current.profile, &current.ip))
        };
        for profile in &snapshot.profiles {
            let Some(device) = active.device.get(&profile.device) else {
                continue;
            };
            let iface = &profile.interface;
            let link = profile.device.as_str();
            for lease in &device.leases {
                let Some(name) = lease.served_name() else {
                    continue;
                };
                let claim = claims.get(&name);
                let needs_assignment =
                    !snapshot.unfiltered.contains(iface) && is_bogus_hostname(&name, bogus);
                let lease_mac = lease.ethernet_mac();
                for addr in lease.valid_addresses() {
                    let observed = neighbors.get(&(link, IpAddr::V6(addr))).copied();
                    let mac = observed.map(|n| n.mac.as_str());
                    let preferred = mac.or(lease_mac.as_deref()).and_then(&v4_binding);
                    // IPv4 breaks ties between unconfirmed IPv6 bindings.
                    if observed.is_none_or(|n| n.state != "REACHABLE")
                        && preferred.is_some_and(|(other, _)| {
                            other.interface != *iface
                                && bound_clients.contains(&(
                                    other.device.as_str(),
                                    lease.duid.as_str(),
                                    lease.iaid,
                                ))
                        })
                    {
                        continue;
                    }
                    if needs_assignment
                        && !mac
                            .and_then(|mac| snapshot.named.get(mac))
                            .is_some_and(|assigned| assigned.eq_ignore_ascii_case(&name))
                    {
                        continue;
                    }
                    if let Some(claim) = claim {
                        let same_device = if claim.v6.is_empty() {
                            mac.is_some_and(|mac| {
                                v4_binding(mac).is_some_and(|(source, ip)| {
                                    source.interface == *iface && claim.v4.contains(ip)
                                }) || claim.v4.iter().any(|ip| {
                                    neighbors
                                        .get(&(link, IpAddr::V4(*ip)))
                                        .is_some_and(|n| n.mac == mac)
                                })
                            })
                        } else {
                            claim.v6.contains(&addr)
                        };
                        if !same_device {
                            continue;
                        }
                    }
                    self.v6
                        .entry(iface.clone())
                        .or_default()
                        .entry(name.clone())
                        .or_default()
                        .insert(addr);
                }
            }
        }
    }

    fn drop_claimed_v4(&mut self, claims: &Claims) {
        let v4_allows = |name: &str, ip: &Ipv4Addr| {
            claims
                .get(name)
                .is_none_or(|c| c.v4.is_empty() || c.v4.contains(ip))
        };
        self.entries.retain(|h| v4_allows(&h.name, &h.ip));
        for names in self.leased.values_mut() {
            names.retain(|name, ips| {
                ips.retain(|ip| v4_allows(name, ip));
                !ips.is_empty()
            });
        }
    }
}

/// The addresses the router's hosts files give one name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Claim {
    v4: BTreeSet<Ipv4Addr>,
    v6: BTreeSet<Ipv6Addr>,
}

/// Lowercase name under `lan.` → its claim.
type Claims = BTreeMap<String, Claim>;

/// What the refresher learns from one UCI pass, before live lease/neighbor
/// data joins it.
#[derive(Default)]
struct NetSnapshot {
    profiles: Vec<ProfileNet>,
    reach: BTreeSet<(String, String)>,
    /// Uppercase MAC → the profile interface it may publish from.
    grants: BTreeMap<String, String>,
    /// Uppercase MAC → its static reservations, one per profile.
    reserved: HashMap<String, Vec<Ipv4Addr>>,
    /// Uppercase MAC → the name set on the device.
    named: BTreeMap<String, String>,
    /// Permitted inbound-WG peer tunnel IP → (public key, profile).
    wg_peers: BTreeMap<Ipv4Addr, (String, String)>,
    /// Every inbound-WG peer's tunnel IP → its derived TSIG key, permitted or
    /// not.
    wg_keys: BTreeMap<Ipv4Addr, [u8; 32]>,
    /// odhcpd's `hostsdir`.
    odhcpd_hosts_dir: Option<PathBuf>,
    /// Profiles whose dnsmasq instance ignores the bogus-hostname list.
    unfiltered: BTreeSet<String>,
}

impl NetSnapshot {
    fn reservations(&self, mac: &str) -> &[Ipv4Addr] {
        self.reserved
            .get(mac)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
}

pub struct DnsInject {
    uci_root: PathBuf,
    injector: Arc<DnsInjector>,
    directory: Arc<SyncMutex<Directory>>,
    /// Latest record snapshot; the renderer always writes the newest one.
    render_rx: tokio::sync::watch::Receiver<Vec<InjectedRecord>>,
    /// Shared with the injector's `on_change`. The refresher sends on it too:
    /// the rendered files encode the directory as well as the records.
    render_tx: tokio::sync::watch::Sender<Vec<InjectedRecord>>,
    /// Wakes the refresher without waiting out the interval.
    poke: Arc<tokio::sync::Notify>,
    listener: tokio::sync::Mutex<Option<NonDetachingJoinHandle<()>>>,
}

impl DnsInject {
    pub fn new(uci_root: PathBuf) -> Arc<Self> {
        let directory = Arc::new(SyncMutex::new(Directory::default()));
        let (tx, rx) = tokio::sync::watch::channel(Vec::new());
        let render_tx = tx.clone();
        let injector = {
            let key_dir = directory.clone();
            let policy_dir = directory.clone();
            DnsInjector::new(
                Vec::new(),
                // `policy` is the one gate; it logs its refusals.
                |_| true,
                move |src| key_dir.peek(|d| d.wg_keys.get(&src).copied()),
                move |records| {
                    let _ = tx.send(records);
                },
                move |src, updates: &[Record], auth, _: &RecordStore| {
                    policy(&policy_dir, src, updates, auth)
                },
            )
        };
        Arc::new(Self {
            uci_root,
            injector,
            directory,
            render_rx: rx,
            render_tx,
            poke: Arc::new(tokio::sync::Notify::new()),
            listener: tokio::sync::Mutex::new(None),
        })
    }

    /// Wakes the refresher now; a revocation drops the device's records on
    /// this pass.
    pub fn invalidate(&self) {
        self.poke.notify_one();
    }

    /// Addresses recently refused for lacking the permission.
    pub fn asking_sources(&self) -> HashSet<IpAddr> {
        self.directory.peek(|d| d.refusals.asking(Instant::now()))
    }
}

/// Run the service for the life of the daemon.
pub async fn run(di: Arc<DnsInject>) {
    // The rendered files outlived the last daemon; the records did not.
    purge_rendered_files().await;
    tokio::join!(
        supervise("dns-inject refresh", di.clone(), run_refresh),
        supervise("dns-inject render", di, run_render),
    );
}

async fn run_refresh(di: Arc<DnsInject>) {
    let mut odhcpd = OdhcpdWatch::default();
    loop {
        match refresh(&di).await {
            Ok(hosts_dir) => odhcpd.follow(hosts_dir),
            Err(e) => tracing::warn!("dns-inject refresh failed: {e}"),
        }
        tokio::select! {
            _ = tokio::time::sleep(REFRESH_INTERVAL) => {}
            _ = di.poke.notified() => {}
            _ = odhcpd.changed() => {}
        }
    }
}

/// Wakes the refresher when odhcpd replaces one of its hosts files.
#[derive(Default)]
struct OdhcpdWatch {
    dir: Option<PathBuf>,
    events: Option<EventStream<[u8; 1024]>>,
}

impl OdhcpdWatch {
    /// Creates a missing directory. A failed watch is retried on the next call,
    /// and warned of once per directory.
    fn follow(&mut self, dir: Option<PathBuf>) {
        if dir == self.dir && self.events.is_some() {
            return;
        }
        let moved = dir != self.dir;
        self.events = dir.as_deref().and_then(|dir| {
            watch_hosts_dir(dir)
                .map_err(|e| {
                    if moved {
                        tracing::warn!("watching {}: {e}", dir.display())
                    }
                })
                .ok()
        });
        self.dir = dir;
    }

    /// Returns once odhcpd's rewrite has settled, or the watch has ended; pends
    /// while nothing is watched. An ended watch is dropped until the next
    /// `follow`.
    async fn changed(&mut self) {
        if self.next_change().await.is_none() {
            return std::future::pending().await;
        }
        tokio::time::sleep(ODHCPD_SETTLE).await;
        while let Some(Some(true)) = futures::FutureExt::now_or_never(self.next_change()) {}
    }

    /// `Some(true)` on a rewrite, `Some(false)` when the watch ends.
    async fn next_change(&mut self) -> Option<bool> {
        let events = self.events.as_mut()?;
        loop {
            match events.next().await {
                Some(Ok(e)) if e.mask.contains(EventMask::IGNORED) => break,
                Some(Ok(e))
                    if e.mask.contains(EventMask::Q_OVERFLOW)
                        || e.name
                            .as_deref()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with(ODHCPD_HOSTS_PREFIX)) =>
                {
                    return Some(true)
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => {
                    tracing::warn!("watching odhcpd's hosts files: {e}");
                    break;
                }
                None => break,
            }
        }
        self.events = None;
        Some(false)
    }
}

/// odhcpd writes a temporary file and renames it over the hosts file.
fn watch_hosts_dir(dir: &Path) -> std::io::Result<EventStream<[u8; 1024]>> {
    std::fs::create_dir_all(dir)?;
    let inotify = Inotify::init()?;
    inotify.watches().add(dir, WatchMask::MOVED_TO)?;
    inotify.into_event_stream([0; 1024])
}

/// Rebuilds the directory, sweeps stale records and retries a failed listener bind.
/// Returns odhcpd's hosts directory.
async fn refresh(di: &Arc<DnsInject>) -> Result<Option<PathBuf>, Error> {
    let uci_root = di.uci_root.clone();
    let (snapshot, networks) = uci_task(move || async move {
        let arena = Arena::new();
        let cfgs = parse_all(
            &uci_root,
            &arena,
            &["startwrt", "network", "dhcp", "firewall"],
        )
        .await?;
        let lookup = crate::profiles::Lookup::parse(ServerContext::default(), &cfgs)?;
        let networks = crate::reservations::profile_networks(&cfgs, &lookup);
        Ok((read_snapshot(&cfgs)?, networks))
    })
    .await?;

    let writer = crate::device_names::writer().await;
    let leases = crate::devices::current_leases().await.unwrap_or_default();
    let profile_leases = profile_leases(&snapshot, &leases);
    writer
        .commit(
            &dhcpv4_name_observations(
                &snapshot,
                &profile_leases.newest,
                &crate::device_names::load_all(),
            ),
            chrono::Utc::now().timestamp(),
        )
        .await;
    let remembered = crate::device_names::load_all();
    let active = if snapshot.odhcpd_hosts_dir.is_some() && !snapshot.profiles.is_empty() {
        read_dhcpv6_leases().await.unwrap_or_default()
    } else {
        Dhcpv6Leases::default()
    };
    let neigh = tokio::process::Command::new("ip")
        .args(["neigh", "show"])
        .invoke(ErrorKind::Network.into())
        .await
        .ok()
        .and_then(|out| String::from_utf8(out).ok())
        .unwrap_or_default();
    let neighbors = crate::devices::parse_neigh_output(&neigh);
    let bridges: Bridges = get_bridge_fdb()
        .await
        .into_iter()
        .filter_map(|(mac, fdb)| {
            let bridge = learned_bridge(Some(&fdb), None, &networks)?.to_owned();
            Some((mac, bridge))
        })
        .collect();
    let hosts = read_host_names(
        &snapshot,
        &profile_leases,
        &remembered,
        &active,
        &neighbors,
        &bridges,
        &NameFiles::system(),
    )
    .await;
    let (by_ip, wg_keys) = injectors(&snapshot, &leases, &neighbors);

    let stale = di.injector.prune_rrsets(|records| {
        di.directory.mutate(|d| {
            d.by_ip = by_ip;
            d.wg_keys = wg_keys;
            d.profiles = snapshot.profiles.clone();
            d.reach = snapshot.reach.clone();
            d.hosts = hosts;
            sweep_owners(d, &snapshot, &leases, &neighbors, records)
        })
    });
    // The daemon's default filter is `warn`.
    for (name, rtype) in stale {
        tracing::warn!(
            "DNS-inject sweep dropped {name} {rtype}: its owner no longer holds \
             the permission or the address it published from"
        );
    }

    // The rendered files encode the directory too; the renderer's content
    // diff keeps a quiet pass free.
    di.render_tx.send_replace(di.injector.list());

    ensure_listener(di).await;
    Ok(snapshot.odhcpd_hosts_dir)
}

/// The device's addresses on the profile: reservations and leases in its
/// subnet, and neighbor entries on its device.
fn device_addrs(
    snapshot: &NetSnapshot,
    leases: &[crate::devices::DhcpLease],
    neighbors: &[crate::devices::ArpEntry],
    mac: &str,
    net: &ProfileNet,
) -> BTreeSet<Ipv4Addr> {
    let on_profile = |ip: &Ipv4Addr| {
        profile_for(&snapshot.profiles, *ip).is_some_and(|p| p.interface == net.interface)
    };
    let reserved = snapshot.reservations(mac).iter().copied();
    let leased = leases
        .iter()
        .filter(|l| l.mac.eq_ignore_ascii_case(mac))
        .filter_map(|l| l.ip.parse().ok());
    let seen = neighbors
        .iter()
        .filter(|e| e.interface == net.device && e.mac.eq_ignore_ascii_case(mac))
        .filter_map(|e| e.ip.parse().ok());
    reserved
        .chain(leased)
        .chain(seen)
        .filter(on_profile)
        .collect()
}

/// The addresses allowed to inject, and the TSIG keys of every peer.
fn injectors(
    snapshot: &NetSnapshot,
    leases: &[crate::devices::DhcpLease],
    neighbors: &[crate::devices::ArpEntry],
) -> (BTreeMap<IpAddr, Injector>, BTreeMap<IpAddr, [u8; 32]>) {
    let mut by_ip: BTreeMap<IpAddr, Injector> = BTreeMap::new();
    for (mac, profile) in &snapshot.grants {
        let Some(net) = snapshot.profiles.iter().find(|p| &p.interface == profile) else {
            continue;
        };
        for ip in device_addrs(snapshot, leases, neighbors, mac, net) {
            by_ip.insert(
                IpAddr::V4(ip),
                Injector {
                    owner: Owner::Device {
                        mac: mac.clone(),
                        profile: profile.clone(),
                    },
                    profile: profile.clone(),
                },
            );
        }
    }
    for (ip, (pubkey, profile)) in &snapshot.wg_peers {
        by_ip.insert(
            IpAddr::V4(*ip),
            Injector {
                owner: Owner::WgPeer(pubkey.clone()),
                profile: profile.clone(),
            },
        );
    }
    let wg_keys = snapshot
        .wg_keys
        .iter()
        .map(|(ip, key)| (IpAddr::V4(*ip), *key))
        .collect();
    (by_ip, wg_keys)
}

/// The (name, rtype) rrsets whose owner lost the permission, the peer entry,
/// or the address it published from.
fn sweep_owners(
    d: &mut Directory,
    snapshot: &NetSnapshot,
    leases: &[crate::devices::DhcpLease],
    neighbors: &[crate::devices::ArpEntry],
    records: &[InjectedRecord],
) -> Vec<(LowerName, RecordType)> {
    let mut stale = Vec::new();
    for ((name, rtype), owner) in &d.owners {
        let mut published = records
            .iter()
            .filter(|r| &LowerName::from(&r.name) == name && r.rtype == *rtype);
        let live = match owner {
            Owner::Device { mac, profile } => {
                let net = snapshot
                    .profiles
                    .iter()
                    .find(|p| &p.interface == profile)
                    .filter(|_| snapshot.grants.get(mac) == Some(profile));
                net.is_some_and(|net| {
                    let held = device_addrs(snapshot, leases, neighbors, mac, net);
                    published.all(|r| match r.source {
                        IpAddr::V4(source) => held.contains(&source),
                        IpAddr::V6(_) => true,
                    })
                })
            }
            Owner::WgPeer(pubkey) => snapshot.wg_peers.values().any(|(pk, _)| pk == pubkey),
        };
        if !live {
            stale.push((name.clone(), *rtype));
        }
    }
    for key in &stale {
        d.owners.remove(key);
    }
    // A withdrawn name releases its claim.
    d.owners.retain(|(name, rtype), _| {
        records
            .iter()
            .any(|r| &LowerName::from(&r.name) == name && r.rtype == *rtype)
    });
    stale
}

/// Whether dnsmasq serves a lease under `name`: a letter or digit, then up to
/// 62 letters, digits, hyphens or underscores.
fn servable_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= 63
        && bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The lowercase names a dnsmasq conf's `dhcp-name-match` lines tag as bogus.
/// A trailing `*` matches any suffix.
fn bogus_hostnames(conf: &str) -> Vec<String> {
    conf.lines()
        .filter_map(|line| line.trim().strip_prefix("dhcp-name-match="))
        .filter_map(|value| {
            let (tag, name) = value.split_once(',')?;
            (tag.strip_prefix("set:").unwrap_or(tag) == BOGUS_HOSTNAME_TAG)
                .then(|| name.trim().to_ascii_lowercase())
        })
        .collect()
}

/// Takes a lowercase name.
fn is_bogus_hostname(name: &str, bogus: &[String]) -> bool {
    bogus.iter().any(|b| match b.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => name == b,
    })
}

/// Where the names a device may not take are read from.
struct NameFiles {
    bogus: PathBuf,
    etc_hosts: PathBuf,
    shared_hosts: PathBuf,
}

impl NameFiles {
    fn system() -> Self {
        Self {
            bogus: BOGUS_HOSTNAME_FILE.into(),
            etc_hosts: ETC_HOSTS.into(),
            shared_hosts: crate::devices::DNSMASQ_HOSTS_DIR.into(),
        }
    }
}

/// The device names to serve, over both families.
async fn read_host_names(
    snapshot: &NetSnapshot,
    leases: &ProfileLeases<'_>,
    remembered: &HashMap<String, CachedName>,
    active: &Dhcpv6Leases,
    neighbors: &[ArpEntry],
    bridges: &Bridges,
    files: &NameFiles,
) -> HostNames {
    let mut hosts = host_names(snapshot, leases, remembered, neighbors, bridges);
    let claims = router_claims(&files.etc_hosts, &files.shared_hosts).await;
    if !active.device.is_empty() {
        let bogus = tokio::fs::read_to_string(&files.bogus)
            .await
            .map(|conf| bogus_hostnames(&conf))
            .unwrap_or_default();
        hosts.add_dhcpv6(snapshot, active, &leases.newest, neighbors, &bogus, &claims);
    }
    hosts.drop_claimed_v4(&claims);
    hosts
}

/// What the router's own hosts files hold.
async fn router_claims(etc_hosts: &Path, hosts_dir: &Path) -> Claims {
    let mut files = vec![etc_hosts.to_path_buf()];
    if let Ok(mut dir) = tokio::fs::read_dir(hosts_dir).await {
        while let Ok(Some(entry)) = dir.next_entry().await {
            if entry.file_name().to_str().is_some_and(router_hosts_file) {
                files.push(entry.path());
            }
        }
    }
    let mut claims = Claims::new();
    for file in files {
        if let Ok(content) = tokio::fs::read_to_string(file).await {
            add_hosts_file(&mut claims, &content);
        }
    }
    claims
}

/// Excludes odhcpd leases and files not yet moved into place.
fn router_hosts_file(name: &str) -> bool {
    let unrenamed = name.starts_with('.')
        || name
            .strip_prefix("dhcp.")
            .and_then(|rest| rest.rsplit_once('.'))
            .is_some_and(|(_, pid)| pid.bytes().all(|b| b.is_ascii_digit()));
    !unrenamed && !name.starts_with(ODHCPD_HOSTS_PREFIX)
}

/// A bare name stands for itself under `lan.`.
fn add_hosts_file(claims: &mut Claims, content: &str) {
    let lan_suffix = format!(".{LAN_DOMAIN}");
    for line in content.lines() {
        let mut fields = line
            .split('#')
            .next()
            .unwrap_or_default()
            .split_whitespace();
        let Some(Ok(ip)) = fields.next().map(str::parse::<IpAddr>) else {
            continue;
        };
        for name in fields.map(str::to_ascii_lowercase) {
            let canonical = name.strip_suffix('.').unwrap_or(&name);
            let label = canonical.strip_suffix(&lan_suffix).unwrap_or(canonical);
            if label.is_empty() || label.contains('.') {
                continue;
            }
            let claim = claims.entry(label.to_string()).or_default();
            match ip {
                IpAddr::V4(ip) => claim.v4.insert(ip),
                IpAddr::V6(ip) => claim.v6.insert(ip),
            };
        }
    }
}

#[derive(Default, Deserialize)]
struct Dhcpv6Leases {
    device: BTreeMap<String, Dhcpv6DeviceLeases>,
}

impl Dhcpv6Leases {
    fn bound_clients(&self) -> HashSet<(&str, &str, i32)> {
        self.device
            .iter()
            .flat_map(|(device, leases)| {
                leases
                    .leases
                    .iter()
                    .filter(|lease| lease.is_bound() && lease.valid_addresses().next().is_some())
                    .map(move |lease| (device.as_str(), lease.duid.as_str(), lease.iaid))
            })
            .collect()
    }
}

#[derive(Deserialize)]
struct Dhcpv6DeviceLeases {
    leases: Vec<Dhcpv6Lease>,
}

#[derive(Deserialize)]
struct Dhcpv6Lease {
    duid: String,
    iaid: i32,
    hostname: String,
    flags: Vec<String>,
    /// ubus prints unsigned lifetimes as signed 32-bit integers.
    valid: i32,
    #[serde(default, rename = "ipv6-addr")]
    addresses: Vec<Dhcpv6LeaseAddress>,
}

impl Dhcpv6Lease {
    fn is_bound(&self) -> bool {
        self.valid != 0 && self.flags.iter().any(|f| f == "bound")
    }

    /// The lowercase name odhcpd's hosts file gives a bound lease.
    fn served_name(&self) -> Option<String> {
        (self.is_bound() && servable_name(&self.hostname) && !self.hostname.ends_with(['-', '_']))
            .then(|| self.hostname.to_ascii_lowercase())
    }

    fn valid_addresses(&self) -> impl Iterator<Item = Ipv6Addr> + '_ {
        self.addresses
            .iter()
            .filter(|a| a.valid != 0)
            .map(|a| a.address)
    }

    /// Client-supplied identity; not sufficient to inherit a configured name.
    fn ethernet_mac(&self) -> Option<String> {
        let mac = self
            .duid
            .strip_prefix("00010001")
            .and_then(|llt| llt.get(8..))
            .or_else(|| self.duid.strip_prefix("00030001"))?;
        crate::device_ident::normalize_mac(mac)
    }
}

#[derive(Deserialize)]
struct Dhcpv6LeaseAddress {
    address: Ipv6Addr,
    #[serde(rename = "valid-lifetime")]
    valid: i32,
}

async fn read_dhcpv6_leases() -> Result<Dhcpv6Leases, Error> {
    let output = tokio::process::Command::new("ubus")
        .args(["call", "dhcp", "ipv6leases"])
        .invoke(ErrorKind::Network.into())
        .await?;
    Ok(serde_json::from_str(&String::from_utf8_lossy(&output))?)
}

type NewestLeases<'a> = BTreeMap<&'a str, ProfileLease<'a>>;

#[derive(Default)]
struct ProfileLeases<'a> {
    newest: NewestLeases<'a>,
    /// An older lease can still hold an address on a profile the device left.
    addresses: HashSet<Ipv4Addr>,
}

struct ProfileLease<'a> {
    lease: &'a DhcpLease,
    ip: Ipv4Addr,
    profile: &'a ProfileNet,
    served_here: bool,
}

/// Unattributed lease files cannot place a device in a profile.
fn profile_leases<'a>(snapshot: &'a NetSnapshot, leases: &'a [DhcpLease]) -> ProfileLeases<'a> {
    let mut attributed = ProfileLeases::default();
    for lease in leases {
        let Some(instance) = lease.instance.as_deref() else {
            continue;
        };
        let Ok(ip) = lease.ip.parse::<Ipv4Addr>() else {
            continue;
        };
        let Some(profile) = profile_for(&snapshot.profiles, ip) else {
            continue;
        };
        let instance_profile = instance.strip_prefix("dns_");
        if instance_profile.is_some_and(|interface| interface != profile.interface) {
            continue;
        }
        attributed.addresses.insert(ip);
        let mac = lease.mac.as_str();
        if attributed
            .newest
            .get(mac)
            .is_none_or(|held| lease_rank(lease) > lease_rank(held.lease))
        {
            attributed.newest.insert(
                mac,
                ProfileLease {
                    lease,
                    ip,
                    profile,
                    served_here: instance_profile.is_some(),
                },
            );
        }
    }
    attributed
}

fn servable_device_name<'a>(
    snapshot: &'a NetSnapshot,
    mac: &str,
    hostname: Option<&'a str>,
) -> Option<(&'a str, bool)> {
    let assigned = snapshot.named.get(mac).map(String::as_str);
    let name = assigned.or(hostname).filter(|name| servable_name(name))?;
    Some((name, assigned.is_some()))
}

/// Durable claims require a lease from the profile's own instance. A remembered
/// hostname that matches the assigned name is marked as configured.
fn dhcpv4_name_observations(
    snapshot: &NetSnapshot,
    newest: &NewestLeases<'_>,
    remembered: &HashMap<String, CachedName>,
) -> Vec<Observation> {
    let unleased = remembered
        .iter()
        .filter(|(mac, _)| !newest.contains_key(mac.as_str()))
        .filter_map(|(mac, cached)| {
            let mut lease_name = cached.lease_name.clone()?;
            lease_name
                .mark_configured(snapshot.named.get(mac)?)
                .then(|| Observation {
                    mac: mac.clone(),
                    hostname: None,
                    lease_name: Some(lease_name),
                    fingerprint: None,
                })
        });
    newest
        .values()
        .filter(|current| current.served_here)
        .filter_map(|current| {
            let hostname = current.lease.sent_hostname();
            let (name, assigned) = servable_device_name(snapshot, &current.lease.mac, hostname)?;
            let mut lease_name = LeaseName {
                profile: current.profile.interface.clone(),
                hostname: hostname.map(str::to_owned),
                configured: false,
            };
            if assigned {
                lease_name.mark_configured(name);
            }
            Some(Observation {
                mac: current.lease.mac.clone(),
                hostname: lease_name.hostname.clone(),
                lease_name: Some(lease_name),
                fingerprint: None,
            })
        })
        .chain(unleased)
        .collect()
}

/// Uppercase MAC → the profile device the LAN bridge last learned it on.
type Bridges = HashMap<String, String>;

/// The addresses other profiles are given for a device without a lease.
/// An unleased name cannot use an address held by a live lease.
/// A remembered DHCP hostname stays on its lease profile. A device that never
/// leased keeps every reservation unless its learned profile has one.
fn unleased_addrs(
    snapshot: &NetSnapshot,
    leased_addrs: &HashSet<Ipv4Addr>,
    neighbors: &[ArpEntry],
    bridges: &Bridges,
    mac: &str,
    assigned: bool,
    last: Option<&LeaseName>,
) -> Vec<Ipv4Addr> {
    let reserved = snapshot.reservations(mac);
    let on_last = |p: &ProfileNet| last.is_some_and(|l| l.profile == p.interface);
    let bridge = bridges.get(mac).map(String::as_str).filter(|_| assigned);
    let learned_on = bridge.or_else(|| {
        snapshot
            .profiles
            .iter()
            .find(|p| on_last(p))
            .map(|p| p.device.as_str())
    });
    let available_profile =
        |ip| profile_for(&snapshot.profiles, ip).filter(|_| !leased_addrs.contains(&ip));
    let confirmed = HashSet::new();
    let seen: Vec<_> = neighbors
        .iter()
        .filter(|e| e.mac == mac && e.has_usable_nud_state())
        .filter_map(|e| {
            let ip = e.ip.parse().ok()?;
            let p = available_profile(ip)?;
            if p.device != e.interface {
                return None;
            }
            let on_profile = if assigned {
                e.state == "REACHABLE" || bridge.is_none_or(|b| p.device == b)
            } else {
                on_last(p)
            };
            on_profile.then_some((ip, e))
        })
        .collect();
    let best = seen.iter().min_by_key(|(ip, e)| {
        (
            e.placement_key(&confirmed, learned_on),
            !reserved.contains(ip),
        )
    });
    if let Some(&(ip, placed)) = best {
        let fixed = seen
            .iter()
            .filter(|_| assigned)
            .find(|(ip, e)| e.interface == placed.interface && reserved.contains(ip));
        return vec![fixed.map_or(ip, |&(fixed, _)| fixed)];
    }
    let (expected, other): (Vec<_>, Vec<_>) = reserved
        .iter()
        .filter_map(|&ip| Some((ip, available_profile(ip)?)))
        .partition(|(_, p)| match bridge {
            Some(bridge) => p.device == bridge,
            None => on_last(p),
        });
    let ips = if expected.is_empty() && last.is_none() {
        other
    } else {
        expected
    };
    ips.into_iter().map(|(ip, _)| ip).collect()
}

/// An addressless name still claims its remembered lease profile.
fn host_names(
    snapshot: &NetSnapshot,
    leases: &ProfileLeases<'_>,
    remembered: &HashMap<String, CachedName>,
    neighbors: &[ArpEntry],
    bridges: &Bridges,
) -> HostNames {
    let newest = &leases.newest;
    let mut hosts = HostNames::default();
    for current in newest.values() {
        if current.served_here && servable_name(&current.lease.hostname) {
            hosts
                .leased
                .entry(current.profile.interface.clone())
                .or_default()
                .entry(current.lease.hostname.to_ascii_lowercase())
                .or_default()
                .insert(current.ip);
        }
    }
    for (mac, cached) in remembered {
        if newest.contains_key(mac.as_str()) {
            continue;
        }
        let Some(lease_name) = &cached.lease_name else {
            continue;
        };
        let Some((name, _)) = servable_device_name(snapshot, mac, lease_name.hostname.as_deref())
        else {
            continue;
        };
        hosts
            .remembered
            .entry(lease_name.profile.clone())
            .or_default()
            .insert(name.to_ascii_lowercase());
    }
    let macs: BTreeSet<&str> = newest
        .keys()
        .copied()
        .chain(snapshot.named.keys().map(String::as_str))
        .chain(remembered.keys().map(String::as_str))
        .collect();
    for mac in macs {
        let lease = newest.get(mac);
        let last = remembered.get(mac).and_then(|c| c.lease_name.as_ref());
        let hostname = match lease {
            Some(l) => l.lease.sent_hostname(),
            None => last.and_then(LeaseName::unassigned_hostname),
        };
        let Some((name, assigned)) = servable_device_name(snapshot, mac, hostname) else {
            continue;
        };
        let ips = match lease {
            Some(l) => vec![(l.ip, HostNameAudience::Reachable)],
            None => {
                let local = snapshot
                    .reservations(mac)
                    .iter()
                    .filter(|ip| assigned && !leases.addresses.contains(ip))
                    .map(|&ip| (ip, HostNameAudience::SourceOnly));
                let shared = unleased_addrs(
                    snapshot,
                    &leases.addresses,
                    neighbors,
                    bridges,
                    mac,
                    assigned,
                    last,
                )
                .into_iter()
                .map(|ip| (ip, HostNameAudience::OtherProfiles));
                local.chain(shared).collect()
            }
        };
        for (ip, audience) in ips {
            let Some(p) = profile_for(&snapshot.profiles, ip) else {
                continue;
            };
            hosts.entries.push(HostName {
                name: name.to_ascii_lowercase(),
                ip,
                profile: p.interface.clone(),
                audience,
                rank: (assigned, lease.map_or(0, |l| lease_rank(l.lease))),
            });
        }
    }
    hosts
}

/// Which profile's /24 contains `ip`. Every profile subnet is a /24, and
/// inbound-VPN peers are allocated inside their profile's.
fn profile_for(profiles: &[ProfileNet], ip: Ipv4Addr) -> Option<&ProfileNet> {
    profiles
        .iter()
        .find(|p| p.gateway.octets()[..3] == ip.octets()[..3])
}

fn read_snapshot(cfgs: &Configs) -> Result<NetSnapshot, Error> {
    let mut snapshot = NetSnapshot::default();

    // Profile → interface section, zone, inbound-VPN interface.
    let mut zones: Vec<(String, Vec<String>)> = Vec::new();
    cfgs["firewall"].each::<FirewallZone, Error>(|_, zone| {
        zones.push((zone.name.clone(), zone.network.clone()));
    })?;
    cfgs["firewall"].each::<FirewallForwarding, Error>(|_, fwd| {
        snapshot.reach.insert((fwd.src, fwd.dest));
    })?;
    cfgs["startwrt"].each::<crate::profiles::UciProfile, Error>(|_, profile| {
        let iface = profile.interface.clone();
        let Some((gateway, device)) = cfgs["network"].sections.iter().find_map(|s| {
            if s.name().as_deref() != Some(iface.as_str()) {
                return None;
            }
            let net = s.get::<NetworkInterface>().ok()?;
            Some((net.ipv4()?, net.device))
        }) else {
            return;
        };
        let zone = zones
            .iter()
            .find(|(_, networks)| networks.iter().any(|n| n == &iface))
            .map(|(name, _)| name.clone())
            .unwrap_or_else(|| format!("vlan_{iface}"));
        let wg_name = format!("wg_{iface}");
        let wg_section = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some(wg_name.as_str()));
        snapshot.profiles.push(ProfileNet {
            interface: iface,
            device,
            gateway,
            zone,
            wg_device: wg_section.map(|_| wg_name.clone()),
        });
    })?;

    snapshot.grants = permissions::grants(&cfgs["dhcp"], Permission::DnsInjection)
        .into_iter()
        .collect();
    cfgs["dhcp"].each::<DhcpHost, Error>(|_, host| {
        if let Some(ip) = host.ip.as_deref().and_then(|ip| ip.parse().ok()) {
            snapshot
                .reserved
                .entry(host.mac.to_uppercase())
                .or_default()
                .push(ip);
        }
        if let Some(name) = host.name.filter(|n| !n.is_empty()) {
            snapshot.named.insert(host.mac.to_uppercase(), name);
        }
    })?;
    cfgs["dhcp"].each::<Odhcpd, Error>(|_, odhcpd| {
        snapshot.odhcpd_hosts_dir = odhcpd
            .hostsdir
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from);
    })?;
    for section in cfgs["dhcp"].sections.iter().filter(|s| s.ty() == "dnsmasq") {
        if option_value(section, "dhcpbogushostname").and_then(|v| uciedit::uci_bool(&v))
            != Some(false)
        {
            continue;
        }
        if let Some(profile) = section
            .name()
            .and_then(|n| n.strip_prefix("dns_").map(str::to_string))
        {
            snapshot.unfiltered.insert(profile);
        }
    }

    // `wireguard_wg_<iface>` peer sections: public key, PSK, tunnel /32.
    for p in &snapshot.profiles {
        let Some(wg) = &p.wg_device else { continue };
        let peer_ty = format!("wireguard_{wg}");
        for section in &cfgs["network"].sections {
            if section.ty() != peer_ty {
                continue;
            }
            let mut pubkey = None;
            let mut psk = None;
            let mut ip = None;
            for line in &section.lines {
                match line {
                    Line::Option { option, value, .. } => match &*option.as_str() {
                        "public_key" => pubkey = Some(value.as_str().to_string()),
                        "preshared_key" => psk = Some(value.as_str().to_string()),
                        _ => {}
                    },
                    Line::List { list, item, .. } if list.as_str() == "allowed_ips" => {
                        if let Some(v4) = item
                            .as_str()
                            .split('/')
                            .next()
                            .and_then(|s| s.parse::<Ipv4Addr>().ok())
                        {
                            ip = Some(v4);
                        }
                    }
                    _ => {}
                }
            }
            let (Some(pubkey), Some(psk), Some(ip)) = (pubkey, psk, ip) else {
                continue;
            };
            use base64::Engine;
            let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(&psk) else {
                continue;
            };
            let Ok(psk) = <[u8; 32]>::try_from(bytes) else {
                continue;
            };
            snapshot.wg_keys.insert(ip, derive_tsig_key(&psk));
            if peer_allows_dns_inject(section) {
                snapshot.wg_peers.insert(ip, (pubkey, p.interface.clone()));
            }
        }
    }
    Ok(snapshot)
}

/// The tiered `pre_update` policy. Every record is validated before any
/// ownership is claimed.
fn policy(
    directory: &SyncMutex<Directory>,
    src: IpAddr,
    updates: &[Record],
    auth: UpdateAuth,
) -> ResponseCode {
    // The client sees only a generic failure.
    directory.mutate(|d| match check(d, src, updates, auth) {
        Ok(owner) => {
            claim(d, &owner, updates);
            d.refusals.admit(src);
            ResponseCode::NoError
        }
        Err(why) => {
            if d.refusals.record(src, &why, Instant::now()) {
                log_refusal(src, &why);
            }
            ResponseCode::Refused
        }
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Refusal {
    NotPermitted,
    NeedsTcp,
    LanZone(LowerName),
    NotInjectable(RecordType),
    NeedsSignature(RecordType),
    OwnedByOther(LowerName),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::NotPermitted => f.write_str(
                "source holds no known address assignment with the DNS-injection permission",
            ),
            Refusal::NeedsTcp => f.write_str("an unsigned update must arrive over TCP"),
            Refusal::LanZone(name) => write!(f, "{name} is inside the reserved `lan.` zone"),
            Refusal::NotInjectable(rtype) => write!(f, "record type {rtype} is not injectable"),
            Refusal::NeedsSignature(rtype) => {
                write!(f, "record type {rtype} needs a signed update")
            }
            Refusal::OwnedByOther(name) => write!(f, "{name} is owned by another device"),
        }
    }
}

/// The latest refusal of each source since it was last admitted.
#[derive(Default)]
struct Refusals(Recent<IpAddr, Option<Refusal>>);

impl Refusals {
    /// Whether the reason is new for the source.
    fn record(&mut self, src: IpAddr, why: &Refusal, now: Instant) -> bool {
        let reason = self.0.touch(src, now);
        if reason.as_ref() == Some(why) {
            return false;
        }
        *reason = Some(why.clone());
        true
    }

    fn admit(&mut self, src: IpAddr) {
        self.0.forget(&src);
    }

    /// Sources recently refused for lacking the permission.
    fn asking(&self, now: Instant) -> HashSet<IpAddr> {
        self.0
            .recent(now)
            .filter(|(_, reason)| **reason == Some(Refusal::NotPermitted))
            .map(|(src, _)| *src)
            .collect()
    }
}

/// The update's owner, when the directory admits every record.
fn check(
    d: &Directory,
    src: IpAddr,
    updates: &[Record],
    auth: UpdateAuth,
) -> Result<Owner, Refusal> {
    // An unproven source never reaches the permission check.
    if !auth.tsig && !auth.tcp {
        return Err(Refusal::NeedsTcp);
    }
    let owner = d
        .by_ip
        .get(&src)
        .map(|i| i.owner.clone())
        .ok_or(Refusal::NotPermitted)?;
    let held_by_other = |name: &LowerName, rtype: RecordType| {
        d.owners
            .get(&(name.clone(), rtype))
            .is_some_and(|o| *o != owner)
    };
    for rec in updates {
        let name = LowerName::from(&rec.name);
        // dnsmasq is authoritative for `lan.`.
        if lan_zone().zone_of(&name) {
            return Err(Refusal::LanZone(name));
        }
        let rtype = rec.record_type();
        let held = match rec.dns_class {
            DNSClass::IN => {
                if !matches!(
                    rtype,
                    RecordType::A | RecordType::AAAA | RecordType::CNAME | RecordType::TXT
                ) {
                    return Err(Refusal::NotInjectable(rtype));
                }
                if !auth.tsig && !matches!(rtype, RecordType::A | RecordType::AAAA) {
                    return Err(Refusal::NeedsSignature(rtype));
                }
                held_by_other(&name, rtype)
            }
            // Deleting an unheld name is a no-op the store ignores.
            DNSClass::ANY if rtype == RecordType::ANY => {
                d.owners.iter().any(|((n, _), o)| *n == name && *o != owner)
            }
            DNSClass::ANY | DNSClass::NONE => held_by_other(&name, rtype),
            _ => false,
        };
        if held {
            return Err(Refusal::OwnedByOther(name));
        }
    }
    Ok(owner)
}

/// Records what an admitted update claims and releases. A `NONE`-class delete
/// may leave the rrset populated; its claim stays until the sweep sees it
/// empty.
fn claim(d: &mut Directory, owner: &Owner, updates: &[Record]) {
    for rec in updates {
        let name = LowerName::from(&rec.name);
        let rtype = rec.record_type();
        match rec.dns_class {
            DNSClass::IN => {
                d.owners.insert((name, rtype), owner.clone());
            }
            DNSClass::ANY if rtype == RecordType::ANY => {
                d.owners.retain(|(n, _), _| *n != name);
            }
            DNSClass::ANY => {
                d.owners.remove(&(name, rtype));
            }
            _ => {}
        }
    }
}

fn lan_zone() -> LowerName {
    LowerName::from(Name::from_ascii("lan.").expect("static valid name"))
}

fn log_refusal(src: IpAddr, why: &Refusal) {
    static WINDOW: Mutex<Option<(Instant, u32)>> = Mutex::new(None);
    let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let (start, count) = window.get_or_insert((now, 0));
    if now.duration_since(*start) >= Duration::from_secs(1) {
        (*start, *count) = (now, 0);
    }
    if *count < REFUSAL_LOG_RATE {
        *count += 1;
        tracing::warn!("DNS UPDATE from {src} refused: {why}");
    }
}

// ── Listeners ──────────────────────────────────────────────

async fn ensure_listener(di: &Arc<DnsInject>) {
    let mut listener = di.listener.lock().await;
    if listener.is_some() {
        return;
    }
    match bind_listener(di) {
        Ok(task) => *listener = Some(task),
        Err(e) => tracing::warn!("dns-inject bind failed: {e}"),
    }
}

fn bind_listener(di: &Arc<DnsInject>) -> Result<NonDetachingJoinHandle<()>, Error> {
    // UDP carries UPDATEs alone; an empty catalog refuses anything else.
    let mut server = Server::new(InjectingHandler::new(di.injector.clone(), Catalog::new()));
    server.register_socket(bind_udp(DNS_UPDATE_ADDR, DNS_UPDATE_PORT)?);
    let tcp = bind_tcp(DNS_UPDATE_ADDR, DNS_UPDATE_PORT)?;
    let shutdown = server.shutdown_token().clone();
    let injector = di.injector.clone();
    let directory = di.directory.clone();
    let upstream = move |src| directory.peek(|d| upstream_for(&d.profiles, src));
    Ok(tokio::spawn(async move {
        let (udp, _) = tokio::join!(
            server.block_until_done(),
            serve_tcp(tcp, injector, upstream, shutdown)
        );
        if let Err(e) = udp {
            tracing::warn!("dns-inject listener exited: {e}");
        }
    })
    .into())
}

fn bind_tcp(addr: Ipv4Addr, port: u16) -> Result<TcpListener, Error> {
    let socket = bound_socket(socket2::Type::STREAM, socket2::Protocol::TCP, addr, port)?;
    socket.listen(128).with_kind(ErrorKind::Network)?;
    TcpListener::from_std(socket.into()).with_kind(ErrorKind::Network)
}

/// Serves DNS-over-TCP clients until `shutdown`. A client whose source has
/// no upstream is closed.
async fn serve_tcp(
    listener: TcpListener,
    injector: Arc<DnsInjector>,
    upstream_for: impl Fn(IpAddr) -> Option<SocketAddr>,
    shutdown: CancellationToken,
) {
    let mut slots: HashMap<SocketAddr, Arc<Semaphore>> = HashMap::new();
    // Dropping the set on shutdown aborts every client.
    let mut clients = JoinSet::new();
    loop {
        let accepted = tokio::select! {
            _ = shutdown.cancelled() => return,
            Some(_) = clients.join_next(), if !clients.is_empty() => continue,
            accepted = listener.accept() => accepted,
        };
        let (stream, peer) = match accepted {
            Ok(accepted) => accepted,
            Err(e) => {
                tracing::warn!("dns-inject TCP accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Some(upstream) = upstream_for(peer.ip()) else {
            continue;
        };
        let profile_slots = slots
            .entry(upstream)
            .or_insert_with(|| Arc::new(Semaphore::new(TCP_MAX_CLIENTS)));
        let Ok(slot) = profile_slots.clone().try_acquire_owned() else {
            continue;
        };
        let injector = injector.clone();
        clients.spawn(async move {
            let _slot = slot;
            if let Err(e) = serve_tcp_client(stream, peer.ip(), &injector, upstream).await {
                tracing::debug!("dns-inject TCP client {peer}: {e}");
            }
        });
    }
}

/// The dnsmasq serving the source's profile. `None` outside every profile.
fn upstream_for(profiles: &[ProfileNet], src: IpAddr) -> Option<SocketAddr> {
    let IpAddr::V4(src) = src else { return None };
    profile_for(profiles, src).map(|p| SocketAddr::from((p.gateway, 53)))
}

/// Answers UPDATEs itself and relays every other message to `upstream`.
async fn serve_tcp_client(
    mut client: TcpStream,
    src: IpAddr,
    injector: &DnsInjector,
    upstream: SocketAddr,
) -> std::io::Result<()> {
    let mut dnsmasq: Option<TcpStream> = None;
    loop {
        let Some(request) = with_timeout(read_frame(&mut client)).await? else {
            return Ok(());
        };
        let response = if is_update(&request) {
            injector
                .answer_update(src, &request, true)
                .await
                .map_err(|e| std::io::Error::other(e.to_string()))?
        } else {
            relay(&mut dnsmasq, upstream, &request).await?
        };
        with_timeout(write_frame(&mut client, &response)).await?;
    }
}

/// One exchange with `upstream`, reusing the open connection. A reused one
/// that fails is replaced once.
async fn relay(
    conn: &mut Option<TcpStream>,
    upstream: SocketAddr,
    request: &[u8],
) -> std::io::Result<Vec<u8>> {
    let reused = conn.is_some();
    match relay_once(conn, upstream, request).await {
        Err(_) if reused => relay_once(conn, upstream, request).await,
        result => result,
    }
}

async fn relay_once(
    conn: &mut Option<TcpStream>,
    upstream: SocketAddr,
    request: &[u8],
) -> std::io::Result<Vec<u8>> {
    let mut stream = match conn.take() {
        Some(stream) => stream,
        None => with_timeout(TcpStream::connect(upstream)).await?,
    };
    with_timeout(write_frame(&mut stream, request)).await?;
    let response = with_timeout(read_frame(&mut stream))
        .await?
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::UnexpectedEof))?;
    *conn = Some(stream);
    Ok(response)
}

async fn with_timeout<T>(
    fut: impl std::future::Future<Output = std::io::Result<T>>,
) -> std::io::Result<T> {
    tokio::time::timeout(TCP_IDLE_TIMEOUT, fut)
        .await
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))?
}

/// A DNS message's opcode is UPDATE.
fn is_update(message: &[u8]) -> bool {
    message.get(2).is_some_and(|flags| (flags >> 3) & 0x0f == 5)
}

/// One length-prefixed DNS message; `None` on a clean close between messages.
async fn read_frame(stream: &mut TcpStream) -> std::io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 2];
    match stream.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let mut message = vec![0u8; usize::from(u16::from_be_bytes(len))];
    stream.read_exact(&mut message).await?;
    Ok(Some(message))
}

async fn write_frame(stream: &mut TcpStream, message: &[u8]) -> std::io::Result<()> {
    let len = u16::try_from(message.len())
        .map_err(|_| std::io::Error::other("DNS message exceeds 65535 bytes"))?;
    let mut framed = Vec::with_capacity(2 + message.len());
    framed.extend_from_slice(&len.to_be_bytes());
    framed.extend_from_slice(message);
    stream.write_all(&framed).await
}

fn bind_udp(addr: Ipv4Addr, port: u16) -> Result<tokio::net::UdpSocket, Error> {
    let socket = bound_socket(socket2::Type::DGRAM, socket2::Protocol::UDP, addr, port)?;
    tokio::net::UdpSocket::from_std(socket.into()).with_kind(ErrorKind::Network)
}

/// Binds while the address is absent, and keeps serving it across the
/// interface's teardown and recreation.
fn bound_socket(
    ty: socket2::Type,
    protocol: socket2::Protocol,
    addr: Ipv4Addr,
    port: u16,
) -> Result<socket2::Socket, Error> {
    let socket = socket2::Socket::new(socket2::Domain::IPV4, ty, Some(protocol))
        .with_kind(ErrorKind::Network)?;
    if ty == socket2::Type::STREAM {
        // A rebind must not wait out the last listener's TIME_WAIT connections.
        socket
            .set_reuse_address(true)
            .with_kind(ErrorKind::Network)?;
    }
    socket.set_freebind_v4(true).with_kind(ErrorKind::Network)?;
    socket.set_nonblocking(true).with_kind(ErrorKind::Network)?;
    socket
        .bind(&SocketAddrV4::new(addr, port).into())
        .with_kind(ErrorKind::Network)?;
    Ok(socket)
}

// ── Answer plane ───────────────────────────────────────────

async fn run_render(di: Arc<DnsInject>) {
    let mut rx = di.render_rx.clone();
    // The refresher's wake after its first pass writes the baseline files.
    let mut last: HashMap<String, String> = HashMap::new();
    loop {
        let records = rx.borrow_and_update().clone();
        if let Err(e) = render_all(&di, &records, &mut last).await {
            tracing::warn!("dns-inject render failed: {e}");
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

/// Renders every profile's addn-hosts file. Unchanged content is neither
/// written nor signalled.
async fn render_all(
    di: &Arc<DnsInject>,
    records: &[InjectedRecord],
    last: &mut HashMap<String, String>,
) -> Result<(), Error> {
    let (profiles, reach, by_ip, hosts) = di.directory.peek(|d| {
        (
            d.profiles.clone(),
            d.reach.clone(),
            d.by_ip
                .iter()
                .map(|(ip, i)| (*ip, i.profile.clone()))
                .collect::<BTreeMap<IpAddr, String>>(),
            d.hosts.clone(),
        )
    });
    for p in &profiles {
        let content = profile_hosts_content(p, &profiles, &reach, &by_ip, records, &hosts);
        if last.get(&p.interface).map(String::as_str) == Some(content.as_str()) {
            continue;
        }
        let path = inject_hosts_path(&p.interface);
        // In place, never tmp + rename: dnsmasq's ujail holds a bind mount on
        // this inode.
        tokio::fs::write(&path, &content)
            .await
            .with_kind(ErrorKind::Filesystem)?;
        signal_dnsmasq_instance(&crate::profiles::dnsmasq_section_name(&p.interface)).await;
        last.insert(p.interface.clone(), content);
    }
    // Profiles that vanished take their files with them.
    let live: BTreeSet<&String> = profiles.iter().map(|p| &p.interface).collect();
    let stale: Vec<String> = last
        .keys()
        .filter(|iface| !live.contains(iface))
        .cloned()
        .collect();
    for iface in stale {
        let _ = tokio::fs::remove_file(inject_hosts_path(&iface)).await;
        last.remove(&iface);
    }
    Ok(())
}

/// The addn-hosts content profile `p` may see: A/AAAA records and device
/// names from profiles `p`'s zone can reach. Sorted and deduped.
fn profile_hosts_content(
    p: &ProfileNet,
    profiles: &[ProfileNet],
    reach: &BTreeSet<(String, String)>,
    by_ip: &BTreeMap<IpAddr, String>,
    records: &[InjectedRecord],
    hosts: &HostNames,
) -> String {
    let reaches = |source: &str| {
        source == p.interface
            || profiles
                .iter()
                .find(|sp| sp.interface == source)
                .is_some_and(|sp| reach.contains(&(p.zone.clone(), sp.zone.clone())))
    };
    // By the source's subnet, else by the directory.
    let source_profile = |r: &InjectedRecord| -> Option<String> {
        match r.source {
            IpAddr::V4(v4) => profile_for(profiles, v4)
                .map(|sp| sp.interface.clone())
                .or_else(|| by_ip.get(&r.source).cloned()),
            _ => by_ip.get(&r.source).cloned(),
        }
    };
    let mut lines: Vec<String> = records
        .iter()
        .filter(|r| matches!(r.rdata, RData::A(_) | RData::AAAA(_)))
        .filter(|r| source_profile(r).is_some_and(|source| reaches(&source)))
        .map(|r| format!("{} {}\n", r.rdata, r.name.to_utf8().trim_end_matches('.')))
        .collect();
    // dnsmasq takes a bare hosts-file name's address as the reservation of a
    // name-only DHCP host.
    lines.extend(
        profile_host_names(p, hosts, reaches)
            .into_iter()
            .map(|(ip, name)| format!("{ip} {name}.{LAN_DOMAIN}\n")),
    );
    lines.sort();
    lines.dedup();
    lines.concat()
}

/// The device names profile `p` serves from its addn-hosts file. Each name
/// comes from one profile: `p` when its own devices hold it, else the best
/// reachable device's over IPv4, else the first reachable one leasing it over
/// DHCPv6. An IPv4 name `p`'s own leases carry is left to them.
/// Inferred addresses stay out of addn-hosts on their profile's DHCP server.
///
/// Invariant: another profile's device never takes, over either family, a name
/// one of `p`'s own devices holds by lease, assignment, reservation or
/// remembered DHCPv4 lease. A remembered name stays with its profile when that
/// profile's subnet changes.
fn profile_host_names<'a>(
    p: &ProfileNet,
    hosts: &'a HostNames,
    reaches: impl Fn(&str) -> bool,
) -> Vec<(IpAddr, &'a str)> {
    let own = p.interface.as_str();
    let leased = |name: &str| hosts.leases(own, name);
    let remembered = |name: &str| {
        hosts
            .remembered
            .get(own)
            .is_some_and(|names| names.contains(name))
    };
    let v6_holds = |profile: &str, name: &str| {
        hosts
            .v6
            .get(profile)
            .is_some_and(|names| names.contains_key(name))
    };
    let can_answer = |h: &HostName| match h.audience {
        HostNameAudience::Reachable => true,
        HostNameAudience::SourceOnly => h.profile == own,
        HostNameAudience::OtherProfiles => h.profile != own,
    };
    let mut best: BTreeMap<&str, &HostName> = BTreeMap::new();
    for h in hosts
        .entries
        .iter()
        .filter(|h| reaches(&h.profile) && (h.profile == own || can_answer(h)))
    {
        let key = |h: &HostName| (h.profile == own, can_answer(h), h.rank, h.ip);
        best.entry(&h.name)
            .and_modify(|b| {
                if key(h) > key(b) {
                    *b = h;
                }
            })
            .or_insert(h);
    }
    let names: BTreeSet<&str> = best
        .keys()
        .copied()
        .chain(
            hosts
                .v6
                .iter()
                .filter(|(profile, _)| reaches(profile))
                .flat_map(|(_, names)| names.keys().map(String::as_str)),
        )
        .collect();
    let mut served = Vec::new();
    for name in names {
        let v4 = best.get(name);
        let owner = if leased(name)
            || remembered(name)
            || v4.is_some_and(|h| h.profile == own)
            || v6_holds(own, name)
        {
            own
        } else if let Some(h) = v4 {
            h.profile.as_str()
        } else if let Some((profile, _)) = hosts
            .v6
            .iter()
            .find(|(profile, names)| reaches(profile) && names.contains_key(name))
        {
            profile.as_str()
        } else {
            continue;
        };
        if let Some(h) = v4.filter(|h| h.profile == owner && !leased(name) && can_answer(h)) {
            served.push((IpAddr::V4(h.ip), name));
        }
        if let Some(ips) = hosts.v6.get(owner).and_then(|names| names.get(name)) {
            served.extend(ips.iter().map(|ip| (IpAddr::V6(*ip), name)));
        }
    }
    served
}

/// SIGHUPs one dnsmasq instance through procd. dnsmasq runs in its own PID
/// namespace, so its pidfile holds `1`.
async fn signal_dnsmasq_instance(instance: &str) {
    if let Err(e) = tokio::process::Command::new("ubus")
        .args([
            "call",
            "service",
            "signal",
            &format!(r#"{{"name":"dnsmasq","instance":"{instance}","signal":1}}"#),
        ])
        .invoke(ErrorKind::Network.into())
        .await
    {
        tracing::warn!("SIGHUP of dnsmasq instance {instance} failed: {e}");
    }
}

/// Truncates, never removes: a running dnsmasq instance holds a bind mount on
/// each file.
async fn purge_rendered_files() {
    let Ok(mut dir) = tokio::fs::read_dir("/tmp").await else {
        return;
    };
    while let Ok(Some(entry)) = dir.next_entry().await {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(INJECT_FILE_PREFIX))
        {
            let _ = tokio::fs::write(entry.path(), b"").await;
        }
    }
}

// ── RPC ────────────────────────────────────────────────────

pub fn dns<C: CtrlContext>() -> ParentHandler<C> {
    ParentHandler::new().subcommand(
        "injected-list",
        from_fn_async_local(injected_list)
            .with_display_serializable()
            .with_call_remote::<CliContext>(),
    )
}

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct InjectedDnsRecord {
    pub name: String,
    pub rtype: String,
    pub value: String,
    pub ttl: u32,
    /// The injecting device's address, when known.
    pub source: Option<String>,
    /// Owning LAN device MAC (uppercase); absent for a WireGuard peer.
    pub owner_mac: Option<String>,
    /// Owning inbound-VPN peer public key; absent for a LAN device.
    pub owner_peer: Option<String>,
    /// Display name of the owning LAN device, when one is known.
    pub device_name: Option<String>,
    /// Profile interface whose subnet the record was injected from.
    pub profile: Option<String>,
}

rpc_toolkit::reflect_ts!(InjectedDnsRecord);

/// The injected records, for the UI.
#[instrument(skip_all)]
pub async fn injected_list(ctx: ServerContext) -> Result<Vec<InjectedDnsRecord>, Error> {
    let Some(di) = DNS_INJECT.get() else {
        return Ok(Vec::new());
    };
    let arena = Arena::new();
    let cfgs = parse_all(ctx.uci_root(), &arena, &["dhcp"]).await?;
    let names = crate::port_control::device_display_names(&cfgs["dhcp"]).unwrap_or_default();
    let owners = di.directory.peek(|d| d.owners.clone());
    let profiles = di.directory.peek(|d| {
        d.by_ip
            .iter()
            .map(|(ip, i)| (*ip, i.profile.clone()))
            .collect::<BTreeMap<IpAddr, String>>()
    });
    Ok(di
        .injector
        .list()
        .into_iter()
        .map(|r| {
            let (name, rtype, value, ttl, source) = r.to_parts();
            let owner = owners.get(&(LowerName::from(&r.name), r.rtype));
            let (owner_mac, owner_peer) = match owner {
                Some(Owner::Device { mac, .. }) => (Some(mac.clone()), None),
                Some(Owner::WgPeer(pk)) => (None, Some(pk.clone())),
                None => (None, None),
            };
            InjectedDnsRecord {
                name,
                rtype,
                value,
                ttl,
                profile: source.and_then(|ip| profiles.get(&ip).cloned()),
                source: source.map(|ip| ip.to_string()),
                device_name: owner_mac.as_ref().and_then(|mac| names.get(mac).cloned()),
                owner_mac,
                owner_peer,
            }
        })
        .collect())
}

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct SetDnsInjectionReq {
    pub mac: String,
    pub allow: bool,
}

rpc_toolkit::reflect_ts!(SetDnsInjectionReq);

/// Sets a device's DNS-injection permission on its DHCP host entry, bound to
/// the profile the device is on.
#[instrument(skip_all)]
pub async fn set_dns_injection<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(req): DeserializeStdin<SetDnsInjectionReq>,
) -> Result<(), Error> {
    let mac_upper = req.mac.to_uppercase();
    let outcome = permissions::set(&ctx, &req.mac, Permission::DnsInjection, req.allow)
        .await
        .inspect_err(|err| {
            crate::activity::log(
                "device",
                "dns-injection",
                false,
                &format!("Failed to update DNS injection for {mac_upper}"),
                Some(&err.to_string()),
            );
        })?;
    let summary = match outcome {
        permissions::Outcome::Unchanged => return Ok(()),
        permissions::Outcome::Granted(profile) => {
            format!("Enabled DNS injection for {mac_upper} on {profile}")
        }
        permissions::Outcome::Revoked => format!("Disabled DNS injection for {mac_upper}"),
    };
    permission_changed();
    crate::activity::log("device", "dns-injection", true, &summary, None);
    Ok(())
}

/// Wakes the refresher after a permission change. A revocation drops the
/// owner's records on this pass.
pub(crate) fn permission_changed() {
    if let Some(di) = DNS_INJECT.get() {
        di.invalidate();
    }
}

#[cfg(test)]
mod tests {
    use hickory_server::proto::rr::rdata::{A, CNAME};

    use super::*;
    use crate::recent::REQUEST_MEMORY;

    fn fqdn(s: &str) -> Name {
        let mut n = Name::from_utf8(s).unwrap();
        n.set_fqdn(true);
        n
    }

    fn a_record(name: &str, addr: Ipv4Addr) -> Record {
        Record::from_rdata(fqdn(name), 300, RData::A(A::from(addr)))
    }

    fn injected(name: &str, addr: Ipv4Addr, source: Ipv4Addr) -> InjectedRecord {
        InjectedRecord {
            name: fqdn(name),
            rtype: RecordType::A,
            rdata: RData::A(A::from(addr)),
            ttl: 300,
            source: IpAddr::V4(source),
        }
    }

    const TCP: UpdateAuth = UpdateAuth {
        tsig: false,
        tcp: true,
    };
    const SIGNED: UpdateAuth = UpdateAuth {
        tsig: true,
        tcp: false,
    };

    async fn admit(
        dir: &SyncMutex<Directory>,
        src: IpAddr,
        updates: &[Record],
        auth: UpdateAuth,
    ) -> ResponseCode {
        policy(dir, src, updates, auth)
    }

    fn lan_ip(host: u8) -> Ipv4Addr {
        Ipv4Addr::new(192, 168, 1, host)
    }

    const DIVERT_RULES: &str =
        include_str!("../../nftables/table-pre/13-startwrt-dns-update-divert.nft");

    #[test]
    fn divert_rules_leave_wan_arrivals_to_published_ports() {
        assert!(DIVERT_RULES.lines().any(|line| {
            line == format!("define startwrt_dns_update_addr = {DNS_UPDATE_ADDR}")
        }));
        assert!(DIVERT_RULES.lines().any(|line| {
            line == format!("define startwrt_dns_update_port = {DNS_UPDATE_PORT}")
        }));
        let rules: Vec<_> = DIVERT_RULES
            .lines()
            .map(str::trim)
            .filter(|l| l.contains(" dnat ip to "))
            .collect();
        assert_eq!(rules.len(), 4, "{rules:?}");
        for rule in &rules {
            assert!(
                rule.ends_with("dnat ip to $startwrt_dns_update_addr:$startwrt_dns_update_port"),
                "{rule}"
            );
        }
        let (lan, wg): (Vec<&str>, Vec<&str>) = rules
            .iter()
            .copied()
            .partition(|r| r.starts_with("iifname \"br-lan*\" "));
        assert_eq!(lan.len(), 2, "{rules:?}");
        for rule in lan {
            assert!(rule.contains("fib daddr . iif type local"), "{rule}");
        }
        for rule in wg {
            assert!(rule.starts_with("iifname \"wg_*\" "), "{rule}");
        }
    }

    #[test]
    fn outside_arrivals_reach_the_listener_only_through_the_divert() {
        assert!(DIVERT_RULES.contains(concat!(
            "chain startwrt_dns_update_guard {\n",
            "\ttype filter hook input priority filter - 1; policy accept;\n",
            "\tip daddr $startwrt_dns_update_addr ct status dnat accept\n",
            "\tiifname != \"lo\" ip daddr $startwrt_dns_update_addr counter drop\n",
            "}",
        )));
    }

    #[test]
    fn divert_target_is_not_forwarded_when_the_local_address_is_absent() {
        assert!(DIVERT_RULES.contains(concat!(
            "chain startwrt_dns_update_no_forward {\n",
            "\ttype filter hook forward priority filter - 1; policy accept;\n",
            "\tip daddr $startwrt_dns_update_addr counter drop\n",
            "}",
        )));
    }

    /// A query relayed over TCP reads its source's profile view, whichever
    /// gateway it was sent to.
    #[test]
    fn tcp_relay_follows_the_source_profile() {
        let profiles = [profile("lan", 1, "lan"), profile("guest", 2, "guest")];
        let dnsmasq = |third: u8| Some(SocketAddr::from((Ipv4Addr::new(192, 168, third, 1), 53)));
        assert_eq!(upstream_for(&profiles, lan_ip(50).into()), dnsmasq(1));
        assert_eq!(
            upstream_for(&profiles, Ipv4Addr::new(192, 168, 2, 200).into()),
            dnsmasq(2)
        );
        assert_eq!(
            upstream_for(&profiles, Ipv4Addr::new(10, 0, 0, 5).into()),
            None
        );
        assert_eq!(upstream_for(&profiles, "fd00::5".parse().unwrap()), None);
    }

    #[test]
    fn listener_address_is_outside_every_profile_subnet() {
        assert!(crate::lan::validate_lan_block(DNS_UPDATE_ADDR).is_err());
    }

    /// A directory with one permitted LAN device and one WireGuard peer.
    fn directory() -> SyncMutex<Directory> {
        let mut d = Directory::default();
        d.by_ip.insert(
            IpAddr::V4(lan_ip(50)),
            Injector {
                owner: device_owner("AA:BB:CC:DD:EE:FF"),
                profile: "lan".into(),
            },
        );
        d.by_ip.insert(
            IpAddr::V4(lan_ip(51)),
            Injector {
                owner: device_owner("11:22:33:44:55:66"),
                profile: "lan".into(),
            },
        );
        d.by_ip.insert(
            IpAddr::V4(lan_ip(200)),
            Injector {
                owner: Owner::WgPeer("pubkey1".into()),
                profile: "lan".into(),
            },
        );
        SyncMutex::new(d)
    }

    #[tokio::test]
    async fn an_unpermitted_source_is_asking_until_admitted() {
        let dir = directory();
        let stranger = IpAddr::V4(lan_ip(77));
        let permitted = IpAddr::V4(lan_ip(50));
        let update = |host| [a_record("nas.example.com", lan_ip(host))];
        assert_eq!(
            admit(&dir, stranger, &update(77), TCP).await,
            ResponseCode::Refused
        );
        assert_eq!(
            admit(&dir, permitted, &update(50), UpdateAuth::default()).await,
            ResponseCode::Refused,
            "refused for another reason"
        );
        let asking = dir.peek(|d| d.refusals.asking(Instant::now()));
        assert_eq!(asking, HashSet::from([stranger]));

        dir.mutate(|d| {
            d.by_ip.insert(
                stranger,
                Injector {
                    owner: device_owner("AA:00:00:00:00:77"),
                    profile: "lan".into(),
                },
            )
        });
        assert_eq!(
            admit(&dir, stranger, &update(77), TCP).await,
            ResponseCode::NoError
        );
        assert!(dir.peek(|d| d.refusals.asking(Instant::now()).is_empty()));
    }

    #[tokio::test]
    async fn an_unproven_source_is_not_asking() {
        let dir = directory();
        let forged = IpAddr::V4(lan_ip(77));
        assert_eq!(
            admit(
                &dir,
                forged,
                &[a_record("nas.example.com", lan_ip(77))],
                UpdateAuth::default()
            )
            .await,
            ResponseCode::Refused
        );
        assert!(
            dir.peek(|d| d.refusals.asking(Instant::now()).is_empty()),
            "an unsigned UDP source address proves nothing"
        );
    }

    #[test]
    fn a_refusal_is_new_only_when_its_reason_changes() {
        let mut refusals = Refusals::default();
        let src = IpAddr::V4(lan_ip(77));
        let now = Instant::now();
        assert!(refusals.record(src, &Refusal::NotPermitted, now));
        assert!(!refusals.record(src, &Refusal::NotPermitted, now));
        assert!(refusals.record(src, &Refusal::NeedsTcp, now));
        assert!(refusals.record(src, &Refusal::NotPermitted, now));
        refusals.admit(src);
        assert!(refusals.record(src, &Refusal::NotPermitted, now));

        let later = now + REQUEST_MEMORY;
        assert!(refusals.asking(later).is_empty(), "forgotten after a while");
    }

    async fn publish_public_name_offline(signed: bool) {
        use hickory_server::proto::op::update_message::append;
        use hickory_server::proto::op::Message;
        use hickory_server::proto::rr::RecordSet;

        let root = tempfile::tempdir().unwrap();
        for file in ["startwrt", "network", "dhcp", "firewall"] {
            std::fs::write(root.path().join(file), "").unwrap();
        }
        let di = DnsInject::new(root.path().to_path_buf());
        let src = IpAddr::V4(lan_ip(if signed { 200 } else { 50 }));
        let key = derive_tsig_key(&[7u8; 32]);
        di.directory.mutate(|d| {
            d.by_ip = directory().peek(|fixture| fixture.by_ip.clone());
            d.wg_keys.insert(src, key);
        });
        let name = "service.example.com";
        let record = if signed {
            Record::from_rdata(fqdn(name), 300, RData::CNAME(CNAME(fqdn("nas.internal"))))
        } else {
            a_record(name, lan_ip(99))
        };
        let mut rrset = RecordSet::new(record.name.clone(), record.record_type(), 0);
        rrset.insert(record.clone(), 0);
        let mut update = append(rrset, fqdn("example.com"), false, false);
        if signed {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let signer = hickory_server::proto::rr::TSigner::new(
                key.to_vec(),
                hickory_server::proto::rr::rdata::tsig::TsigAlgorithm::HmacSha256,
                fqdn("startos-dns-update"),
                300,
            )
            .unwrap();
            update.finalize(&signer, now).unwrap();
        }
        let bytes = update.to_vec().unwrap();
        let response = di
            .injector
            .answer_update(src, &bytes, !signed)
            .await
            .unwrap();
        let response = Message::from_vec(&response).unwrap();
        assert_eq!(response.metadata.response_code, ResponseCode::NoError);
        let stored = di.injector.list();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].name, record.name);
        assert_eq!(stored[0].rdata, record.data);
        assert_eq!(stored[0].source, src);
        assert!(di.directory.peek(|d| d
            .owners
            .contains_key(&(LowerName::from(&record.name), record.record_type()))));
    }

    #[tokio::test]
    async fn unsigned_tcp_publishes_public_name_offline() {
        publish_public_name_offline(false).await;
    }

    #[tokio::test]
    async fn valid_tsig_publishes_public_name_offline() {
        publish_public_name_offline(true).await;
    }

    #[tokio::test]
    async fn unsigned_tier_publishes_addresses_only() {
        let dir = directory();
        let src = IpAddr::V4(lan_ip(50));
        assert_eq!(
            admit(&dir, src, &[a_record("nas.example.com", lan_ip(99))], TCP).await,
            ResponseCode::NoError,
            "any address"
        );
        let cname = Record::from_rdata(
            fqdn("alias.example.com"),
            300,
            RData::CNAME(CNAME(fqdn("nas.example.com"))),
        );
        assert_eq!(
            admit(&dir, src, &[cname], TCP).await,
            ResponseCode::Refused,
            "unsigned tier is A/AAAA only"
        );
    }

    /// Serving an address the interface does not hold yet.
    #[tokio::test]
    async fn listeners_bind_an_absent_address() {
        let absent = Ipv4Addr::new(192, 0, 2, 1);
        bind_udp(absent, 0).unwrap();
        bind_tcp(absent, 0).unwrap();
    }

    /// An unsigned UDP source is unproven, even one naming a WireGuard peer.
    #[tokio::test]
    async fn unsigned_udp_is_refused() {
        let dir = directory();
        for host in [50, 200] {
            assert_eq!(
                admit(
                    &dir,
                    IpAddr::V4(lan_ip(host)),
                    &[a_record("nas.example.com", lan_ip(host))],
                    UpdateAuth::default()
                )
                .await,
                ResponseCode::Refused
            );
        }
        assert!(dir.peek(|d| d.owners.is_empty()));
    }

    /// A TCP client's UPDATE is answered here with `tcp` set; its queries
    /// reach the upstream unchanged.
    #[tokio::test]
    async fn tcp_client_updates_locally_and_relays_queries() {
        use hickory_server::proto::op::update_message::append;
        use hickory_server::proto::op::{Message, Query};
        use hickory_server::proto::rr::RecordSet;

        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        let canned = b"upstream-answer".to_vec();
        let upstream_reply = canned.clone();
        let upstream_task = tokio::spawn(async move {
            let (mut conn, _) = upstream.accept().await.unwrap();
            let mut seen = Vec::new();
            while let Some(request) = read_frame(&mut conn).await.unwrap() {
                seen.push(request);
                write_frame(&mut conn, &upstream_reply).await.unwrap();
            }
            seen
        });

        let seen_auth = Arc::new(Mutex::new(None));
        let record_auth = seen_auth.clone();
        let injector = DnsInjector::new(
            Vec::new(),
            |_| true,
            |_| None,
            |_| {},
            move |_, _, auth, _: &RecordStore| {
                *record_auth.lock().unwrap() = Some(auth);
                ResponseCode::NoError
            },
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let server = tokio::spawn(serve_tcp(
            listener,
            injector.clone(),
            move |_| Some(upstream_addr),
            shutdown.clone(),
        ));

        let mut client = TcpStream::connect(addr).await.unwrap();
        let mut query = Message::query();
        query.add_query(Query::query(fqdn("other.example.com"), RecordType::A));
        let query = query.to_vec().unwrap();
        write_frame(&mut client, &query).await.unwrap();
        assert_eq!(read_frame(&mut client).await.unwrap().unwrap(), canned);

        let mut rrset = RecordSet::new(fqdn("nas.example.com"), RecordType::A, 0);
        rrset.insert(a_record("nas.example.com", lan_ip(50)), 0);
        let update = append(rrset, fqdn("example.com"), false, false);
        write_frame(&mut client, &update.to_vec().unwrap())
            .await
            .unwrap();
        let reply = Message::from_vec(&read_frame(&mut client).await.unwrap().unwrap()).unwrap();
        assert_eq!(reply.metadata.id, update.metadata.id);
        assert_eq!(reply.metadata.response_code, ResponseCode::NoError);
        assert_eq!(injector.list().len(), 1);
        assert_eq!(
            *seen_auth.lock().unwrap(),
            Some(UpdateAuth {
                tsig: false,
                tcp: true
            })
        );

        drop(client);
        assert_eq!(
            upstream_task.await.unwrap(),
            vec![query],
            "only the query reached the upstream"
        );
        shutdown.cancel();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn signed_tier_allows_any_rdata_and_more_types() {
        let dir = directory();
        let src = IpAddr::V4(lan_ip(200));
        assert_eq!(
            admit(&dir, src, &[a_record("svc.example.com", lan_ip(7))], SIGNED).await,
            ResponseCode::NoError,
            "signed: any rdata"
        );
        let cname = Record::from_rdata(
            fqdn("alias.example.com"),
            300,
            RData::CNAME(CNAME(fqdn("svc.example.com"))),
        );
        assert_eq!(
            admit(&dir, src, &[cname], SIGNED).await,
            ResponseCode::NoError
        );
        let srv = Record::from_rdata(
            fqdn("_x._tcp.example.com"),
            300,
            RData::SRV(hickory_server::proto::rr::rdata::SRV::new(
                0,
                0,
                443,
                fqdn("svc.example.com"),
            )),
        );
        assert_eq!(
            admit(&dir, src, &[srv], SIGNED).await,
            ResponseCode::Refused,
            "even signed injection is limited to the admin-path types"
        );
    }

    #[tokio::test]
    async fn unknown_source_is_refused() {
        let dir = directory();
        assert_eq!(
            admit(
                &dir,
                IpAddr::V4(lan_ip(9)),
                &[a_record("nas.example.com", lan_ip(9))],
                TCP
            )
            .await,
            ResponseCode::Refused
        );
    }

    #[tokio::test]
    async fn lan_names_are_reserved() {
        let dir = directory();
        assert_eq!(
            admit(
                &dir,
                IpAddr::V4(lan_ip(50)),
                &[a_record("nas.lan", lan_ip(50))],
                TCP
            )
            .await,
            ResponseCode::Refused,
            "dnsmasq is authoritative for lan."
        );
        assert_eq!(
            admit(
                &dir,
                IpAddr::V4(lan_ip(200)),
                &[a_record("nas.lan", lan_ip(7))],
                SIGNED
            )
            .await,
            ResponseCode::Refused,
            "reserved even for the signed tier"
        );
    }

    #[tokio::test]
    async fn name_ownership_is_first_come() {
        let dir = directory();
        let first = IpAddr::V4(lan_ip(50));
        let second = IpAddr::V4(lan_ip(51));
        assert_eq!(
            admit(&dir, first, &[a_record("nas.example.com", lan_ip(50))], TCP).await,
            ResponseCode::NoError
        );
        assert_eq!(
            admit(
                &dir,
                second,
                &[a_record("nas.example.com", lan_ip(51))],
                TCP
            )
            .await,
            ResponseCode::Refused,
            "a held name refuses a different identity"
        );
        assert_eq!(
            admit(&dir, first, &[a_record("nas.example.com", lan_ip(50))], TCP).await,
            ResponseCode::NoError,
            "the owner may re-assert"
        );
        // A whole-name delete from the non-owner is refused; from the owner
        // it releases the claim, so the second device may then take the name.
        let delete = |name: &str| {
            let mut r = Record::update0(fqdn(name), 0, RecordType::ANY);
            r.dns_class = DNSClass::ANY;
            r
        };
        assert_eq!(
            admit(&dir, second, &[delete("nas.example.com")], TCP).await,
            ResponseCode::Refused
        );
        assert_eq!(
            admit(&dir, first, &[delete("nas.example.com")], TCP).await,
            ResponseCode::NoError
        );
        assert_eq!(
            admit(
                &dir,
                second,
                &[a_record("nas.example.com", lan_ip(51))],
                TCP
            )
            .await,
            ResponseCode::NoError,
            "released name is claimable again"
        );
    }

    #[tokio::test]
    async fn refused_message_claims_nothing() {
        let dir = directory();
        let src = IpAddr::V4(lan_ip(50));
        // Second record invalid (unsigned CNAME), so the whole message
        // refuses — and the valid first record must not have claimed its name.
        let updates = [
            a_record("good.example.com", lan_ip(50)),
            Record::from_rdata(
                fqdn("bad.example.com"),
                300,
                RData::CNAME(CNAME(fqdn("good.example.com"))),
            ),
        ];
        assert_eq!(admit(&dir, src, &updates, TCP).await, ResponseCode::Refused);
        assert!(
            dir.peek(|d| d.owners.is_empty()),
            "refusal leaves no ownership trace"
        );
    }

    fn device_owner(mac: &str) -> Owner {
        Owner::Device {
            mac: mac.into(),
            profile: "lan".into(),
        }
    }

    /// lan and guest, with `macs` granted on lan.
    fn snapshot_with(macs: &[&str]) -> NetSnapshot {
        NetSnapshot {
            profiles: vec![profile("lan", 1, "lan"), profile("guest", 20, "vlan_guest")],
            grants: macs
                .iter()
                .map(|mac| (mac.to_string(), "lan".to_string()))
                .collect(),
            ..NetSnapshot::default()
        }
    }

    fn leased(mac: &str, ip: Ipv4Addr) -> Vec<crate::devices::DhcpLease> {
        vec![lease("dns_lan", mac, ip, "*", 0)]
    }

    fn neighbor(mac: &str, ip: Ipv4Addr, interface: &str) -> crate::devices::ArpEntry {
        crate::devices::ArpEntry {
            ip: ip.to_string(),
            mac: mac.into(),
            interface: interface.into(),
            state: "REACHABLE".into(),
        }
    }

    #[tokio::test]
    async fn sweep_reaps_revoked_and_moved_owners() {
        let mac = "AA:BB:CC:DD:EE:FF";
        let mut d = Directory::default();
        let name = LowerName::from(&fqdn("nas.example.com"));
        d.owners
            .insert((name.clone(), RecordType::A), device_owner(mac));
        let records = vec![injected("nas.example.com", lan_ip(50), lan_ip(50))];

        // Permission revoked → reaped.
        let stale = sweep_owners(&mut d, &snapshot_with(&[]), &[], &[], &records);
        assert_eq!(stale, vec![(name.clone(), RecordType::A)]);
        assert!(d.owners.is_empty());

        // Permitted and holding the address (lease) → kept.
        d.owners
            .insert((name.clone(), RecordType::A), device_owner(mac));
        let leases = leased(mac, lan_ip(50));
        assert!(sweep_owners(&mut d, &snapshot_with(&[mac]), &leases, &[], &records).is_empty());
        assert_eq!(d.owners.len(), 1);

        // Address moved to a different lease → reaped: DHCP is free to hand
        // the old address to someone else.
        let moved = leased(mac, lan_ip(77));
        assert_eq!(
            sweep_owners(&mut d, &snapshot_with(&[mac]), &moved, &[], &records),
            vec![(name.clone(), RecordType::A)]
        );

        // A WireGuard owner lives exactly as long as its permitted peer entry.
        d.owners
            .insert((name.clone(), RecordType::A), Owner::WgPeer("pk".into()));
        let mut with_peer = snapshot_with(&[]);
        with_peer
            .wg_peers
            .insert(lan_ip(200), ("pk".into(), "lan".into()));
        let wg_records = vec![injected("nas.example.com", lan_ip(200), lan_ip(200))];
        assert!(sweep_owners(&mut d, &with_peer, &[], &[], &wg_records).is_empty());
        assert_eq!(
            sweep_owners(&mut d, &snapshot_with(&[]), &[], &[], &wg_records),
            vec![(name, RecordType::A)]
        );
    }

    /// A record lives as long as its owner holds the address it published
    /// from, wherever the record points.
    #[tokio::test]
    async fn sweep_follows_the_publishing_address() {
        let mac = "AA:BB:CC:DD:EE:FF";
        let mut d = Directory::default();
        let name = LowerName::from(&fqdn("nas.example.com"));
        d.owners
            .insert((name.clone(), RecordType::A), device_owner(mac));
        let records = vec![injected("nas.example.com", lan_ip(99), lan_ip(50))];
        let holds = leased(mac, lan_ip(50));
        assert!(sweep_owners(&mut d, &snapshot_with(&[mac]), &holds, &[], &records).is_empty());
        let moved = leased(mac, lan_ip(99));
        assert_eq!(
            sweep_owners(&mut d, &snapshot_with(&[mac]), &moved, &[], &records),
            vec![(name, RecordType::A)],
            "holding the target address is not holding the source"
        );
    }

    /// A static-IP device is admitted on its neighbor entry alone; the sweep
    /// counts that entry too.
    #[tokio::test]
    async fn sweep_keeps_owner_known_only_from_neighbors() {
        let mac = "AA:BB:CC:DD:EE:FF";
        let mut d = Directory::default();
        let name = LowerName::from(&fqdn("nas.example.com"));
        d.owners
            .insert((name.clone(), RecordType::A), device_owner(mac));
        let records = vec![injected("nas.example.com", lan_ip(50), lan_ip(50))];
        // Lowercase, as `ip neigh` prints it: the match is case-insensitive.
        let neighbors = vec![neighbor(&mac.to_lowercase(), lan_ip(50), "br-lan.1")];
        assert!(
            sweep_owners(&mut d, &snapshot_with(&[mac]), &[], &neighbors, &records).is_empty(),
            "a neighbor entry holds the address as surely as a lease does"
        );
        assert_eq!(d.owners.len(), 1);
    }

    /// A device on another profile presenting the owner's MAC neither gains
    /// the permission nor costs the owner its records.
    #[tokio::test]
    async fn a_copied_mac_on_another_profile_is_a_stranger() {
        let mac = "AA:BB:CC:DD:EE:FF";
        let guest_ip = Ipv4Addr::new(192, 168, 20, 66);
        let snapshot = snapshot_with(&[mac]);
        let mut leases = leased(mac, lan_ip(50));
        leases.push(lease("dns_guest", mac, guest_ip, "*", u64::MAX));
        let neighbors = vec![
            neighbor(mac, guest_ip, "br-lan.20"),
            // A lan-subnet source presented on the guest bridge.
            neighbor(mac, lan_ip(66), "br-lan.20"),
        ];
        let (by_ip, _) = injectors(&snapshot, &leases, &neighbors);
        assert_eq!(
            by_ip.keys().copied().collect::<Vec<_>>(),
            vec![IpAddr::V4(lan_ip(50))]
        );

        let mut d = Directory::default();
        let name = LowerName::from(&fqdn("nas.example.com"));
        d.owners
            .insert((name.clone(), RecordType::A), device_owner(mac));
        let records = vec![injected("nas.example.com", lan_ip(50), lan_ip(50))];
        assert!(sweep_owners(&mut d, &snapshot, &leases, &neighbors, &records).is_empty());

        // Granted on guest instead: the lan owner's claim lapses.
        let mut moved = snapshot_with(&[]);
        moved.grants.insert(mac.into(), "guest".into());
        assert_eq!(
            sweep_owners(&mut d, &moved, &leases, &neighbors, &records),
            vec![(name, RecordType::A)]
        );
    }

    #[tokio::test]
    async fn ownership_does_not_outlive_records() {
        let mac = "AA:BB:CC:DD:EE:FF";
        let mut d = Directory::default();
        d.owners.insert(
            (LowerName::from(&fqdn("gone.example.com")), RecordType::A),
            device_owner(mac),
        );
        let leases = leased(mac, lan_ip(50));
        // No record backs the claim (the client withdrew it): released, but
        // not reported stale — there is nothing to delete from the store.
        assert!(sweep_owners(&mut d, &snapshot_with(&[mac]), &leases, &[], &[]).is_empty());
        assert!(d.owners.is_empty());
    }

    fn profile(iface: &str, third_octet: u8, zone: &str) -> ProfileNet {
        ProfileNet {
            interface: iface.into(),
            device: format!("br-lan.{third_octet}"),
            gateway: Ipv4Addr::new(192, 168, third_octet, 1),
            zone: zone.into(),
            wg_device: None,
        }
    }

    /// A permitted `wireguard_wg_<iface>` peer section yields a directory entry
    /// and a TSIG key derived from its PSK, both keyed by its tunnel /32.
    #[tokio::test]
    async fn snapshot_derives_wg_peer_tsig_keys() {
        use base64::Engine;
        let dir = tempfile::tempdir().unwrap();
        let psk = [7u8; 32];
        let psk_b64 = base64::engine::general_purpose::STANDARD.encode(psk);
        std::fs::write(
            dir.path().join("startwrt"),
            "config profile lan\n\toption fullname 'Admin'\n\toption interface 'lan'\n\toption vlan_tag '1'\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("network"),
            format!(
                "config interface 'lan'\n\toption proto 'static'\n\toption ipaddr '192.168.1.1'\n\toption device 'br-lan.1'\n\n\
                 config interface 'wg_lan'\n\toption proto 'wireguard'\n\toption private_key 'k'\n\tlist addresses '192.168.1.254/32'\n\tlist addresses 'fd00::1/128'\n\n\
                 config wireguard_wg_lan\n\toption public_key 'peer-pub'\n\toption preshared_key '{psk_b64}'\n\toption _allow_dns_inject '1'\n\tlist allowed_ips '10.59.0.2/32'\n\n\
                 config wireguard_wg_lan\n\toption public_key 'broken'\n\toption preshared_key 'not-base64!'\n\toption _allow_dns_inject '1'\n\tlist allowed_ips '10.59.0.3/32'\n"
            ),
        )
        .unwrap();
        std::fs::write(dir.path().join("dhcp"), "").unwrap();
        std::fs::write(dir.path().join("firewall"), "").unwrap();

        let arena = Arena::new();
        let cfgs = parse_all(
            dir.path(),
            &arena,
            &["startwrt", "network", "dhcp", "firewall"],
        )
        .await
        .unwrap();
        let snapshot = read_snapshot(&cfgs).unwrap();

        let p = snapshot
            .profiles
            .iter()
            .find(|p| p.interface == "lan")
            .unwrap();
        assert_eq!(p.device, "br-lan.1");
        assert_eq!(p.wg_device.as_deref(), Some("wg_lan"));

        let (pubkey, profile) = snapshot
            .wg_peers
            .get(&Ipv4Addr::new(10, 59, 0, 2))
            .expect("peer keyed by its tunnel /32");
        assert_eq!(pubkey, "peer-pub");
        assert_eq!(profile, "lan");
        assert_eq!(
            snapshot.wg_keys.get(&Ipv4Addr::new(10, 59, 0, 2)),
            Some(&derive_tsig_key(&psk)),
            "the key the listener verifies against derives from the peer's PSK \
             exactly as the client derives its signing key"
        );
        let broken = Ipv4Addr::new(10, 59, 0, 3);
        assert!(
            !snapshot.wg_peers.contains_key(&broken) && !snapshot.wg_keys.contains_key(&broken),
            "a peer whose PSK cannot decode contributes no key"
        );
    }

    #[tokio::test]
    async fn an_unpermitted_peer_has_a_key_but_no_entry() {
        let snapshot = snapshot_with_two_peers(true).await;
        let (by_ip, wg_keys) = injectors(&snapshot, &[], &[]);
        let unpermitted = IpAddr::V4(lan_ip(201));
        assert!(!by_ip.contains_key(&unpermitted));
        assert_eq!(wg_keys.get(&unpermitted), Some(&derive_tsig_key(&[8; 32])));
    }

    /// One profile with an inbound VPN and two peers: `.201` never holds the
    /// permission, `.200` holds it when `permitted`.
    async fn snapshot_with_two_peers(permitted: bool) -> NetSnapshot {
        use base64::Engine;
        let b64 = |b: u8| base64::engine::general_purpose::STANDARD.encode([b; 32]);
        let allow = if permitted {
            "\toption _allow_dns_inject '1'\n"
        } else {
            ""
        };
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("startwrt"),
            "config profile lan\n\toption fullname 'Admin'\n\toption interface 'lan'\n\toption vlan_tag '1'\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("network"),
            format!(
                "config interface 'lan'\n\toption proto 'static'\n\toption ipaddr '192.168.1.1'\n\toption device 'br-lan.1'\n\n\
                 config interface 'wg_lan'\n\toption proto 'wireguard'\n\n\
                 config wireguard_wg_lan\n\toption public_key 'permitted'\n\toption preshared_key '{}'\n{allow}\tlist allowed_ips '192.168.1.200/32'\n\n\
                 config wireguard_wg_lan\n\toption public_key 'unpermitted'\n\toption preshared_key '{}'\n\tlist allowed_ips '192.168.1.201/32'\n",
                b64(7),
                b64(8),
            ),
        )
        .unwrap();
        std::fs::write(dir.path().join("dhcp"), "").unwrap();
        std::fs::write(dir.path().join("firewall"), "").unwrap();
        let arena = Arena::new();
        let cfgs = parse_all(
            dir.path(),
            &arena,
            &["startwrt", "network", "dhcp", "firewall"],
        )
        .await
        .unwrap();
        read_snapshot(&cfgs).unwrap()
    }

    fn signed_cname_update(key: [u8; 32]) -> Vec<u8> {
        use hickory_server::proto::op::update_message::append;
        use hickory_server::proto::rr::RecordSet;

        let record = Record::from_rdata(
            fqdn("service.example.com"),
            300,
            RData::CNAME(CNAME(fqdn("nas.internal"))),
        );
        let mut rrset = RecordSet::new(record.name.clone(), record.record_type(), 0);
        rrset.insert(record, 0);
        let mut update = append(rrset, fqdn("example.com"), false, false);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let signer = hickory_server::proto::rr::TSigner::new(
            key.to_vec(),
            hickory_server::proto::rr::rdata::tsig::TsigAlgorithm::HmacSha256,
            fqdn("startos-dns-update"),
            300,
        )
        .unwrap();
        update.finalize(&signer, now).unwrap();
        update.to_vec().unwrap()
    }

    /// A peer's valid signature alone does not admit it.
    #[tokio::test]
    async fn peer_publishes_only_with_the_permission() {
        use hickory_server::proto::op::Message;

        let snapshot = snapshot_with_two_peers(true).await;
        let root = tempfile::tempdir().unwrap();
        let di = DnsInject::new(root.path().to_path_buf());
        let (by_ip, wg_keys) = injectors(&snapshot, &[], &[]);
        di.directory.mutate(|d| {
            d.by_ip = by_ip;
            d.wg_keys = wg_keys;
        });
        let answer = |host: u8, psk: u8| {
            let di = di.clone();
            async move {
                let response = di
                    .injector
                    .answer_update(
                        IpAddr::V4(lan_ip(host)),
                        &signed_cname_update(derive_tsig_key(&[psk; 32])),
                        false,
                    )
                    .await
                    .unwrap();
                Message::from_vec(&response).unwrap().metadata.response_code
            }
        };
        let asking = || di.asking_sources();
        assert_eq!(
            answer(201, 9).await,
            ResponseCode::Refused,
            "a wrong key proves nothing"
        );
        assert!(asking().is_empty());
        assert_eq!(
            answer(201, 8).await,
            ResponseCode::Refused,
            "an unpermitted peer is refused despite signing with its own PSK"
        );
        assert_eq!(asking(), HashSet::from([IpAddr::V4(lan_ip(201))]));
        assert!(di.injector.list().is_empty());
        assert_eq!(answer(200, 7).await, ResponseCode::NoError);
        assert_eq!(di.injector.list().len(), 1);
    }

    #[tokio::test]
    async fn revoking_a_peer_sweeps_its_records() {
        let mut d = Directory::default();
        let name = LowerName::from(&fqdn("nas.example.com"));
        let records = vec![injected("nas.example.com", lan_ip(200), lan_ip(200))];
        d.owners.insert(
            (name.clone(), RecordType::A),
            Owner::WgPeer("permitted".into()),
        );
        let granted = snapshot_with_two_peers(true).await;
        assert!(sweep_owners(&mut d, &granted, &[], &[], &records).is_empty());
        let revoked = snapshot_with_two_peers(false).await;
        assert_eq!(
            sweep_owners(&mut d, &revoked, &[], &[], &records),
            vec![(name, RecordType::A)],
            "the peer config remains, but its permission is gone"
        );
    }

    #[tokio::test]
    async fn rendered_hosts_follow_lan_access() {
        let profiles = vec![
            profile("lan", 1, "lan"),
            profile("guest", 101, "vlan_guest"),
            profile("iot", 102, "vlan_iot"),
        ];
        // guest → lan is forwarded (guest may reach lan); iot reaches nobody.
        let reach = BTreeSet::from([("vlan_guest".into(), "lan".into())]);
        let by_ip = BTreeMap::new();
        let records = vec![
            injected("nas.example.com", lan_ip(50), lan_ip(50)),
            InjectedRecord {
                name: fqdn("txt.example.com"),
                rtype: RecordType::TXT,
                rdata: RData::TXT(hickory_server::proto::rr::rdata::TXT::new(vec!["x".into()])),
                ttl: 300,
                source: IpAddr::V4(lan_ip(50)),
            },
        ];
        let content = |p: &ProfileNet| {
            profile_hosts_content(
                p,
                &profiles,
                &reach,
                &by_ip,
                &records,
                &HostNames::default(),
            )
        };
        assert_eq!(
            content(&profiles[0]),
            "192.168.1.50 nas.example.com\n",
            "a profile always sees its own records; TXT cannot appear in a hosts file"
        );
        assert_eq!(
            content(&profiles[1]),
            "192.168.1.50 nas.example.com\n",
            "guest reaches lan, so the name resolves there"
        );
        assert_eq!(
            content(&profiles[2]),
            "",
            "iot is firewalled away from lan: resolving the name would only leak it"
        );
    }

    fn lease(
        instance: &str,
        mac: &str,
        ip: Ipv4Addr,
        hostname: &str,
        expires: u64,
    ) -> crate::devices::DhcpLease {
        crate::devices::DhcpLease {
            mac: mac.into(),
            ip: ip.to_string(),
            hostname: hostname.into(),
            expires,
            instance: Some(instance.into()),
        }
    }

    /// lan, guest and iot; guest may reach lan, iot reaches nobody.
    fn name_fixture() -> (NetSnapshot, BTreeSet<(String, String)>) {
        let snapshot = NetSnapshot {
            profiles: vec![
                profile("lan", 1, "lan"),
                profile("guest", 101, "vlan_guest"),
                profile("iot", 102, "vlan_iot"),
            ],
            ..Default::default()
        };
        (
            snapshot,
            BTreeSet::from([("vlan_guest".into(), "lan".into())]),
        )
    }

    fn rendered_names(
        snapshot: &NetSnapshot,
        reach: &BTreeSet<(String, String)>,
        leases: &[crate::devices::DhcpLease],
    ) -> Vec<String> {
        rendered_names_remembering(snapshot, reach, leases, &HashMap::new())
    }

    fn rendered_names_remembering(
        snapshot: &NetSnapshot,
        reach: &BTreeSet<(String, String)>,
        leases: &[crate::devices::DhcpLease],
        remembered: &HashMap<String, CachedName>,
    ) -> Vec<String> {
        render_hosts(snapshot, reach, &leased_names(snapshot, leases, remembered))
    }

    fn leased_names(
        snapshot: &NetSnapshot,
        leases: &[crate::devices::DhcpLease],
        remembered: &HashMap<String, CachedName>,
    ) -> HostNames {
        host_names(
            snapshot,
            &profile_leases(snapshot, leases),
            remembered,
            &[],
            &Bridges::new(),
        )
    }

    /// Before any device has renewed its lease.
    fn rendered_after_reboot(
        snapshot: &NetSnapshot,
        reach: &BTreeSet<(String, String)>,
        remembered: &HashMap<String, CachedName>,
        neighbors: &[ArpEntry],
    ) -> Vec<String> {
        rendered_on_bridges(snapshot, reach, remembered, neighbors, &Bridges::new())
    }

    fn rendered_on_bridges(
        snapshot: &NetSnapshot,
        reach: &BTreeSet<(String, String)>,
        remembered: &HashMap<String, CachedName>,
        neighbors: &[ArpEntry],
        bridges: &Bridges,
    ) -> Vec<String> {
        let hosts = host_names(
            snapshot,
            &ProfileLeases::default(),
            remembered,
            neighbors,
            bridges,
        );
        render_hosts(snapshot, reach, &hosts)
    }

    fn remember_leases(
        snapshot: &NetSnapshot,
        leases: &[DhcpLease],
    ) -> HashMap<String, CachedName> {
        crate::device_names::observed_names(&dhcpv4_name_observations(
            snapshot,
            &profile_leases(snapshot, leases).newest,
            &HashMap::new(),
        ))
    }

    fn render_hosts(
        snapshot: &NetSnapshot,
        reach: &BTreeSet<(String, String)>,
        hosts: &HostNames,
    ) -> Vec<String> {
        snapshot
            .profiles
            .iter()
            .map(|p| {
                profile_hosts_content(p, &snapshot.profiles, reach, &BTreeMap::new(), &[], hosts)
            })
            .collect()
    }

    fn lease_v6(hosts: &mut HostNames, profile: &str, name: &str, ip: &str) {
        hosts
            .v6
            .entry(profile.into())
            .or_default()
            .entry(name.into())
            .or_default()
            .insert(ip.parse().unwrap());
    }

    /// dnsmasq's list as StartWRT ships it.
    const BOGUS_CONF: &str = "\
# file included by default, option dhcpbogushostname 0  to disable

dhcp-name-match=set:dhcp_bogus_hostname,localhost
dhcp-name-match=set:dhcp_bogus_hostname,wpad
";

    #[test]
    fn bogus_names_match_as_dnsmasq_matches_them() {
        let bogus = bogus_hostnames(
            "dhcp-name-match=set:dhcp_bogus_hostname,WPAD\n\
             dhcp-name-match=dhcp_bogus_hostname,localhost*\n\
             dhcp-name-match=set:other,printer\n\
             # dhcp-name-match=set:dhcp_bogus_hostname,phone\n",
        );
        assert!(is_bogus_hostname("wpad", &bogus));
        assert!(!is_bogus_hostname("wpad2", &bogus));
        assert!(is_bogus_hostname("localhost2", &bogus));
        assert!(!is_bogus_hostname("printer", &bogus), "another tag");
        assert!(!is_bogus_hostname("phone", &bogus), "a comment");
    }

    fn dhcpv6_lease(duid: &str, hostname: &str, address: &str) -> serde_json::Value {
        serde_json::json!({
            "duid": duid,
            "iaid": 1,
            "hostname": hostname,
            "flags": ["bound"],
            "ipv6-addr": [{ "address": address, "valid-lifetime": -1 }],
            "valid": -1,
        })
    }

    fn active_dhcpv6(devices: &[(&str, Vec<serde_json::Value>)]) -> Dhcpv6Leases {
        let device: BTreeMap<_, _> = devices
            .iter()
            .map(|(device, leases)| (*device, serde_json::json!({ "leases": leases })))
            .collect();
        serde_json::from_value(serde_json::json!({ "device": device })).unwrap()
    }

    fn fixture_name_files(
        etc_hosts: &str,
        shared: &[(&str, &str)],
    ) -> (tempfile::TempDir, NameFiles) {
        let dir = tempfile::tempdir().unwrap();
        let files = NameFiles {
            bogus: dir.path().join("bogus.conf"),
            etc_hosts: dir.path().join("hosts"),
            shared_hosts: dir.path().join("shared"),
        };
        std::fs::write(&files.bogus, BOGUS_CONF).unwrap();
        std::fs::write(&files.etc_hosts, etc_hosts).unwrap();
        std::fs::create_dir(&files.shared_hosts).unwrap();
        for (name, content) in shared {
            std::fs::write(files.shared_hosts.join(name), content).unwrap();
        }
        (dir, files)
    }

    async fn read_fixture_names(
        snapshot: &NetSnapshot,
        leases: &[crate::devices::DhcpLease],
        etc_hosts: &str,
        shared: &[(&str, &str)],
        active: &Dhcpv6Leases,
        neighbors: &str,
    ) -> HostNames {
        let (_dir, files) = fixture_name_files(etc_hosts, shared);
        let neighbors = crate::devices::parse_neigh_output(neighbors);
        read_host_names(
            snapshot,
            &profile_leases(snapshot, leases),
            &HashMap::new(),
            active,
            &neighbors,
            &Bridges::new(),
            &files,
        )
        .await
    }

    #[tokio::test]
    async fn dhcpv6_names_follow_live_bound_leases() {
        let (snapshot, reach) = name_fixture();
        let desktop = dhcpv6_lease("00030001020000000010", "Desktop", "fd00:1::10");
        let mut expired = dhcpv6_lease("00030001020000000011", "camera", "fd00:1::11");
        expired["valid"] = serde_json::json!(0);
        let mut withdrawn = dhcpv6_lease("00030001020000000012", "radio", "fd00:1::12");
        withdrawn["ipv6-addr"][0]["valid-lifetime"] = serde_json::json!(0);
        let mut offered = dhcpv6_lease("00030001020000000013", "tv", "fd00:1::13");
        offered["flags"] = serde_json::json!([]);
        let refused = dhcpv6_lease("00030001020000000014", "radio-", "fd00:1::14");
        let active = active_dhcpv6(&[
            (
                "br-lan.1",
                vec![desktop, expired, withdrawn, offered, refused],
            ),
            (
                "wan",
                vec![dhcpv6_lease(
                    "00030001020000000020",
                    "monitor",
                    "fd00:2::20",
                )],
            ),
        ]);
        let hosts = read_fixture_names(&snapshot, &[], "", &[], &active, "").await;
        assert_eq!(
            render_hosts(&snapshot, &reach, &hosts),
            ["fd00:1::10 desktop.lan\n", "fd00:1::10 desktop.lan\n", ""],
        );

        let no_leases = active_dhcpv6(&[]);
        let hosts = read_fixture_names(&snapshot, &[], "", &[], &no_leases, "").await;
        assert_eq!(render_hosts(&snapshot, &reach, &hosts), ["", "", ""]);
    }

    #[tokio::test]
    async fn a_bogus_dhcpv6_name_stays_only_where_dnsmasq_would_allow_it() {
        let (mut snapshot, _) = name_fixture();
        let reach = BTreeSet::from([
            ("lan".into(), "vlan_guest".into()),
            ("lan".into(), "vlan_iot".into()),
        ]);
        snapshot.unfiltered = BTreeSet::from(["iot".to_string()]);
        snapshot
            .named
            .insert("02:00:00:00:00:05".into(), "wpad".into());
        let leases = [lease(
            "dns_lan",
            "02:00:00:00:00:05",
            Ipv4Addr::new(192, 168, 1, 5),
            "proxy",
            0,
        )];
        let active = active_dhcpv6(&[
            (
                "br-lan.1",
                vec![
                    dhcpv6_lease("00030001020000000005", "wpad", "fd00:1::5"),
                    dhcpv6_lease("00030001020000000009", "wpad", "fd00:1::9"),
                ],
            ),
            (
                "br-lan.101",
                vec![
                    dhcpv6_lease("00030001ab0000000006", "wpad", "fd00:65::6"),
                    dhcpv6_lease("00030001ab0000000007", "localhost", "fd00:65::7"),
                ],
            ),
            (
                "br-lan.102",
                vec![dhcpv6_lease(
                    "00030001ab0000000008",
                    "localhost",
                    "fd00:66::8",
                )],
            ),
        ]);
        let hosts = read_fixture_names(&snapshot, &leases, "", &[], &active, "").await;
        assert_eq!(
            render_hosts(&snapshot, &reach, &hosts)[0],
            "192.168.1.5 wpad.lan\nfd00:66::8 localhost.lan\n",
            "a reported client identity alone does not extend the configured name to IPv6"
        );
        let hosts = read_fixture_names(
            &snapshot,
            &leases,
            "",
            &[],
            &active,
            "fd00:1::5 dev br-lan.1 lladdr 02:00:00:00:00:05 STALE\n",
        )
        .await;
        assert_eq!(
            render_hosts(&snapshot, &reach, &hosts)[0],
            "192.168.1.5 wpad.lan\nfd00:1::5 wpad.lan\nfd00:66::8 localhost.lan\n",
            "lan assigned its device wpad and iot's dnsmasq ignores the list; guest's are refused"
        );
    }

    #[tokio::test]
    async fn a_moved_devices_dhcpv6_name_leaves_its_old_profile() {
        let (snapshot, _) = name_fixture();
        let reach = BTreeSet::from([
            ("lan".into(), "vlan_guest".into()),
            ("vlan_guest".into(), "lan".into()),
        ]);
        let leases = [
            lease(
                "dns_lan",
                "02:00:00:00:00:07",
                Ipv4Addr::new(192, 168, 1, 7),
                "laptop",
                100,
            ),
            lease(
                "dns_guest",
                "02:00:00:00:00:07",
                Ipv4Addr::new(192, 168, 101, 7),
                "laptop",
                200,
            ),
        ];
        let active = active_dhcpv6(&[
            (
                "br-lan.1",
                vec![dhcpv6_lease("00030001020000000007", "laptop", "fd00:1::7")],
            ),
            (
                "br-lan.101",
                vec![dhcpv6_lease("00030001020000000007", "laptop", "fd00:65::7")],
            ),
        ]);
        let hosts = read_fixture_names(&snapshot, &leases, "", &[], &active, "").await;
        let rendered = render_hosts(&snapshot, &reach, &hosts);
        assert_eq!(
            rendered[0], "192.168.101.7 laptop.lan\nfd00:65::7 laptop.lan\n",
            "lan's stale DHCPv6 lease no longer shadows the device's new address"
        );
        assert_eq!(
            rendered[1], "fd00:65::7 laptop.lan\n",
            "guest's dnsmasq serves the IPv4 lease itself"
        );
        let hosts = read_fixture_names(&snapshot, &leases[1..], "", &[], &active, "").await;
        assert_eq!(render_hosts(&snapshot, &reach, &hosts), rendered);
    }

    #[tokio::test]
    async fn a_remaining_ipv4_lease_cannot_hide_the_only_ipv6_binding() {
        let (snapshot, reach) = name_fixture();
        let old_ipv4 = [lease(
            "dns_lan",
            "02:00:00:00:00:07",
            Ipv4Addr::new(192, 168, 1, 7),
            "laptop",
            100,
        )];
        let active = active_dhcpv6(&[(
            "br-lan.101",
            vec![dhcpv6_lease("00030001020000000007", "laptop", "fd00:65::7")],
        )]);
        let hosts = read_fixture_names(&snapshot, &old_ipv4, "", &[], &active, "").await;
        assert_eq!(
            render_hosts(&snapshot, &reach, &hosts)[1],
            "fd00:65::7 laptop.lan\n"
        );
    }

    #[test]
    fn dhcpv6_names_follow_lan_access() {
        let (snapshot, reach) = name_fixture();
        let mut hosts = HostNames::default();
        lease_v6(&mut hosts, "lan", "desktop", "fd00:1::10");
        lease_v6(&mut hosts, "guest", "phone", "fd00:65::20");
        lease_v6(&mut hosts, "iot", "cam", "fd00:66::30");
        assert_eq!(
            render_hosts(&snapshot, &reach, &hosts),
            vec![
                "fd00:1::10 desktop.lan\n".to_string(),
                "fd00:1::10 desktop.lan\nfd00:65::20 phone.lan\n".into(),
                "fd00:66::30 cam.lan\n".into(),
            ],
            "each profile serves its own; guest reaches lan; lan and iot reach nobody"
        );
    }

    #[test]
    fn a_profiles_own_device_keeps_its_name_from_dhcpv6_elsewhere() {
        let (snapshot, _) = name_fixture();
        let reach = BTreeSet::from([
            ("lan".into(), "vlan_guest".into()),
            ("vlan_guest".into(), "lan".into()),
        ]);
        let leases = [
            lease(
                "dns_lan",
                "FF:00:00:00:00:01",
                Ipv4Addr::new(192, 168, 1, 20),
                "admin1",
                0,
            ),
            lease(
                "dns_guest",
                "FF:00:00:00:00:02",
                Ipv4Addr::new(192, 168, 101, 50),
                "nas",
                0,
            ),
        ];
        let mut hosts = leased_names(&snapshot, &leases, &HashMap::new());
        lease_v6(&mut hosts, "guest", "admin1", "fd00:65::66");
        lease_v6(&mut hosts, "lan", "nas", "fd00:1::50");
        lease_v6(&mut hosts, "guest", "printer", "fd00:65::70");
        let rendered = render_hosts(&snapshot, &reach, &hosts);
        assert_eq!(
            rendered[0], "fd00:1::50 nas.lan\nfd00:65::70 printer.lan\n",
            "lan's leased admin1 has no IPv6 name of guest's, and its nas none of guest's IPv4"
        );
        assert_eq!(
            rendered[1], "fd00:65::66 admin1.lan\nfd00:65::70 printer.lan\n",
            "guest's dnsmasq serves its leased nas, and lan's IPv6 nas is not served beside it"
        );
    }

    #[test]
    fn a_name_comes_from_one_profile_over_both_families() {
        let (snapshot, _) = name_fixture();
        let reach = BTreeSet::from([
            ("vlan_iot".into(), "lan".into()),
            ("vlan_iot".into(), "vlan_guest".into()),
        ]);
        let leases = [lease(
            "dns_lan",
            "FF:00:00:00:00:03",
            Ipv4Addr::new(192, 168, 1, 30),
            "tv",
            0,
        )];
        let mut hosts = leased_names(&snapshot, &leases, &HashMap::new());
        lease_v6(&mut hosts, "lan", "tv", "fd00:1::30");
        lease_v6(&mut hosts, "guest", "tv", "fd00:65::30");
        lease_v6(&mut hosts, "lan", "pad", "fd00:1::40");
        lease_v6(&mut hosts, "guest", "pad", "fd00:65::40");
        assert_eq!(
            render_hosts(&snapshot, &reach, &hosts)[2],
            "192.168.1.30 tv.lan\nfd00:1::30 tv.lan\nfd00:65::40 pad.lan\n",
            "the IPv4 holder's profile, else the first leasing it over DHCPv6"
        );
    }

    #[tokio::test]
    async fn the_router_claims_its_hosts_files_names_at_their_addresses() {
        let dir = tempfile::tempdir().unwrap();
        let etc_hosts = dir.path().join("hosts");
        let shared = dir.path().join("shared");
        std::fs::create_dir(&shared).unwrap();
        std::fs::write(
            &etc_hosts,
            "127.0.0.1 localhost\n::1 localhost ip6-localhost\n",
        )
        .unwrap();
        for (name, content) in [
            (
                "dhcp.cfg01411c",
                "# auto-generated config file from /etc/config/dhcp\n\
                 192.168.0.1 router\n\
                 fd00::1 Router\n\
                 192.168.0.50 NAS.lan. nas-alias # a comment\n\
                 10.0.0.1 host.example.com bare.\n\
                 not-an-address bogus\n\
                 #192.168.0.9 commented\n",
            ),
            ("odhcpd.hosts.lan", "fd00::5\tphone\n"),
            ("dhcp.cfg01411c.4242", "192.168.0.60 unrenamed\n"),
            (".hidden", "192.168.0.61 hidden\n"),
        ] {
            std::fs::write(shared.join(name), content).unwrap();
        }
        let v4 = |s: &str| s.parse::<Ipv4Addr>().unwrap();
        let v6 = |s: &str| s.parse::<Ipv6Addr>().unwrap();
        let claim = |a: &[&str], b: &[&str]| Claim {
            v4: a.iter().map(|s| v4(s)).collect(),
            v6: b.iter().map(|s| v6(s)).collect(),
        };
        assert_eq!(
            router_claims(&etc_hosts, &shared).await,
            Claims::from([
                ("localhost".into(), claim(&["127.0.0.1"], &["::1"])),
                ("ip6-localhost".into(), claim(&[], &["::1"])),
                ("router".into(), claim(&["192.168.0.1"], &["fd00::1"])),
                ("nas".into(), claim(&["192.168.0.50"], &[])),
                ("nas-alias".into(), claim(&["192.168.0.50"], &[])),
                ("bare".into(), claim(&["10.0.0.1"], &[])),
            ]),
            "odhcpd's file and dnsmasq.init's unrenamed one are not the router's"
        );
        assert_eq!(
            router_claims(&dir.path().join("absent"), &dir.path().join("absent")).await,
            Claims::new()
        );
    }

    #[tokio::test]
    async fn a_claimed_name_follows_its_device_not_its_profile() {
        let (snapshot, _) = name_fixture();
        let reach = BTreeSet::from([
            ("lan".into(), "vlan_guest".into()),
            ("vlan_guest".into(), "lan".into()),
        ]);
        let leases = [
            lease(
                "dns_lan",
                "02:00:00:00:00:50",
                Ipv4Addr::new(192, 168, 1, 50),
                "nas",
                0,
            ),
            lease(
                "dns_guest",
                "AB:00:00:00:00:60",
                Ipv4Addr::new(192, 168, 101, 60),
                "nas",
                0,
            ),
            lease(
                "dns_guest",
                "AB:00:00:00:00:61",
                Ipv4Addr::new(192, 168, 101, 61),
                "router",
                0,
            ),
        ];
        let active = active_dhcpv6(&[
            (
                "br-lan.1",
                vec![
                    dhcpv6_lease("00030001020000000050", "nas", "fd00:1::50"),
                    dhcpv6_lease("00030001020000000051", "nas", "fd00:1::51"),
                    dhcpv6_lease("00030001ab0000000098", "printer", "fd00:1::98"),
                    dhcpv6_lease("00030001ab0000000099", "printer", "fd00:1::99"),
                ],
            ),
            (
                "br-lan.101",
                vec![
                    dhcpv6_lease("00030001ab0000000060", "nas", "fd00:65::60"),
                    dhcpv6_lease("00030001ab0000000061", "router", "fd00:65::61"),
                ],
            ),
        ]);
        let hosts = read_fixture_names(
            &snapshot,
            &leases,
            "fd00:1::99 printer\n",
            &[
                (
                    "dhcp.cfg01411c",
                    "192.168.1.1 router\n192.168.1.50 nas.lan.\n",
                ),
                ("dhcp.dns_guest", "192.168.101.1 router\n"),
            ],
            &active,
            "fd00:1::50 dev br-lan.1 lladdr 02:00:00:00:00:50 REACHABLE\n",
        )
        .await;
        let rendered = render_hosts(&snapshot, &reach, &hosts);
        assert_eq!(
            rendered[0], "fd00:1::50 nas.lan\nfd00:1::99 printer.lan\n",
            "the device the router names nas keeps its IPv6 name; guest's nas and router are refused"
        );
        assert_eq!(
            rendered[1], "192.168.1.50 nas.lan\nfd00:1::50 nas.lan\nfd00:1::99 printer.lan\n",
            "guest's own instance refuses them too, and reaches lan's"
        );
    }

    #[test]
    fn a_claim_with_an_ipv4_neighbor_uses_the_same_links_ipv6_neighbor() {
        let (snapshot, reach) = name_fixture();
        let active = active_dhcpv6(&[(
            "br-lan.1",
            vec![
                dhcpv6_lease("000402000000000000000000000000000050", "nas", "fd00:1::50"),
                dhcpv6_lease("000402000000000000000000000000000051", "nas", "fd00:1::51"),
            ],
        )]);
        let neighbors = crate::devices::parse_neigh_output(
            "192.168.1.50 dev br-lan.1 lladdr 02:00:00:00:00:50 REACHABLE\n\
             fd00:1::50 dev br-lan.1 lladdr 02:00:00:00:00:50 REACHABLE\n\
             fd00:1::51 dev br-lan.101 lladdr 02:00:00:00:00:50 STALE\n",
        );
        let mut claims = Claims::new();
        add_hosts_file(&mut claims, "192.168.1.50 nas\n");
        let mut hosts = HostNames::default();
        hosts.add_dhcpv6(
            &snapshot,
            &active,
            &BTreeMap::new(),
            &neighbors,
            &[],
            &claims,
        );
        assert_eq!(
            render_hosts(&snapshot, &reach, &hosts)[0],
            "fd00:1::50 nas.lan\n"
        );
    }

    #[tokio::test]
    async fn odhcpd_replacing_a_hosts_file_wakes_the_refresher() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("odhcpd-hosts");
        let quiet = Duration::from_millis(200);
        let woken = Duration::from_secs(5);
        let replace = |name: &str| {
            std::fs::write(dir.join(".odhcpd.tmp"), "fd00::1\tphone\n").unwrap();
            std::fs::rename(dir.join(".odhcpd.tmp"), dir.join(name)).unwrap();
        };
        let mut watch = OdhcpdWatch::default();
        watch.follow(None);
        assert!(tokio::time::timeout(quiet, watch.changed()).await.is_err());

        watch.follow(Some(dir.clone()));
        assert!(dir.is_dir(), "odhcpd's directory is created");
        replace("unrelated");
        assert!(tokio::time::timeout(quiet, watch.changed()).await.is_err());
        replace("odhcpd.hosts.lan");
        replace("odhcpd.hosts.guest");
        replace("odhcpd.hosts.lan");
        assert!(tokio::time::timeout(woken, watch.changed()).await.is_ok());
        assert!(
            tokio::time::timeout(quiet, watch.changed()).await.is_err(),
            "one rewrite of several files wakes it once"
        );

        std::fs::remove_dir_all(&dir).unwrap();
        assert!(
            tokio::time::timeout(woken, watch.changed()).await.is_ok(),
            "a removed directory wakes it"
        );
        assert!(watch.events.is_none(), "and ends the watch");
        assert!(tokio::time::timeout(quiet, watch.changed()).await.is_err());
        watch.follow(Some(dir.clone()));
        replace("odhcpd.hosts.guest");
        assert!(
            tokio::time::timeout(woken, watch.changed()).await.is_ok(),
            "the next follow watches again"
        );
    }

    async fn snapshot_of_dhcp(dhcp: &str) -> NetSnapshot {
        let dir = tempfile::tempdir().unwrap();
        for f in ["startwrt", "network", "firewall"] {
            std::fs::write(dir.path().join(f), "").unwrap();
        }
        std::fs::write(dir.path().join("dhcp"), dhcp).unwrap();
        let arena = Arena::new();
        let cfgs = parse_all(
            dir.path(),
            &arena,
            &["startwrt", "network", "dhcp", "firewall"],
        )
        .await
        .unwrap();
        read_snapshot(&cfgs).unwrap()
    }

    #[tokio::test]
    async fn snapshot_reads_odhcpds_hosts_dir() {
        for (dhcp, expected) in [
            (
                "config odhcpd 'odhcpd'\n\toption maindhcp '0'\n\toption hostsdir '/tmp/odhcpd-hosts'\n",
                Some(PathBuf::from("/tmp/odhcpd-hosts")),
            ),
            ("config odhcpd 'odhcpd'\n\toption hostsdir ''\n", None),
            ("", None),
        ] {
            assert_eq!(
                snapshot_of_dhcp(dhcp).await.odhcpd_hosts_dir,
                expected,
                "{dhcp}"
            );
        }
    }

    #[tokio::test]
    async fn snapshot_reads_unfiltered_instances() {
        let snapshot = snapshot_of_dhcp(
            "config dnsmasq 'dns_lan'\n\toption dhcpbogushostname '0'\n\n\
             config dnsmasq 'dns_guest'\n\toption dhcpbogushostname ' 0 '\n\n\
             config dnsmasq 'dns_iot'\n\n\
             config dnsmasq\n\toption dhcpbogushostname 'off'\n",
        )
        .await;
        assert_eq!(snapshot.unfiltered, BTreeSet::from(["lan".to_string()]));
    }

    #[test]
    fn lease_names_follow_lan_access() {
        let (snapshot, reach) = name_fixture();
        let leases = [
            lease(
                "dns_lan",
                "AA:00:00:00:00:01",
                Ipv4Addr::new(192, 168, 1, 110),
                "Debian",
                0,
            ),
            lease(
                "dns_guest",
                "AA:00:00:00:00:02",
                Ipv4Addr::new(192, 168, 101, 20),
                "phone",
                0,
            ),
            lease(
                "dns_lan",
                "AA:00:00:00:00:03",
                Ipv4Addr::new(192, 168, 1, 111),
                "*",
                0,
            ),
            lease(
                "dns_lan",
                "AA:00:00:00:00:04",
                Ipv4Addr::new(192, 168, 1, 112),
                "-bad",
                0,
            ),
            lease(
                "dns_lan",
                "AA:00:00:00:00:05",
                Ipv4Addr::new(192, 168, 1, 113),
                "DESKTOP_1",
                0,
            ),
        ];
        assert_eq!(
            rendered_names(&snapshot, &reach, &leases),
            vec![
                String::new(),
                "192.168.1.110 debian.lan\n192.168.1.113 desktop_1.lan\n".into(),
                String::new(),
            ],
            "lan serves its own leases and cannot reach guest; guest reaches lan; iot reaches \
             nobody; a name dnsmasq would not serve is never served"
        );
    }

    #[test]
    fn former_main_instance_leases_are_rendered_for_their_own_profile() {
        let (snapshot, reach) = name_fixture();
        let leases = [lease(
            "cfg_main",
            "AA:00:00:00:00:01",
            Ipv4Addr::new(192, 168, 1, 110),
            "debian",
            0,
        )];
        let rendered = rendered_names(&snapshot, &reach, &leases);
        assert_eq!(rendered[0], "192.168.1.110 debian.lan\n");
        assert_eq!(rendered[1], rendered[0]);
        assert_eq!(rendered[2], "");
        assert!(remember_leases(&snapshot, &leases).is_empty());
    }

    #[test]
    fn a_profiles_own_device_keeps_a_shared_name() {
        let (mut snapshot, reach) = name_fixture();
        snapshot.reserved.insert(
            "BB:00:00:00:00:02".into(),
            vec![Ipv4Addr::new(192, 168, 101, 40)],
        );
        snapshot
            .named
            .insert("BB:00:00:00:00:02".into(), "nas".into());
        let leases = [
            lease(
                "dns_lan",
                "BB:00:00:00:00:01",
                Ipv4Addr::new(192, 168, 1, 110),
                "debian",
                0,
            ),
            lease(
                "dns_guest",
                "BB:00:00:00:00:03",
                Ipv4Addr::new(192, 168, 101, 30),
                "debian",
                0,
            ),
            lease(
                "dns_lan",
                "BB:00:00:00:00:04",
                Ipv4Addr::new(192, 168, 1, 50),
                "nas",
                0,
            ),
        ];
        assert_eq!(
            rendered_names(&snapshot, &reach, &leases)[1],
            "192.168.101.40 nas.lan
",
            "guest's own leased debian and reserved nas win over lan's"
        );
    }

    #[test]
    fn an_offline_device_keeps_its_name_from_other_profiles() {
        let (snapshot, _) = name_fixture();
        let reach = BTreeSet::from([
            ("lan".into(), "vlan_guest".into()),
            ("vlan_guest".into(), "lan".into()),
        ]);
        let remembered = remember_leases(
            &snapshot,
            &[
                lease(
                    "dns_lan",
                    "AB:00:00:00:00:01",
                    [192, 168, 1, 5].into(),
                    "NAS",
                    0,
                ),
                lease(
                    "dns_lan",
                    "AB:00:00:00:00:03",
                    [192, 168, 1, 7].into(),
                    "laptop",
                    0,
                ),
            ],
        );
        let leases = [
            lease(
                "dns_guest",
                "AB:00:00:00:00:02",
                Ipv4Addr::new(192, 168, 101, 50),
                "nas",
                0,
            ),
            lease(
                "dns_guest",
                "AB:00:00:00:00:03",
                Ipv4Addr::new(192, 168, 101, 51),
                "laptop",
                0,
            ),
        ];
        assert_eq!(
            rendered_names_remembering(&snapshot, &reach, &leases, &remembered)[0],
            "192.168.101.51 laptop.lan\n",
            "lan's offline nas keeps its name from guest's device; the laptop now \
             leasing on guest resolves there"
        );
        assert_eq!(
            rendered_names(&snapshot, &reach, &leases)[0],
            "192.168.101.50 nas.lan\n192.168.101.51 laptop.lan\n",
            "with nothing remembered, a name lan's devices do not hold resolves \
             to guest's device"
        );
    }

    #[tokio::test]
    async fn a_remembered_dhcpv4_name_blocks_cross_profile_a_and_aaaa() {
        let (snapshot, _) = name_fixture();
        let reach = BTreeSet::from([("lan".into(), "vlan_guest".into())]);
        let remembered = remember_leases(
            &snapshot,
            &[
                lease(
                    "dns_lan",
                    "AC:00:00:00:00:01",
                    [192, 168, 1, 5].into(),
                    "nas",
                    0,
                ),
                lease(
                    "dns_lan",
                    "AC:00:00:00:00:02",
                    [192, 168, 1, 6].into(),
                    "printer",
                    0,
                ),
            ],
        );
        let guest_nas = [lease(
            "dns_guest",
            "AC:00:00:00:00:03",
            [192, 168, 101, 50].into(),
            "nas",
            0,
        )];
        let active = active_dhcpv6(&[(
            "br-lan.101",
            vec![
                dhcpv6_lease("00030001ac0000000003", "nas", "fd00:65::50"),
                dhcpv6_lease("00030001ac0000000004", "printer", "fd00:65::51"),
            ],
        )]);
        let (_dir, files) = fixture_name_files("", &[]);
        let leases = profile_leases(&snapshot, &guest_nas);
        let protected = read_host_names(
            &snapshot,
            &leases,
            &remembered,
            &active,
            &[],
            &Bridges::new(),
            &files,
        )
        .await;
        assert_eq!(render_hosts(&snapshot, &reach, &protected)[0], "");
        let unprotected = read_host_names(
            &snapshot,
            &leases,
            &HashMap::new(),
            &active,
            &[],
            &Bridges::new(),
            &files,
        )
        .await;
        assert_eq!(
            render_hosts(&snapshot, &reach, &unprotected)[0],
            "192.168.101.50 nas.lan\nfd00:65::50 nas.lan\nfd00:65::51 printer.lan\n"
        );
    }

    #[test]
    fn renumbering_a_profile_does_not_transfer_its_remembered_names() {
        let (mut snapshot, _) = name_fixture();
        let reach = BTreeSet::from([
            ("lan".into(), "vlan_guest".into()),
            ("vlan_iot".into(), "vlan_guest".into()),
        ]);
        let former_lease = lease(
            "dns_lan",
            "AB:00:00:00:00:01",
            [192, 168, 1, 5].into(),
            "nas",
            0,
        );
        let remembered = remember_leases(&snapshot, std::slice::from_ref(&former_lease));
        let remembered =
            serde_json::from_str(&serde_json::to_string(&remembered).unwrap()).unwrap();
        snapshot.profiles[0].gateway = [192, 168, 2, 1].into();
        snapshot.profiles[2].gateway = [192, 168, 1, 1].into();
        let mut leases = [
            lease(
                "dns_guest",
                "AB:00:00:00:00:02",
                [192, 168, 101, 50].into(),
                "nas",
                0,
            ),
            former_lease,
        ];
        let rendered = rendered_names_remembering(&snapshot, &reach, &leases[..1], &remembered);
        assert_eq!(rendered[0], "");
        assert_eq!(rendered[2], "192.168.101.50 nas.lan\n");
        assert_eq!(
            rendered_names_remembering(&snapshot, &reach, &leases, &remembered),
            rendered,
            "an instance still holding an old lease cannot transfer the name"
        );
        leases[1].instance = None;
        assert_eq!(
            rendered_names_remembering(&snapshot, &reach, &leases, &remembered),
            rendered,
            "a stopped instance's old lease cannot transfer the name"
        );
        assert!(!remember_leases(&snapshot, &leases).contains_key(&leases[1].mac));
    }

    #[test]
    fn a_remembered_lease_keeps_a_configured_name_without_a_dhcp_hostname() {
        let (mut snapshot, _) = name_fixture();
        let assigned_mac = "AB:00:00:00:00:01";
        snapshot.named.insert(assigned_mac.into(), "printer".into());
        let reach = BTreeSet::from([("lan".into(), "vlan_guest".into())]);
        let remembered = remember_leases(
            &snapshot,
            &[lease(
                "dns_lan",
                assigned_mac,
                [192, 168, 1, 5].into(),
                "*",
                0,
            )],
        );
        let leases = [lease(
            "dns_guest",
            "AB:00:00:00:00:02",
            [192, 168, 101, 50].into(),
            "printer",
            0,
        )];
        assert_eq!(
            rendered_names_remembering(&snapshot, &reach, &leases, &remembered)[0],
            ""
        );
        snapshot.named.remove(assigned_mac);
        assert_eq!(
            rendered_names_remembering(&snapshot, &reach, &leases, &remembered)[0],
            "192.168.101.50 printer.lan\n"
        );
    }

    #[test]
    fn assigned_names_win_and_reach_their_own_profile() {
        let (mut snapshot, reach) = name_fixture();
        // Reserved and offline: no lease serves the name.
        snapshot.reserved.insert(
            "CC:00:00:00:00:01".into(),
            vec![Ipv4Addr::new(192, 168, 1, 60)],
        );
        snapshot
            .named
            .insert("CC:00:00:00:00:01".into(), "printer".into());
        // Assigned over the hostname the device sends.
        snapshot
            .named
            .insert("CC:00:00:00:00:02".into(), "tablet".into());
        // Assigned but neither leased nor reserved: no address to serve.
        snapshot
            .named
            .insert("CC:00:00:00:00:03".into(), "ghost".into());
        let leases = [lease(
            "dns_lan",
            "CC:00:00:00:00:02",
            Ipv4Addr::new(192, 168, 1, 70),
            "android-1234",
            0,
        )];
        let rendered = rendered_names(&snapshot, &reach, &leases);
        assert_eq!(
            rendered[0],
            "192.168.1.60 printer.lan
192.168.1.70 tablet.lan
",
            "lan's own instance serves neither from a lease carrying that name"
        );
        assert_eq!(rendered[1], rendered[0]);
        assert_eq!(rendered[2], "");
    }

    #[test]
    fn an_offline_device_resolves_to_its_reservation_on_each_profile() {
        let (mut snapshot, reach) = name_fixture();
        snapshot.reserved.insert(
            "CC:00:00:00:00:01".into(),
            vec![
                Ipv4Addr::new(192, 168, 1, 60),
                Ipv4Addr::new(192, 168, 101, 60),
            ],
        );
        snapshot
            .named
            .insert("CC:00:00:00:00:01".into(), "nas".into());
        let rendered = rendered_names(&snapshot, &reach, &[]);
        assert_eq!(rendered[0], "192.168.1.60 nas.lan\n");
        assert_eq!(rendered[1], "192.168.101.60 nas.lan\n");
        assert_eq!(rendered[2], "");

        let leases = [lease(
            "dns_guest",
            "CC:00:00:00:00:01",
            Ipv4Addr::new(192, 168, 101, 60),
            "nas",
            0,
        )];
        let rendered = rendered_names(&snapshot, &reach, &leases);
        assert_eq!(
            rendered[0], "",
            "lan cannot reach guest, where the device is"
        );
    }

    /// iot may reach both lan and guest; the device was last leased on lan.
    fn reboot_fixture() -> (
        NetSnapshot,
        BTreeSet<(String, String)>,
        HashMap<String, CachedName>,
    ) {
        let (snapshot, _) = name_fixture();
        let reach = BTreeSet::from([
            ("vlan_iot".into(), "lan".into()),
            ("vlan_iot".into(), "vlan_guest".into()),
        ]);
        let leases = [lease(
            "dns_lan",
            REBOOTED,
            [192, 168, 1, 60].into(),
            "nas",
            0,
        )];
        let remembered = remember_leases(&snapshot, &leases);
        (snapshot, reach, remembered)
    }

    const REBOOTED: &str = "CE:00:00:00:00:01";

    #[test]
    fn after_a_reboot_an_inactive_reservation_is_not_served_to_other_profiles() {
        let (mut snapshot, reach, remembered) = reboot_fixture();
        snapshot.named.insert(REBOOTED.into(), "nas".into());
        snapshot.reserved.insert(
            REBOOTED.into(),
            vec![[192, 168, 101, 60].into(), [192, 168, 1, 60].into()],
        );
        let rendered = rendered_after_reboot(&snapshot, &reach, &remembered, &[]);
        assert_eq!(rendered[0], "192.168.1.60 nas.lan\n");
        assert_eq!(rendered[1], "192.168.101.60 nas.lan\n");
        assert_eq!(rendered[2], "192.168.1.60 nas.lan\n");

        snapshot
            .reserved
            .insert(REBOOTED.into(), vec![[192, 168, 101, 60].into()]);
        assert_eq!(
            rendered_after_reboot(&snapshot, &reach, &remembered, &[]),
            ["", "192.168.101.60 nas.lan\n", ""],
            "its only reservation is on the profile it left"
        );
    }

    #[test]
    fn after_reboot_a_neighbor_address_is_shared_but_not_given_to_its_dhcp_server() {
        let (snapshot, reach, remembered) = reboot_fixture();
        assert_eq!(
            rendered_after_reboot(&snapshot, &reach, &remembered, &[]),
            ["", "", ""]
        );
        let mut seen = [neighbor(REBOOTED, [192, 168, 1, 60].into(), "br-lan.1")];
        assert_eq!(
            rendered_after_reboot(&snapshot, &reach, &remembered, &seen),
            ["", "", "192.168.1.60 nas.lan\n"]
        );

        seen[0].state = "FAILED".into();
        assert_eq!(
            rendered_after_reboot(&snapshot, &reach, &remembered, &seen),
            ["", "", ""]
        );
    }

    #[test]
    fn an_inferred_local_name_still_blocks_another_profiles_answer() {
        let (mut snapshot, mut reach, _) = reboot_fixture();
        reach.insert(("lan".into(), "vlan_guest".into()));
        snapshot.named.insert(REBOOTED.into(), "nas".into());
        let seen = [neighbor(REBOOTED, [192, 168, 1, 60].into(), "br-lan.1")];
        let guest = [lease(
            "dns_guest",
            "CE:00:00:00:00:02",
            [192, 168, 101, 60].into(),
            "nas",
            0,
        )];
        let render = |snapshot: &NetSnapshot| {
            let hosts = host_names(
                snapshot,
                &profile_leases(snapshot, &guest),
                &HashMap::new(),
                &seen,
                &Bridges::new(),
            );
            render_hosts(snapshot, &reach, &hosts)
        };
        assert_eq!(render(&snapshot), ["", "", "192.168.1.60 nas.lan\n"]);

        let reserved = "CE:00:00:00:00:03";
        snapshot.named.insert(reserved.into(), "nas".into());
        snapshot
            .reserved
            .insert(reserved.into(), vec![[192, 168, 1, 50].into()]);
        assert_eq!(render(&snapshot)[0], "192.168.1.50 nas.lan\n");
    }

    #[test]
    fn a_hostname_is_not_served_for_its_mac_on_another_profile() {
        let (mut snapshot, reach, remembered) = reboot_fixture();
        let copied = [neighbor(REBOOTED, [192, 168, 101, 9].into(), "br-lan.101")];
        assert_eq!(
            rendered_after_reboot(&snapshot, &reach, &remembered, &copied),
            ["", "", ""]
        );
        snapshot.named.insert(REBOOTED.into(), "nas".into());
        assert_eq!(
            rendered_after_reboot(&snapshot, &reach, &remembered, &copied)[2],
            "192.168.101.9 nas.lan\n",
            "an assigned name follows the device"
        );
    }

    #[test]
    fn an_idle_device_resolves_where_the_bridge_last_learned_it() {
        let (mut snapshot, reach, remembered) = reboot_fixture();
        snapshot.named.insert(REBOOTED.into(), "nas".into());
        let mut seen = [
            neighbor(REBOOTED, [192, 168, 1, 60].into(), "br-lan.1"),
            neighbor(REBOOTED, [192, 168, 101, 9].into(), "br-lan.101"),
        ];
        seen.iter_mut().for_each(|e| e.state = "STALE".into());
        let served = |bridges: &Bridges| {
            rendered_on_bridges(&snapshot, &reach, &remembered, &seen, bridges)[2].clone()
        };
        let on_guest = Bridges::from([(REBOOTED.into(), "br-lan.101".into())]);
        assert_eq!(served(&on_guest), "192.168.101.9 nas.lan\n");
        assert_eq!(
            served(&Bridges::new()),
            "192.168.1.60 nas.lan\n",
            "unlearned, it is placed where it last leased"
        );
    }

    #[test]
    fn clearing_an_assignment_does_not_recover_it_as_a_dhcp_hostname() {
        let (mut snapshot, reach, _) = reboot_fixture();
        snapshot.named.insert(REBOOTED.into(), "nas".into());
        let address = [192, 168, 1, 60].into();
        let lease = lease("dns_lan", REBOOTED, address, "nas", 0);
        let remembered = remember_leases(&snapshot, &[lease]);
        let seen = [neighbor(REBOOTED, address, "br-lan.1")];
        assert_eq!(
            rendered_after_reboot(&snapshot, &reach, &remembered, &seen)[2],
            "192.168.1.60 nas.lan\n"
        );
        snapshot.named.remove(REBOOTED);
        assert_eq!(
            rendered_after_reboot(&snapshot, &reach, &remembered, &seen)[2],
            ""
        );
    }

    #[test]
    fn a_hostname_remembered_unmarked_is_marked_while_it_is_the_assigned_name() {
        let (mut snapshot, reach, remembered) = reboot_fixture();
        let seen = [neighbor(REBOOTED, [192, 168, 1, 60].into(), "br-lan.1")];
        let unleased = NewestLeases::new();
        assert!(dhcpv4_name_observations(&snapshot, &unleased, &remembered).is_empty());

        snapshot.named.insert(REBOOTED.into(), "NAS".into());
        let marks = dhcpv4_name_observations(&snapshot, &unleased, &remembered);
        let marked = crate::device_names::observed_names(&marks);
        assert!(dhcpv4_name_observations(&snapshot, &unleased, &marked).is_empty());
        snapshot.named.remove(REBOOTED);
        assert_eq!(
            rendered_after_reboot(&snapshot, &reach, &remembered, &seen)[2],
            "192.168.1.60 nas.lan\n"
        );
        assert_eq!(
            rendered_after_reboot(&snapshot, &reach, &marked, &seen)[2],
            ""
        );
    }

    #[test]
    fn an_unleased_name_does_not_use_an_address_leased_to_a_different_device() {
        let (mut snapshot, reach, remembered) = reboot_fixture();
        let address = [192, 168, 1, 60].into();
        let mut seen = [neighbor(REBOOTED, address, "br-lan.1")];
        seen[0].state = "STALE".into();
        let other = "CE:00:00:00:00:02";
        let leases = [
            lease("dns_lan", other, address, "camera", 100),
            lease(
                "dns_guest",
                other,
                [192, 168, 101, 33].into(),
                "camera",
                200,
            ),
        ];
        for (active, want) in [
            (&leases[..1], "192.168.1.60 camera.lan\n"),
            (&leases[..], "192.168.101.33 camera.lan\n"),
        ] {
            let leases = profile_leases(&snapshot, active);
            let hosts = host_names(&snapshot, &leases, &remembered, &seen, &Bridges::new());
            assert_eq!(render_hosts(&snapshot, &reach, &hosts)[2], want);
        }

        snapshot.reserved.insert(REBOOTED.into(), vec![address]);
        let leases = profile_leases(&snapshot, &leases);
        let hosts = host_names(&snapshot, &leases, &remembered, &[], &Bridges::new());
        assert_eq!(
            render_hosts(&snapshot, &reach, &hosts)[2],
            "192.168.101.33 camera.lan\n"
        );
    }

    #[test]
    fn a_learned_move_excludes_an_old_unconfirmed_address_and_reservation() {
        let (mut snapshot, reach, remembered) = reboot_fixture();
        snapshot.named.insert(REBOOTED.into(), "nas".into());
        let old = [192, 168, 1, 60].into();
        let mut seen = [neighbor(REBOOTED, old, "br-lan.1")];
        seen[0].state = "STALE".into();
        let on_guest = Bridges::from([(REBOOTED.into(), "br-lan.101".into())]);
        snapshot.reserved.insert(REBOOTED.into(), vec![old]);
        for neighbors in [&[][..], &seen[..]] {
            assert_eq!(
                rendered_on_bridges(&snapshot, &reach, &remembered, neighbors, &on_guest)[2],
                ""
            );
        }
        snapshot
            .reserved
            .insert(REBOOTED.into(), vec![old, [192, 168, 101, 60].into()]);
        assert_eq!(
            rendered_on_bridges(&snapshot, &reach, &remembered, &seen, &on_guest)[2],
            "192.168.101.60 nas.lan\n"
        );
        snapshot.named.remove(REBOOTED);
        assert_eq!(
            rendered_on_bridges(&snapshot, &reach, &remembered, &seen, &on_guest)[2],
            "192.168.1.60 nas.lan\n"
        );
    }

    #[test]
    fn a_device_that_never_leased_keeps_a_reservation_off_its_learned_profile() {
        let (mut snapshot, reach, _) = reboot_fixture();
        snapshot.named.insert(REBOOTED.into(), "switch".into());
        let own = [192, 168, 101, 60].into();
        snapshot.reserved.insert(REBOOTED.into(), vec![own]);
        let mut seen = [neighbor(REBOOTED, own, "br-lan.101")];
        seen[0].state = "STALE".into();
        let on_lan = Bridges::from([(REBOOTED.into(), "br-lan.1".into())]);
        let served = |snapshot: &NetSnapshot| {
            rendered_on_bridges(snapshot, &reach, &HashMap::new(), &seen, &on_lan)[2].clone()
        };
        assert_eq!(served(&snapshot), "192.168.101.60 switch.lan\n");
        let on_learned = [192, 168, 1, 60].into();
        snapshot
            .reserved
            .insert(REBOOTED.into(), vec![own, on_learned]);
        assert_eq!(served(&snapshot), "192.168.1.60 switch.lan\n");
    }

    #[test]
    fn seeing_an_alias_does_not_drop_the_local_reservation() {
        let (mut snapshot, reach, _) = reboot_fixture();
        snapshot.named.insert(REBOOTED.into(), "nas".into());
        let fixed = [192, 168, 1, 50].into();
        snapshot.reserved.insert(REBOOTED.into(), vec![fixed]);
        let remembered = HashMap::new();
        let seen = [neighbor(REBOOTED, [192, 168, 1, 60].into(), "br-lan.1")];
        assert_eq!(
            rendered_after_reboot(&snapshot, &reach, &remembered, &[]),
            ["192.168.1.50 nas.lan\n", "", "192.168.1.50 nas.lan\n"]
        );
        assert_eq!(
            rendered_after_reboot(&snapshot, &reach, &remembered, &seen),
            ["192.168.1.50 nas.lan\n", "", "192.168.1.60 nas.lan\n"]
        );

        let reused = [lease("dns_lan", "CE:00:00:00:00:02", fixed, "camera", 0)];
        let hosts = host_names(
            &snapshot,
            &profile_leases(&snapshot, &reused),
            &remembered,
            &seen,
            &Bridges::new(),
        );
        assert_eq!(
            render_hosts(&snapshot, &reach, &hosts),
            ["", "", "192.168.1.50 camera.lan\n192.168.1.60 nas.lan\n"]
        );
    }

    #[test]
    fn an_assigned_name_stays_at_its_reservation_when_the_device_has_a_second_address() {
        let (mut snapshot, reach, _) = reboot_fixture();
        snapshot.named.insert(REBOOTED.into(), "nas".into());
        let fixed = [192, 168, 1, 50].into();
        snapshot.reserved.insert(REBOOTED.into(), vec![fixed]);
        let mut seen = [
            neighbor(REBOOTED, [192, 168, 1, 60].into(), "br-lan.1"),
            neighbor(REBOOTED, fixed, "br-lan.1"),
        ];
        for state in ["REACHABLE", "STALE"] {
            seen[1].state = state.into();
            assert_eq!(
                rendered_after_reboot(&snapshot, &reach, &HashMap::new(), &seen),
                ["192.168.1.50 nas.lan\n", "", "192.168.1.50 nas.lan\n"],
                "{state}"
            );
        }
        seen[0] = neighbor(REBOOTED, [192, 168, 101, 60].into(), "br-lan.101");
        assert_eq!(
            rendered_after_reboot(&snapshot, &reach, &HashMap::new(), &seen),
            ["192.168.1.50 nas.lan\n", "", "192.168.101.60 nas.lan\n"],
            "a stale reservation answers only on its own profile"
        );
    }

    #[test]
    fn an_assigned_name_keeps_each_local_reservation_wherever_the_device_is_seen() {
        let (mut snapshot, mut reach, _) = reboot_fixture();
        reach.insert(("lan".into(), "vlan_guest".into()));
        reach.insert(("vlan_guest".into(), "lan".into()));
        snapshot.named.insert(REBOOTED.into(), "nas".into());
        let fixed = [[192, 168, 1, 50].into(), [192, 168, 101, 50].into()];
        snapshot.reserved.insert(REBOOTED.into(), fixed.to_vec());
        for (ip, device) in fixed.into_iter().zip(["br-lan.1", "br-lan.101"]) {
            assert_eq!(
                rendered_on_bridges(
                    &snapshot,
                    &reach,
                    &HashMap::new(),
                    &[neighbor(REBOOTED, ip, device)],
                    &Bridges::from([(REBOOTED.into(), device.into())]),
                ),
                [
                    "192.168.1.50 nas.lan\n".to_string(),
                    "192.168.101.50 nas.lan\n".to_string(),
                    format!("{ip} nas.lan\n"),
                ],
                "seen on {device}"
            );
        }
    }

    #[test]
    fn a_seen_address_wins_over_a_reservation_and_a_reserved_one_over_its_ties() {
        let (mut snapshot, reach, remembered) = reboot_fixture();
        snapshot
            .reserved
            .insert(REBOOTED.into(), vec![[192, 168, 1, 60].into()]);
        let mut seen = vec![neighbor(REBOOTED, [192, 168, 1, 33].into(), "br-lan.1")];
        assert_eq!(
            rendered_after_reboot(&snapshot, &reach, &remembered, &seen)[2],
            "192.168.1.33 nas.lan\n"
        );
        seen.push(neighbor(REBOOTED, [192, 168, 1, 60].into(), "br-lan.1"));
        assert_eq!(
            rendered_after_reboot(&snapshot, &reach, &remembered, &seen)[2],
            "192.168.1.60 nas.lan\n"
        );
        seen[1].state = "STALE".into();
        assert_eq!(
            rendered_after_reboot(&snapshot, &reach, &remembered, &seen)[2],
            "192.168.1.33 nas.lan\n"
        );
    }

    #[test]
    fn one_device_per_name_from_other_profiles() {
        let (mut snapshot, _) = name_fixture();
        // iot may reach both lan and guest.
        let reach = BTreeSet::from([
            ("vlan_iot".into(), "lan".into()),
            ("vlan_iot".into(), "vlan_guest".into()),
        ]);
        snapshot
            .named
            .insert("DD:00:00:00:00:02".into(), "cam".into());
        let leases = [
            lease(
                "dns_lan",
                "DD:00:00:00:00:01",
                Ipv4Addr::new(192, 168, 1, 80),
                "cam",
                2_000_000_000,
            ),
            lease(
                "dns_guest",
                "DD:00:00:00:00:02",
                Ipv4Addr::new(192, 168, 101, 80),
                "cam",
                1_000_000_000,
            ),
            lease(
                "dns_lan",
                "DD:00:00:00:00:03",
                Ipv4Addr::new(192, 168, 1, 90),
                "box",
                1_000_000_000,
            ),
            lease(
                "dns_guest",
                "DD:00:00:00:00:04",
                Ipv4Addr::new(192, 168, 101, 90),
                "box",
                2_000_000_000,
            ),
            // A device seen on two profiles is served at its later lease.
            lease(
                "dns_lan",
                "DD:00:00:00:00:05",
                Ipv4Addr::new(192, 168, 1, 100),
                "roamer",
                1_000_000_000,
            ),
            lease(
                "dns_guest",
                "DD:00:00:00:00:05",
                Ipv4Addr::new(192, 168, 101, 100),
                "roamer",
                2_000_000_000,
            ),
        ];
        assert_eq!(
            rendered_names(&snapshot, &reach, &leases)[2],
            "192.168.101.100 roamer.lan
192.168.101.80 cam.lan
192.168.101.90 box.lan
",
            "an assigned name beats a sent one; then the later lease"
        );
    }

    #[test]
    fn a_moved_device_resolves_at_its_new_lease_from_its_old_profile() {
        let (snapshot, _) = name_fixture();
        let reach = BTreeSet::from([
            ("lan".into(), "vlan_guest".into()),
            ("vlan_guest".into(), "lan".into()),
        ]);
        let moved = |lan_expires, guest_expires| {
            [
                lease(
                    "dns_lan",
                    "EE:00:00:00:00:01",
                    Ipv4Addr::new(192, 168, 1, 110),
                    "debian",
                    lan_expires,
                ),
                lease(
                    "dns_guest",
                    "EE:00:00:00:00:01",
                    Ipv4Addr::new(192, 168, 101, 110),
                    "debian",
                    guest_expires,
                ),
            ]
        };
        assert_eq!(
            rendered_names(&snapshot, &reach, &moved(1_000_000_000, 2_000_000_000))[..2],
            ["192.168.101.110 debian.lan\n".to_string(), String::new()],
            "lan's older lease of the device yields the name to its guest lease"
        );
        assert_eq!(
            rendered_names(&snapshot, &reach, &moved(2_000_000_000, 1_000_000_000))[..2],
            [String::new(), "192.168.1.110 debian.lan\n".to_string()],
            "moved back: lan's lease is the newest again and serves the name itself"
        );
    }

    /// The rendered files encode the directory, so a refresh wakes the
    /// renderer even when no record changed.
    #[tokio::test]
    async fn refresh_wakes_render_without_record_change() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["startwrt", "network", "dhcp", "firewall"] {
            std::fs::write(dir.path().join(f), "").unwrap();
        }
        let di = DnsInject::new(dir.path().to_path_buf());
        let mut rx = di.render_rx.clone();
        rx.borrow_and_update();
        assert!(!rx.has_changed().unwrap());

        refresh(&di).await.unwrap();
        assert!(
            rx.has_changed().unwrap(),
            "a refresh with unchanged records must still wake the renderer"
        );
        rx.borrow_and_update();

        refresh(&di).await.unwrap();
        assert!(
            rx.has_changed().unwrap(),
            "every pass wakes; the renderer's content diff is what keeps quiet passes free"
        );
    }
}
