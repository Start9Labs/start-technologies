//! What adopt requires of `/etc/config`; each mutation names one option or section.

use std::net::Ipv4Addr;

use uciedit::openwrt::{
    DhcpHost, FirewallForwarding, FirewallTarget, FirewallZone, InterfaceProto, NetworkGlobals,
    NetworkInterface, WifiDevice, WifiInterface, WifiMode,
};
use uciedit::{Arena, Configs, Section};

use super::leases::LanLeaseSource;
use super::AdoptReport;
use crate::ethernet::DEFAULT_LAN_BRIDGE as LAN_BRIDGE;
use crate::lan::{LAN_INTERFACE, LAN_NETMASK};
use crate::prelude::*;

/// Configs the assertions read; indexing an unread name panics.
pub const ASSERTED: &[&str] = &[
    "network",
    "dhcp",
    "firewall",
    "uhttpd",
    "luci",
    "nlbwmon",
    "upnpd",
    "wireless",
    super::STARTWRT_CONFIG,
];

/// RFC1918 blocks nlbwmon must count as local rather than as WAN usage.
const PRIVATE_BLOCKS: &[&str] = &["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"];
/// The image's default LAN address.
const DEFAULT_LAN: Ipv4Addr = Ipv4Addr::new(192, 168, 0, 1);

/// Collects conflicts on the report; `Err` means a config would not parse.
pub fn assert_all<'a>(
    cfgs: &mut Configs<'a>,
    arena: &'a Arena,
    first_adopt: bool,
    resolve: bool,
    wan_v4: &[Ipv4Addr],
    report: &mut AdoptReport,
) -> Result<(), Error> {
    if assert_network(cfgs, arena, first_adopt, resolve, report)? {
        assert_dhcp(cfgs, arena, first_adopt, resolve, report)?;
        assert_firewall(cfgs, first_adopt, resolve, wan_v4, report)?;
    }
    assert_wan_access(cfgs, resolve, report);
    assert_luci_proxy(cfgs, report);
    assert_nlbwmon(cfgs, report);
    assert_upnpd(cfgs, resolve, report);
    assert_wireless(cfgs, first_adopt, report);
    if first_adopt {
        assert_user_settings(cfgs, resolve, report)?;
    }
    Ok(())
}

/// Keeps the user's LAN address. Returns whether a usable `lan` exists.
fn assert_network<'a>(
    cfgs: &mut Configs<'a>,
    arena: &'a Arena,
    first_adopt: bool,
    resolve: bool,
    report: &mut AdoptReport,
) -> Result<bool, Error> {
    let (names, lan_idx, bridges, devices) = {
        let cfg = &cfgs["network"];
        let mut names = Vec::new();
        let mut lan_idx = None;
        let mut bridges = Vec::new();
        let mut devices = Vec::new();
        for (i, s) in cfg.sections.iter().enumerate() {
            match s.ty().as_ref() {
                "interface" => {
                    let name = s.name().map(|n| n.into_owned());
                    if name.as_deref() == Some("lan") {
                        lan_idx = Some(i);
                    }
                    names.extend(name);
                }
                "device" => {
                    let name = s.option("name").map(|n| n.into_owned());
                    if s.option("type").as_deref() == Some("bridge") {
                        bridges.extend(name.clone());
                    }
                    devices.extend(name);
                }
                _ => (),
            }
        }
        (names, lan_idx, bridges, devices)
    };

    let (idx, renamed) = match lan_idx {
        Some(idx) => (idx, None),
        None => {
            let candidate = lan_candidate(cfgs, &bridges);
            report.conflict(
                "network",
                format!(
                    "no interface named 'lan' (found: {})",
                    if names.is_empty() {
                        "none".into()
                    } else {
                        names.join(", ")
                    }
                ),
                "an interface named 'lan' — StartWRT manages the LAN through a \
                 section with that literal name",
                candidate.as_deref().map(|c| {
                    format!(
                        "rename '{c}' to 'lan' and update its static routes and firewall, DHCP and \
                         Wi-Fi references"
                    )
                }),
            );
            let Some(from) = candidate.filter(|_| resolve) else {
                return Ok(false);
            };
            let idx = cfgs["network"]
                .sections
                .iter()
                .position(|s| s.ty() == "interface" && s.name().as_deref() == Some(from.as_str()))
                .expect("LAN candidate exists");
            (idx, Some(from))
        }
    };
    let mut lan: NetworkInterface = cfgs["network"].sections[idx].get()?;
    report.current_lan = lan.ipv4();
    if first_adopt {
        report.lan_leases =
            LanLeaseSource::from_config(cfgs, renamed.as_deref().unwrap_or(LAN_INTERFACE), &lan);
    }
    if let Some(from) = renamed {
        report.note("network", format!("renamed interface '{from}' to 'lan'"));
        for file in rename_interface(cfgs, &from, LAN_INTERFACE) {
            report.note(file, format!("'{from}' → 'lan'"));
        }
        report.reload.network = true;
        report.reload.firewall = true;
        report.reload.dnsmasq = true;
    }

    let cfg = &mut cfgs["network"];

    // In the order a user would fix them.
    let readdress = format!(
        "set the LAN to a static {DEFAULT_LAN}/24 (StartWRT's default) — devices will \
         have to reconnect, and the router moves to http://{DEFAULT_LAN}/"
    );
    let mut readdressed = false;
    if lan.proto != InterfaceProto::STATIC {
        report.conflict(
            "network",
            format!("the 'lan' interface is proto '{}'", lan.proto),
            "a static LAN address — StartWRT runs DHCP, DNS and the firewall for \
             the LAN, so a dumb-AP deployment is not supported",
            Some(readdress.clone()),
        );
        readdressed = true;
    } else if lan.ipaddr.is_none() {
        report.conflict(
            "network",
            "the 'lan' interface has no ipaddr".into(),
            "a static RFC1918 /24 address on the LAN",
            Some(readdress.clone()),
        );
        readdressed = true;
    } else if let Some(addr) = lan.ipv4().filter(|a| !a.is_private()) {
        report.conflict(
            "network",
            format!("LAN address {addr} is outside the private ranges"),
            "a LAN address inside 10.0.0.0/8, 172.16.0.0/12 or 192.168.0.0/16",
            Some(readdress.clone()),
        );
        readdressed = true;
    } else if lan.ipv4_netmask() != Some(LAN_NETMASK) {
        report.conflict(
            "network",
            format!(
                "LAN netmask is {}",
                lan.ipv4_netmask()
                    .map(|m| m.to_string())
                    .unwrap_or_else(|| "unset".into())
            ),
            "a /24 LAN (netmask 255.255.255.0) — network profiles are derived \
             as /24s inside the LAN's /16",
            Some("change the LAN netmask to 255.255.255.0, keeping the address".into()),
        );
        if !resolve {
            return Ok(false);
        }
        lan.ipaddr = lan.ipv4().map(Into::into);
        lan.netmask = Some(LAN_NETMASK);
        cfg.sections[idx].set(&lan)?;
        report.note("network", "lan: netmask 255.255.255.0");
        report.reload.network = true;
    }
    if readdressed {
        if !resolve {
            return Ok(false);
        }
        lan.proto = InterfaceProto::STATIC;
        lan.ipaddr = Some(DEFAULT_LAN.into());
        lan.netmask = Some(LAN_NETMASK);
        lan.gateway = None;
        cfg.sections[idx].set(&lan)?;
        report.note("network", format!("lan: static {DEFAULT_LAN}/24"));
        report.reload.network = true;
    }
    let addr = lan.ipv4().expect("lan address asserted above");
    report.lan = Some(addr);

    if !on_bridge(&lan.device, &bridges) {
        let can_bridge = !lan.device.is_empty() && !devices.iter().any(|d| d == LAN_BRIDGE);
        report.conflict(
            "network",
            format!("the 'lan' interface sits directly on '{}'", lan.device),
            "the LAN on br-lan — network profiles are VLANs on that bridge",
            can_bridge.then(|| {
                format!(
                    "create a bridge '{LAN_BRIDGE}' over '{}' and attach 'lan' to it",
                    lan.device
                )
            }),
        );
        if !resolve || !can_bridge {
            return Ok(false);
        }
        let port = std::mem::replace(&mut lan.device, LAN_BRIDGE.into());
        let mut bridge = Section::new(arena, arena.alloc("device".to_string()), None);
        bridge.set_option("name", LAN_BRIDGE);
        bridge.set_option("type", "bridge");
        bridge.push_list("ports", &port);
        cfg.sections.insert(idx, bridge);
        let idx = idx + 1;
        cfg.sections[idx].set(&lan)?;
        report.note("network", format!("lan: bridged '{port}' as {LAN_BRIDGE}"));
        report.reload.network = true;
        return finish_network(cfgs, arena, idx, lan, &names, first_adopt, report).map(|()| true);
    }
    if !is_bridge_device(&lan.device, LAN_BRIDGE) {
        report.conflict(
            "network",
            format!("the 'lan' interface is on '{}'", lan.device),
            "the LAN on br-lan or a VLAN of it — IPv6 VPN return marking exempts br-lan",
            None,
        );
        return Ok(false);
    }
    finish_network(cfgs, arena, idx, lan, &names, first_adopt, report).map(|()| true)
}

