//! The management tunnel between a main router and one access point.
//!
//! One WireGuard interface per access point on the main router, one on the
//! access point, over IPv6 link-local on the backhaul VLAN. It carries sync,
//! status, liveness, logs, firmware and the access point's time; profile
//! traffic never enters it.
//!
//! Both ends keep a persistent keepalive and both can initiate: the access
//! point listens on a fixed port, and the main router re-pins the endpoint it
//! last learned (`liveness`), so an access point that reboots with a stale
//! clock, whose own handshakes the main router's replay check drops, is reached
//! from the main router's side.

use std::collections::BTreeSet;
use std::net::IpAddr;

use ipnet::Ipv4Net;
use uciedit::openwrt::{FirewallRule, FirewallTarget, FirewallZone, Timeserver};
use uciedit::{Arena, Configs, Line, LineComment, Section, Token, TypedSection};

use crate::backhaul::{ensure_udp_rule, ensure_zone, remove_zone, BACKHAUL_ZONE};
use crate::prelude::*;
use crate::vpn_server::{
    remove_wireguard_firewall_rule, wireguard_rule_name, wireguard_rule_section_name, WgInterface,
};

/// The main router's zone holding every management tunnel.
pub const AP_ZONE: &str = "ap_mgmt";
/// The access point's tunnel interface and zone.
pub const MAIN_INTERFACE: &str = "main";
pub const MAIN_ZONE: &str = "main";
/// Below the main router's listen ports, which start at 51900.
pub const AP_LISTEN_PORT: u16 = 51899;
pub const KEEPALIVE: &str = "25";
/// The tunnel's two addresses share a /24, which makes the access point a
/// local client of the main router's dnsmasq.
pub(crate) const PREFIX_LEN: u8 = 24;

const AP_INTERFACE_PREFIX: &str = "ap_";
const AP_PEER_OWNER: &str = "_startwrt_access_point";
const AP_PEER_DESCRIPTION: &str = "access point ";

/// The main router's interface for one access point's tunnel, and the stem of
/// every UCI identifier derived from it. For a name
/// [`crate::access_points::validate_name`] accepts, it is a valid libuci
/// section name (`[A-Za-z0-9_]`) and fits Linux `IFNAMSIZ` (15 characters).
pub fn ap_interface_name(access_point: &str) -> String {
    format!("{AP_INTERFACE_PREFIX}{}", access_point.replace('-', "_"))
}

/// The main router's end of one provisioned tunnel, as its network config
/// records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvisionedMainEnd {
    pub interface: String,
    pub address: Option<Ipv4Net>,
    pub listen_port: Option<u16>,
}

fn peer_type(interface: &str) -> String {
    format!("wireguard_{interface}")
}

fn peer_section_name(interface: &str) -> String {
    format!("{interface}_peer")
}

/// Earlier images identify the generated peer by its name and description.
fn main_peer_interface(peer: &Section<'_>) -> Option<String> {
    let owner = peer.option(AP_PEER_OWNER);
    let description = peer.option("description");
    let name = owner
        .as_deref()
        .or_else(|| description.as_deref()?.strip_prefix(AP_PEER_DESCRIPTION))?;
    let interface = ap_interface_name(name);
    (peer.ty() == peer_type(&interface)
        && peer.name().as_deref() == Some(peer_section_name(&interface).as_str()))
    .then_some(interface)
}

fn main_peer_interfaces(cfgs: &Configs) -> BTreeSet<String> {
    cfgs["network"]
        .sections
        .iter()
        .filter_map(main_peer_interface)
        .collect()
}

/// Every provisioned access point tunnel; the interface prefix alone grants no ownership.
pub fn main_ends(cfgs: &Configs) -> Vec<ProvisionedMainEnd> {
    let owned = main_peer_interfaces(cfgs);
    cfgs["network"]
        .sections
        .iter()
        .filter_map(|s| {
            let interface = s.name()?.to_string();
            if !owned.contains(&interface) {
                return None;
            }
            let wg = s.get::<WgInterface>().ok().filter(|w| w.is_wireguard())?;
            Some(ProvisionedMainEnd {
                interface,
                address: wg.addresses.iter().find_map(|a| a.parse().ok()),
                listen_port: wg.listen_port,
            })
        })
        .collect()
}

