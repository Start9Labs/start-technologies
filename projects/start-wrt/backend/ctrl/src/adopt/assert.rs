//! The audited set of things StartWRT requires of `/etc/config`, and nothing
//! else.
//!
//! Adopt used to install StartWRT's own copies of eight config files over the
//! router's. That cost the operator their hostname, timezone, firewall rules,
//! DHCP pool, SSH and LuCI settings — and bought nothing: the daemon never
//! reads `dropbear`, `luci`, `nlbwmon`, `rpcd` or `uhttpd` at all, and reads
//! `system` only for `@system[0].{zonename,hostname}`. What it genuinely needs
//! is the short structural list below, each row traceable to the code that
//! breaks without it.
//!
//! Two rules hold everything together:
//!
//! - **Assert, never transplant.** Every mutation here names one option or one
//!   section. `uciedit`'s writes are surgical, so anything StartWRT doesn't
//!   name survives byte-for-byte — comments included.
//! - **Every adopt, not just the first.** The set is small and idempotent, so
//!   re-running it is free and repairs a router whose config came back from a
//!   stock `sysupgrade` without StartWRT's sections. `first_adopt` gates only
//!   the IPv6 posture seed, which the user may legitimately turn off later.

use uciedit::openwrt::{
    FirewallForwarding, FirewallTarget, FirewallZone, InterfaceProto, NetworkGlobals,
    NetworkInterface,
};
use uciedit::{Arena, Configs, Section};

use super::{AdoptReport, LAN_NETMASK};
use crate::prelude::*;

/// Config files the assertions read. `Configs` indexing panics on a name that
/// wasn't read, so this list and the reads must stay together.
pub const ASSERTED: &[&str] = &["network", "dhcp", "firewall", "uhttpd", "luci", "nlbwmon"];

/// Where LuCI moves so the daemon can own :80. Hardcoded in `luci_proxy`.
const LUCI_PORT: u16 = 8080;
/// RFC1918 blocks nlbwmon must count as local rather than as WAN usage.
const PRIVATE_BLOCKS: &[&str] = &["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"];

fn invalid(msg: String) -> Error {
    Error::new(eyre!("{msg}"), ErrorKind::InvalidRequest)
}

/// Assert every requirement across the parsed config set.
///
/// Returns `Err` — leaving the caller to abandon the whole transaction, so
/// nothing is written — when the router's layout is one StartWRT cannot manage.
/// Those errors carry the remedy, not just the diagnosis.
pub fn assert_all<'a>(
    cfgs: &mut Configs<'a>,
    arena: &'a Arena,
    first_adopt: bool,
    report: &mut AdoptReport,
) -> Result<(), Error> {
    assert_network(cfgs, arena, report)?;
    assert_dhcp(cfgs, arena, first_adopt, report)?;
    assert_firewall(cfgs, report)?;
    let ubus_prefix = assert_uhttpd(cfgs, report);
    assert_luci(cfgs, ubus_prefix.as_deref(), report);
    assert_nlbwmon(cfgs, report);
    Ok(())
}

// ---------------------------------------------------------------------------
// network
// ---------------------------------------------------------------------------