fn finish_network<'a>(
    cfgs: &mut Configs<'a>,
    arena: &'a Arena,
    idx: usize,
    mut lan: NetworkInterface,
    names: &[String],
    first_adopt: bool,
    report: &mut AdoptReport,
) -> Result<(), Error> {
    let cfg = &mut cfgs["network"];
    // `lan::ipv6_set` clears it to turn IPv6 off.
    if first_adopt && lan.ip6assign.is_none() {
        lan.ip6assign = Some(super::LAN_IP6ASSIGN.into());
        cfg.sections[idx].set(&lan)?;
        report.note("network", "lan: ip6assign 60");
        report.reload.network = true;
    }

    assert_ula(cfg, arena, report)?;

    for iface in ["wan", "wan6"] {
        if !names.iter().any(|n| n == iface) {
            report.warn(format!(
                "no '{iface}' interface — the WAN page will have nothing to show"
            ));
        }
    }
    Ok(())
}

fn on_bridge(device: &str, bridges: &[String]) -> bool {
    bridges
        .iter()
        .any(|bridge| is_bridge_device(device, bridge))
}

fn is_bridge_device(device: &str, bridge: &str) -> bool {
    device == bridge
        || device
            .strip_prefix(bridge)
            .and_then(|rest| rest.strip_prefix('.'))
            .is_some_and(|vid| vid.parse::<u16>().is_ok())
}

/// The interface meant as the LAN; `None` when ambiguous.
fn lan_candidate(cfgs: &Configs<'_>, bridges: &[String]) -> Option<String> {
    let statics: Vec<(String, String)> = cfgs["network"]
        .sections
        .iter()
        .filter(|s| s.ty() == "interface" && s.name().as_deref() != Some("loopback"))
        .filter(|s| s.option("proto").as_deref() == Some("static"))
        .filter_map(|s| {
            Some((
                s.name()?.into_owned(),
                s.option("device")
                    .map(|d| d.into_owned())
                    .unwrap_or_default(),
            ))
        })
        .collect();
    let bridged: Vec<&String> = statics
        .iter()
        .filter(|(_, dev)| on_bridge(dev, bridges))
        .map(|(name, _)| name)
        .collect();
    match (bridged.as_slice(), statics.as_slice()) {
        ([one], _) => Some((*one).clone()),
        ([], [(one, _)]) => Some(one.clone()),
        _ => None,
    }
}

