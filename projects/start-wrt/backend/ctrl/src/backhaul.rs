//! The trunk between a main router and its access points.
//!
//! A trunk port on the main router carries every profile VLAN tagged and the
//! backhaul VLAN untagged. The backhaul VLAN is not a profile: it carries IPv6
//! link-local only, for adoption and each access point's management tunnel. An
//! access point's uplink port is the mirror image, so both roles share the
//! constants and the backhaul interface and zone here.
//!
//! The backhaul crosses the wire untagged, so its VLAN number exists only
//! inside each router's bridge and need not match between routers. The
//! backhaul interface's device (`<bridge>.<vlan>`) records it.

use std::collections::BTreeSet;

use uciedit::openwrt::{
    FirewallForwarding, FirewallRule, FirewallTarget, FirewallZone, InterfaceProto,
    NetworkBridgeVlan, NetworkInterface, NetworkVlanPortTagging,
};
use uciedit::{parse_all, Arena, Config, Configs};

use crate::prelude::*;
use crate::trunk::member;

/// The VLAN a backhaul takes while no bridge VLAN holds it.
pub const DEFAULT_BACKHAUL_VLAN: u16 = 4094;
pub const BACKHAUL_INTERFACE: &str = "backhaul";
pub const BACKHAUL_ZONE: &str = "backhaul";
/// The candidate's rule, kept by name when its zone is replaced at adoption.
pub const CANDIDATE_RULE: &str = "Allow-Adoption";
pub const CANDIDATE_RULE_SECTION: &str = "allow_adoption";
const ADOPTION_RULE: &str = "Allow-Adoption-Backhaul";
const ADOPTION_RULE_SECTION: &str = "allow_adoption_backhaul";
const MAIN_OWNER: &str = "_startwrt_main_backhaul";

pub fn backhaul_device(bridge: &str, vlan: u16) -> String {
    format!("{bridge}.{vlan}")
}

fn interface_index(network: &Config<'_>, name: &str) -> Option<usize> {
    network
        .sections
        .iter()
        .position(|s| s.ty() == "interface" && s.name().as_deref() == Some(name))
}

fn interface(cfgs: &Configs, name: &str) -> Option<NetworkInterface> {
    let network = &cfgs["network"];
    network.sections[interface_index(network, name)?].get().ok()
}

/// The device of a named interface, while one is configured.
pub fn interface_device(cfgs: &Configs, name: &str) -> Option<String> {
    interface(cfgs, name).map(|i| i.device)
}

fn has_main_adoption_rule(firewall: &Config<'_>) -> bool {
    firewall.sections.iter().any(|s| {
        s.name().as_deref() == Some(ADOPTION_RULE_SECTION)
            && s.get::<FirewallRule>()
                .is_ok_and(|r| r.name == ADOPTION_RULE && r.src == BACKHAUL_ZONE)
    })
}

fn owns_main_backhaul(cfgs: &Configs) -> bool {
    let network = &cfgs["network"];
    interface_index(network, BACKHAUL_INTERFACE)
        .is_some_and(|i| network.sections[i].option(MAIN_OWNER).as_deref() == Some("1"))
        || has_main_adoption_rule(&cfgs["firewall"])
}

fn mark_main_interface(cfgs: &mut Configs) -> bool {
    let network = &mut cfgs["network"];
    let index = interface_index(network, BACKHAUL_INTERFACE).expect("main backhaul interface");
    network.sections[index].set_option(MAIN_OWNER, "1")
}

/// The device of StartWRT's main backhaul, not an unrelated interface named `backhaul`.
pub(crate) fn main_device(cfgs: &Configs) -> Option<String> {
    if !has_main_adoption_rule(&cfgs["firewall"]) {
        return None;
    }
    let iface = interface(cfgs, BACKHAUL_INTERFACE)?;
    (iface.proto == InterfaceProto::NONE).then_some(iface.device)
}

pub(crate) async fn read_main_device() -> Option<String> {
    let arena = Arena::new();
    let cfgs = parse_all("/etc/config", &arena, &["network", "firewall"])
        .await
        .ok()?;
    main_device(&cfgs)
}