/// The `lan` interface is StartWRT's identity: `lan.rs` and `profiles.rs` look
/// it up by that literal name, and the admin profile is defined as it. Its
/// address, though, is the **user's** — a router already on 192.168.1.1 keeps
/// it, so adoption doesn't drop the operator's session.
fn assert_network<'a>(
    cfgs: &mut Configs<'a>,
    arena: &'a Arena,
    report: &mut AdoptReport,
) -> Result<(), Error> {
    let cfg = &mut cfgs["network"];

    let mut names = Vec::new();
    let mut lan_idx = None;
    let mut has_bridge = false;
    for (i, s) in cfg.sections.iter().enumerate() {
        match s.ty().as_ref() {
            "interface" => {
                let name = s.name().map(|n| n.into_owned());
                if name.as_deref() == Some("lan") {
                    lan_idx = Some(i);
                }
                names.extend(name);
            }
            "device" => has_bridge |= s.option("type").as_deref() == Some("bridge"),
            _ => (),
        }
    }

    let Some(idx) = lan_idx else {
        return Err(invalid(format!(
            "no interface named 'lan' in /etc/config/network (found: {}). StartWRT \
             manages the LAN through a section with that name — rename yours with \
             `uci rename network.<yours>=lan; uci commit network` and re-run \
             `startwrt-cli adopt`.",
            if names.is_empty() {
                "none".into()
            } else {
                names.join(", ")
            }
        )));
    };

    let section = &mut cfg.sections[idx];
    let mut lan: NetworkInterface = section.get()?;

    if lan.proto != InterfaceProto::STATIC {
        return Err(invalid(format!(
            "the 'lan' interface is proto '{}'. StartWRT runs DHCP, DNS and the \
             firewall for the LAN, so it needs a static LAN address — a dumb-AP \
             deployment is not supported.",
            lan.proto
        )));
    }
    let Some(addr) = lan.ipaddr else {
        return Err(invalid(
            "the 'lan' interface has no ipaddr. Set a static RFC1918 /24 address \
             on it and re-run `startwrt-cli adopt`."
                .into(),
        ));
    };
    if !addr.is_private() {
        return Err(invalid(format!(
            "LAN address {addr} is outside the supported private ranges \
             (10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16)."
        )));
    }
    if lan.netmask != Some(LAN_NETMASK) {
        return Err(invalid(format!(
            "LAN netmask is {}, and StartWRT requires {LAN_NETMASK} (a /24) — \
             network profiles are derived as /24s inside the LAN's /16. Change \
             the LAN to a /24 and re-run `startwrt-cli adopt`.",
            lan.netmask
                .map(|m| m.to_string())
                .unwrap_or_else(|| "unset".into())
        )));
    }
    report.lan = Some(addr);

    // Prefix delegation to the LAN and to profile interfaces; only seeded,
    // never re-asserted — `lan::ipv6_set` owns it afterwards.
    if lan.ip6assign.is_none() {
        lan.ip6assign = Some(super::LAN_IP6ASSIGN.into());
        section.set(&lan)?;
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
    if !has_bridge {
        report.warn("no bridge device on this router — LAN profiles need one".into());
    }
    Ok(())
}

/// `vpn_server` refuses to assign a peer an IPv6 address unless the device has
/// a real ULA. `auto` is a firstboot placeholder OpenWrt's own uci-default
/// resolves; on an already-running router that hook has been and gone, so an
/// `auto` still sitting here means we have to generate one.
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
        ula_prefix: Some(prefix.clone()),
    };
    match idx {
        Some(i) => cfg.sections[i].set(&globals)?,
        None => {
            let mut section = Section::new(arena, arena.alloc("globals".to_string()), None);
            section.set(&globals)?;
            section.set_name(Some("globals"));
            cfg.sections.push(section);
        }
    }
    report.note("network", format!("globals: ula_prefix {prefix}"));
    report.reload.network = true;
    Ok(())
}

// ---------------------------------------------------------------------------
// dhcp
// ---------------------------------------------------------------------------