fn host_cidr(addr: IpAddr) -> String {
    match addr {
        IpAddr::V4(a) => format!("{a}/32"),
        IpAddr::V6(a) => format!("{a}/128"),
    }
}

fn tunnel_cidr(addr: IpAddr) -> String {
    match addr {
        IpAddr::V4(a) => format!("{a}/{PREFIX_LEN}"),
        IpAddr::V6(a) => format!("{a}/64"),
    }
}

/// Admits a tunnel's listen port from the backhaul.
fn ensure_listen_rule(cfgs: &mut Configs, interface: &str, port: u16) -> Result<(), Error> {
    ensure_udp_rule(
        cfgs,
        &wireguard_rule_section_name(interface),
        &wireguard_rule_name(interface),
        BACKHAUL_ZONE,
        port,
    )
}

fn main_listen_rule(section: &Section<'_>, id: &str, name: &str) -> bool {
    section.name().as_deref() == Some(id)
        && section
            .get::<FirewallRule>()
            .is_ok_and(|rule| rule.name == name && rule.src == BACKHAUL_ZONE)
}

fn check_main_listen_rule(cfgs: &Configs, interface: &str) -> Result<(), Error> {
    let id = wireguard_rule_section_name(interface);
    let name = wireguard_rule_name(interface);
    if cfgs["firewall"].sections.iter().any(|s| {
        (s.name().as_deref() == Some(id.as_str())
            || s.ty() == "rule" && s.option("name").as_deref() == Some(name.as_str()))
            && !main_listen_rule(s, &id, &name)
    }) {
        return Err(Error::new(
            eyre!("a firewall rule already uses the reserved name '{name}'"),
            ErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

/// Admits only provisioned main ends when the backhaul returns.
pub fn restore_listen_rules(cfgs: &mut Configs) -> Result<(), Error> {
    for end in main_ends(cfgs) {
        if let Some(port) = end.listen_port {
            check_main_listen_rule(cfgs, &end.interface)?;
            ensure_listen_rule(cfgs, &end.interface, port)?;
        }
    }
    Ok(())
}

fn set_interface(
    cfgs: &mut Configs,
    name: &str,
    private_key: &str,
    listen_port: Option<u16>,
    address: IpAddr,
    nohostroute: Option<bool>,
    dns: Vec<String>,
) -> Result<(), Error> {
    let addresses = vec![tunnel_cidr(address)];
    for section in &mut cfgs["network"].sections {
        if section.name().as_deref() != Some(name) {
            continue;
        }
        let Ok(mut wg) = section.get::<WgInterface>() else {
            continue;
        };
        if !wg.is_wireguard() {
            continue;
        }
        wg.private_key = private_key.to_string();
        wg.listen_port = listen_port;
        wg.addresses = addresses;
        wg.nohostroute = nohostroute;
        wg.dns = dns;
        section.set(&wg)?;
        return Ok(());
    }
    cfgs["network"].append(
        &WgInterface {
            proto: "wireguard".to_string(),
            private_key: private_key.to_string(),
            listen_port,
            addresses,
            disabled: None,
            mtu: None,
            nohostroute,
            dns,
        },
        Some(name),
    )?;
    Ok(())
}

struct Peer<'p> {
    public_key: &'p str,
    preshared_key: &'p str,
    access_point: Option<&'p str>,
    allowed_ip: String,
    endpoint: Option<(&'p str, u16)>,
}

/// Exactly one peer per tunnel; re-provisioning replaces it.
fn set_peer<'a>(
    cfgs: &mut Configs<'a>,
    arena: &'a Arena,
    interface: &str,
    peer: &Peer,
) -> Result<(), Error> {
    let peer_type: &str = arena.alloc(peer_type(interface));
    cfgs["network"].sections.retain(|s| s.ty() != peer_type);
    let peer_name: &str = arena.alloc(peer_section_name(interface));
    let mut lines = vec![Line::Section {
        ty: Token::from_str(peer_type, arena),
        name: Some(Token::from_str(peer_name, arena)),
        comment: LineComment::None,
    }];
    let mut option = |option: &'a str, value: String| {
        let value: &str = arena.alloc(value);
        lines.push(Line::Option {
            option: Token::from_str(option, arena),
            value: Token::from_str(value, arena),
            comment: LineComment::None,
        });
    };
    option("public_key", peer.public_key.to_string());
    let description = match peer.access_point {
        Some(name) => {
            option(AP_PEER_OWNER, name.to_string());
            format!("{AP_PEER_DESCRIPTION}{name}")
        }
        None => "main router".to_string(),
    };
    option("description", description);
    option("preshared_key", peer.preshared_key.to_string());
    option("persistent_keepalive", KEEPALIVE.to_string());
    option("route_allowed_ips", "1".to_string());
    if let Some((host, port)) = peer.endpoint {
        option("endpoint_host", host.to_string());
        option("endpoint_port", port.to_string());
    }
    let allowed: &str = arena.alloc(peer.allowed_ip.clone());
    lines.push(Line::List {
        list: Token::from_str("allowed_ips", arena),
        item: Token::from_str(allowed, arena),
        comment: LineComment::None,
    });
    cfgs["network"].sections.push(Section { arena, lines });
    Ok(())
}

pub struct MainEnd<'p> {
    pub access_point: &'p str,
    pub main_addr: IpAddr,
    pub access_point_addr: IpAddr,
    pub access_point_public_key: &'p str,
    pub preshared_key: &'p str,
    pub listen_port: u16,
    pub main_private_key: &'p str,
}

fn named_main_zone(section: &Section<'_>) -> Option<FirewallZone> {
    let zone = section.get::<FirewallZone>().ok()?;
    (zone.name == AP_ZONE && section.name().as_deref() == Some(AP_ZONE)).then_some(zone)
}

fn main_zone_conflict() -> Error {
    Error::new(
        eyre!("the firewall already uses the reserved zone '{AP_ZONE}'"),
        ErrorKind::InvalidRequest,
    )
}

/// The generated listen rule identifies an adoption interrupted before the network write.
fn incomplete_main_ends(
    cfgs: &Configs,
    owned: &BTreeSet<String>,
) -> Result<BTreeSet<String>, Error> {
    let firewall = &cfgs["firewall"].sections;
    let mut incomplete = BTreeSet::new();
    for section in firewall {
        if let Some(zone) = named_main_zone(section) {
            if zone.input != FirewallTarget::ACCEPT
                || zone.output != FirewallTarget::ACCEPT
                || zone.forward != FirewallTarget::REJECT
                || section.lines.iter().any(|line| match line {
                    Line::Option { option, .. } => !matches!(
                        option.as_str().as_ref(),
                        "name" | "input" | "output" | "forward"
                    ),
                    Line::List { list, .. } => list.as_str() != "network",
                    _ => false,
                })
            {
                return Err(main_zone_conflict());
            }
            for interface in zone.network.into_iter().filter(|n| !owned.contains(n)) {
                let id = wireguard_rule_section_name(&interface);
                let name = wireguard_rule_name(&interface);
                if !firewall.iter().any(|s| main_listen_rule(s, &id, &name))
                    || cfgs["network"]
                        .sections
                        .iter()
                        .any(|s| s.name().as_deref() == Some(interface.as_str()))
                {
                    return Err(main_zone_conflict());
                }
                incomplete.insert(interface);
            }
        } else if section.name().as_deref() == Some(AP_ZONE)
            || (section.ty() == "zone" && section.option("name").as_deref() == Some(AP_ZONE))
            || section.option("src").as_deref() == Some(AP_ZONE)
            || section.option("dest").as_deref() == Some(AP_ZONE)
        {
            return Err(main_zone_conflict());
        }
    }
    Ok(incomplete)
}

/// An access point may replace its own tunnel, not another network's UCI sections.
pub(crate) fn check_main_end_names(cfgs: &Configs, access_point: &str) -> Result<(), Error> {
    let interface = ap_interface_name(access_point);
    let ty = peer_type(&interface);
    let peer = peer_section_name(&interface);
    let owned = main_peer_interfaces(cfgs);
    let replacing = owned.contains(&interface);
    if cfgs["network"].sections.iter().any(|s| {
        let name = s.name();
        if name.as_deref() == Some(interface.as_str()) {
            !replacing || !s.get::<WgInterface>().is_ok_and(|wg| wg.is_wireguard())
        } else {
            !replacing && (name.as_deref() == Some(peer.as_str()) || s.ty() == ty)
        }
    }) {
        return Err(Error::new(
            eyre!("the network already uses '{interface}'; choose a different access point name"),
            ErrorKind::InterfaceNameConflict,
        ));
    }
    check_main_listen_rule(cfgs, &interface)?;
    incomplete_main_ends(cfgs, &owned).map(|_| ())
}

/// The main router's end: listens on the backhaul, learns the access point's
/// endpoint from its first handshake.
pub fn provision_main_end<'a>(
    cfgs: &mut Configs<'a>,
    arena: &'a Arena,
    end: &MainEnd,
) -> Result<(), Error> {
    check_main_end_names(cfgs, end.access_point)?;
    let interface = ap_interface_name(end.access_point);
    set_interface(
        cfgs,
        &interface,
        end.main_private_key,
        Some(end.listen_port),
        end.main_addr,
        None,
        Vec::new(),
    )?;
    set_peer(
        cfgs,
        arena,
        &interface,
        &Peer {
            public_key: end.access_point_public_key,
            preshared_key: end.preshared_key,
            access_point: Some(end.access_point),
            allowed_ip: host_cidr(end.access_point_addr),
            endpoint: None,
        },
    )?;
    ensure_zone(cfgs, AP_ZONE, FirewallTarget::ACCEPT, &interface)?;
    ensure_listen_rule(cfgs, &interface, end.listen_port)
}