/// The backhaul's VLAN on the bridge, while one is configured there.
pub fn recorded_vlan(cfgs: &Configs, bridge: &str) -> Option<u16> {
    let device = interface_device(cfgs, BACKHAUL_INTERFACE)?;
    crate::ethernet::bridge_vlan(&device, bridge)
}

/// The highest VLAN that neither `avoid` nor a bridge VLAN of the bridge holds,
/// the VLAN `except` aside.
pub fn free_vlan(cfgs: &Configs, bridge: &str, avoid: &BTreeSet<u16>, except: Option<u16>) -> u16 {
    let held: BTreeSet<u16> = cfgs["network"]
        .sections
        .iter()
        .filter_map(|s| s.get::<NetworkBridgeVlan>().ok())
        .filter(|v| v.device == bridge && Some(v.vlan) != except)
        .map(|v| v.vlan)
        .chain(avoid.iter().copied())
        .collect();
    (2..=DEFAULT_BACKHAUL_VLAN)
        .rev()
        .find(|v| !held.contains(v))
        .unwrap_or(DEFAULT_BACKHAUL_VLAN)
}

/// The recorded backhaul VLAN unless it is one of `avoid`; otherwise the
/// highest free one.
pub fn choose_vlan(cfgs: &Configs, bridge: &str, avoid: &BTreeSet<u16>) -> u16 {
    let recorded = recorded_vlan(cfgs, bridge);
    match recorded.filter(|v| !avoid.contains(v)) {
        Some(vlan) => vlan,
        None => free_vlan(cfgs, bridge, avoid, recorded),
    }
}

pub fn backhaul_bridge_vlan(
    bridge: &str,
    vlan: u16,
    trunks: &BTreeSet<String>,
) -> NetworkBridgeVlan {
    NetworkBridgeVlan {
        device: bridge.to_string(),
        vlan,
        ports: trunks.iter().map(|p| member(p, false)).collect(),
    }
}

/// The backhaul interface: no address, no DHCP, kernel link-local only.
pub fn ensure_backhaul_interface(cfgs: &mut Configs, bridge: &str, vlan: u16) -> Result<(), Error> {
    let device = backhaul_device(bridge, vlan);
    for section in &mut cfgs["network"].sections {
        if section.name().as_deref() != Some(BACKHAUL_INTERFACE) {
            continue;
        }
        let Ok(mut iface) = section.get::<NetworkInterface>() else {
            continue;
        };
        if iface.device != device || iface.proto != InterfaceProto::NONE {
            iface.device = device;
            iface.proto = InterfaceProto::NONE;
            section.set(&iface)?;
        }
        return Ok(());
    }
    cfgs["network"].append(
        &NetworkInterface {
            device,
            proto: InterfaceProto::NONE,
            ..Default::default()
        },
        Some(BACKHAUL_INTERFACE),
    )?;
    Ok(())
}

pub fn remove_backhaul_interface(cfgs: &mut Configs) {
    cfgs["network"]
        .sections
        .retain(|s| !(s.ty() == "interface" && s.name().as_deref() == Some(BACKHAUL_INTERFACE)));
}

/// A zone that rejects everything but what rules admit, holding `member`.
pub fn ensure_zone(
    cfgs: &mut Configs,
    name: &str,
    input: FirewallTarget,
    member: &str,
) -> Result<(), Error> {
    for section in &mut cfgs["firewall"].sections {
        let Ok(mut zone) = section.get::<FirewallZone>() else {
            continue;
        };
        if zone.name != name {
            continue;
        }
        let mut changed = false;
        if !zone.network.iter().any(|n| n == member) {
            zone.network.push(member.to_string());
            changed = true;
        }
        if zone.input != input {
            zone.input = input;
            changed = true;
        }
        if changed {
            section.set(&zone)?;
        }
        return Ok(());
    }
    cfgs["firewall"].append(
        &FirewallZone {
            name: name.to_string(),
            input,
            output: FirewallTarget::ACCEPT,
            forward: FirewallTarget::REJECT,
            network: vec![member.to_string()],
            masq: None,
            masq6: None,
            mtu_fix: None,
        },
        Some(name),
    )?;
    Ok(())
}