/// Returns the files besides `network` that changed.
fn rename_interface(cfgs: &mut Configs<'_>, from: &str, to: &str) -> Vec<&'static str> {
    for s in &mut cfgs["network"].sections {
        if s.ty() == "interface" && s.name().as_deref() == Some(from) {
            s.set_name(to);
        }
        if matches!(s.ty().as_ref(), "route" | "route6") {
            rename_word(s, "interface", from, to);
        }
    }
    let mut touched = Vec::new();
    let mut changed = false;
    for s in &mut cfgs["firewall"].sections {
        if s.ty() == "zone" {
            changed |= rename_word(s, "network", from, to);
        }
    }
    if changed {
        touched.push("firewall");
    }
    changed = false;
    for s in &mut cfgs["dhcp"].sections {
        if s.ty() == "dhcp" && s.option("interface").as_deref() == Some(from) {
            changed |= s.set_option("interface", to);
        }
    }
    if changed {
        touched.push("dhcp");
    }
    changed = false;
    if let Some(cfg) = cfgs.get_mut("wireless") {
        for s in &mut cfg.sections {
            if s.ty() != "wifi-iface" {
                continue;
            }
            changed |= rename_word(s, "network", from, to);
        }
    }
    if changed {
        touched.push("wireless");
    }
    touched
}

/// Keeps the value's spelling, `option` or `list`.
fn rename_word(section: &mut Section<'_>, name: &str, from: &str, to: &str) -> bool {
    let mut changed = section.map_list(name, |item| {
        Some(if item == from { to.into() } else { item.into() })
    });
    if let Some(value) = section.option(name).map(|v| v.into_owned()) {
        if value.split_whitespace().any(|word| word == from) {
            let renamed: Vec<&str> = value
                .split_whitespace()
                .map(|word| if word == from { to } else { word })
                .collect();
            changed |= section.set_option(name, renamed.join(" "));
        }
    }
    changed
}

fn rename_zone(cfg: &mut uciedit::Config<'_>, from: &str, to: &str) {
    for s in &mut cfg.sections {
        match s.ty().as_ref() {
            "zone" => {
                if s.option("name").as_deref() == Some(from) {
                    s.set_option("name", to);
                }
            }
            "rule" | "redirect" | "forwarding" | "nat" => {
                for option in ["src", "dest"] {
                    if s.option(option).as_deref() == Some(from) {
                        s.set_option(option, to);
                    }
                }
                rename_word(s, "reflection_zone", from, to);
            }
            _ => (),
        }
    }
}

/// An `auto` on a running router never resolves; `vpn_server` needs a real ULA.
fn assert_ula<'a>(
    cfg: &mut uciedit::Config<'a>,
    arena: &'a Arena,
    report: &mut AdoptReport,
) -> Result<(), Error> {
    let idx = cfg.sections.iter().position(|s| s.ty() == "globals");
    let current = idx.and_then(|i| cfg.sections[i].get_typed::<NetworkGlobals>().ok().flatten());
    let ok = current
        .as_ref()
        .and_then(|g| g.ula_prefix.as_deref())
        .is_some_and(|p| {
            p.split('/')
                .next()
                .and_then(|a| a.parse::<std::net::Ipv6Addr>().ok())
                .is_some_and(|a| a.octets()[0] & 0xfe == 0xfc)
        });
    if ok {
        return Ok(());
    }

    let mut bytes = [0u8; 5];
    rand::RngCore::fill_bytes(&mut rand::rng(), &mut bytes);
    let prefix = format!(
        "fd{:02x}:{:02x}{:02x}:{:02x}{:02x}::/48",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4]
    );
    let globals = NetworkGlobals {
        ula_prefix: Some(prefix),
    };
    match idx {
        Some(i) => cfg.sections[i].set(&globals)?,
        None => {
            let mut section = Section::new(arena, arena.alloc("globals".to_string()), None);
            section.set(&globals)?;
            section.set_name("globals");
            cfg.sections.push(section);
        }
    }
    report.note("network", "globals: generate an IPv6 ULA prefix");
    report.reload.network = true;
    Ok(())
}

const POOL_NEEDS: &str = "dnsmasq serving DHCP on the LAN — device discovery, reservations \
                          and profiles all depend on it";
/// OpenWrt's default LAN pool.
const STOCK_POOL: [(&str, &str); 3] = [("start", "100"), ("limit", "150"), ("leasetime", "12h")];
const IPV6_SEED: [(&str, &str); 3] = [
    ("ra", "server"),
    ("dhcpv6", "server"),
    ("ra_management", "1"),
];