fn remove_main_firewall_end(cfgs: &mut Configs, interface: &str) -> Result<(), Error> {
    let rule_id = wireguard_rule_section_name(interface);
    let rule_name = wireguard_rule_name(interface);
    cfgs["firewall"]
        .sections
        .retain(|s| !main_listen_rule(s, &rule_id, &rule_name));
    for section in &mut cfgs["firewall"].sections {
        let Some(mut zone) = named_main_zone(section) else {
            continue;
        };
        let size = zone.network.len();
        zone.network.retain(|n| n != interface);
        if zone.network.len() != size {
            section.set(&zone)?;
        }
    }
    Ok(())
}

/// Clears firewall-only ends before backhaul removal discards their listen rules.
pub(crate) fn remove_incomplete_main_ends(cfgs: &mut Configs) -> Result<(), Error> {
    let Ok(incomplete) = incomplete_main_ends(cfgs, &main_peer_interfaces(cfgs)) else {
        return Ok(());
    };
    for interface in incomplete {
        remove_main_firewall_end(cfgs, &interface)?;
    }
    Ok(())
}

/// Removes the main router's end, including a committed firewall-only end.
pub fn remove_main_end(cfgs: &mut Configs, access_point: &str) -> Result<(), Error> {
    let interface = ap_interface_name(access_point);
    let owned = main_peer_interfaces(cfgs);
    if owned.contains(&interface) {
        let ty = peer_type(&interface);
        cfgs["network"].sections.retain(|s| {
            s.ty() != ty
                && !(s.ty() == "interface" && s.name().as_deref() == Some(interface.as_str()))
        });
    } else if !incomplete_main_ends(cfgs, &owned).is_ok_and(|ends| ends.contains(&interface)) {
        return Ok(());
    }
    remove_main_firewall_end(cfgs, &interface)
}

