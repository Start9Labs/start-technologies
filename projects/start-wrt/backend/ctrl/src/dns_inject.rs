//! DNS injection: RFC 2136 UPDATE ingress for the router's resolver.
//!
//! The nft include `13-startwrt-dns-update-divert.nft` redirects UDP UPDATE
//! packets and every TCP connection arriving on a gateway's port 53 to the
//! per-profile listeners here. UDP queries stay with dnsmasq; a TCP
//! connection's queries pass through to it. Accepted records are rendered
//! into per-profile addn-hosts files that dnsmasq re-reads on SIGHUP.
//!
//! Only a LAN device or an inbound WireGuard peer holding the permission may
//! publish. `policy` decides two tiers. A TSIG-signed UPDATE (a peer, key
//! derived from its PSK) may publish any A/AAAA/CNAME/TXT record. An unsigned
//! one (a LAN device) must arrive over TCP and may publish A/AAAA records.
//! Both are refused a name under `lan.`. A name belongs to the first owner
//! that claims it.
//!
//! Listeners bind each profile's gateway address, and its WireGuard server
//! address for inbound-VPN arrivals, and outlive the interface being
//! recreated. Records, ownership and the directory live in memory;
//! clients re-assert within 180 s of a restart.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use hickory_server::proto::op::ResponseCode;
use hickory_server::proto::rr::{DNSClass, LowerName, Name, RData, Record, RecordType};
use hickory_server::server::Server;
use rpc_toolkit::{from_fn_async_local, HandlerExt as _, ParentHandler};
use serde::{Deserialize, Serialize};
use startos::net::dns_update::rfc2136::{
    DnsInjector, InjectedRecord, InjectingHandler, UpdateAuth,
};
use startos::net::dns_update::{derive_tsig_key, forwarding_catalog};
use startos::util::future::NonDetachingJoinHandle;
use startos::util::sync::SyncMutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uciedit::openwrt::{DhcpHost, FirewallForwarding, FirewallZone, NetworkInterface};
use uciedit::{parse_all, Arena, Configs, Line, LineComment, Section, Token};

use crate::device_names::{CachedName, LeaseName, Observation};
use crate::devices::{lease_rank, DhcpLease};
use crate::error::ErrorKind;
use crate::invoke::Invoke;
use crate::permissions::{self, Permission};
use crate::port_control::{supervise, uci_task};
use crate::prelude::*;
use crate::recent::Recent;
use crate::utils::{DeserializeStdin, HandlerExtSerde};
use crate::{CliContext, CtrlContext, Error, ServerContext};

/// Redirect targets of the nft include for LAN and inbound-WireGuard
/// arrivals. Both sit above SmartDNS's 5300–9394 range.
pub(crate) const DNS_UPDATE_PORT_LAN: u16 = 9553;
pub(crate) const DNS_UPDATE_PORT_WG: u16 = 9554;

/// Directory rebuild and sweep cadence.
const REFRESH_INTERVAL: Duration = Duration::from_secs(60);
const FORWARD_TIMEOUT: Duration = Duration::from_secs(30);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
/// Idle limit on a TCP client, and on each exchange with dnsmasq.
const TCP_IDLE_TIMEOUT: Duration = Duration::from_secs(10);
/// Concurrent TCP clients per listening socket; more are closed on accept.
const TCP_MAX_CLIENTS: usize = 16;
/// Refusal log lines per second, box-wide.
const REFUSAL_LOG_RATE: u32 = 20;
const INJECT_FILE_PREFIX: &str = "startwrt-dns-inject.dns_";
/// The domain every profile instance serves its devices under.
const LAN_DOMAIN: &str = "lan";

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

/// One profile's network identity, as the listeners and renderer need it.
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
    /// The inbound-VPN device's IPv4 address, where `redirect` delivers its
    /// updates.
    wg_address: Option<Ipv4Addr>,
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
    /// Orders devices claiming one name: a name set on the device, then the
    /// later lease expiry.
    rank: (bool, u64),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct HostNames {
    entries: Vec<HostName>,
    /// Profile → lowercase names its own leases carry, counting only each
    /// device's newest lease. That profile's instance serves them itself and
    /// refuses a lease a name it already has at another address.
    leased: BTreeMap<String, BTreeSet<String>>,
    /// Profile → lowercase names remembered for its devices that hold no
    /// lease.
    remembered: BTreeMap<String, BTreeSet<String>>,
}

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
    listeners: tokio::sync::Mutex<Vec<Listener>>,
}