/// `profiles` edits the first dnsmasq instance; IPv6 posture is read from `dhcp.lan`.
fn assert_dhcp<'a>(
    cfgs: &mut Configs<'a>,
    arena: &'a Arena,
    first_adopt: bool,
    resolve: bool,
    report: &mut AdoptReport,
) -> Result<(), Error> {
    let cfg = &mut cfgs["dhcp"];

    let mains: Vec<usize> = cfg
        .sections
        .iter()
        .enumerate()
        .filter(|(_, s)| s.ty() == "dnsmasq" && !s.name().is_some_and(|n| n.starts_with("dns_")))
        .map(|(i, _)| i)
        .collect();
    let main = match mains.as_slice() {
        [one] => *one,
        [] => {
            report.conflict(
                "dhcp",
                "no dnsmasq instance".into(),
                "one main dnsmasq instance — StartWRT manages DNS and DHCP through \
                 the router's dnsmasq",
                Some("create a dnsmasq instance with OpenWrt's defaults".into()),
            );
            if !resolve {
                return Ok(());
            }
            let mut section = Section::new(arena, arena.alloc("dnsmasq".to_string()), None);
            for (option, value) in [
                ("domainneeded", "1"),
                ("localise_queries", "1"),
                ("rebind_protection", "1"),
                ("rebind_localhost", "1"),
                ("local", "/lan/"),
                ("domain", "lan"),
                ("expandhosts", "1"),
                ("cachesize", "1000"),
                ("authoritative", "1"),
                ("readethers", "1"),
                ("leasefile", "/tmp/dhcp.leases"),
                ("localservice", "1"),
                ("ednspacket_max", "1232"),
            ] {
                section.set_option(option, value);
            }
            cfg.sections.insert(0, section);
            report.note("dhcp", "created a dnsmasq instance");
            report.reload.dnsmasq = true;
            0
        }
        [first, rest @ ..] => {
            let label = |i: &usize| {
                cfg.sections[*i]
                    .name()
                    .map(|n| n.into_owned())
                    .unwrap_or_else(|| "(anonymous)".into())
            };
            let others: Vec<String> = rest.iter().map(label).collect();
            report.conflict(
                "dhcp",
                format!("{} dnsmasq instances", mains.len()),
                "exactly one main dnsmasq instance — StartWRT cannot tell which one \
                 serves the LAN (per-profile instances are named dns_*)",
                Some(format!(
                    "keep '{}' and remove {}",
                    label(first),
                    others.join(", ")
                )),
            );
            if !resolve {
                return Ok(());
            }
            for i in rest.iter().rev() {
                cfg.sections.remove(*i);
            }
            report.note(
                "dhcp",
                format!("removed dnsmasq instance(s) {}", others.join(", ")),
            );
            report.reload.dnsmasq = true;
            *first
        }
    };

    let main_section = &mut cfg.sections[main];
    // Device discovery reads only /tmp/dhcp.leases*.
    if main_section
        .option("leasefile")
        .is_some_and(|f| !f.starts_with("/tmp/dhcp.leases"))
    {
        main_section.set_option("leasefile", "/tmp/dhcp.leases");
        report.note("dhcp", "dnsmasq: leasefile /tmp/dhcp.leases");
        report.reload.dnsmasq = true;
    }
    // StartWRT's DNS features all run through dnsmasq on :53.
    if main_section.option("port").as_deref() == Some("0") {
        report.conflict(
            "dhcp",
            "dnsmasq DNS is disabled (port 0)".into(),
            "dnsmasq answering DNS on the LAN",
            Some("re-enable dnsmasq's DNS listener (remove `port 0`)".into()),
        );
        if resolve {
            main_section.remove_option("port");
            report.note("dhcp", "dnsmasq: DNS listener re-enabled");
            report.reload.dnsmasq = true;
        }
    }

    let idx =
        match cfg
            .sections
            .iter()
            .position(|s| s.ty() == "dhcp" && s.name().as_deref() == Some("lan"))
        {
            Some(i) => i,
            None => {
                // Adopts the LAN's existing pool rather than adding a second one.
                match cfg.sections.iter().position(|s| {
                    s.ty() == "dhcp" && s.option("interface").as_deref() == Some("lan")
                }) {
                    Some(i) => {
                        cfg.sections[i].set_name("lan");
                        report.note("dhcp", "renamed the LAN pool section to 'lan'");
                        report.reload.dnsmasq = true;
                        i
                    }
                    None => {
                        report.conflict(
                            "dhcp",
                            "the LAN has no DHCP pool".into(),
                            POOL_NEEDS,
                            Some(
                                "create a LAN pool serving addresses .100 to .249 with \
                                 12-hour leases"
                                    .into(),
                            ),
                        );
                        if !resolve {
                            return Ok(());
                        }
                        let mut section =
                            Section::new(arena, arena.alloc("dhcp".to_string()), Some("lan"));
                        section.set_option("interface", "lan");
                        cfg.sections.push(section);
                        report.note("dhcp", "created the 'lan' pool section");
                        report.reload.dnsmasq = true;
                        cfg.sections.len() - 1
                    }
                }
            }
        };

    let section = &mut cfg.sections[idx];
    // `uciedit::openwrt::Dhcp` cannot read a pool without all three.
    for (option, value) in STOCK_POOL {
        if section.option(option).is_none() {
            section.set_option(option, value);
            report.note("dhcp", format!("lan: {option} {value}"));
            report.reload.dnsmasq = true;
        }
    }
    // `ignore 1` means another DHCP server owns the LAN.
    if section.option("ignore").as_deref() == Some("1") {
        report.conflict(
            "dhcp",
            "the LAN DHCP pool is disabled (ignore 1)".into(),
            POOL_NEEDS,
            Some("enable the LAN pool (remove `ignore 1`)".into()),
        );
        if resolve {
            section.remove_option("ignore");
            report.note("dhcp", "lan: DHCP pool enabled");
            report.reload.dnsmasq = true;
        }
    }

    let admin_dnsmasq = crate::profiles::dnsmasq_section_name(LAN_INTERFACE);
    if let Some(instance) = section
        .option("instance")
        .filter(|instance| !instance.is_empty() && instance.as_ref() != admin_dnsmasq.as_str())
    {
        report.conflict(
            "dhcp",
            format!("the LAN pool is bound to dnsmasq instance '{instance}'"),
            "the LAN pool available to StartWRT's Admin dnsmasq instance",
            Some("remove the pool's explicit dnsmasq instance binding".into()),
        );
        if resolve {
            section.remove_option("instance");
            report.note("dhcp", "removed the LAN pool's explicit instance binding");
            report.reload.dnsmasq = true;
        }
    }

    // Seeded once; the user may turn it off through `lan::ipv6_set`.
    if first_adopt {
        let replaced: Vec<String> = IPV6_SEED
            .iter()
            .filter_map(|(option, value)| {
                let found = section.option(option)?;
                (found != *value).then(|| format!("{option} '{found}'"))
            })
            .collect();
        if !replaced.is_empty() {
            report.conflict(
                "dhcp",
                format!(
                    "the LAN's IPv6 announcements are set to {}",
                    replaced.join(", ")
                ),
                "the router announcing IPv6 and serving DHCPv6 on the LAN itself, \
                 which StartWRT's IPv6 setting starts from",
                Some("set the LAN to `ra server`, `dhcpv6 server`, `ra_management 1`".into()),
            );
            if !resolve {
                return Ok(());
            }
        }
        let mut set = Vec::new();
        for (option, value) in IPV6_SEED {
            if section.set_option(option, value) {
                set.push(format!("{option} {value}"));
            }
        }
        if !set.is_empty() {
            report.note(
                "dhcp",
                format!(
                    "lan: the router serves IPv6 announcements and DHCPv6 ({})",
                    set.join(", ")
                ),
            );
            report.reload.odhcpd = true;
        }
    }
    Ok(())
}