pub struct ApEnd<'p> {
    pub access_point_addr: IpAddr,
    pub main_addr: IpAddr,
    pub main_public_key: &'p str,
    /// `<link-local>%<interface>`; netifd brackets a host with a colon itself.
    pub main_endpoint_host: &'p str,
    pub main_endpoint_port: u16,
    pub preshared_key: &'p str,
    pub private_key: &'p str,
}

/// The access point's end dials the main router, listens on [`AP_LISTEN_PORT`]
/// for the main router's own initiations, and routes everything that is not
/// on-link through the tunnel.
pub fn provision_ap_end<'a>(
    cfgs: &mut Configs<'a>,
    arena: &'a Arena,
    end: &ApEnd,
) -> Result<(), Error> {
    let nohostroute = end.main_endpoint_host.contains('%').then_some(true);
    set_interface(
        cfgs,
        MAIN_INTERFACE,
        end.private_key,
        Some(AP_LISTEN_PORT),
        end.access_point_addr,
        nohostroute,
        vec![end.main_addr.to_string()],
    )?;
    set_peer(
        cfgs,
        arena,
        MAIN_INTERFACE,
        &Peer {
            public_key: end.main_public_key,
            preshared_key: end.preshared_key,
            access_point: None,
            allowed_ip: match end.main_addr {
                IpAddr::V4(_) => "0.0.0.0/0".to_string(),
                IpAddr::V6(_) => "::/0".to_string(),
            },
            endpoint: Some((end.main_endpoint_host, end.main_endpoint_port)),
        },
    )?;
    ensure_zone(cfgs, MAIN_ZONE, FirewallTarget::ACCEPT, MAIN_INTERFACE)?;
    ensure_listen_rule(cfgs, MAIN_INTERFACE, AP_LISTEN_PORT)?;
    set_ap_timeserver(cfgs, end.main_addr)?;
    Ok(())
}

