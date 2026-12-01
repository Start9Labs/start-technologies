//! The main router's side of adoption: it announces on the backhaul, lists the
//! candidates that answer, and adopts one when the admin asks.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{Ipv6Addr, SocketAddr, SocketAddrV6};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use clap::Parser;
use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;
use tokio::sync::oneshot;
use uciedit::openwrt::NetworkInterface;
use uciedit::{dump_all, parse_all, Arena, Configs};

use super::proof::{b64, Adopter, AttemptGuard, Reject, Secret, TunnelSpec};
use super::{bind, encode, if_index, if_name, parse_ip, Message, Present, MAX_DATAGRAM, PORT};
use crate::access_points::{self, AccessPoint};
use crate::prelude::*;
use crate::wg::WgKey;
use crate::ServerContext;

const ANNOUNCE_EVERY: Duration = Duration::from_secs(5);
const CANDIDATE_TTL: Duration = Duration::from_secs(30);
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(5);
const ALL_NODES: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1);
const LISTEN_PORT_BASE: u16 = 51900;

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
    loop {
        tokio::select! {
            _ = tick.tick() => {
                if let Some(iface) = backhaul_interface() {
                    let Some(idx) = if_index(&iface) else { continue };
                    let dst = SocketAddrV6::new(ALL_NODES, PORT, 0, idx);
                    if let Err(e) = link.socket.send_to(&announce, dst).await {
                        tracing::debug!("adoption: announce on {iface}: {e}");
                    }
                }
            }
            r = link.socket.recv_from(&mut buf) => {
                let Ok((n, SocketAddr::V6(src))) = r else { continue };
                if !src.ip().is_unicast_link_local() {
                    continue;
                }
                let Ok(msg) = serde_json::from_slice::<Message>(&buf[..n]) else { continue };
                match msg {
                    Message::Present(p) => {
                        link.candidates.lock().unwrap().insert(src, Seen { present: p, at: Instant::now() });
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
    /// The MAC address the router reports for its LAN bridge.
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
    let mut seen = link.candidates.lock().unwrap();
    seen.retain(|_, s| now.duration_since(s.at) < CANDIDATE_TTL);
    Ok(seen
        .iter()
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

#[derive(Deserialize, Serialize, Parser, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct AdoptParams {
    /// A candidate's address as `candidates` lists it.
    address: String,
    /// The access point's registry name. An existing entry of that name is
    /// replaced: an access point re-adopted after a factory reset keeps its
    /// name.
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

/// The first UDP port from `base` no WireGuard interface listens on.
fn next_free_listen_port(cfgs: &Configs<'_>, base: u16) -> u16 {
    let used: Vec<u16> = cfgs["network"]
        .sections
        .iter()
        .filter_map(|s| s.get::<crate::vpn_server::WgInterface>().ok())
        .filter_map(|w| w.listen_port)
        .collect();
    (base..=u16::MAX)
        .find(|p| !used.contains(p))
        .unwrap_or(base)
}

/// The main router's tunnel address and listen port for one access point, if
/// provisioned.
fn existing_main_end(cfgs: &Configs<'_>, access_point: &str) -> Option<(String, u16)> {
    let interface = crate::mgmt_tunnel::ap_interface_name(access_point);
    let wg = cfgs["network"]
        .sections
        .iter()
        .find(|s| s.name().as_deref() == Some(interface.as_str()))
        .and_then(|s| s.get::<crate::vpn_server::WgInterface>().ok())?;
    let addr = wg.addresses.first()?.split('/').next()?.to_string();
    Some((addr, wg.listen_port?))
}

/// The lowest tunnel subnet no access point in the registry uses.
fn free_transit_index(registry: &[AccessPoint]) -> Result<u8, Error> {
    let used: BTreeSet<u8> = registry
        .iter()
        .filter_map(|s| s.mgmt_address.parse::<std::net::Ipv4Addr>().ok())
        .filter(|a| a.octets()[..2] == access_points::TRANSIT_BASE)
        .map(|a| a.octets()[2])
        .collect();
    (1..=u8::MAX).find(|i| !used.contains(i)).ok_or_else(|| {
        Error::new(
            eyre!("no free management tunnel address is left"),
            ErrorKind::InvalidRequest,
        )
    })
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
fn refused(link: &MainLink, target: SocketAddrV6, name: &str, r: Reject) -> Error {
    if matches!(r, Reject::BadProof { .. }) {
        link.guards
            .lock()
            .unwrap()
            .entry(*target.ip())
            .or_default()
            .fail(Instant::now());
    }
    crate::activity::log(
        "access-point",
        "adopt",
        false,
        &format!("Adoption of '{name}' refused: {r}"),
        None,
    );
    let kind = match r {
        Reject::Locked { .. } => ErrorKind::RateLimited,
        Reject::BadProof { .. } => ErrorKind::IncorrectPassword,
        Reject::NoExchange => ErrorKind::InvalidRequest,
    };
    Error::new(eyre!("{r}"), kind)
}

#[instrument(skip_all)]
pub async fn adopt(_ctx: ServerContext, p: AdoptParams) -> Result<AdoptResponse, Error> {
    access_points::ensure_main()?;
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
            return Err(Error::new(eyre!("{r}"), ErrorKind::RateLimited));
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
    // A same-name re-adoption keeps the tunnel's addresses and port.
    let existing = registry.iter().find(|s| s.name == p.name);
    let (listen_port, main_existing) = {
        let arena = Arena::new();
        let cfgs = parse_all("/etc/config", &arena, &["network"]).await?;
        let current = existing.and_then(|_| existing_main_end(&cfgs, &p.name));
        let port = current
            .as_ref()
            .map(|c| c.1)
            .unwrap_or_else(|| next_free_listen_port(&cfgs, LISTEN_PORT_BASE));
        (port, current.map(|c| c.0))
    };
    let (main_default, ap_default) = match (existing, main_existing) {
        (Some(e), Some(addr)) => (addr, e.mgmt_address.clone()),
        _ => {
            let (m, a) = access_points::transit_addrs(free_transit_index(&registry)?);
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
        Some(Message::Reject(r)) => return Err(refused(&link, target, &p.name, r)),
        _ => return Err(no_answer(&p.address)),
    };
    let confirm = adopter.confirm(&offer, tunnel.clone());
    let accept = match exchange(&link, target, Message::Confirm(confirm)).await? {
        Some(Message::Accept(a)) => a,
        Some(Message::Reject(r)) => return Err(refused(&link, target, &p.name, r)),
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
            return Err(refused(&link, target, &p.name, r));
        }
    };

    let access_point_key = b64(adopted.access_point_key.as_bytes());
    let preshared_key = b64(&adopted.preshared_key);
    let main_private_key = b64(main_key.as_ref());
    let main_addr = parse_ip(&tunnel.main_tunnel_addr)?;
    let access_point_addr = parse_ip(&tunnel.access_point_tunnel_addr)?;
    {
        let arena = Arena::new();
        let mut cfgs = parse_all("/etc/config", &arena, &["network", "firewall", "system"]).await?;
        crate::mgmt_tunnel::provision_main_end(
            &mut cfgs,
            &arena,
            &crate::mgmt_tunnel::MainEnd {
                access_point: &p.name,
                main_addr,
                access_point_addr,
                access_point_public_key: &access_point_key,
                preshared_key: &preshared_key,
                listen_port,
                main_private_key: &main_private_key,
            },
        )?;
        crate::mgmt_tunnel::ensure_main_ntp_server(&mut cfgs)?;
        dump_all("/etc/config", cfgs).await?;
    }
    crate::mgmt_tunnel::reload_services().await;
    let mut registry = registry;
    // A saved configuration: re-adopting a name keeps its port
    // assignments; everything else the new router reports afresh.
    let saved_ports = registry
        .iter()
        .find(|s| s.name == p.name)
        .map(|s| s.ports.clone())
        .unwrap_or_default();
    access_points::remove_access_point(&mut registry, &p.name);
    access_points::add_access_point(
        &mut registry,
        AccessPoint {
            name: p.name.clone(),
            public_key: access_point_key.clone(),
            mgmt_address: tunnel.access_point_tunnel_addr.clone(),
            ports: saved_ports,
            ..Default::default()
        },
    )?;
    access_points::persist_registry(&registry).await?;
    drop(registry_guard);
    // Datagrams can be lost; the candidate ignores repeats once it has switched.
    for _ in 0..3 {
        let _ = link.socket.send_to(&encode(&Message::Done), target).await;
    }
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

    #[test]
    fn transit_index_follows_the_registry() {
        assert_eq!(free_transit_index(&[]).unwrap(), 1);
        assert_eq!(free_transit_index(&[ap("10.42.1.2")]).unwrap(), 2);
        // A freed subnet is taken again before a new one.
        assert_eq!(
            free_transit_index(&[ap("10.42.3.2"), ap("10.42.1.2")]).unwrap(),
            2
        );
        assert_eq!(free_transit_index(&[ap("192.168.130.2")]).unwrap(), 1);
        let full: Vec<_> = (1..=u8::MAX).map(|i| ap(&format!("10.42.{i}.2"))).collect();
        assert!(free_transit_index(&full).is_err());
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
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network"]).await.unwrap();
        assert_eq!(next_free_listen_port(&cfgs, 51900), 51901);
        assert_eq!(next_free_listen_port(&cfgs, 51950), 51950);
    }
}