/// `profiles::rewrite_firewall` needs a zone named `wan` and finds profile zones by network.
fn assert_firewall(
    cfgs: &mut Configs<'_>,
    first_adopt: bool,
    resolve: bool,
    wan_v4: &[Ipv4Addr],
    report: &mut AdoptReport,
) -> Result<(), Error> {
    let unrestricted_wan =
        crate::profiles::admin_allows_unrestricted_wan(&cfgs[super::STARTWRT_CONFIG])?;
    let cfg = &mut cfgs["firewall"];
    if firewall_defaults(cfg)
        .and_then(|defaults| defaults.option("auto_includes"))
        .is_some_and(|value| fw4_disabled(&value))
    {
        report.conflict(
            "firewall",
            "fw4 automatic includes are disabled".into(),
            "automatic firewall includes — fw4 must load StartWRT's rules",
            None,
        );
    }

    let mut has_wan_zone = false;
    let mut other_wan_zone: Option<String> = None;
    let mut lan_zone: Option<String> = None;
    for s in &cfg.sections {
        if s.ty() != "zone" {
            continue;
        }
        let name = s.option("name").map(|n| n.into_owned());
        let networks = s.words("network");
        if name.as_deref() == Some("wan") {
            has_wan_zone = true;
        } else if other_wan_zone.is_none() && networks.iter().any(|n| n == "wan" || n == "wan6") {
            other_wan_zone = name.clone();
        }
        if lan_zone.is_none() && networks.iter().any(|n| n == "lan") {
            lan_zone = name;
        }
    }

    if let (false, Some(from)) = (has_wan_zone, other_wan_zone) {
        report.conflict(
            "firewall",
            format!("the WAN's firewall zone is named '{from}'"),
            "a firewall zone named 'wan' — StartWRT's rules name it",
            Some(format!(
                "rename zone '{from}' to 'wan' and update the rules, forwardings and \
                 redirects that name it"
            )),
        );
        if !resolve {
            return Ok(());
        }
        rename_zone(cfg, &from, "wan");
        report.note("firewall", format!("renamed zone '{from}' to 'wan'"));
        has_wan_zone = true;
    }

    let created_zone = !has_wan_zone || lan_zone.is_none();
    if !has_wan_zone {
        cfg.append(
            &FirewallZone {
                name: "wan".into(),
                input: FirewallTarget::REJECT,
                output: FirewallTarget::ACCEPT,
                forward: FirewallTarget::REJECT,
                network: vec!["wan".into(), "wan6".into()],
                masq: Some(true),
                masq6: None,
                mtu_fix: Some(true),
            },
            None,
        )?;
        report.note("firewall", "created the 'wan' zone");
    }
    if lan_zone.is_none() {
        cfg.append(
            &FirewallZone {
                name: "lan".into(),
                input: FirewallTarget::ACCEPT,
                output: FirewallTarget::ACCEPT,
                forward: FirewallTarget::ACCEPT,
                network: vec!["lan".into()],
                masq: None,
                masq6: None,
                mtu_fix: None,
            },
            None,
        )?;
        report.note("firewall", "created the 'lan' zone");
        lan_zone = Some("lan".into());
    }

    if let Some(lan) = lan_zone {
        let before_egress = (!unrestricted_wan).then(|| cfg.dump_str());
        assert_lan_egress(
            cfg,
            &lan,
            first_adopt,
            created_zone,
            unrestricted_wan,
            resolve,
            report,
        )?;
        if let Some(before) = before_egress {
            assert_admin_policy(cfgs, &lan, wan_v4, &before, report)?;
        }
    }
    if report.touched("firewall") {
        report.reload.firewall = true;
    }
    Ok(())
}

/// Answers the profile writers' WAN address query.
#[derive(Clone)]
struct ProfileCtx(Vec<Ipv4Addr>);
impl rpc_toolkit::Context for ProfileCtx {}
impl crate::CtrlContext for ProfileCtx {
    fn uci_root(&self) -> std::path::PathBuf {
        "/etc/config".into()
    }
    fn effectful(&self) -> bool {
        false
    }
    fn wan_ipv4_addrs(&self) -> Vec<Ipv4Addr> {
        self.0.clone()
    }
}

fn assert_admin_policy(
    cfgs: &mut Configs<'_>,
    lan_zone: &str,
    wan_v4: &[Ipv4Addr],
    before_firewall: &str,
    report: &mut AdoptReport,
) -> Result<(), Error> {
    use crate::profiles::{sections_snapshot, WanAccess};
    let before_network = sections_snapshot(&cfgs["network"]);
    let profile =
        crate::profiles::rewrite_admin_egress(&ProfileCtx(wan_v4.to_vec()), cfgs, lan_zone)?;
    let via = match profile.outbound.as_str() {
        crate::profiles::DEFAULT_WAN_ZONE => "the WAN".to_string(),
        vpn => format!("VPN '{vpn}'"),
    };
    let access = match &profile.wan_access {
        WanAccess::None => "no WAN access".to_string(),
        WanAccess::All => format!("all destinations through {via}"),
        WanAccess::Whitelist(allowed) if allowed.is_empty() => {
            format!("no destinations through {via}")
        }
        WanAccess::Whitelist(allowed) => format!("only {} through {via}", allowed.join(", ")),
        WanAccess::Blacklist(blocked) if blocked.is_empty() => {
            format!("all destinations through {via}")
        }
        WanAccess::Blacklist(blocked) => {
            format!("all destinations but {} through {via}", blocked.join(", "))
        }
    };
    if cfgs["firewall"].dump_str() != before_firewall {
        report.note(
            "firewall",
            format!("the Admin profile's saved WAN Access applies to the LAN: {access}"),
        );
    }
    if sections_snapshot(&cfgs["network"]) != before_network {
        report.note(
            "network",
            format!("the Admin profile routes the LAN through {via}"),
        );
        report.reload.network = true;
    }
    Ok(())
}

const EGRESS_NEEDS: &str = "LAN traffic to the WAN governed by the Admin profile's WAN Access \
                            setting";

