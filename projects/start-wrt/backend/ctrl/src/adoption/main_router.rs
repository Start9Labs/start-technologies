//! The main router's side of adoption: it announces on the backhaul, lists the
//! candidates that answer, and adopts one when the admin asks.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use clap::Parser;
use ipnet::Ipv4Net;
use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;
use tokio::sync::oneshot;
use uciedit::openwrt::NetworkInterface;
use uciedit::{dump_all, parse_all, Arena, Configs};

use super::proof::{b64, Adopter, AttemptGuard, Reject, Secret, TunnelSpec};
use super::{
    bind, encode, from_peer, if_index, if_name, parse_ip, Message, Present, MAX_DATAGRAM, PORT,
};
use crate::access_points::{self, AccessPoint};
use crate::prelude::*;
use crate::wg::WgKey;
use crate::{CtrlContext, ServerContext};

const ANNOUNCE_EVERY: Duration = Duration::from_secs(5);
const CANDIDATE_TTL: Duration = Duration::from_secs(30);
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(5);
const ALL_NODES: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1);
const LISTEN_PORT_BASE: u16 = 51900;
/// The most candidates the main router remembers at once.
const MAX_CANDIDATES: usize = 32;

struct Seen {
    present: Present,
    at: Instant,
}

struct MainLink {
    socket: UdpSocket,
    candidates: Mutex<BTreeMap<SocketAddrV6, Seen>>,
    pending: Mutex<HashMap<SocketAddrV6, oneshot::Sender<Message>>>,
    guards: Mutex<HashMap<Ipv6Addr, AttemptGuard>>,
}

static MAIN_LINK: OnceLock<Arc<MainLink>> = OnceLock::new();

/// The main router announces on its backhaul alone: a router on a profile
/// port is a client, not a candidate.
fn backhaul_interface() -> Option<String> {
    let arena = Arena::new();
    let file = std::fs::File::open("/etc/config/network").ok()?;
    let network = uciedit::Config::parse_io(&arena, file).ok()?;
    let device = network
        .sections
        .iter()
        .find(|s| {
            s.ty() == "interface"
                && s.name().as_deref() == Some(crate::backhaul::BACKHAUL_INTERFACE)
        })
        .and_then(|s| s.get::<NetworkInterface>().ok())?
        .device;
    std::path::Path::new("/sys/class/net")
        .join(&device)
        .exists()
        .then_some(device)
}