pub fn remove_zone(cfgs: &mut Configs, name: &str) {
    cfgs["firewall"].sections.retain(|s| {
        if let Ok(zone) = s.get::<FirewallZone>() {
            return zone.name != name;
        }
        if let Ok(rule) = s.get::<FirewallRule>() {
            return rule.src != name && rule.dest.as_deref() != Some(name);
        }
        if let Ok(fwd) = s.get::<FirewallForwarding>() {
            return fwd.src != name && fwd.dest != name;
        }
        true
    });
}

/// Admits one UDP port from `zone`, replacing a rule of the same name.
pub fn ensure_udp_rule(
    cfgs: &mut Configs,
    section_name: &str,
    rule_name: &str,
    zone: &str,
    port: u16,
) -> Result<(), Error> {
    let port = port.to_string();
    for section in &mut cfgs["firewall"].sections {
        let Ok(mut rule) = section.get::<FirewallRule>() else {
            continue;
        };
        if rule.name != rule_name {
            continue;
        }
        if rule.src != zone || rule.dest_port.as_deref() != Some(&port) {
            rule.src = zone.to_string();
            rule.dest_port = Some(port.clone());
            section.set(&rule)?;
        }
        return Ok(());
    }
    cfgs["firewall"].append(
        &FirewallRule {
            name: rule_name.to_string(),
            src: zone.to_string(),
            dest_port: Some(port),
            proto: vec!["udp".to_string()],
            target: FirewallTarget::ACCEPT,
            ..Default::default()
        },
        Some(section_name),
    )?;
    Ok(())
}

fn icmpv6_rule_names(zone: &str) -> (String, String) {
    (
        format!("allow_icmpv6_{zone}"),
        format!("Allow-ICMPv6-{zone}"),
    )
}