/// Stock forwarding requires unrestricted WAN access through the WAN zone.
fn assert_lan_egress(
    cfg: &mut uciedit::Config<'_>,
    lan: &str,
    first_adopt: bool,
    created_zone: bool,
    unrestricted_wan: bool,
    resolve: bool,
    report: &mut AdoptReport,
) -> Result<(), Error> {
    let owned = crate::profiles::wan_forwarding_name(LAN_INTERFACE);
    let prefix = crate::profiles::owned_prefix(LAN_INTERFACE);
    let unowned = |s: &Section<'_>, ty: &str| {
        s.ty() == ty
            && !s.name().is_some_and(|n| n.starts_with(&prefix))
            && !s.option("enabled").is_some_and(|v| fw4_disabled(&v))
            && s.option("src").is_some_and(|src| src == lan || src == "*")
            && s.option("dest")
                .is_some_and(|dest| dest == "wan" || dest == "*")
    };
    let mut has_owned = cfg
        .sections
        .iter()
        .any(|s| s.ty() == "forwarding" && s.name().as_deref() == Some(owned.as_str()));
    let mut forwardings: Vec<usize> = (0..cfg.sections.len())
        .filter(|i| unowned(&cfg.sections[*i], "forwarding"))
        .collect();
    let stock: Vec<usize> = forwardings
        .iter()
        .copied()
        .filter(|i| {
            let forward = &cfg.sections[*i];
            forward.name().is_none()
                && forward.option("src").as_deref() == Some(lan)
                && forward.option("dest").as_deref() == Some("wan")
                && ["enabled", "family", "name"]
                    .iter()
                    .all(|option| forward.option(option).is_none())
        })
        .collect();
    if let ([one], true) = (
        stock.as_slice(),
        first_adopt && unrestricted_wan && !has_owned,
    ) {
        cfg.sections[*one].set_name(&owned);
        report.note(
            "firewall",
            format!("the Admin profile manages {lan} → wan forwarding"),
        );
        has_owned = true;
        forwardings.retain(|i| i != one);
    }
    let rules = (0..cfg.sections.len()).filter(|i| {
        unowned(&cfg.sections[*i], "rule")
            && cfg.sections[*i]
                .option("target")
                .is_some_and(|t| t.eq_ignore_ascii_case("ACCEPT"))
    });
    let mut removed: Vec<(usize, String)> = forwardings
        .iter()
        .map(|&index| {
            let section = &cfg.sections[index];
            let label = match section.option("name").or_else(|| section.name()) {
                Some(name) => format!("forwarding '{name}'"),
                None => format!("an unnamed {lan} → wan forwarding"),
            };
            (index, label)
        })
        .collect();
    removed.extend(rules.map(|index| (index, rule_label(&cfg.sections[index]))));
    let add_forwarding = unrestricted_wan && !has_owned && (created_zone || !removed.is_empty());
    for (_, label) in &removed {
        let remedy = if add_forwarding {
            format!("remove {label}; add unrestricted {lan} → wan forwarding (IPv4 and IPv6)")
        } else {
            format!("remove {label}")
        };
        report.conflict(
            "firewall",
            format!("{label} lets {lan} traffic reach the WAN outside StartWRT's profiles"),
            EGRESS_NEEDS,
            Some(remedy),
        );
    }
    let default_forward = firewall_defaults(cfg)
        .and_then(|s| s.option("forward"))
        .is_some_and(|forward| forward.eq_ignore_ascii_case("ACCEPT"));
    if default_forward {
        report.conflict(
            "firewall",
            "the firewall forwards every connection between zones by default".into(),
            EGRESS_NEEDS,
            Some("set the firewall's default forward policy to REJECT, OpenWrt's default".into()),
        );
    }
    if !resolve && (default_forward || !removed.is_empty()) {
        return Ok(());
    }
    if default_forward {
        if let Some(defaults) = cfg.sections.iter_mut().find(|s| s.ty() == "defaults") {
            defaults.set_option("forward", "REJECT");
            report.note("firewall", "defaults: forward REJECT");
        }
    }
    removed.sort_unstable_by_key(|(index, _)| *index);
    for (index, label) in removed.into_iter().rev() {
        cfg.sections.remove(index);
        report.note("firewall", format!("removed {label}"));
    }
    if add_forwarding {
        cfg.append(
            &FirewallForwarding {
                src: lan.into(),
                dest: "wan".into(),
            },
            Some(&owned),
        )?;
        report.note(
            "firewall",
            format!("the Admin profile manages {lan} → wan forwarding"),
        );
    }
    Ok(())
}

/// Gives the LuCI proxy a reachable upstream in both install modes.
/// The package's prerm restores each option this touches.
pub(super) fn assert_luci_proxy(cfgs: &mut Configs<'_>, report: &mut AdoptReport) {
    let Some(section) = cfgs
        .get_mut("uhttpd")
        .and_then(|cfg| cfg.sections.iter_mut().find(|s| s.ty() == "uhttpd"))
    else {
        return;
    };
    use crate::luci_proxy::{UBUS_PREFIX, UPSTREAM_LISTENER};

    let mut changed = false;
    // uhttpd's init honours either spelling.
    for listeners in ["listen_http", "listen_https"] {
        changed |= section.option_to_list(listeners);
    }
    let upstream_port = UPSTREAM_LISTENER.port();
    let loopback = UPSTREAM_LISTENER.to_string();
    let wildcard4 = format!("0.0.0.0:{upstream_port}");
    let wildcard6 = format!("[::]:{upstream_port}");
    let bare_port = upstream_port.to_string();
    let listeners = section.list("listen_http");
    let has_listener = |wanted: &str| listeners.iter().any(|item| item.as_ref() == wanted);
    let wildcard_v4 = has_listener(&wildcard4) || has_listener(&bare_port);
    let wildcard_v6 = has_listener(&wildcard6) || has_listener(&bare_port);
    let mut seen = std::collections::HashSet::new();
    changed |= section.map_list("listen_http", |item| {
        let (host, port) = item.rsplit_once(':').unwrap_or(("", item));
        let listen = match (host.starts_with('['), port) {
            (true, "80") if !wildcard_v6 => format!("[::1]:{upstream_port}"),
            (false, "80") if !wildcard_v4 => loopback.clone(),
            (_, "80") => return None,
            _ => item.to_string(),
        };
        // uhttpd fails to start on a duplicate listener.
        seen.insert(listen.clone()).then_some(listen)
    });
    if !wildcard_v4 && !seen.contains(&loopback) {
        changed |= section.push_list("listen_http", &loopback);
    }
    // TLS is the daemon's (ssl.rs); uhttpd holding :443 would collide.
    let had_https = !section.list("listen_https").is_empty();
    changed |= section.map_list("listen_https", |_| None);
    changed |= section.remove_option("cert");
    changed |= section.remove_option("key");

    if section.set_option("ubus_prefix", UBUS_PREFIX) {
        report.note("uhttpd", format!("ubus_prefix {UBUS_PREFIX}"));
        changed = true;
    }

    if changed {
        report.note(
            "uhttpd",
            if had_https {
                format!("LuCI moved to port {upstream_port}; its HTTPS listener removed (StartWRT serves TLS)")
            } else {
                format!("LuCI is proxied through port {upstream_port}")
            },
        );
        report.reload.uhttpd = true;
    }

    let Some(cfg) = cfgs.get_mut("luci") else {
        return;
    };
    let Some(section) = cfg
        .sections
        .iter_mut()
        .find(|s| s.ty() == "core" && s.name().as_deref() == Some("main"))
    else {
        return;
    };
    let path = format!("{UBUS_PREFIX}/");
    if section.set_option("ubuspath", &path) {
        report.note("luci", format!("ubuspath {path}"));
    }
}