/// Two things matter here. `profiles` injects `notinterface` into *the* main
/// dnsmasq instance (first match wins), and `lan.rs`/`profiles.rs` read the
/// LAN's IPv6 posture from a `config dhcp` section literally named `lan` —
/// whose absence reads as "IPv6 off" for every profile and VPN server.
fn assert_dhcp<'a>(
    cfgs: &mut Configs<'a>,
    arena: &'a Arena,
    first_adopt: bool,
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
    match mains.len() {
        1 => {
            let main = &mut cfg.sections[mains[0]];
            // Device discovery enumerates /tmp/dhcp.leases* — a lease file
            // anywhere else is invisible to it.
            if main
                .option("leasefile")
                .is_some_and(|f| !f.starts_with("/tmp/dhcp.leases"))
            {
                main.set_option("leasefile", "/tmp/dhcp.leases");
                report.note("dhcp", "dnsmasq: leasefile /tmp/dhcp.leases");
                report.reload.dnsmasq = true;
            }
        }
        0 => {
            return Err(invalid(
                "no dnsmasq instance in /etc/config/dhcp. StartWRT manages DNS \
                 through the router's main dnsmasq — install/restore it and \
                 re-run `startwrt-cli adopt`."
                    .into(),
            ))
        }
        n => {
            return Err(invalid(format!(
                "{n} dnsmasq instances in /etc/config/dhcp. StartWRT cannot tell \
                 which one serves the LAN — leave one main instance (per-profile \
                 instances are named dns_*) and re-run `startwrt-cli adopt`."
            )))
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
                // A stock router may serve the LAN from a differently-named (or
                // anonymous) section; adopt the existing one rather than creating
                // a second pool for the same interface.
                match cfg.sections.iter().position(|s| {
                    s.ty() == "dhcp" && s.option("interface").as_deref() == Some("lan")
                }) {
                    Some(i) => {
                        cfg.sections[i].set_name(Some("lan"));
                        report.note("dhcp", "renamed the LAN pool section to 'lan'");
                        report.reload.dnsmasq = true;
                        i
                    }
                    None => {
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

    // StartWRT's IPv6 story (per-device GUAs, IPv6 published ports) needs the
    // router doing RA + DHCPv6 on the LAN. Seeded once: `lan::ipv6_set` lets
    // the user turn it off afterwards, and re-asserting would undo that.
    if first_adopt {
        let section = &mut cfg.sections[idx];
        let mut changed = false;
        for (option, value) in [
            ("ra", "server"),
            ("dhcpv6", "server"),
            ("ra_management", "1"),
        ] {
            changed |= section.set_option(option, value);
        }
        if changed {
            report.note("dhcp", "lan: RA + DHCPv6 enabled");
            report.reload.odhcpd = true;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// firewall
// ---------------------------------------------------------------------------

/// `profiles::rewrite_firewall` fails outright without a zone named `wan`, and
/// resolves a profile's own zone by network membership. Those two facts are the
/// whole requirement — every rule StartWRT needs it writes itself, so the
/// router's existing zones, rules and policies are left alone.
fn assert_firewall(cfgs: &mut Configs<'_>, report: &mut AdoptReport) -> Result<(), Error> {
    let cfg = &mut cfgs["firewall"];

    let mut has_wan_zone = false;
    let mut lan_zone: Option<String> = None;
    for s in &cfg.sections {
        if s.ty() != "zone" {
            continue;
        }
        let name = s.option("name").map(|n| n.into_owned());
        if name.as_deref() == Some("wan") {
            has_wan_zone = true;
        }
        if lan_zone.is_none() && s.list("network").iter().any(|n| n == "lan") {
            lan_zone = name;
        }
    }

    let mut created = None;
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
        created = Some("wan");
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
        created = Some("lan");
        lan_zone = Some("lan".into());
    }

    // Only when we invented a zone: if both already existed, whether the LAN
    // reaches the internet is the operator's policy, not ours to assert.
    if let (Some(_), Some(lan)) = (created, lan_zone) {
        let exists = cfg.sections.iter().any(|s| {
            s.ty() == "forwarding"
                && s.option("src").as_deref() == Some(lan.as_str())
                && s.option("dest").as_deref() == Some("wan")
        });
        if !exists {
            cfg.append(
                &FirewallForwarding {
                    src: lan.clone(),
                    dest: "wan".into(),
                },
                None,
            )?;
            report.note("firewall", format!("created forwarding {lan} → wan"));
        }
    }
    if !report.changes.iter().any(|c| c.file == "firewall") {
        return Ok(());
    }
    report.reload.firewall = true;
    Ok(())
}

// ---------------------------------------------------------------------------
// uhttpd / luci
// ---------------------------------------------------------------------------

/// The daemon binds :80 and :443 and reverse-proxies LuCI on 127.0.0.1:8080.
/// That port move is the entire uhttpd requirement — none of uhttpd's config is
/// ever read by StartWRT. Returns the ubus prefix LuCI must be told about.
fn assert_uhttpd(cfgs: &mut Configs<'_>, report: &mut AdoptReport) -> Option<String> {
    let cfg = cfgs.get_mut("uhttpd")?;
    let section = cfg.sections.iter_mut().find(|s| s.ty() == "uhttpd")?;

    let mut changed = false;
    changed |= section.map_list("listen_http", |item| {
        Some(match item.rsplit_once(':') {
            Some((host, "80")) => format!("{host}:{LUCI_PORT}"),
            None if item == "80" => LUCI_PORT.to_string(),
            _ => item.to_string(),
        })
    });
    // TLS is the daemon's (ssl.rs); uhttpd holding :443 would collide.
    changed |= section.map_list("listen_https", |_| None);
    changed |= section.remove_option("cert");
    changed |= section.remove_option("key");
    // The proxy forwards the original Host, which for remote access is a public
    // name — uhttpd's rebinding filter would reject it.
    changed |= section.set_option("rfc1918_filter", 0);

    let ubus_prefix = match section.option("ubus_prefix") {
        Some(p) => p.into_owned(),
        None => {
            section.set_option("ubus_prefix", "/ubus");
            changed = true;
            "/ubus".to_string()
        }
    };

    if changed {
        report.note("uhttpd", format!("LuCI moved to port {LUCI_PORT}"));
        report.reload.uhttpd = true;
    }
    Some(ubus_prefix)
}

/// LuCI itself is untouched except for the one value that has to agree with the
/// proxy. Absent config means LuCI isn't installed — nothing to do, and nothing
/// to create.
fn assert_luci(cfgs: &mut Configs<'_>, ubus_prefix: Option<&str>, report: &mut AdoptReport) {
    let Some(prefix) = ubus_prefix else { return };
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
    let want = if prefix.ends_with('/') {
        prefix.to_string()
    } else {
        format!("{prefix}/")
    };
    if section.set_option("ubuspath", &want) {
        report.note("luci", format!("ubuspath {want}"));
    }
}

// ---------------------------------------------------------------------------
// nlbwmon
// ---------------------------------------------------------------------------

/// The per-device bandwidth history reads nlbwmon's archives as one file per
/// day out of a directory that has to survive a reboot, so these four values
/// are load-bearing even though the daemon never parses this config.
fn assert_nlbwmon(cfgs: &mut Configs<'_>, report: &mut AdoptReport) {
    let Some(cfg) = cfgs.get_mut("nlbwmon") else {
        return;
    };
    let Some(section) = cfg.sections.iter_mut().find(|s| s.ty() == "nlbwmon") else {
        return;
    };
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
}