/// Admits neighbour discovery and echo from the backhaul.
pub fn ensure_icmpv6_rule(cfgs: &mut Configs, zone: &str) -> Result<(), Error> {
    let (section, name) = icmpv6_rule_names(zone);
    if cfgs["firewall"]
        .sections
        .iter()
        .any(|s| s.get::<FirewallRule>().is_ok_and(|r| r.name == name))
    {
        return Ok(());
    }
    cfgs["firewall"].append(
        &FirewallRule {
            name,
            src: zone.to_string(),
            proto: vec!["icmp".to_string()],
            icmp_type: [
                "echo-request",
                "echo-reply",
                "destination-unreachable",
                "packet-too-big",
                "time-exceeded",
                "router-solicitation",
                "neighbour-solicitation",
                "router-advertisement",
                "neighbour-advertisement",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
            family: Some("ipv6".to_string()),
            target: FirewallTarget::ACCEPT,
            ..Default::default()
        },
        Some(section.as_str()),
    )?;
    Ok(())
}

fn check_main_backhaul_names(cfgs: &Configs) -> Result<(), Error> {
    let (icmp_section, icmp_rule) = icmpv6_rule_names(BACKHAUL_ZONE);
    let reserved_sections = [BACKHAUL_ZONE, ADOPTION_RULE_SECTION, icmp_section.as_str()];
    let occupied = cfgs["network"]
        .sections
        .iter()
        .any(|s| s.name().as_deref() == Some(BACKHAUL_INTERFACE))
        || cfgs["firewall"].sections.iter().any(|s| {
            s.name()
                .is_some_and(|n| reserved_sections.contains(&n.as_ref()))
                || match s.ty().as_ref() {
                    "zone" => s.option("name").as_deref() == Some(BACKHAUL_ZONE),
                    "rule" => s
                        .option("name")
                        .is_some_and(|n| n == ADOPTION_RULE || n.as_ref() == icmp_rule.as_str()),
                    _ => false,
                }
        });
    if occupied {
        return Err(Error::new(
            eyre!("a network or firewall section already uses a reserved backhaul name"),
            ErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

/// Keeps the main backhaul only while delegate ports need it.
/// The interface marker survives partial removal; earlier builds have only the rule.
pub fn sync_main_backhaul(
    cfgs: &mut Configs,
    bridge: &str,
    vlan: Option<u16>,
) -> Result<(), Error> {
    if !owns_main_backhaul(cfgs) {
        if vlan.is_none() {
            return Ok(());
        }
        check_main_backhaul_names(cfgs)?;
    }
    if let Some(vlan) = vlan {
        ensure_backhaul_interface(cfgs, bridge, vlan)?;
        mark_main_interface(cfgs);
        ensure_zone(
            cfgs,
            BACKHAUL_ZONE,
            FirewallTarget::REJECT,
            BACKHAUL_INTERFACE,
        )?;
        ensure_icmpv6_rule(cfgs, BACKHAUL_ZONE)?;
        ensure_udp_rule(
            cfgs,
            ADOPTION_RULE_SECTION,
            ADOPTION_RULE,
            BACKHAUL_ZONE,
            crate::adoption::PORT,
        )?;
        crate::mgmt_tunnel::restore_listen_rules(cfgs)?;
    } else {
        crate::mgmt_tunnel::remove_incomplete_main_ends(cfgs)?;
        remove_zone(cfgs, BACKHAUL_ZONE);
        remove_backhaul_interface(cfgs);
    }
    Ok(())
}

/// Saved backhaul delegates carry the corrected Admin VLAN tagged.
/// Native VLANs outside the owned backhaul stay in place.
pub(crate) fn add_to_trunks(cfgs: &mut Configs) -> Result<bool, Error> {
    let existing = main_device(cfgs);
    let mut changed = existing.is_some() && mark_main_interface(cfgs);
    let Some(bridge) = crate::ethernet::find_lan_bridge(cfgs)? else {
        return Ok(changed);
    };
    let previous = existing
        .as_deref()
        .and_then(|device| crate::ethernet::bridge_vlan(device, &bridge.name));
    if existing.is_some() && previous.is_none() {
        return Ok(changed);
    }
    let tags = crate::profiles::profile_vlans(cfgs)?;
    let mut trunks = crate::trunk::trunk_ports(cfgs, &bridge.name, &tags)?;
    trunks.retain(|port| bridge.ports.contains(port) && crate::ethernet::is_wired_port(port));
    let mut carried_backhaul = BTreeSet::new();
    for vlan in cfgs["network"]
        .sections
        .iter()
        .filter_map(|s| s.get::<NetworkBridgeVlan>().ok())
        .filter(|v| v.device == bridge.name)
    {
        for p in vlan.ports {
            if p.tagging == Some(NetworkVlanPortTagging::TAGGED) {
                continue;
            }
            if Some(vlan.vlan) == previous {
                carried_backhaul.insert(p.port);
            } else {
                trunks.remove(&p.port);
            }
        }
    }
    if previous.is_some() {
        trunks.retain(|port| carried_backhaul.contains(port));
    }
    if trunks.is_empty() {
        return Ok(changed);
    }

    let admin = crate::profiles::admin_vlan(&cfgs["startwrt"]);
    let tagged_admin = crate::ethernet::lan_vlan(&cfgs["network"], &bridge.name)
        .filter(|&tag| tag == admin && tags.contains(&tag));
    if let Some(admin) = tagged_admin {
        changed |=
            crate::trunk::tag_ports(&mut cfgs["network"], &bridge.name, admin, &trunks)?;
    }
    if previous.is_some() && previous != tagged_admin {
        return Ok(changed);
    }
    let vlan = free_vlan(cfgs, &bridge.name, &tags, None);
    sync_main_backhaul(cfgs, &bridge.name, Some(vlan))?;
    cfgs["network"].append(&backhaul_bridge_vlan(&bridge.name, vlan, &trunks), None)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NETWORK: &str = "\
config device\n\toption name 'br-lan'\n\toption type 'bridge'\n\tlist ports 'eth0'\n\tlist ports 'eth2'\n\n\
config interface 'lan'\n\toption device 'br-lan.1'\n\toption proto 'static'\n\toption ipaddr '192.168.0.1'\n\toption netmask '255.255.255.0'\n\n\
config bridge-vlan\n\toption device 'br-lan'\n\toption vlan '1'\n\tlist ports 'eth0:u*'\n\tlist ports 'eth2:t'\n\n\
config bridge-vlan\n\toption device 'br-lan'\n\toption vlan '4094'\n\tlist ports 'eth2:u*'\n";

    async fn fixture(dir: &std::path::Path) {
        tokio::fs::write(dir.join("network"), NETWORK)
            .await
            .unwrap();
        tokio::fs::write(dir.join("firewall"), "").await.unwrap();
    }

    #[tokio::test]
    async fn the_backhaul_keeps_its_recorded_vlan_and_otherwise_takes_the_highest_free_one() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path()).await;
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "firewall"])
            .await
            .unwrap();
        assert_eq!(recorded_vlan(&cfgs, "br-lan"), None);
        // The fixture's VLAN 4094 belongs to no backhaul, so it is held.
        assert_eq!(choose_vlan(&cfgs, "br-lan", &BTreeSet::new()), 4093);
        assert_eq!(choose_vlan(&cfgs, "br-lan", &[4093].into()), 4092);
        sync_main_backhaul(&mut cfgs, "br-lan", Some(4094)).unwrap();
        assert_eq!(recorded_vlan(&cfgs, "br-lan"), Some(4094));
        assert_eq!(recorded_vlan(&cfgs, "br-other"), None);
        assert_eq!(choose_vlan(&cfgs, "br-lan", &[1, 2].into()), 4094);
        assert_eq!(choose_vlan(&cfgs, "br-lan", &[4094].into()), 4093);
    }

    #[tokio::test]
    async fn only_saved_delegates_without_a_native_vlan_gain_a_backhaul() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(
            dir.path().join("network"),
            "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'
\tlist ports 'eth2'
\tlist ports 'eth3'
\tlist ports 'eth4'

config interface 'lan'
\toption device 'br-lan.1'
\toption proto 'static'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '1'
\tlist ports 'eth0:u*'
\tlist ports 'eth2:t'
\tlist ports 'eth3:t'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '4094'
\tlist ports 'eth3:u*'
\tlist ports 'eth4:t'
",
        )
        .await
        .unwrap();
        tokio::fs::write(dir.path().join("firewall"), "")
            .await
            .unwrap();
        tokio::fs::write(
            dir.path().join("startwrt"),
            "config profile 'lan'\n\toption fullname 'Admin'\n\toption interface 'lan'\n\toption vlan_tag '1'\n",
        )
        .await
        .unwrap();
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "firewall", "startwrt"])
            .await
            .unwrap();
        assert!(add_to_trunks(&mut cfgs).unwrap());
        assert_eq!(recorded_vlan(&cfgs, "br-lan"), Some(4093));
        let ports = |vlan| {
            cfgs["network"]
                .sections
                .iter()
                .filter_map(|s| s.get::<NetworkBridgeVlan>().ok())
                .find(|v| v.vlan == vlan)
                .unwrap()
                .ports
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        };
        assert_eq!(ports(1), ["eth0:u*", "eth2:t", "eth3:t"]);
        assert_eq!(ports(4093), ["eth2:u*"]);
        assert_eq!(ports(4094), ["eth3:u*", "eth4:t"]);
        assert!(!add_to_trunks(&mut cfgs).unwrap());
    }

    #[tokio::test]
    async fn a_same_named_stock_network_is_not_a_startwrt_backhaul() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(
            dir.path().join("network"),
            "config interface 'backhaul'\n\toption proto 'none'\n\toption device 'br-lan.7'\n",
        )
        .await
        .unwrap();
        tokio::fs::write(
            dir.path().join("firewall"),
            "config zone 'backhaul'\n\toption name 'backhaul'\n\tlist network 'backhaul'\n",
        )
        .await
        .unwrap();
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "firewall"])
            .await
            .unwrap();
        let network = cfgs["network"].dump_str();
        let firewall = cfgs["firewall"].dump_str();
        assert_eq!(main_device(&cfgs), None);
        sync_main_backhaul(&mut cfgs, "br-lan", None).unwrap();
        assert!(sync_main_backhaul(&mut cfgs, "br-lan", Some(4094)).is_err());
        assert_eq!(cfgs["network"].dump_str(), network);
        assert_eq!(cfgs["firewall"].dump_str(), firewall);
    }

    #[tokio::test]
    async fn a_returning_backhaul_readmits_every_management_tunnel() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path()).await;
        tokio::fs::write(dir.path().join("system"), "")
            .await
            .unwrap();
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "firewall", "system"])
            .await
            .unwrap();
        sync_main_backhaul(&mut cfgs, "br-lan", Some(4094)).unwrap();
        for (name, index, port) in [("garage", 1, 51900), ("attic-2", 2, 51901)] {
            let (main_addr, access_point_addr) = crate::access_points::transit_addrs(index);
            crate::mgmt_tunnel::provision_main_end(
                &mut cfgs,
                &arena,
                &crate::mgmt_tunnel::MainEnd {
                    access_point: name,
                    main_addr: main_addr.into(),
                    access_point_addr: access_point_addr.into(),
                    access_point_public_key: "APKEY=",
                    preshared_key: "PSK=",
                    listen_port: port,
                    main_private_key: "MAINPRIV=",
                },
            )
            .unwrap();
        }
        let listen_rules = |cfgs: &Configs| {
            let mut rules: Vec<(String, Option<String>)> = cfgs["firewall"]
                .sections
                .iter()
                .filter_map(|s| s.get::<FirewallRule>().ok())
                .filter(|r| r.name.starts_with("Allow-WireGuard-") && r.src == BACKHAUL_ZONE)
                .map(|r| (r.name, r.dest_port))
                .collect();
            rules.sort();
            rules
        };
        let provisioned = listen_rules(&cfgs);
        assert_eq!(provisioned.len(), 2);

        sync_main_backhaul(&mut cfgs, "br-lan", None).unwrap();
        assert!(listen_rules(&cfgs).is_empty());
        sync_main_backhaul(&mut cfgs, "br-lan", Some(4094)).unwrap();
        assert_eq!(
            listen_rules(&cfgs),
            [
                ("Allow-WireGuard-ap_attic_2".into(), Some("51901".into())),
                ("Allow-WireGuard-ap_garage".into(), Some("51900".into())),
            ]
        );
    }

    #[tokio::test]
    async fn main_backhaul_comes_and_goes_with_the_trunk() {
        let dir = tempfile::tempdir().unwrap();
        fixture(dir.path()).await;
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "firewall"])
            .await
            .unwrap();
        sync_main_backhaul(&mut cfgs, "br-lan", Some(4094)).unwrap();
        sync_main_backhaul(&mut cfgs, "br-lan", Some(4094)).unwrap();
        let ifaces: Vec<_> = cfgs["network"]
            .sections
            .iter()
            .filter(|s| s.name().as_deref() == Some(BACKHAUL_INTERFACE))
            .collect();
        assert_eq!(ifaces.len(), 1, "idempotent interface");
        let iface = ifaces[0].get::<NetworkInterface>().unwrap();
        assert_eq!(iface.device, "br-lan.4094");
        assert_eq!(iface.proto, InterfaceProto::NONE);
        let zones = cfgs["firewall"]
            .sections
            .iter()
            .filter(|s| {
                s.get::<FirewallZone>()
                    .is_ok_and(|z| z.name == BACKHAUL_ZONE)
            })
            .count();
        assert_eq!(zones, 1);
        let rules = cfgs["firewall"]
            .sections
            .iter()
            .filter(|s| {
                s.get::<FirewallRule>()
                    .is_ok_and(|r| r.name == ADOPTION_RULE)
            })
            .count();
        assert_eq!(rules, 1);
        assert!(cfgs["firewall"].sections.iter().any(|s| {
            s.get::<FirewallRule>()
                .is_ok_and(|r| r.name == "Allow-ICMPv6-backhaul" && r.icmp_type.len() == 9)
        }));

        remove_zone(&mut cfgs, BACKHAUL_ZONE);
        assert_eq!(main_device(&cfgs), None);
        sync_main_backhaul(&mut cfgs, "br-lan", None).unwrap();
        assert!(cfgs["network"]
            .sections
            .iter()
            .all(|s| s.name().as_deref() != Some(BACKHAUL_INTERFACE)));
        assert!(cfgs["firewall"].sections.iter().all(|s| {
            !s.get::<FirewallZone>()
                .is_ok_and(|z| z.name == BACKHAUL_ZONE)
                && !s
                    .get::<FirewallRule>()
                    .is_ok_and(|r| r.src == BACKHAUL_ZONE)
        }));
    }
}