/// Bandwidth history reads one nlbwmon archive per day from a persistent directory.
fn assert_nlbwmon(cfgs: &mut Configs<'_>, report: &mut AdoptReport) {
    let Some(cfg) = cfgs.get_mut("nlbwmon") else {
        return;
    };
    let Some(section) = cfg.sections.iter_mut().find(|s| s.ty() == "nlbwmon") else {
        return;
    };
    let moved = section.option("database_directory").is_some_and(|d| {
        d != super::NLBWMON_DATA_DIR
            && std::fs::read_dir(&*d).is_ok_and(|mut entries| entries.next().is_some())
    });
    let mut changed = false;
    for (option, value) in [
        ("database_directory", super::NLBWMON_DATA_DIR),
        ("database_interval", "2017-01-01/1"),
        ("database_generations", "100"),
    ] {
        changed |= section.set_option(option, value);
    }
    // Additive: a user's extra local networks are theirs to keep.
    for block in PRIVATE_BLOCKS {
        changed |= section.push_list("local_network", block);
    }
    if changed {
        report.note("nlbwmon", "daily archives in a persistent directory");
    }
    if moved {
        report.warn(
            "nlbwmon's database directory changes — existing bandwidth history stays \
             where it was and is not shown"
                .into(),
        );
    }
}

/// StartWRT's port control serves UPnP and PCP on miniupnpd's ports.
fn assert_upnpd(cfgs: &mut Configs<'_>, resolve: bool, report: &mut AdoptReport) {
    let Some(cfg) = cfgs.get_mut("upnpd") else {
        return;
    };
    let Some(section) = cfg.sections.iter_mut().find(|s| s.ty() == "upnpd") else {
        return;
    };
    if section.option("enabled").as_deref() != Some("1") {
        return;
    }
    report.conflict(
        "upnpd",
        "miniupnpd is enabled".into(),
        "StartWRT's own UPnP and PCP service, which uses the same ports",
        Some(
            "disable miniupnpd — devices that open their own port forwards then need \
             Allow automatic port forwarding turned on in StartWRT"
                .into(),
        ),
    );
    if resolve {
        section.set_option("enabled", 0);
        report.note("upnpd", "miniupnpd disabled");
        report.reload.miniupnpd = true;
    }
}

/// First adoption relocates off switches only on single-interface LAN AP radios.
fn assert_wireless(cfgs: &mut Configs<'_>, first_adopt: bool, report: &mut AdoptReport) {
    let Some(cfg) = cfgs.get_mut("wireless") else {
        return;
    };
    let anonymous = cfg
        .sections
        .iter()
        .filter(|s| matches!(s.ty().as_ref(), "wifi-device" | "wifi-iface") && s.name().is_none())
        .count();
    if anonymous > 0 {
        report.warn(format!(
            "{anonymous} unnamed wireless section(s) — the Wi-Fi page cannot load them; \
             name each one (`uci rename wireless.@wifi-iface[0]=wifinet0`)"
        ));
    }
    if !first_adopt {
        return;
    }
    let switches: Vec<_> = cfg
        .sections
        .iter()
        .enumerate()
        .filter(|(_, section)| section.ty() == "wifi-device")
        .filter_map(|(radio_index, section)| {
            section.get::<WifiDevice>().ok()?;
            let radio = section.name()?;
            let mut ifaces = cfg.sections.iter().enumerate().filter(|(_, s)| {
                s.ty() == "wifi-iface" && s.option("device").as_deref() == Some(radio.as_ref())
            });
            let (iface_index, iface) = ifaces.next()?;
            let ap = iface.name()?;
            if ifaces.next().is_some()
                || iface.get::<WifiInterface>().ok()?.mode != WifiMode::AP
                || !matches!(iface.words("network").as_slice(), [network] if network == LAN_INTERFACE)
                || iface.option("disabled").and_then(|v| uciedit::uci_bool(&v)) != Some(true)
            {
                return None;
            }
            Some((radio_index, iface_index, radio.into_owned(), ap.into_owned()))
        })
        .collect();
    for (radio_index, iface_index, radio, ap) in switches {
        cfg.sections[radio_index].set_option("disabled", "1");
        cfg.sections[iface_index].remove_option("disabled");
        report.note(
            "wireless",
            format!("{radio}: stays off, with the off switch moved from '{ap}' to the radio"),
        );
    }
}

/// The admin ports Remote Access governs, with their names.
const WAN_ADMIN_PORTS: &[(u16, &str)] = &[(22, "SSH"), (80, "HTTP"), (443, "HTTPS")];

/// Asked once, at opt-in; a repair never re-asks.
fn assert_user_settings(
    cfgs: &mut Configs<'_>,
    resolve: bool,
    report: &mut AdoptReport,
) -> Result<(), Error> {
    assert_reservation_names(cfgs, resolve, report)?;
    assert_dhcp_scripts(cfgs, resolve, report);
    assert_forward_rules(cfgs, report);
    Ok(())
}

/// StartWRT clears any other name at every boot.
fn assert_reservation_names(
    cfgs: &mut Configs<'_>,
    resolve: bool,
    report: &mut AdoptReport,
) -> Result<(), Error> {
    let invalid: Vec<(String, String)> = cfgs["dhcp"]
        .sections
        .iter()
        .filter_map(|s| s.get_typed::<DhcpHost>().ok().flatten())
        .filter_map(|host| {
            let name = host.name.filter(|name| !name.is_empty())?;
            crate::devices::validate_device_name(&name)
                .is_err()
                .then(|| (host.mac.to_uppercase(), name))
        })
        .collect();
    if invalid.is_empty() {
        return Ok(());
    }
    for (mac, name) in &invalid {
        report.conflict(
            "dhcp",
            format!("the reservation for {mac} is named '{name}'"),
            "reservation names StartWRT can use as device names: letters, digits and hyphens",
            Some(
                "clear the name — the device keeps its reserved address but no longer \
                 resolves by that name"
                    .into(),
            ),
        );
    }
    if resolve {
        for cleared in crate::devices::clear_unservable_host_names(cfgs)? {
            report.note("dhcp", format!("cleared the reservation name {cleared}"));
        }
        report.reload.dnsmasq = true;
    }
    Ok(())
}