/// A running per-profile UPDATE listener. Shut down by cancelling `shutdown`
/// and then awaiting `task`; an abort alone leaves the socket bound.
struct Listener {
    net: ProfileNet,
    shutdown: CancellationToken,
    task: NonDetachingJoinHandle<()>,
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
                move |src, updates: Vec<Record>, auth| {
                    let directory = policy_dir.clone();
                    async move { policy(&directory, src, &updates, auth) }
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
            listeners: tokio::sync::Mutex::new(Vec::new()),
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
    loop {
        if let Err(e) = refresh(&di).await {
            tracing::warn!("dns-inject refresh failed: {e}");
        }
        tokio::select! {
            _ = tokio::time::sleep(REFRESH_INTERVAL) => {}
            _ = di.poke.notified() => {}
        }
    }
}

/// One refresher pass: rebuild the directory, sweep stale records, rebind
/// listeners to the current profile set.
async fn refresh(di: &Arc<DnsInject>) -> Result<(), Error> {
    let uci_root = di.uci_root.clone();
    let snapshot = uci_task(move || async move {
        let arena = Arena::new();
        let cfgs = parse_all(
            &uci_root,
            &arena,
            &["startwrt", "network", "dhcp", "firewall"],
        )
        .await?;
        read_snapshot(&cfgs)
    })
    .await?;

    let writer = crate::device_names::writer().await;
    let leases = crate::devices::current_leases().await.unwrap_or_default();
    let newest = newest_profile_leases(&snapshot, &leases);
    let observations = lease_observations(&snapshot, &newest);
    writer
        .commit(&observations, chrono::Utc::now().timestamp())
        .await;
    let remembered = crate::device_names::load_all();
    let hosts = host_names(&snapshot, &newest, &remembered);
    let neigh = tokio::process::Command::new("ip")
        .args(["neigh", "show"])
        .invoke(ErrorKind::Network.into())
        .await
        .ok()
        .and_then(|out| String::from_utf8(out).ok())
        .unwrap_or_default();
    let neighbors = crate::devices::parse_neigh_output(&neigh);
    let (by_ip, wg_keys) = injectors(&snapshot, &leases, &neighbors);

    // The sweep runs under the same lock that publishes the directory.
    let stale = di.directory.mutate(|d| {
        d.by_ip = by_ip;
        d.wg_keys = wg_keys;
        d.profiles = snapshot.profiles.clone();
        d.reach = snapshot.reach.clone();
        d.hosts = hosts;
        sweep_owners(d, &snapshot, &leases, &neighbors, &di.injector.list())
    });
    // The daemon's default filter is `warn`.
    for (name, rtype) in stale {
        tracing::warn!(
            "DNS-inject sweep dropped {name} {rtype}: its owner no longer holds \
             the permission or the address it published from"
        );
        di.injector.delete(&Name::from(name), Some(rtype));
    }

    // The rendered files encode the directory too; the renderer's content
    // diff keeps a quiet pass free.
    di.render_tx.send_replace(di.injector.list());

    sync_listeners(di, &snapshot.profiles).await;
    Ok(())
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
    let reserved = snapshot.reserved.get(mac).into_iter().flatten().copied();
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

struct ProfileLease<'a> {
    lease: &'a DhcpLease,
    ip: Ipv4Addr,
    profile: &'a ProfileNet,
    served_here: bool,
}

/// Unattributed lease files cannot place a device in a profile.
fn newest_profile_leases<'a>(
    snapshot: &'a NetSnapshot,
    leases: &'a [DhcpLease],
) -> BTreeMap<&'a str, ProfileLease<'a>> {
    let mut newest: BTreeMap<&str, ProfileLease<'_>> = BTreeMap::new();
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
        let mac = lease.mac.as_str();
        if newest
            .get(mac)
            .is_none_or(|held| lease_rank(lease) > lease_rank(held.lease))
        {
            newest.insert(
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
    newest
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

/// Durable claims require a lease from the profile's own instance.
fn lease_observations(
    snapshot: &NetSnapshot,
    newest: &BTreeMap<&str, ProfileLease<'_>>,
) -> Vec<Observation> {
    newest
        .values()
        .filter(|current| current.served_here)
        .filter_map(|current| {
            let hostname = current.lease.sent_hostname();
            servable_device_name(snapshot, &current.lease.mac, hostname)?;
            let hostname = hostname.map(str::to_owned);
            Some(Observation {
                mac: current.lease.mac.clone(),
                hostname: hostname.clone(),
                lease_name: Some(LeaseName {
                    profile: current.profile.interface.clone(),
                    hostname,
                }),
                fingerprint: None,
            })
        })
        .collect()
}

fn host_names(
    snapshot: &NetSnapshot,
    newest: &BTreeMap<&str, ProfileLease<'_>>,
    remembered: &HashMap<String, CachedName>,
) -> HostNames {
    let mut hosts = HostNames::default();
    for current in newest.values() {
        if current.served_here && servable_name(&current.lease.hostname) {
            hosts
                .leased
                .entry(current.profile.interface.clone())
                .or_default()
                .insert(current.lease.hostname.to_ascii_lowercase());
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
        .collect();
    for mac in macs {
        let lease = newest.get(mac);
        let hostname = lease.and_then(|l| l.lease.sent_hostname());
        let Some((name, assigned)) = servable_device_name(snapshot, mac, hostname) else {
            continue;
        };
        let ips = match lease {
            Some(l) => vec![l.ip],
            None => snapshot.reserved.get(mac).cloned().unwrap_or_default(),
        };
        for ip in ips {
            let Some(p) = profile_for(&snapshot.profiles, ip) else {
                continue;
            };
            hosts.entries.push(HostName {
                name: name.to_ascii_lowercase(),
                ip,
                profile: p.interface.clone(),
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
        let wg_address = wg_section
            .and_then(|s| s.get::<crate::vpn_server::WgInterface>().ok())
            .and_then(|wg| {
                wg.addresses
                    .iter()
                    .find_map(|a| a.split('/').next()?.parse::<Ipv4Addr>().ok())
            });
        snapshot.profiles.push(ProfileNet {
            interface: iface,
            device,
            gateway,
            zone,
            wg_device: wg_section.map(|_| wg_name.clone()),
            wg_address,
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

/// Rebinds listeners to the current profile set. A failed bind is retried
/// next refresh.
async fn sync_listeners(di: &Arc<DnsInject>, profiles: &[ProfileNet]) {
    let mut listeners = di.listeners.lock().await;
    let (keep, drop): (Vec<_>, Vec<_>) = std::mem::take(&mut *listeners)
        .into_iter()
        .partition(|l| profiles.contains(&l.net));
    *listeners = keep;
    for l in drop {
        l.shutdown.cancel();
        if tokio::time::timeout(SHUTDOWN_TIMEOUT, l.task)
            .await
            .is_err()
        {
            tracing::warn!(
                "dns-inject listener for {} did not shut down in time",
                l.net.interface
            );
        }
    }
    for p in profiles {
        if listeners.iter().any(|l| &l.net == p) {
            continue;
        }
        match bind_listener(di.injector.clone(), p) {
            Ok(l) => listeners.push(l),
            Err(e) => {
                tracing::warn!("dns-inject bind for {} failed: {e}", p.interface);
            }
        }
    }
}

fn bind_listener(injector: Arc<DnsInjector>, p: &ProfileNet) -> Result<Listener, Error> {
    // The profile's own dnsmasq.
    let upstream = SocketAddr::from((p.gateway, 53));
    let catalog = forwarding_catalog(vec![upstream], FORWARD_TIMEOUT)?;
    let mut server = Server::new(InjectingHandler::new(injector.clone(), catalog));
    server.register_socket(bind_udp(p.gateway, DNS_UPDATE_PORT_LAN)?);
    let mut tcp = vec![bind_tcp(p.gateway, DNS_UPDATE_PORT_LAN)?];
    if let Some(wg_address) = p.wg_address {
        server.register_socket(bind_udp(wg_address, DNS_UPDATE_PORT_WG)?);
        tcp.push(bind_tcp(wg_address, DNS_UPDATE_PORT_WG)?);
    }
    let shutdown = server.shutdown_token().clone();
    let tcp_shutdown = shutdown.clone();
    let iface = p.interface.clone();
    let task = tokio::spawn(async move {
        let tcp = futures::future::join_all(
            tcp.into_iter()
                .map(|l| serve_tcp(l, injector.clone(), upstream, tcp_shutdown.clone())),
        );
        let (udp, _) = tokio::join!(server.block_until_done(), tcp);
        if let Err(e) = udp {
            tracing::warn!("dns-inject listener for {iface} exited: {e}");
        }
    })
    .into();
    Ok(Listener {
        net: p.clone(),
        shutdown,
        task,
    })
}

fn bind_tcp(addr: Ipv4Addr, port: u16) -> Result<TcpListener, Error> {
    let socket = bound_socket(socket2::Type::STREAM, socket2::Protocol::TCP, addr, port)?;
    socket.listen(128).with_kind(ErrorKind::Network)?;
    TcpListener::from_std(socket.into()).with_kind(ErrorKind::Network)
}

/// Serves DNS-over-TCP clients until `shutdown`.
async fn serve_tcp(
    listener: TcpListener,
    injector: Arc<DnsInjector>,
    upstream: SocketAddr,
    shutdown: CancellationToken,
) {
    let slots = Arc::new(Semaphore::new(TCP_MAX_CLIENTS));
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
        let Ok(slot) = slots.clone().try_acquire_owned() else {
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
        signal_dnsmasq_instance(&format!("dns_{}", p.interface)).await;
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
            .map(|h| format!("{} {}.{LAN_DOMAIN}\n", h.ip, h.name)),
    );
    lines.sort();
    lines.dedup();
    lines.concat()
}

/// The device names profile `p` serves from its addn-hosts file, one device
/// per name and its own devices first. A name its own leases carry is left to
/// them.
///
/// Invariant: another profile's device never takes a name one of `p`'s own
/// devices holds, by lease, assignment, reservation or remembered lease. A
/// remembered name stays with its profile when that profile's subnet changes.
fn profile_host_names<'a>(
    p: &ProfileNet,
    hosts: &'a HostNames,
    reaches: impl Fn(&str) -> bool,
) -> impl Iterator<Item = &'a HostName> {
    let leased = hosts.leased.get(&p.interface);
    let remembered = hosts.remembered.get(&p.interface);
    let mut best: BTreeMap<&str, &HostName> = BTreeMap::new();
    for h in &hosts.entries {
        if leased.is_some_and(|names| names.contains(&h.name))
            || (h.profile != p.interface && remembered.is_some_and(|names| names.contains(&h.name)))
            || !reaches(&h.profile)
        {
            continue;
        }
        let key = |h: &HostName| (h.profile == p.interface, h.rank, h.ip);
        best.entry(&h.name)
            .and_modify(|b| {
                if key(h) > key(b) {
                    *b = h;
                }
            })
            .or_insert(h);
    }
    best.into_values()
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

    #[test]
    fn divert_rules_leave_wan_arrivals_to_published_ports() {
        let rules: Vec<&str> = include_str!("../../nftables/13-startwrt-dns-update-divert.nft")
            .lines()
            .map(str::trim)
            .filter(|l| l.contains("redirect to"))
            .collect();
        let lan_target = format!("redirect to :{DNS_UPDATE_PORT_LAN}");
        let wg_target = format!("redirect to :{DNS_UPDATE_PORT_WG}");
        let (lan, wg): (Vec<&str>, Vec<&str>) = rules
            .iter()
            .copied()
            .partition(|r| r.ends_with(&lan_target));
        assert_eq!(lan.len(), 2, "{rules:?}");
        assert_eq!(wg.len(), 2, "{rules:?}");
        for rule in lan {
            assert!(rule.starts_with("iifname \"br-lan*\" "), "{rule}");
            assert!(rule.contains("fib daddr . iif type local"), "{rule}");
        }
        for rule in wg {
            assert!(rule.ends_with(&wg_target), "{rule}");
            assert!(rule.starts_with("iifname \"wg_*\" "), "{rule}");
        }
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
            move |_, _, auth| {
                *record_auth.lock().unwrap() = Some(auth);
                async { ResponseCode::NoError }
            },
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let server = tokio::spawn(serve_tcp(
            listener,
            injector.clone(),
            upstream_addr,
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
            wg_address: None,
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
        assert_eq!(p.wg_device.as_deref(), Some("wg_lan"));
        assert_eq!(
            p.wg_address,
            Some(Ipv4Addr::new(192, 168, 1, 254)),
            "`redirect` delivers a peer's update to the WireGuard interface's \
             own address, so the listener binds there, not the gateway"
        );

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
        remembered: &HashMap<String, crate::device_names::CachedName>,
    ) -> Vec<String> {
        let hosts = host_names(
            snapshot,
            &newest_profile_leases(snapshot, leases),
            remembered,
        );
        snapshot
            .profiles
            .iter()
            .map(|p| {
                profile_hosts_content(p, &snapshot.profiles, reach, &BTreeMap::new(), &[], &hosts)
            })
            .collect()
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

    fn remember_leases(
        snapshot: &NetSnapshot,
        leases: &[DhcpLease],
    ) -> HashMap<String, CachedName> {
        crate::device_names::observed_names(&lease_observations(
            snapshot,
            &newest_profile_leases(snapshot, leases),
        ))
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