#[derive(Debug, TypedSection, Default)]
#[uci(ty = "wireguard_main")]
struct PeerEndpoint {
    #[uci(default)]
    endpoint_host: Option<String>,
}

/// Scopes the access point's link-local endpoint for the main router to the
/// backhaul device.
pub fn rescope_ap_endpoint(cfgs: &mut Configs, device: &str) -> Result<(), Error> {
    let peer_type = peer_type(MAIN_INTERFACE);
    for section in &mut cfgs["network"].sections {
        if section.ty() != peer_type {
            continue;
        }
        let mut peer = section.get::<PeerEndpoint>()?;
        let Some((ip, scope)) = peer
            .endpoint_host
            .as_deref()
            .and_then(|h| h.split_once('%'))
        else {
            continue;
        };
        if scope == device {
            continue;
        }
        peer.endpoint_host = Some(format!("{ip}%{device}"));
        section.set(&peer)?;
    }
    Ok(())
}

/// Removes the access point's end: the tunnel, its zone and listen rule, and
/// the main router as its time source. The base layout stays.
pub fn remove_ap_end(cfgs: &mut Configs) -> Result<(), Error> {
    let peer_type = peer_type(MAIN_INTERFACE);
    cfgs["network"].sections.retain(|s| {
        s.ty() != peer_type
            && !(s.ty() == "interface" && s.name().as_deref() == Some(MAIN_INTERFACE))
    });
    remove_wireguard_firewall_rule(cfgs, MAIN_INTERFACE)?;
    remove_zone(cfgs, MAIN_ZONE);
    set_timeserver(cfgs, |t| {
        t.server.clear();
        t.enabled = Some(false);
    })
}

fn set_timeserver(cfgs: &mut Configs, edit: impl FnOnce(&mut Timeserver)) -> Result<(), Error> {
    for section in &mut cfgs["system"].sections {
        let Ok(mut ts) = section.get::<Timeserver>() else {
            continue;
        };
        edit(&mut ts);
        section.set(&ts)?;
        return Ok(());
    }
    let mut ts = Timeserver::default();
    edit(&mut ts);
    cfgs["system"].append(&ts, Some("ntp"))?;
    Ok(())
}

/// The main router answers NTP on every management tunnel.
pub fn ensure_main_ntp_server(cfgs: &mut Configs) -> Result<(), Error> {
    set_timeserver(cfgs, |t| {
        t.enabled = Some(true);
        t.enable_server = Some(true);
    })
}

/// The access point takes its time from the main router alone.
fn set_ap_timeserver(cfgs: &mut Configs, main_addr: IpAddr) -> Result<(), Error> {
    set_timeserver(cfgs, |t| {
        t.enabled = Some(true);
        t.enable_server = Some(false);
        t.server = vec![main_addr.to_string()];
        t.use_dhcp = Some(false);
    })
}