fn assert_dhcp_scripts(cfgs: &mut Configs<'_>, resolve: bool, report: &mut AdoptReport) {
    for section in &mut cfgs["dhcp"].sections {
        if section.ty() != "dnsmasq" {
            continue;
        }
        let Some(script) = section.option("dhcpscript").map(|s| s.into_owned()) else {
            continue;
        };
        if script == crate::device_ident::FINGERPRINT_SCRIPT_PATH {
            continue;
        }
        report.conflict(
            "dhcp",
            format!("dnsmasq runs '{script}' on DHCP events"),
            "dnsmasq's one DHCP event script, which StartWRT uses to identify devices",
            Some(format!(
                "remove '{script}' — StartWRT installs its own script there"
            )),
        );
        if resolve {
            section.remove_option("dhcpscript");
            report.note("dhcp", format!("removed the DHCP event script '{script}'"));
            report.reload.dnsmasq = true;
        }
    }
}

fn firewall_defaults<'a, 'uci>(cfg: &'a uciedit::Config<'uci>) -> Option<&'a Section<'uci>> {
    cfg.sections.iter().find(|s| s.ty() == "defaults")
}

fn fw4_disabled(value: &str) -> bool {
    matches!(value, "0" | "off" | "false" | "no")
}

/// Reports unmanaged WAN admin access on every adopt.
fn assert_wan_access(cfgs: &mut Configs<'_>, resolve: bool, report: &mut AdoptReport) {
    const NEEDS: &str = "WAN access to the router through StartWRT's Remote Access setting, \
                         which starts at Never";
    let cfg = &mut cfgs["firewall"];
    let default_input = firewall_defaults(cfg).and_then(|s| s.option("input"));
    let mut removed = Vec::new();
    for (index, section) in cfg.sections.iter().enumerate() {
        if section.ty() != "rule"
            || section.option("enabled").is_some_and(|v| fw4_disabled(&v))
            || section.option("dest").is_some()
            || !matches!(section.option("src").as_deref(), Some("wan" | "*"))
            || !section
                .option("target")
                .is_some_and(|t| t.eq_ignore_ascii_case("ACCEPT"))
            || section
                .option("name")
                .is_some_and(|n| n.starts_with(crate::system::REMOTE_RULE_PREFIX))
        {
            continue;
        }
        let admitted = admin_ports(section);
        if admitted.is_empty() {
            continue;
        }
        let label = rule_label(section);
        report.conflict(
            "firewall",
            format!("{label} admits {} from the WAN", admitted.join(", ")),
            NEEDS,
            Some(format!(
                "remove {label} — set Remote Access in StartWRT to reach the router from the WAN"
            )),
        );
        removed.push((index, label));
    }
    let mut open_zone = None;
    for (index, section) in cfg.sections.iter().enumerate() {
        if section.ty() == "zone"
            && section.option("name").as_deref() == Some("wan")
            && section
                .option("input")
                .as_deref()
                .or(default_input.as_deref())
                .is_some_and(|input| input.eq_ignore_ascii_case("ACCEPT"))
        {
            report.conflict(
                "firewall",
                "the 'wan' zone accepts every connection to the router".into(),
                NEEDS,
                Some("set the 'wan' zone's input to REJECT, OpenWrt's default".into()),
            );
            open_zone = Some(index);
        }
    }
    if !resolve {
        return;
    }
    if let Some(index) = open_zone {
        cfg.sections[index].set_option("input", "REJECT");
        report.note("firewall", "wan zone: input REJECT");
        report.reload.firewall = true;
    }
    for (index, label) in removed.into_iter().rev() {
        cfg.sections.remove(index);
        report.note("firewall", format!("removed {label}"));
        report.reload.firewall = true;
    }
}

/// StartWRT accepts port-forwarded connections ahead of every forward rule.
fn assert_forward_rules(cfgs: &Configs<'_>, report: &mut AdoptReport) {
    let admin = crate::profiles::owned_prefix(LAN_INTERFACE);
    for section in &cfgs["firewall"].sections {
        if section.ty() != "rule"
            || section.name().is_some_and(|name| name.starts_with(&admin))
            || section.option("enabled").is_some_and(|v| fw4_disabled(&v))
            || section.option("dest").is_none()
            || section.option("src").is_none()
            || !section
                .option("target")
                .is_some_and(|t| t.eq_ignore_ascii_case("REJECT") || t.eq_ignore_ascii_case("DROP"))
        {
            continue;
        }
        let label = rule_label(section);
        report.conflict(
            "firewall",
            format!("{label} blocks forwarded traffic"),
            "StartWRT accepts every connection that arrives through a port forward before \
             the firewall's forward rules",
            Some(format!(
                "keep {label} — it no longer applies to connections that arrive through a \
                 port forward"
            )),
        );
    }
}

fn rule_label(section: &Section<'_>) -> String {
    match section.option("name").or_else(|| section.name()) {
        Some(name) => format!("rule '{name}'"),
        None => "an unnamed rule".into(),
    }
}

/// The admin ports a rule admits over TCP. An unset port list admits all of them.
fn admin_ports(section: &Section<'_>) -> Vec<String> {
    let words = |option: &str| -> Vec<String> {
        section
            .option(option)
            .map(|v| v.split([' ', ',']).map(str::to_string).collect::<Vec<_>>())
            .unwrap_or_default()
            .into_iter()
            .chain(section.list(option).into_iter().map(|v| v.into_owned()))
            .filter(|w| !w.is_empty())
            .collect()
    };
    let proto = words("proto");
    let tcp = proto.is_empty()
        || proto.iter().any(|p| {
            matches!(
                p.to_ascii_lowercase().as_str(),
                "tcp" | "tcpudp" | "all" | "any" | "*" | "6"
            )
        });
    if !tcp {
        return Vec::new();
    }
    let ports = words("dest_port");
    let (excluded, included): (Vec<_>, Vec<_>) =
        ports.iter().partition(|word| word.starts_with('!'));
    let covers = |port: u16| {
        let contains = |word: &str| {
            crate::port_control::parse_port_range(word)
                .is_some_and(|(low, high)| (low..=high).contains(&port))
        };
        (included.is_empty() || included.iter().any(|word| contains(word)))
            && !excluded.iter().any(|word| contains(word[1..].trim()))
    };
    WAN_ADMIN_PORTS
        .iter()
        .filter(|(port, _)| covers(*port))
        .map(|(port, name)| format!("{name} ({port})"))
        .collect()
}