pub(super) async fn run() -> Result<(), Error> {
    let link = Arc::new(MainLink {
        socket: bind().await?,
        candidates: Mutex::new(BTreeMap::new()),
        pending: Mutex::new(HashMap::new()),
        guards: Mutex::new(HashMap::new()),
    });
    if MAIN_LINK.set(link.clone()).is_err() {
        return Ok(());
    }
    tracing::info!("adoption: main router announcing on the backhaul, port {PORT}");
    let announce = encode(&Message::Announce);
    let mut tick = tokio::time::interval(ANNOUNCE_EVERY);
    let mut buf = vec![0u8; MAX_DATAGRAM];
    let mut backhaul = None;
    loop {
        tokio::select! {
            _ = tick.tick() => {
                let iface = backhaul_interface();
                backhaul = iface.as_deref().and_then(if_index);
                if let (Some(iface), Some(idx)) = (iface, backhaul) {
                    let dst = SocketAddrV6::new(ALL_NODES, PORT, 0, idx);
                    if let Err(e) = link.socket.send_to(&announce, dst).await {
                        tracing::debug!("adoption: announce on {iface}: {e}");
                    }
                }
            }
            r = link.socket.recv_from(&mut buf) => {
                let Ok((n, SocketAddr::V6(src))) = r else { continue };
                if !from_peer(&src, backhaul) {
                    continue;
                }
                let Ok(msg) = serde_json::from_slice::<Message>(&buf[..n]) else { continue };
                match msg {
                    Message::Present(p) => {
                        record_candidate(&mut link.candidates.lock().unwrap(), src, p, Instant::now());
                    }
                    m @ (Message::Offer(_) | Message::Accept(_) | Message::Reject(_)) => {
                        if let Some(tx) = link.pending.lock().unwrap().remove(&src) {
                            let _ = tx.send(m);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Records a candidate's presentation. Expired entries go first; a new
/// candidate beyond [`MAX_CANDIDATES`] is dropped.
fn record_candidate(
    seen: &mut BTreeMap<SocketAddrV6, Seen>,
    src: SocketAddrV6,
    present: Present,
    now: Instant,
) {
    seen.retain(|_, s| now.duration_since(s.at) < CANDIDATE_TTL);
    if seen.len() >= MAX_CANDIDATES && !seen.contains_key(&src) {
        return;
    }
    seen.insert(src, Seen { present, at: now });
}

/// A router waiting to be adopted, as the main router sees it.
#[derive(Clone, Debug, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    /// Link-local address with its interface, e.g. `fe80::1%br-lan.1`.
    pub address: String,
    pub interface: String,
    pub access_point_key: String,
    pub version: String,
    pub has_sticker: bool,
    /// The board model the router reports, e.g. `spacemit k1-x deb1 board`.
    pub model: String,
    /// The MAC address of the router's first wired LAN port.
    pub lan_mac: String,
    pub last_seen_secs: u64,
}
rpc_toolkit::reflect_ts!(Candidate);

fn main_link() -> Result<Arc<MainLink>, Error> {
    MAIN_LINK.get().cloned().ok_or_else(|| {
        Error::new(
            eyre!("adoption listener is not running on this router"),
            ErrorKind::Uninitialized,
        )
    })
}

#[instrument(skip_all)]
pub async fn candidates(_ctx: ServerContext) -> Result<Vec<Candidate>, Error> {
    access_points::ensure_main()?;
    let link = main_link()?;
    let now = Instant::now();
    let adopted: BTreeSet<String> = access_points::load_registry()
        .into_iter()
        .map(|ap| ap.public_key)
        .collect();
    let mut seen = link.candidates.lock().unwrap();
    seen.retain(|_, s| now.duration_since(s.at) < CANDIDATE_TTL);
    Ok(seen
        .iter()
        .filter(|(_, s)| waiting(&s.present, &adopted))
        .map(|(addr, s)| {
            let interface = if_name(addr.scope_id()).unwrap_or_default();
            Candidate {
                address: format!("{}%{}", addr.ip(), interface),
                interface,
                access_point_key: s.present.access_point_key.clone(),
                version: s.present.version.clone(),
                has_sticker: s.present.has_sticker,
                model: s.present.model.clone(),
                lan_mac: s.present.lan_mac.clone(),
                last_seen_secs: now.duration_since(s.at).as_secs(),
            }
        })
        .collect())
}

/// Whether a router that answered is waiting to be adopted: not one of this
/// main router's own access points, out of contact for a moment.
fn waiting(present: &Present, adopted: &BTreeSet<String>) -> bool {
    present
        .adopted_key
        .as_ref()
        .is_none_or(|k| !adopted.contains(k))
}

#[derive(Deserialize, Serialize, Parser, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct AdoptParams {
    /// A candidate's address as `candidates` lists it.
    address: String,
    /// The access point's registry name: 1 to 11 lowercase letters, digits
    /// and dashes. An existing entry of that name whose access point is out of
    /// contact is replaced: an access point re-adopted after a factory reset
    /// keeps its name.
    name: String,
    /// The candidate's sticker Wi-Fi password, or its adoption code.
    #[clap(long)]
    secret: String,
}
rpc_toolkit::reflect_ts!(AdoptParams);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct AdoptResponse {
    pub name: String,
    pub access_point_key: String,
    pub interface: String,
}
rpc_toolkit::reflect_ts!(AdoptResponse);

fn parse_candidate_address(s: &str) -> Result<SocketAddrV6, Error> {
    let (ip, iface) = s.split_once('%').ok_or_else(|| {
        Error::new(
            eyre!("address must be <link-local>%<interface>"),
            ErrorKind::InvalidRequest,
        )
    })?;
    let ip: Ipv6Addr = ip
        .parse()
        .map_err(|_| Error::new(eyre!("invalid address '{ip}'"), ErrorKind::InvalidRequest))?;
    let idx = if_index(iface)
        .ok_or_else(|| Error::new(eyre!("no interface '{iface}'"), ErrorKind::NotFound))?;
    Ok(SocketAddrV6::new(ip, PORT, 0, idx))
}

/// The first UDP port from `base` WireGuard does not hold.
fn next_free_listen_port(cfgs: &Configs<'_>, base: u16) -> u16 {
    let used = crate::vpn_server::wireguard_ports(cfgs, None);
    (base..=u16::MAX)
        .find(|p| !used.contains(p))
        .unwrap_or(base)
}

/// The main router's tunnel address and listen port for one access point, if
/// provisioned.
fn existing_main_end(cfgs: &Configs<'_>, access_point: &str) -> Option<(String, u16)> {
    let interface = crate::mgmt_tunnel::ap_interface_name(access_point);
    let end = crate::mgmt_tunnel::main_ends(cfgs)
        .into_iter()
        .find(|e| e.interface == interface)?;
    Some((end.address?.addr().to_string(), end.listen_port?))
}

/// The lowest tunnel subnet no access point in the registry uses and no
/// occupied network overlaps.
fn free_transit_index(registry: &[AccessPoint], occupied: &[Ipv4Net]) -> Result<u8, Error> {
    let used: BTreeSet<u8> = registry
        .iter()
        .filter_map(|s| s.mgmt_address.parse::<std::net::Ipv4Addr>().ok())
        .filter(|a| a.octets()[..2] == access_points::TRANSIT_BASE)
        .map(|a| a.octets()[2])
        .collect();
    (1..=u8::MAX)
        .filter(|i| !used.contains(i))
        .find(|i| {
            let subnet = Ipv4Net::new(
                access_points::transit_addrs(*i).0,
                crate::mgmt_tunnel::PREFIX_LEN,
            )
            .expect("management subnet")
            .trunc();
            !occupied.iter().any(|o| crate::subnets::overlap(*o, subnet))
        })
        .ok_or_else(|| {
            Error::new(
                eyre!("no free management tunnel address is left"),
                ErrorKind::InvalidRequest,
            )
        })
}

/// Refuses a name whose access point is in contact.
fn check_name_free(registry: &[AccessPoint], name: &str) -> Result<(), Error> {
    if registry.iter().any(|s| s.name == name && s.live) {
        return Err(Error::new(
            eyre!("access point '{name}' is in contact; remove it before adopting another under its name"),
            ErrorKind::Duplicate,
        ));
    }
    Ok(())
}

/// The registry with an adopted access point recorded. It replaces an
/// out-of-contact entry of its name and takes over that entry's port
/// assignments.
fn with_adopted(registry: &[AccessPoint], adopted: AccessPoint) -> Result<Vec<AccessPoint>, Error> {
    check_name_free(registry, &adopted.name)?;
    let ports = registry
        .iter()
        .find(|s| s.name == adopted.name)
        .map(|s| s.ports.clone())
        .unwrap_or_default();
    let mut next = registry.to_vec();
    access_points::remove_access_point(&mut next, &adopted.name);
    access_points::add_access_point(&mut next, AccessPoint { ports, ..adopted })?;
    Ok(next)
}

/// Management allocations cannot overlap another configured network or WireGuard listener.
fn check_allocation(
    cfgs: &Configs<'_>,
    end: &crate::mgmt_tunnel::MainEnd<'_>,
    wan: Vec<Ipv4Net>,
) -> Result<(), Error> {
    let interface = crate::mgmt_tunnel::ap_interface_name(end.access_point);
    let IpAddr::V4(address) = end.main_addr else {
        return Err(Error::new(
            eyre!("management address must be IPv4"),
            ErrorKind::InvalidRequest,
        ));
    };
    let network = Ipv4Net::new(address, crate::mgmt_tunnel::PREFIX_LEN)
        .unwrap()
        .trunc();
    if crate::subnets::Subnets::of(cfgs)
        .occupied(Some(&interface), wan)
        .iter()
        .any(|other| crate::subnets::overlap(*other, network))
    {
        return Err(Error::new(
            eyre!("management network {network} is already in use"),
            ErrorKind::SubnetCollision,
        ));
    }
    if crate::vpn_server::wireguard_ports(cfgs, Some(&interface)).contains(&end.listen_port) {
        return Err(Error::new(
            eyre!(
                "management listen port {} is already in use",
                end.listen_port
            ),
            ErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

async fn provision(
    ctx: &ServerContext,
    end: &crate::mgmt_tunnel::MainEnd<'_>,
) -> Result<(), Error> {
    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(
            "/etc/config",
            &arena,
            &["network", "firewall", "system", "startwrt"],
        )
        .await?;
        check_allocation(&cfgs, end, ctx.wan_ipv4_networks())?;
        crate::mgmt_tunnel::provision_main_end(&mut cfgs, &arena, end)?;
        crate::mgmt_tunnel::ensure_main_ntp_server(&mut cfgs)?;
        match dump_all("/etc/config", cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => retries -= 1,
            r => return r.map_err(Error::from),
        }
    }
}

/// Sends `msg` to the candidate and waits for its answer.
async fn exchange(
    link: &MainLink,
    target: SocketAddrV6,
    msg: Message,
) -> Result<Option<Message>, Error> {
    let (tx, rx) = oneshot::channel();
    link.pending.lock().unwrap().insert(target, tx);
    link.socket
        .send_to(&encode(&msg), target)
        .await
        .with_kind(ErrorKind::Network)?;
    let reply = tokio::time::timeout(EXCHANGE_TIMEOUT, rx).await;
    link.pending.lock().unwrap().remove(&target);
    Ok(reply.ok().and_then(Result::ok))
}

fn no_answer(address: &str) -> Error {
    Error::new(
        eyre!(
            "no answer from {address} within {} s",
            EXCHANGE_TIMEOUT.as_secs()
        ),
        ErrorKind::Timeout,
    )
}

/// A refused exchange, from either side. A wrong password counts against the
/// candidate on this side too.
fn refused(
    link: &MainLink,
    target: SocketAddrV6,
    name: &str,
    r: Reject,
    proof_sent: bool,
) -> Error {
    if matches!(r, Reject::BadProof { .. }) {
        link.guards
            .lock()
            .unwrap()
            .entry(*target.ip())
            .or_default()
            .fail(Instant::now());
    }
    let has_sticker = link
        .candidates
        .lock()
        .unwrap()
        .get(&target)
        .is_some_and(|s| s.present.has_sticker);
    let message = refusal_message(&r, has_sticker, proof_sent);
    crate::activity::log(
        "access-point",
        "adopt",
        false,
        &format!("Adoption of '{name}' refused: {message}"),
        None,
    );
    let kind = match r {
        Reject::Locked { .. } => ErrorKind::RateLimited,
        Reject::BadProof { .. } => ErrorKind::IncorrectPassword,
        Reject::NoExchange => ErrorKind::InvalidRequest,
    };
    Error::new(eyre!("{message}"), kind)
}

/// What the admin reads for a refusal. A lockout in answer to a proof is
/// also a wrong secret.
fn refusal_message(r: &Reject, has_sticker: bool, proof_sent: bool) -> String {
    let wrong = if has_sticker {
        "Wrong sticker Wi-Fi password"
    } else {
        "Wrong adoption code"
    };
    match r {
        Reject::BadProof { remaining: 1 } => format!("{wrong}. 1 attempt left."),
        Reject::BadProof { remaining } => format!("{wrong}. {remaining} attempts left."),
        Reject::Locked { retry_after_secs } if proof_sent => {
            format!("{wrong}. Too many failed attempts: try again in {retry_after_secs} s.")
        }
        Reject::Locked { retry_after_secs } => {
            format!("Too many failed attempts: try again in {retry_after_secs} s.")
        }
        Reject::NoExchange => "The router stopped the adoption. Try again.".into(),
    }
}

#[instrument(skip_all)]
pub async fn adopt(ctx: ServerContext, p: AdoptParams) -> Result<AdoptResponse, Error> {
    access_points::ensure_main()?;
    access_points::validate_name(&p.name)?;
    let link = main_link()?;
    let target = parse_candidate_address(&p.address)?;
    let iface = if_name(target.scope_id()).unwrap_or_default();
    {
        let mut guards = link.guards.lock().unwrap();
        if let Some(r) = guards
            .entry(*target.ip())
            .or_default()
            .check(Instant::now())
        {
            return Err(Error::new(
                eyre!("{}", refusal_message(&r, false, false)),
                ErrorKind::RateLimited,
            ));
        }
    }

    // The country is the main router's and travels in the payload.
    if crate::wifi::get(ServerContext::default())
        .await
        .map(|w| w.country.is_none())
        .unwrap_or(false)
    {
        return Err(Error::new(
            eyre!("set the main router's Wi-Fi country before adopting an access point"),
            ErrorKind::InvalidRequest,
        ));
    }
    let registry_guard = access_points::REGISTRY_LOCK.lock().await;
    let registry = access_points::load_registry();
    check_name_free(&registry, &p.name)?;
    // A same-name re-adoption keeps the tunnel's addresses and port.
    let existing = registry.iter().find(|s| s.name == p.name);
    let (listen_port, main_existing, occupied) = {
        let arena = Arena::new();
        let cfgs = parse_all("/etc/config", &arena, &["network", "startwrt"]).await?;
        let current = existing.and_then(|_| existing_main_end(&cfgs, &p.name));
        let port = current
            .as_ref()
            .map(|c| c.1)
            .unwrap_or_else(|| next_free_listen_port(&cfgs, LISTEN_PORT_BASE));
        let occupied = crate::subnets::Subnets::of(&cfgs).occupied(None, ctx.wan_ipv4_networks());
        (port, current.map(|c| c.0), occupied)
    };
    let (main_default, ap_default) = match (existing, main_existing) {
        (Some(e), Some(addr)) => (addr, e.mgmt_address.clone()),
        _ => {
            let (m, a) = access_points::transit_addrs(free_transit_index(&registry, &occupied)?);
            (m.to_string(), a.to_string())
        }
    };
    let tunnel = TunnelSpec {
        access_point: p.name.clone(),
        main_listen_port: listen_port,
        main_tunnel_addr: main_default,
        access_point_tunnel_addr: ap_default,
    };

    let main_key = WgKey::generate();
    let mut adopter = Adopter::new(Secret::new(p.secret), main_key.public_key());
    let offer = match exchange(&link, target, Message::Hello(adopter.hello())).await? {
        Some(Message::Offer(o)) => o,
        Some(Message::Reject(r)) => return Err(refused(&link, target, &p.name, r, false)),
        _ => return Err(no_answer(&p.address)),
    };
    let confirm = adopter.confirm(&offer, tunnel.clone());
    let accept = match exchange(&link, target, Message::Confirm(confirm)).await? {
        Some(Message::Accept(a)) => a,
        Some(Message::Reject(r)) => return Err(refused(&link, target, &p.name, r, true)),
        _ => return Err(no_answer(&p.address)),
    };
    let accepted = {
        let mut guards = link.guards.lock().unwrap();
        let guard = guards.entry(*target.ip()).or_default();
        adopter.accept(&accept, guard, Instant::now())
    };
    let adopted = match accepted {
        Ok(a) => a,
        Err(r) => {
            let _ = link
                .socket
                .send_to(&encode(&Message::Reject(r.clone())), target)
                .await;
            return Err(refused(&link, target, &p.name, r, true));
        }
    };

    let access_point_key = b64(adopted.access_point_key.as_bytes());
    let preshared_key = b64(&adopted.preshared_key);
    let main_private_key = b64(main_key.as_ref());
    let main_addr = parse_ip(&tunnel.main_tunnel_addr)?;
    let access_point_addr = parse_ip(&tunnel.access_point_tunnel_addr)?;
    let next = with_adopted(
        &registry,
        AccessPoint {
            name: p.name.clone(),
            public_key: access_point_key.clone(),
            mgmt_address: tunnel.access_point_tunnel_addr.clone(),
            ..Default::default()
        },
    )?;
    access_points::persist_registry(&next).await?;
    let provisioned = provision(
        &ctx,
        &crate::mgmt_tunnel::MainEnd {
            access_point: &p.name,
            main_addr,
            access_point_addr,
            access_point_public_key: &access_point_key,
            preshared_key: &preshared_key,
            listen_port,
            main_private_key: &main_private_key,
        },
    )
    .await;
    if let Err(e) = provisioned {
        if let Err(restore) = access_points::persist_registry(&registry).await {
            tracing::error!("adoption: registry not restored after a failed adoption: {restore}");
        }
        return Err(e);
    }
    drop(registry_guard);
    crate::mgmt_tunnel::reload_services().await;
    // Datagrams can be lost; the candidate ignores repeats once it has switched.
    for _ in 0..3 {
        let _ = link.socket.send_to(&encode(&Message::Done), target).await;
    }
    link.candidates.lock().unwrap().remove(&target);
    crate::activity::log(
        "access-point",
        "adopt",
        true,
        &format!("Adopted access point '{}' on {iface}", p.name),
        None,
    );
    Ok(AdoptResponse {
        name: p.name,
        access_point_key,
        interface: crate::mgmt_tunnel::ap_interface_name(&tunnel.access_point),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ap(addr: &str) -> AccessPoint {
        AccessPoint {
            name: "s".into(),
            public_key: "k".into(),
            mgmt_address: addr.into(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn provisioning_rechecks_addresses_and_ports_after_the_exchange() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("startwrt"), "").unwrap();
        let end = crate::mgmt_tunnel::MainEnd {
            access_point: "garage",
            main_addr: "10.42.1.1".parse().unwrap(),
            access_point_addr: "10.42.1.2".parse().unwrap(),
            access_point_public_key: "k",
            preshared_key: "p",
            listen_port: 51900,
            main_private_key: "m",
        };
        for network in [
            "config interface 'lan'\n\toption proto 'static'\n\toption device 'br-lan'\n\toption ipaddr '10.42.1.1'\n\toption netmask '255.255.255.0'\n",
            "config interface 'wg_client'\n\toption proto 'wireguard'\n\toption private_key 'k'\n\tlist addresses '10.42.1.2/32'\n",
            "config interface 'wg_client'\n\toption proto 'wireguard'\n\toption private_key 'k'\n\toption listen_port '51900'\n",
        ] {
            std::fs::write(dir.path().join("network"), network).unwrap();
            let arena = Arena::new();
            let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
                .await
                .unwrap();
            assert!(check_allocation(&cfgs, &end, Vec::new()).is_err());
            if network.contains("10.42.1.2/32") {
                let occupied = crate::subnets::Subnets::of(&cfgs).occupied(None, Vec::new());
                assert_eq!(free_transit_index(&[], &occupied).unwrap(), 2);
            }
        }
        std::fs::write(
            dir.path().join("network"),
            "config interface 'ap_garage'\n\toption proto 'wireguard'\n\toption private_key 'k'\n\toption listen_port '51900'\n\tlist addresses '10.42.1.1/24'\n",
        )
        .unwrap();
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        assert!(check_allocation(&cfgs, &end, Vec::new()).is_ok());
    }

    #[test]
    fn transit_index_follows_the_registry() {
        assert_eq!(free_transit_index(&[], &[]).unwrap(), 1);
        assert_eq!(free_transit_index(&[ap("10.42.1.2")], &[]).unwrap(), 2);
        // A freed subnet is taken again before a new one.
        assert_eq!(
            free_transit_index(&[ap("10.42.3.2"), ap("10.42.1.2")], &[]).unwrap(),
            2
        );
        assert_eq!(free_transit_index(&[ap("192.168.130.2")], &[]).unwrap(), 1);
        let full: Vec<_> = (1..=u8::MAX).map(|i| ap(&format!("10.42.{i}.2"))).collect();
        assert!(free_transit_index(&full, &[]).is_err());
    }

    #[test]
    fn transit_index_skips_occupied_networks() {
        let net = |s: &str| s.parse::<Ipv4Net>().unwrap();
        // A profile on 10.42.1.0/24 and a WAN address on 10.42.2.0/23.
        let occupied = [net("10.42.1.0/24"), net("10.42.2.7/23")];
        assert_eq!(free_transit_index(&[], &occupied).unwrap(), 4);
        assert!(free_transit_index(&[], &[net("10.42.0.0/16")]).is_err());
    }

    fn present(key: &str) -> Present {
        Present {
            access_point_key: key.into(),
            version: String::new(),
            has_sticker: false,
            model: String::new(),
            lan_mac: String::new(),
            adopted_key: None,
        }
    }

    #[test]
    fn a_routers_own_access_points_are_not_listed_as_waiting() {
        let adopted = BTreeSet::from(["mine".to_string()]);
        assert!(waiting(&present("k"), &adopted));
        let ours = Present {
            adopted_key: Some("mine".into()),
            ..present("k")
        };
        assert!(!waiting(&ours, &adopted), "out of contact, not removed");
        let removed = Present {
            adopted_key: Some("forgotten".into()),
            ..present("k")
        };
        assert!(waiting(&removed, &adopted), "removed while out of contact");
    }

    #[test]
    fn the_candidate_list_is_bounded() {
        let now = Instant::now();
        let mut seen = BTreeMap::new();
        let src =
            |i: u16| SocketAddrV6::new(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, i), PORT, 0, 2);
        for i in 0..(MAX_CANDIDATES as u16 + 10) {
            record_candidate(&mut seen, src(i), present("k"), now);
        }
        assert_eq!(seen.len(), MAX_CANDIDATES);
        // A known candidate still refreshes at the cap.
        record_candidate(&mut seen, src(0), present("k2"), now);
        assert_eq!(seen[&src(0)].present.access_point_key, "k2");
        // Expired ones make room.
        let later = now + CANDIDATE_TTL;
        record_candidate(&mut seen, src(500), present("k"), later);
        assert_eq!(seen.len(), 1);
    }

    #[test]
    fn a_name_in_contact_is_not_taken_over() {
        let mut live = ap("10.42.1.2");
        live.name = "garage".into();
        live.live = true;
        let adopted = AccessPoint {
            name: "garage".into(),
            public_key: "new".into(),
            mgmt_address: "10.42.1.2".into(),
            ..Default::default()
        };
        let err = with_adopted(std::slice::from_ref(&live), adopted.clone()).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Duplicate);
        assert!(check_name_free(std::slice::from_ref(&live), "garage").is_err());

        let mut saved = live.clone();
        saved.live = false;
        saved.ports = BTreeMap::from([("eth0".into(), Some(101))]);
        let next = with_adopted(std::slice::from_ref(&saved), adopted.clone()).unwrap();
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].public_key, "new");
        assert_eq!(next[0].ports, saved.ports);
    }

    #[test]
    fn a_duplicate_key_is_refused_before_anything_is_written() {
        let mut other = ap("10.42.1.2");
        other.name = "attic".into();
        other.public_key = "same".into();
        let adopted = AccessPoint {
            name: "garage".into(),
            public_key: "same".into(),
            mgmt_address: "10.42.2.2".into(),
            ..Default::default()
        };
        assert_eq!(
            with_adopted(&[other], adopted).unwrap_err().kind,
            ErrorKind::Duplicate
        );
    }

    #[test]
    fn candidate_address_needs_an_interface() {
        assert!(parse_candidate_address("fe80::1").is_err());
        assert!(parse_candidate_address("nope%lo").is_err());
        let a = parse_candidate_address("fe80::1%lo").unwrap();
        assert_eq!(a.port(), PORT);
        assert_eq!(a.scope_id(), if_index("lo").unwrap());
    }

    #[tokio::test]
    async fn listen_port_skips_ports_in_use() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("network"),
            "config interface 'wg_a'\n\toption proto 'wireguard'\n\toption private_key 'k'\n\
             \toption listen_port '51900'\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("startwrt"),
            "config vpn_server\n\toption interface 'wg_guest'\n\toption profile_interface 'guest'\n\
             \toption label 'Guest'\n\toption listen_port '51901'\n\toption endpoint 'example.com'\n",
        )
        .unwrap();
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        assert_eq!(next_free_listen_port(&cfgs, 51900), 51902);
        assert_eq!(next_free_listen_port(&cfgs, 51950), 51950);
    }
}