/// Applies a tunnel change: interfaces, firewall and the time server.
pub async fn reload_services() {
    for (service, action) in [
        ("network", "reload"),
        ("firewall", "reload"),
        ("sysntpd", "restart"),
    ] {
        let _ = crate::run_quiet_async(
            tokio::process::Command::new(format!("/etc/init.d/{service}")).arg(action),
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use uciedit::openwrt::FirewallRule;
    use uciedit::parse_all;

    use super::*;

    async fn fixture(dir: &std::path::Path) {
        tokio::fs::write(dir.join("network"), "").await.unwrap();
        tokio::fs::write(dir.join("firewall"), "").await.unwrap();
        tokio::fs::write(
            dir.join("system"),
            "config timeserver 'ntp'\n\toption enabled '1'\n\toption enable_server '0'\n\
             \tlist server '0.openwrt.pool.ntp.org'\n",
        )
        .await
        .unwrap();
    }

    const ALL: &[&str] = &["network", "firewall", "system"];

    fn timeserver(cfgs: &Configs) -> Timeserver {
        cfgs["system"]
            .sections
            .iter()
            .find_map(|s| s.get::<Timeserver>().ok())
            .unwrap()
    }

    fn main_end() -> MainEnd<'static> {
        MainEnd {
            access_point: "s1",
            main_addr: "10.42.1.1".parse().unwrap(),
            access_point_addr: "10.42.1.2".parse().unwrap(),
            access_point_public_key: "APKEY=",
            preshared_key: "PSK=",
            listen_port: 51900,
            main_private_key: "MAINPRIV=",
        }
    }

    #[tokio::test]
    async fn the_backhaul_and_adoption_leave_a_same_named_stock_vpn_alone() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path()).await;
        tokio::fs::write(
            dir.path().join("network"),
            "\
config interface 'ap_s1'
\toption proto 'wireguard'
\toption private_key 'stock'
\toption listen_port '51000'
\tlist addresses '172.16.1.1/24'

config wireguard_ap_s1 'ap_s1_peer'
\toption public_key 'stock-peer'
\toption description 'Office VPN'
\tlist allowed_ips '172.16.1.2/32'
",
        )
        .await
        .unwrap();
        tokio::fs::write(
            dir.path().join("firewall"),
            "\
config rule 'allow_wireguard_ap_s1'
\toption name 'Allow-WireGuard-ap_s1'
\toption src 'wan'
\toption dest_port '51000'
\tlist proto 'udp'
\toption target 'ACCEPT'
",
        )
        .await
        .unwrap();
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, ALL).await.unwrap();
        assert!(main_ends(&cfgs).is_empty());
        crate::backhaul::sync_main_backhaul(&mut cfgs, "br-lan", Some(4094)).unwrap();
        let rule = cfgs["firewall"]
            .sections
            .iter()
            .find_map(|s| {
                s.get::<FirewallRule>()
                    .ok()
                    .filter(|r| r.name == "Allow-WireGuard-ap_s1")
            })
            .unwrap();
        assert_eq!(
            (rule.src.as_str(), rule.dest_port.as_deref()),
            ("wan", Some("51000"))
        );
        let before = [cfgs["network"].dump_str(), cfgs["firewall"].dump_str()];
        let err = provision_main_end(&mut cfgs, &arena, &main_end()).unwrap_err();
        assert_eq!(err.kind, ErrorKind::InterfaceNameConflict);
        remove_main_end(&mut cfgs, "s1").unwrap();
        assert_eq!(
            [cfgs["network"].dump_str(), cfgs["firewall"].dump_str()],
            before
        );
    }

    #[tokio::test]
    async fn adoption_refuses_a_listen_rule_name_owned_by_another_zone() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path()).await;
        tokio::fs::write(
            dir.path().join("firewall"),
            "\
config rule
\toption name 'Allow-WireGuard-ap_s1'
\toption src 'wan'
\toption dest_port '51000'
\tlist proto 'udp'
\toption target 'ACCEPT'
",
        )
        .await
        .unwrap();
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, ALL).await.unwrap();
        let before = cfgs["firewall"].dump_str();
        let err = provision_main_end(&mut cfgs, &arena, &main_end()).unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidRequest);
        assert_eq!(cfgs["firewall"].dump_str(), before);
        assert!(cfgs["network"].sections.is_empty());
    }

    #[tokio::test]
    async fn adoption_leaves_an_unrelated_management_zone_alone() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path()).await;
        tokio::fs::write(
            dir.path().join("firewall"),
            "\
config zone 'ap_mgmt'
\toption name 'ap_mgmt'
\toption input 'REJECT'
\toption output 'ACCEPT'
\toption forward 'REJECT'
\tlist network 'stock_vpn'
",
        )
        .await
        .unwrap();
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, ALL).await.unwrap();
        let before = [cfgs["network"].dump_str(), cfgs["firewall"].dump_str()];
        let err = provision_main_end(&mut cfgs, &arena, &main_end()).unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidRequest);
        assert_eq!(
            [cfgs["network"].dump_str(), cfgs["firewall"].dump_str()],
            before
        );
    }

    #[tokio::test]
    async fn main_end_is_idempotent_and_removable() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path()).await;
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, ALL).await.unwrap();
        provision_main_end(&mut cfgs, &arena, &main_end()).unwrap();
        let peer = cfgs["network"]
            .sections
            .iter_mut()
            .find(|s| s.ty() == "wireguard_ap_s1")
            .unwrap();
        assert!(peer.remove_option(AP_PEER_OWNER));
        assert_eq!(main_ends(&cfgs).len(), 1);
        provision_main_end(&mut cfgs, &arena, &main_end()).unwrap();
        cfgs["network"].sections.clear();
        provision_main_end(&mut cfgs, &arena, &main_end()).unwrap();
        ensure_main_ntp_server(&mut cfgs).unwrap();
        let ts = timeserver(&cfgs);
        assert_eq!(ts.enable_server, Some(true));
        assert_eq!(ts.server.len(), 1, "the main router keeps its own sources");
        let ifaces = cfgs["network"]
            .sections
            .iter()
            .filter(|s| s.name().as_deref() == Some("ap_s1"))
            .count();
        let peers = cfgs["network"]
            .sections
            .iter()
            .filter(|s| s.ty() == "wireguard_ap_s1")
            .count();
        assert_eq!((ifaces, peers), (1, 1));
        let wg = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("ap_s1"))
            .unwrap()
            .get::<WgInterface>()
            .unwrap();
        assert_eq!(wg.listen_port, Some(51900));
        assert_eq!(wg.addresses, vec!["10.42.1.1/24"]);
        let zone = cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| s.get::<uciedit::openwrt::FirewallZone>().ok())
            .find(|z| z.name == AP_ZONE)
            .unwrap();
        assert_eq!(zone.network, vec!["ap_s1"]);
        let rule = cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| s.get::<uciedit::openwrt::FirewallRule>().ok())
            .find(|r| r.name == "Allow-WireGuard-ap_s1")
            .unwrap();
        assert_eq!(
            (rule.src.as_str(), rule.dest_port.as_deref()),
            (BACKHAUL_ZONE, Some("51900"))
        );

        remove_main_end(&mut cfgs, "s1").unwrap();
        assert!(cfgs["network"]
            .sections
            .iter()
            .all(|s| s.name().as_deref() != Some("ap_s1") && s.ty() != "wireguard_ap_s1"));
        let zone = cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| s.get::<uciedit::openwrt::FirewallZone>().ok())
            .find(|z| z.name == AP_ZONE)
            .unwrap();
        assert!(zone.network.is_empty());
    }

    #[tokio::test]
    async fn cycling_the_backhaul_after_an_incomplete_adoption_keeps_existing_tunnels() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path()).await;
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, ALL).await.unwrap();
        crate::backhaul::sync_main_backhaul(&mut cfgs, "br-lan", Some(4094)).unwrap();
        let existing = MainEnd {
            access_point: "s2",
            main_addr: "10.42.2.1".parse().unwrap(),
            access_point_addr: "10.42.2.2".parse().unwrap(),
            listen_port: 51901,
            ..main_end()
        };
        provision_main_end(&mut cfgs, &arena, &existing).unwrap();
        let saved_network = cfgs["network"].sections.clone();
        provision_main_end(&mut cfgs, &arena, &main_end()).unwrap();
        cfgs["network"].sections = saved_network;

        crate::backhaul::sync_main_backhaul(&mut cfgs, "br-lan", None).unwrap();
        crate::backhaul::sync_main_backhaul(&mut cfgs, "br-lan", Some(4094)).unwrap();
        let firewall = &cfgs["firewall"].sections;
        assert_eq!(
            firewall.iter().find_map(named_main_zone).unwrap().network,
            ["ap_s2"]
        );
        let restored = firewall
            .iter()
            .filter_map(|s| s.get::<FirewallRule>().ok())
            .find(|rule| rule.name == "Allow-WireGuard-ap_s2")
            .unwrap();
        assert_eq!(
            (restored.src.as_str(), restored.dest_port.as_deref()),
            (BACKHAUL_ZONE, Some("51901"))
        );
        provision_main_end(&mut cfgs, &arena, &main_end()).unwrap();
    }

    #[tokio::test]
    async fn removing_an_incomplete_adoption_clears_its_firewall_membership() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path()).await;
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, ALL).await.unwrap();
        let firewall = cfgs["firewall"].dump_str();
        provision_main_end(&mut cfgs, &arena, &main_end()).unwrap();
        cfgs["network"].sections.clear();
        remove_main_end(&mut cfgs, "s1").unwrap();
        assert!(cfgs["firewall"]
            .sections
            .iter()
            .find_map(named_main_zone)
            .unwrap()
            .network
            .is_empty());
        cfgs["firewall"]
            .sections
            .retain(|s| named_main_zone(s).is_none());
        assert_eq!(cfgs["firewall"].dump_str(), firewall);
    }

    #[tokio::test]
    async fn a_dashed_name_writes_only_libuci_section_names() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path()).await;
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, ALL).await.unwrap();
        let name = "a-b-c-d-e-f";
        crate::access_points::validate_name(name).unwrap();
        let interface = ap_interface_name(name);
        assert!(interface.len() <= 15, "{interface}");
        provision_main_end(
            &mut cfgs,
            &arena,
            &MainEnd {
                access_point: name,
                ..main_end()
            },
        )
        .unwrap();
        let mut names = Vec::new();
        for config in ALL {
            for section in &cfgs[*config].sections {
                names.extend(section.name().map(|n| n.to_string()));
                names.push(section.ty().to_string());
            }
        }
        assert!(names.contains(&interface));
        for n in &names {
            assert!(
                n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
                "{n}"
            );
        }
        assert_eq!(
            main_ends(&cfgs),
            [ProvisionedMainEnd {
                interface: interface.clone(),
                address: Some("10.42.1.1/24".parse().unwrap()),
                listen_port: Some(51900),
            }]
        );
        remove_main_end(&mut cfgs, name).unwrap();
        assert!(main_ends(&cfgs).is_empty());
    }

    #[tokio::test]
    async fn ap_end_dials_a_scoped_endpoint_without_a_host_route() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path()).await;
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, ALL).await.unwrap();
        let end = ApEnd {
            access_point_addr: "10.42.1.2".parse().unwrap(),
            main_addr: "10.42.1.1".parse().unwrap(),
            main_public_key: "MAINKEY=",
            main_endpoint_host: "fe80::1%br-lan.4094",
            main_endpoint_port: 51900,
            preshared_key: "PSK=",
            private_key: "APPRIV=",
        };
        provision_ap_end(&mut cfgs, &arena, &end).unwrap();
        let wg = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some(MAIN_INTERFACE))
            .unwrap()
            .get::<WgInterface>()
            .unwrap();
        assert_eq!(wg.nohostroute, Some(true));
        assert_eq!(wg.listen_port, Some(AP_LISTEN_PORT));
        assert_eq!(wg.dns, vec!["10.42.1.1"]);
        let peer = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.ty() == "wireguard_main")
            .unwrap();
        let text = peer
            .lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("endpoint_host") && text.contains("fe80::1%br-lan.4094"),
            "{text}"
        );
        assert!(
            text.contains("allowed_ips") && text.contains("0.0.0.0/0"),
            "{text}"
        );
        assert!(cfgs["firewall"].sections.iter().any(|s| {
            s.get::<FirewallRule>().is_ok_and(|r| {
                r.name == "Allow-WireGuard-main"
                    && r.src == BACKHAUL_ZONE
                    && r.dest_port.as_deref() == Some("51899")
            })
        }));
        let ts = timeserver(&cfgs);
        assert_eq!(ts.server, vec!["10.42.1.1"]);
        assert_eq!(ts.use_dhcp, Some(false));

        remove_ap_end(&mut cfgs).unwrap();
        assert!(cfgs["network"]
            .sections
            .iter()
            .all(|s| s.name().as_deref() != Some(MAIN_INTERFACE) && s.ty() != "wireguard_main"));
        assert!(cfgs["firewall"].sections.iter().all(|s| {
            !s.get::<FirewallRule>()
                .is_ok_and(|r| r.name == "Allow-WireGuard-main")
                && !s
                    .get::<uciedit::openwrt::FirewallZone>()
                    .is_ok_and(|z| z.name == MAIN_ZONE)
        }));
        assert!(timeserver(&cfgs).server.is_empty());
    }
}
