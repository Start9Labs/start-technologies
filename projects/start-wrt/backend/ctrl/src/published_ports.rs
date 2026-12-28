use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use imbl_value::Value;
use ipnet::IpNet;
use rpc_toolkit::{from_fn_async_local, HandlerExt as _, ParentHandler};
use serde::{Deserialize, Serialize};
use uciedit::openwrt::{
    DhcpHost, FirewallForwarding, FirewallRedirect, FirewallRule, FirewallTarget, FirewallZone,
    InterfaceProto, NetworkInterface,
};
use uciedit::{dump_all, parse_all, Arena, Configs};

use crate::devices::{self, Device, DeviceStatus};
use crate::error::ErrorKind;
use crate::invoke::Invoke;
use crate::prelude::*;
use crate::profiles::Lookup;
use crate::reservations::{self, ProfileNetwork};
use crate::utils::{DeserializeStdin, HandlerExtSerde};
use crate::{CliContext, CtrlContext, Error, ServerContext};

pub fn published_ports<C: CtrlContext>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "list",
            from_fn_async_local(list)
                .with_display_serializable()
                .with_call_remote::<CliContext>(),
        )
        .subcommand("set", from_fn_async_local(set::<C>).no_display())
        .subcommand(
            "reconcile",
            // Forwarded to the daemon: reconcile depends on the ipv6_tracker's
            // live in-memory history, which a one-shot CLI process (the wan6
            // hotplug hook) does not have — it would see only the disk
            // snapshot, stale by up to PERSIST_MIN_INTERVAL_SECS or absent on
            // first boot, and reconcile against a fiction.
            from_fn_async_local(reconcile)
                .no_display()
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "auto-list",
            from_fn_async_local(crate::port_control::auto_list)
                .with_display_serializable()
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "wan-changed",
            // Live SNI routes exist only in daemon memory.
            from_fn_async_local(crate::port_control::wan_changed)
                .no_display()
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "sync-hairpin",
            from_fn_async_local(sync_hairpin_cmd::<C>).no_display(),
        )
}

/// Uppercase MACs referenced by `pp_*_v6` rules, kept current by [`set`] and
/// [`reconcile`] so the `ipv6_tracker` can cheaply skip neighbor churn from
/// devices no rule targets (every guest that joins the network would otherwise
/// schedule a reconcile). `None` until first populated — treated as "any MAC
/// may be relevant" so nothing is missed before the startup reconcile runs.
static V6_RULE_MACS: std::sync::RwLock<Option<HashSet<String>>> = std::sync::RwLock::new(None);

fn note_v6_rule_macs(macs: HashSet<String>) {
    if let Ok(mut guard) = V6_RULE_MACS.write() {
        *guard = Some(macs);
    }
}

/// Whether a tracker event for `mac` (uppercase) could affect a `pp_*_v6`
/// rule, i.e. is worth scheduling a reconcile for.
pub(crate) fn may_affect_v6_rules(mac: &str) -> bool {
    match V6_RULE_MACS.read() {
        Ok(guard) => guard.as_ref().is_none_or(|macs| macs.contains(mac)),
        Err(_) => true,
    }
}

// ── Types ──────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, visit_rs::VisitVariants)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Tcp,
    Udp,
    #[serde(rename = "tcp+udp")]
    TcpUdp,
}
rpc_toolkit::reflect_ts!(Protocol);

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitVariants)]
#[serde(rename_all = "lowercase")]
pub enum PublishedPortStatus {
    Active,
    Partial,
    Paused,
    /// Forwards into a profile the device is not on.
    Inactive,
    Error,
    Disabled,
}
rpc_toolkit::reflect_ts!(PublishedPortStatus);

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct PublishedPort {
    pub id: String,
    pub enabled: bool,
    pub label: String,
    pub device_mac: String,
    pub ports: String,
    pub protocol: Protocol,
    pub ipv4: bool,
    pub ipv6: bool,
    pub ipv4_public_port: Option<String>,
    pub source: String,
    /// Whether WAN collision confirmation remains active.
    pub override_wan_ports: bool,
    pub status: PublishedPortStatus,
    pub status_reason: Option<String>,
    pub device_name: Option<String>,
    pub device_ipv4: Option<String>,
    pub device_ipv6: Option<String>,
}
rpc_toolkit::reflect_ts!(PublishedPort);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct PublishedPortInput {
    pub id: String,
    pub enabled: bool,
    pub label: String,
    pub device_mac: String,
    pub ports: String,
    pub protocol: Protocol,
    pub ipv4: bool,
    pub ipv6: bool,
    pub ipv4_public_port: Option<String>,
    pub source: String,
    /// Confirms an enabled IPv4 WAN collision.
    #[serde(default)]
    pub override_wan_ports: bool,
}
rpc_toolkit::reflect_ts!(PublishedPortInput);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct PublishedPortsSetRequest {
    pub ports: Vec<PublishedPortInput>,
}
rpc_toolkit::reflect_ts!(PublishedPortsSetRequest);

/// An enabled IPv4 forward overlapping a router- or SNI-owned WAN port.
#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct WanPortCollision {
    pub id: String,
    pub label: String,
    pub router_service_ports: Vec<String>,
    pub hostname_route_ports: Vec<SniPortUse>,
}
rpc_toolkit::reflect_ts!(WanPortCollision);

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct SniPortUse {
    pub ports: String,
    pub hostnames: Vec<String>,
    pub devices: Vec<String>,
}
rpc_toolkit::reflect_ts!(SniPortUse);

/// [`set`] response. A non-empty collision list means nothing was applied —
/// the caller confirms and re-saves; empty means the request was applied.
#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct PublishedPortsSetResult {
    pub pending_wan_port_collisions: Vec<WanPortCollision>,
}
rpc_toolkit::reflect_ts!(PublishedPortsSetResult);

/// A device that keeps a reservation or published port for the profile it is
/// leaving. They apply again when it returns.
#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct DeviceLeavingProfile {
    pub mac: String,
    pub name: Option<String>,
    pub profile: String,
}
rpc_toolkit::reflect_ts!(DeviceLeavingProfile);

/// Of `leaving` (uppercase MAC → the profile it leaves), the devices with a
/// reservation or published port in that profile. `cfgs` must contain "dhcp",
/// "firewall", "network", and "startwrt".
pub(crate) fn devices_leaving_profile(
    cfgs: &Configs,
    lookup: &Lookup,
    leaving: &HashMap<String, String>,
    names: &HashMap<String, String>,
) -> Vec<DeviceLeavingProfile> {
    let networks = reservations::profile_networks(cfgs, lookup);
    let zones = zone_profiles(cfgs, lookup);
    let reserved = reservations::reservations_by_mac(&cfgs["dhcp"]);
    let ports = raw_ports(cfgs);
    let mut out: Vec<DeviceLeavingProfile> = leaving
        .iter()
        .filter(|(mac, profile)| {
            let in_profile = |p: Option<&str>| p.is_some_and(|p| p == profile.as_str());
            reserved.get(*mac).is_some_and(|ips| {
                ips.iter().any(|ip| {
                    in_profile(reservations::profile_of(&networks, *ip).map(|p| p.name.as_str()))
                })
            }) || ports.iter().any(|port| {
                port.device_mac.eq_ignore_ascii_case(mac)
                    && in_profile(port_profile(port, &networks, &zones))
            })
        })
        .map(|(mac, profile)| DeviceLeavingProfile {
            mac: mac.clone(),
            name: names.get(mac).cloned(),
            profile: profile.clone(),
        })
        .collect();
    out.sort_by(|a, b| a.mac.cmp(&b.mac));
    out
}

/// A published port deleted with the profile it forwards into.
#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct DeletedPublishedPort {
    pub id: String,
    pub label: String,
    pub mac: String,
    pub name: Option<String>,
}
rpc_toolkit::reflect_ts!(DeletedPublishedPort);

/// Deletes the published ports forwarding into `profile`, returned in label
/// order. `cfgs` must contain "firewall", "network", and "startwrt", with the
/// profile still in them.
pub(crate) fn remove_profile_ports(
    cfgs: &mut Configs,
    lookup: &Lookup,
    profile: &str,
) -> Vec<DeletedPublishedPort> {
    let networks = reservations::profile_networks(cfgs, lookup);
    let zones = zone_profiles(cfgs, lookup);
    let removed: BTreeMap<String, DeletedPublishedPort> = raw_ports(cfgs)
        .into_iter()
        .filter(|port| port_profile(port, &networks, &zones) == Some(profile))
        .map(|port| {
            let deleted = DeletedPublishedPort {
                id: port.id.clone(),
                label: port.label,
                mac: port.device_mac.to_uppercase(),
                name: None,
            };
            (port.id, deleted)
        })
        .collect();
    cfgs["firewall"]
        .sections
        .retain(|section| !pp_section_id(section).is_some_and(|id| removed.contains_key(&id)));
    let mut removed: Vec<DeletedPublishedPort> = removed.into_values().collect();
    removed.sort_by(|a, b| a.label.cmp(&b.label).then_with(|| a.id.cmp(&b.id)));
    removed
}

/// The id of the published port a firewall section belongs to.
fn pp_section_id(section: &uciedit::Section<'_>) -> Option<String> {
    if let Ok(redirect) = section.get::<FirewallRedirect>() {
        if redirect.target == "DNAT" && redirect._pp_id.is_some() {
            return redirect._pp_id;
        }
    }
    if let Ok(rule) = section.get::<FirewallRule>() {
        if is_pp_v6_rule(&rule) {
            return rule._pp_id;
        }
    }
    let name = section.name()?;
    let id = name.strip_prefix("pp_")?;
    Some(id.strip_suffix("_v6").unwrap_or(id).to_string())
}

/// Firewall zone → the profile whose interface it holds. `cfgs` must contain
/// "firewall".
fn zone_profiles(cfgs: &Configs, lookup: &Lookup) -> HashMap<String, String> {
    zones_holding(cfgs, lookup.list(), |p| &p.interface)
        .into_iter()
        .map(|(zone, profile)| (zone, profile.fullname.clone()))
        .collect()
}

/// Firewall zone → the L3 device of the profile it holds.
fn zone_devices(cfgs: &Configs, networks: &[ProfileNetwork]) -> HashMap<String, String> {
    zones_holding(cfgs, networks, |p| &p.interface)
        .into_iter()
        .map(|(zone, network)| (zone, network.device.clone()))
        .collect()
}

/// Firewall zone → the first of the profiles whose interface it holds.
fn zones_holding<'a, P>(
    cfgs: &Configs,
    profiles: &'a [P],
    interface: impl Fn(&P) -> &String,
) -> HashMap<String, &'a P> {
    let mut zones = HashMap::new();
    for zone in cfgs["firewall"]
        .sections
        .iter()
        .filter_map(|s| s.get_typed::<FirewallZone>().ok().flatten())
    {
        if let Some(profile) = profiles
            .iter()
            .find(|p| zone.network.contains(interface(p)))
        {
            zones.entry(zone.name.clone()).or_insert(profile);
        }
    }
    zones
}

/// The profile a published port forwards into: its IPv4 target's subnet, else
/// its zone's.
fn port_profile<'a>(
    port: &RawPort,
    networks: &'a [ProfileNetwork],
    zones: &'a HashMap<String, String>,
) -> Option<&'a str> {
    port.dest_ipv4
        .as_deref()
        .and_then(|ip| ip.parse::<Ipv4Addr>().ok())
        .and_then(|ip| reservations::profile_of(networks, ip))
        .map(|p| p.name.as_str())
        .or_else(|| zones.get(port.dest_zone.as_deref()?).map(String::as_str))
}

// ── Helpers ──────────────────────────────────────────────

/// Convert our Protocol enum to UCI proto string
fn protocol_to_uci(proto: &Protocol) -> Vec<String> {
    match proto {
        Protocol::Tcp => vec!["tcp".into()],
        Protocol::Udp => vec!["udp".into()],
        Protocol::TcpUdp => vec!["tcp".into(), "udp".into()],
    }
}

/// Check whether an IPv6 address is a Global Unicast Address (2000::/3 —
/// routable from the internet). Delegates to `system::has_global_ipv6` so the
/// backend keeps a single, authoritative definition of "global" rather than a
/// separate prefix-string heuristic; a string that doesn't parse as an IPv6
/// address is treated as non-global.
fn is_gua(ip: &str) -> bool {
    ip.parse::<std::net::Ipv6Addr>()
        .map(|addr| crate::system::has_global_ipv6(std::slice::from_ref(&addr)))
        .unwrap_or(false)
}

/// Combine a delegated prefix with a stored hostid suffix into a full GUA. This
/// is how `reconcile` rebuilds a device's forward address after the ISP rotates
/// the delegated prefix: the host suffix (the interface identifier) is stable, so
/// `new_prefix ++ same_suffix` yields the device's new address without having to
/// reach the device. `suffix` is a hostid like "dead:beef:0:50" (the form
/// produced by `devices::extract_ipv6_hostid`); parsing it as `::<suffix>` zeroes
/// the high bits, so the prefix mask cleanly selects which half comes from where.
fn recombine_gua(prefix: Ipv6Addr, prefix_len: u8, suffix: &str) -> Option<Ipv6Addr> {
    if prefix_len > 128 {
        return None;
    }
    let suffix_bits = format!("::{suffix}").parse::<Ipv6Addr>().ok()?;
    let mask: u128 = if prefix_len == 0 {
        0
    } else {
        u128::MAX << (128 - prefix_len)
    };
    Some(Ipv6Addr::from(
        (u128::from(prefix) & mask) | (u128::from(suffix_bits) & !mask),
    ))
}

/// Whether a firewall rule is a published-port IPv6 ACCEPT rule (a `pp_*_v6`
/// forward), as written by `set`. Shared by `set`'s clear pass, `reconcile`,
/// and `lan::ipv6_set`'s disable guard.
pub(crate) fn is_pp_v6_rule(rule: &FirewallRule) -> bool {
    rule._pp_id.is_some()
        && rule.family.as_deref() == Some("ipv6")
        && matches!(rule.target, FirewallTarget::ACCEPT)
}

/// Convert UCI proto list to our Protocol enum
fn uci_to_protocol(proto: &[String]) -> Protocol {
    let has_tcp = proto.iter().any(|p| p == "tcp");
    let has_udp = proto.iter().any(|p| p == "udp");
    match (has_tcp, has_udp) {
        (true, true) => Protocol::TcpUdp,
        (false, true) => Protocol::Udp,
        _ => Protocol::Tcp,
    }
}

// ── Validation ──────────────────────────────────────────

fn validate_port_or_range(s: &str) -> bool {
    if let Some((a, b)) = s.split_once('-') {
        let (Ok(a), Ok(b)) = (a.parse::<u16>(), b.parse::<u16>()) else {
            return false;
        };
        a >= 1 && b >= 1 && a <= b
    } else {
        matches!(s.parse::<u16>(), Ok(p) if p >= 1)
    }
}

pub(crate) fn validate_mac(s: &str) -> bool {
    let parts: Vec<&str> = s.split(':').collect();
    parts.len() == 6
        && parts
            .iter()
            .all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()))
}

fn validate_source(s: &str) -> bool {
    if let Some((ip_str, prefix_str)) = s.split_once('/') {
        let Ok(prefix) = prefix_str.parse::<u8>() else {
            return false;
        };
        prefix <= 32 && ip_str.parse::<std::net::Ipv4Addr>().is_ok()
    } else {
        s.parse::<std::net::Ipv4Addr>().is_ok()
    }
}

fn validate_id(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn validate_inputs(ports: &[PublishedPortInput]) -> Result<(), Error> {
    for port in ports {
        if !validate_id(&port.id) {
            return Err(Error::new(
                eyre!("invalid id: {}", port.id),
                ErrorKind::InvalidValue,
            ));
        }
        if port.label.trim().is_empty() {
            return Err(Error::new(
                eyre!("invalid label: {}", port.label),
                ErrorKind::InvalidValue,
            ));
        }
        if !port.device_mac.is_empty() && !validate_mac(&port.device_mac) {
            return Err(Error::new(
                eyre!("invalid device_mac: {}", port.device_mac),
                ErrorKind::InvalidValue,
            ));
        }
        if !validate_port_or_range(&port.ports) {
            return Err(Error::new(
                eyre!("invalid ports: {}", port.ports),
                ErrorKind::InvalidValue,
            ));
        }
        if let Some(ref pub_port) = port.ipv4_public_port {
            if !validate_port_or_range(pub_port) {
                return Err(Error::new(
                    eyre!("invalid ipv4_public_port: {pub_port}"),
                    ErrorKind::InvalidValue,
                ));
            }
        }
        if port.source != "any" && !validate_source(&port.source) {
            return Err(Error::new(
                eyre!("invalid source: {}", port.source),
                ErrorKind::InvalidValue,
            ));
        }
    }
    Ok(())
}

struct RawPort {
    id: String,
    enabled: bool,
    label: String,
    device_mac: String,
    ports: String,
    protocol: Protocol,
    ipv4: bool,
    ipv6: bool,
    ipv4_public_port: Option<String>,
    source: String,
    /// Confirmed WAN-port collision (`_pp_wan_override` on the redirect).
    override_wan_ports: bool,
    /// The IPv6 rule's stored `dest_ip` (the full GUA it forwards to), if any.
    /// Used by `compute_status` to detect a rule stranded on an old prefix.
    dest_ipv6: Option<String>,
    /// The IPv4 redirect's stored `dest_ip`.
    dest_ipv4: Option<String>,
    /// The firewall zone it forwards into.
    dest_zone: Option<String>,
}

/// Extract raw published ports from firewall config sections.
#[cfg(test)]
async fn extract_ports(arena: &Arena, uci_root: &std::path::Path) -> Result<Vec<RawPort>, Error> {
    let cfgs = parse_all(uci_root, arena, &["firewall"]).await?;
    Ok(raw_ports(&cfgs))
}

fn raw_ports(cfgs: &Configs) -> Vec<RawPort> {
    // Collect redirects and rules with _pp_id metadata
    let mut redirects_by_id: HashMap<String, FirewallRedirect> = HashMap::new();
    let mut rules_by_id: HashMap<String, FirewallRule> = HashMap::new();
    let mut unmatched_redirects: Vec<(Option<String>, FirewallRedirect)> = Vec::new();
    let mut unmatched_rules: Vec<(Option<String>, FirewallRule)> = Vec::new();

    for section in &cfgs["firewall"].sections {
        let sec_name = section.name().map(|s| s.to_string());

        // Try as redirect
        if let Ok(redirect) = section.get::<FirewallRedirect>() {
            if redirect.target == "DNAT" {
                if let Some(ref pp_id) = redirect._pp_id {
                    if redirect._pp_mac.as_ref().is_some_and(|m| !m.is_empty()) {
                        redirects_by_id.insert(pp_id.clone(), redirect);
                    }
                } else {
                    unmatched_redirects.push((sec_name, redirect));
                }
                continue;
            }
        }

        // Try as rule (IPv6 port forward)
        if let Ok(rule) = section.get::<FirewallRule>() {
            if rule.family.as_deref() == Some("ipv6")
                && matches!(rule.target, FirewallTarget::ACCEPT)
                && rule.src == "wan"
                && rule.dest_port.is_some()
            {
                if let Some(ref pp_id) = rule._pp_id {
                    if rule._pp_mac.as_ref().is_some_and(|m| !m.is_empty()) {
                        rules_by_id.insert(pp_id.clone(), rule);
                    }
                } else {
                    unmatched_rules.push((sec_name, rule));
                }
            }
        }
    }

    let mut ports = Vec::new();

    // Process matched pairs
    let mut processed = std::collections::HashSet::new();
    for (pp_id, redirect) in &redirects_by_id {
        let rule = rules_by_id.get(pp_id);
        ports.push(sections_to_raw_port(pp_id.clone(), Some(redirect), rule));
        processed.insert(pp_id.clone());
    }

    // IPv6-only rules with _pp_id but no matching redirect
    for (pp_id, rule) in &rules_by_id {
        if !processed.contains(pp_id) {
            ports.push(sections_to_raw_port(pp_id.clone(), None, Some(rule)));
        }
    }

    // Unmatched redirects/rules are only treated as legacy published ports
    // if their section name starts with "pp_". Otherwise they are standard
    // firewall entries (e.g. Allow_DHCPv6) that happen to match the shape.
    for (sec_name, redirect) in &unmatched_redirects {
        let name = sec_name.as_deref().unwrap_or("");
        if let Some(id) = name.strip_prefix("pp_") {
            ports.push(sections_to_raw_port(id.to_string(), Some(redirect), None));
        }
    }

    for (sec_name, rule) in &unmatched_rules {
        let name = sec_name.as_deref().unwrap_or("");
        if let Some(id) = name.strip_prefix("pp_").and_then(|s| s.strip_suffix("_v6")) {
            ports.push(sections_to_raw_port(id.to_string(), None, Some(rule)));
        }
    }

    ports
}

fn sections_to_raw_port(
    id: String,
    redirect: Option<&FirewallRedirect>,
    rule: Option<&FirewallRule>,
) -> RawPort {
    // Determine enabled/protocol/label from whichever section exists
    let (enabled, label, protocol, ports, source, device_mac) = if let Some(r) = redirect {
        let enabled = r.enabled.as_deref() != Some("0");
        let protocol = uci_to_protocol(&r.proto);
        let ports = r.dest_port.clone().unwrap_or_default();
        let source = r.src_ip.clone().unwrap_or_else(|| "any".into());
        let mac = r._pp_mac.clone().unwrap_or_default();
        (enabled, r.name.clone(), protocol, ports, source, mac)
    } else if let Some(r) = rule {
        let enabled = r.enabled.as_deref() != Some("0");
        let protocol = uci_to_protocol(&r.proto);
        let ports = r.dest_port.clone().unwrap_or_default();
        let source = r.src_ip.clone().unwrap_or_else(|| "any".into());
        let mac = r._pp_mac.clone().unwrap_or_default();
        (enabled, r.name.clone(), protocol, ports, source, mac)
    } else {
        unreachable!("at least one section must exist")
    };

    let ipv4_public_port = redirect.and_then(|r| {
        let src_dport = r.src_dport.as_deref()?;
        let dest_port = r.dest_port.as_deref()?;
        if src_dport != dest_port {
            Some(src_dport.to_string())
        } else {
            None
        }
    });

    RawPort {
        id,
        enabled,
        label,
        device_mac,
        ports,
        protocol,
        ipv4: redirect.is_some(),
        ipv6: rule.is_some(),
        ipv4_public_port,
        source,
        override_wan_ports: enabled
            && redirect.is_some_and(|redirect| redirect._pp_wan_override.as_deref() == Some("1")),
        dest_ipv6: rule.and_then(|r| r.dest_ip.clone()),
        dest_ipv4: redirect.and_then(|r| r.dest_ip.clone()),
        dest_zone: redirect
            .and_then(|r| r.dest.clone())
            .or_else(|| rule.and_then(|r| r.dest.clone())),
    }
}

/// `port_profile` is the profile the port forwards into.
fn compute_status(
    port: &RawPort,
    device: Option<&Device>,
    router_has_gua: bool,
    port_profile: Option<&str>,
) -> (PublishedPortStatus, Option<String>) {
    if !port.enabled {
        return (PublishedPortStatus::Disabled, None);
    }

    let device = match device {
        Some(d) => d,
        None => return (PublishedPortStatus::Paused, Some("Device not found".into())),
    };

    if matches!(device.status, DeviceStatus::Offline) {
        return (PublishedPortStatus::Paused, Some("Device offline".into()));
    }
    if let Some(port_profile) = port_profile {
        if device.profile_network.is_some()
            && device.security_profile.as_deref() != Some(port_profile)
        {
            return (
                PublishedPortStatus::Inactive,
                Some(format!(
                    "Applies when the device is on the {port_profile} profile"
                )),
            );
        }
    }
    let has_ipv4 = device.ipv4.is_some();
    let has_ipv6 = device.ipv6.is_some();
    let stale_ipv6 = port.ipv6
        && port
            .dest_ipv6
            .as_deref()
            .zip(device.ipv6.as_deref())
            .is_some_and(|(dest, cur)| {
                is_gua(dest) && is_gua(cur) && same_v6_prefix64(dest, cur) == Some(false)
            });
    let working_ipv6 = port.ipv6 && has_ipv6 && !stale_ipv6;

    if port.ipv6 && !router_has_gua {
        let reason = Some("Router has no global IPv6 address".into());
        if port.ipv4 && has_ipv4 {
            return (PublishedPortStatus::Partial, reason);
        }
        return (PublishedPortStatus::Error, reason);
    }

    if port.ipv4 && !has_ipv4 {
        if working_ipv6 {
            return (
                PublishedPortStatus::Partial,
                Some("IPv4 unavailable".into()),
            );
        }
        return (
            PublishedPortStatus::Error,
            Some("No addresses available".into()),
        );
    }

    if port.ipv6 && !has_ipv6 {
        if port.ipv4 && has_ipv4 {
            return (
                PublishedPortStatus::Partial,
                Some("IPv6 unavailable".into()),
            );
        }
        return (
            PublishedPortStatus::Error,
            Some("No addresses available".into()),
        );
    }

    if stale_ipv6 {
        return (
            if port.ipv4 && has_ipv4 {
                PublishedPortStatus::Partial
            } else {
                PublishedPortStatus::Error
            },
            Some("IPv6 address out of date".into()),
        );
    }

    (PublishedPortStatus::Active, None)
}

/// Whether two IPv6 addresses share the same /64 prefix (high 64 bits). `None`
/// if either fails to parse. Used to detect a published-port rule left stranded
/// on an old delegated prefix after an ISP prefix rotation.
fn same_v6_prefix64(a: &str, b: &str) -> Option<bool> {
    let a = a.parse::<Ipv6Addr>().ok()?;
    let b = b.parse::<Ipv6Addr>().ok()?;
    Some((u128::from(a) >> 64) == (u128::from(b) >> 64))
}

/// Generate a v4-style UUID from random bytes
#[cfg(test)]
fn uuid_v4() -> String {
    use rand::Rng;
    let mut bytes = [0u8; 16];
    rand::rng().fill(&mut bytes);
    // Set version (4) and variant (RFC 4122)
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        u16::from_be_bytes([bytes[4], bytes[5]]),
        u16::from_be_bytes([bytes[6], bytes[7]]),
        u16::from_be_bytes([bytes[8], bytes[9]]),
        u64::from_be_bytes([
            0, 0, bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
        ]),
    )
}

// ── Handlers ──────────────────────────────────────────────

#[instrument(skip_all)]
pub async fn list(_ctx: ServerContext) -> Result<Vec<PublishedPort>, Error> {
    // Read firewall config and device list in parallel
    let (ports_result, devices_result) = tokio::join!(
        async {
            let arena = Arena::new();
            let cfgs = parse_all(
                std::path::Path::new("/etc/config"),
                &arena,
                &["firewall", "network", "startwrt"],
            )
            .await?;
            let lookup = Lookup::parse(ServerContext::default(), &cfgs)?;
            let networks = reservations::profile_networks(&cfgs, &lookup);
            let zones = zone_profiles(&cfgs, &lookup);
            let devices = zone_devices(&cfgs, &networks);
            let ports: Vec<(RawPort, Option<String>, Option<String>)> = raw_ports(&cfgs)
                .into_iter()
                .map(|port| {
                    let profile = port_profile(&port, &networks, &zones).map(str::to_string);
                    let device = port
                        .dest_zone
                        .as_deref()
                        .and_then(|zone| devices.get(zone).cloned());
                    (port, profile, device)
                })
                .collect();
            Ok::<_, Error>(ports)
        },
        devices::list(ServerContext::default()),
    );

    let raw_ports = ports_result?;
    let devices = devices_result?;
    let router_has_gua = wan_has_gua().await;

    // Index devices by MAC (skip VPN devices which have no MAC)
    let devices_by_mac: HashMap<String, &Device> = devices
        .iter()
        .filter_map(|d| Some((d.mac.as_ref()?.to_uppercase(), d)))
        .collect();

    let now = chrono::Utc::now().timestamp();
    // Every currently-assigned LAN-side GUA prefix, by bridge, so the reported
    // address is scoped exactly as `reconcile` scopes the rule target (below).
    let assignments = crate::ssl::read_gua_prefix_assignments().await;
    let bridge_prefix = bridge_prefixes(&assignments);
    let mut ports: Vec<PublishedPort> = raw_ports
        .iter()
        .map(|(raw, port_profile, bridge)| {
            let mac = raw.device_mac.to_uppercase();
            let device_owned = devices_by_mac.get(&mac).copied().map(|d| {
                let mut d = d.clone();
                let elected = if assignments.is_empty() {
                    crate::ipv6_tracker::elected_live(&mac, now)
                } else {
                    bridge.as_deref().and_then(|bridge| {
                        let prefixes = bridge_prefix.get(bridge)?;
                        crate::ipv6_tracker::elected_live_on(&mac, now, bridge, prefixes)
                    })
                };
                d.ipv6 = published_ipv6_endpoint(elected, d.ipv6.as_deref(), &assignments);
                d
            });
            let device = device_owned.as_ref();
            let (status, status_reason) =
                compute_status(raw, device, router_has_gua, port_profile.as_deref());

            PublishedPort {
                id: raw.id.clone(),
                enabled: raw.enabled,
                label: raw.label.clone(),
                device_mac: raw.device_mac.clone(),
                ports: raw.ports.clone(),
                protocol: raw.protocol.clone(),
                ipv4: raw.ipv4,
                ipv6: raw.ipv6,
                ipv4_public_port: raw.ipv4_public_port.clone(),
                source: raw.source.clone(),
                override_wan_ports: raw.override_wan_ports,
                status,
                status_reason,
                device_name: device.map(|d| d.name.clone()),
                device_ipv4: raw
                    .dest_ipv4
                    .clone()
                    .or_else(|| device.and_then(|d| d.ipv4.clone())),
                device_ipv6: device.and_then(|d| d.ipv6.clone()),
            }
        })
        .collect();

    // Stable order for the UI and CLI: `raw_ports` builds the list from
    // `HashMap`s (randomized iteration), so without this the rows reshuffle on
    // every poll. Sort by label (the user-meaningful column), tie-broken by the
    // stable id.
    ports.sort_by(|a, b| {
        a.label
            .to_lowercase()
            .cmp(&b.label.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });

    Ok(ports)
}

/// The scoped election alone names the endpoint while any prefix is assigned.
fn published_ipv6_endpoint(
    elected: Option<Ipv6Addr>,
    unscoped: Option<&str>,
    assignments: &[(String, Ipv6Addr, u8)],
) -> Option<String> {
    elected.map(|addr| addr.to_string()).or_else(|| {
        if assignments.is_empty() {
            unscoped.map(str::to_string)
        } else {
            None
        }
    })
}

async fn wan_has_gua() -> bool {
    crate::system::has_global_ipv6(&crate::system::get_wan_ipv6s().await.unwrap_or_default())
}

#[instrument(skip_all)]
pub async fn set<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(req): DeserializeStdin<PublishedPortsSetRequest>,
) -> Result<PublishedPortsSetResult, Error> {
    validate_inputs(&req.ports)?;

    // A missed WAN probe rejects every new IPv6 port.
    let router_has_gua = ctx.effectful() && wan_has_gua().await;
    let port_control = ctx
        .effectful()
        .then(|| crate::port_control::PORT_CONTROL.get())
        .flatten();
    let port_control_serial = match port_control {
        Some(port_control) => Some(port_control.lock_writes().await),
        None => None,
    };

    let mut retries = 4;
    loop {
        // Resolve device IPs and interfaces inside the retry loop so they stay fresh
        let device_info: HashMap<String, DeviceNetInfo> = if ctx.effectful() {
            resolve_device_info(&req.ports).await
        } else {
            HashMap::new()
        };
        // Currently-assigned LAN-side GUA prefixes by bridge, to scope a v6
        // rule's initial dest_ip to a routable address on its profile (see the
        // IPv6 rule write below). Empty in configs-only mode or when the
        // router has none.
        let assignments = if ctx.effectful() {
            crate::ssl::read_gua_prefix_assignments().await
        } else {
            Vec::new()
        };
        let bridge_prefix = bridge_prefixes(&assignments);
        let now = chrono::Utc::now().timestamp();

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["firewall", "dhcp", "network", "startwrt"],
        )
        .await?;
        let v6_dests = v6_rule_dests(&cfgs["firewall"]);
        let networks = reservations::profile_networks(&cfgs, &Lookup::parse(ctx.clone(), &cfgs)?);
        let zone_bridges = zone_devices(&cfgs, &networks);
        let targets = ipv4_targets(&cfgs, &networks, &req.ports, &device_info);

        if ctx.effectful() {
            validate_device_addresses(
                &req.ports,
                &targets,
                &device_info,
                router_has_gua,
                &v6_dests,
            )?;
        }

        // Effectful saves require explicit confirmation for occupied WAN ports.
        if ctx.effectful() {
            let mut pending = wan_port_collisions(&cfgs["firewall"], &req.ports);
            if !pending.is_empty() {
                for collision in &mut pending {
                    for sni in &mut collision.hostname_route_ports {
                        if let Some(want) = crate::port_control::parse_port_range(&sni.ports) {
                            (sni.hostnames, sni.devices) =
                                crate::port_control::sni_route_holders(&cfgs["dhcp"], want).await;
                        }
                    }
                }
                return Ok(PublishedPortsSetResult {
                    pending_wan_port_collisions: pending,
                });
            }
        }

        // Auto-reserve each enabled IPv4 port's target in its profile (the
        // dest_ip of the DNAT redirect must stay put). There is no IPv6
        // counterpart: the device chooses its own IPv6 address (SLAAC), so the
        // rule tracks it via `ipv6_tracker` + `reconcile` instead of a
        // reservation. (Older releases pinned a `hostid` here; existing
        // entries are left alone and still serve as a last-resort reconcile
        // fallback.)
        let mut dhcp_modified = false;
        if ctx.effectful() {
            let stored_ports = raw_ports(&cfgs);
            for port in req.ports.iter().filter(|p| p.enabled && p.ipv4) {
                let mac = port.device_mac.to_uppercase();
                let Some(target) = targets.get(&port.id).copied().flatten() else {
                    continue;
                };
                let stored_dest = stored_ports
                    .iter()
                    .find(|s| s.id == port.id && s.device_mac.eq_ignore_ascii_case(&mac))
                    .and_then(|s| s.dest_ipv4.as_deref()?.parse().ok());
                if !reserves_target(&cfgs["dhcp"], &networks, port, target, stored_dest)? {
                    continue;
                }
                let mut want = reservations::reservations_of(&cfgs["dhcp"], &mac);
                want.push(target);
                reservations::write_reservations(&mut cfgs["dhcp"], &mac, &want)?;
                dhcp_modified = true;
            }
        }

        // Build MAC → zone lookup from profiles and firewall zones
        let mac_zones = if ctx.effectful() {
            resolve_device_zones(ctx.uci_root().as_path(), &device_info).await
        } else {
            HashMap::new()
        };

        cfgs["firewall"]
            .sections
            .retain(|section| pp_section_id(section).is_none());

        // Manual rules win over automatic (PCP/UPnP) forwards: drop any auto
        // forward whose external range overlaps an enabled manual port, so the
        // two DNAT redirects never coexist (fw4 first-match would silently
        // keep routing to the auto target). The device is refused on its next
        // renewal by the auto path's own conflict check.
        let manual_ranges = active_ipv4_ranges(&req.ports);
        let sni_displacement_ranges = active_sni_conflicting_ranges(&req.ports);
        let mut displaced_auto: Vec<String> = Vec::new();
        cfgs["firewall"].sections.retain(|section| {
            let Ok(r) = section.get::<FirewallRedirect>() else {
                return true;
            };
            if r._apf_label.is_none() || r.target != "DNAT" {
                return true;
            }
            let Some(range) = r
                .src_dport
                .as_deref()
                .and_then(crate::port_control::parse_port_range)
            else {
                return true;
            };
            let displaced = manual_ranges
                .iter()
                .any(|m| crate::port_control::ranges_overlap(*m, range));
            if displaced {
                displaced_auto.push(section.name().unwrap_or_default().to_string());
            }
            !displaced
        });

        // Add new sections for each published port
        for port in &req.ports {
            let proto = protocol_to_uci(&port.protocol);
            let safe_id: String = port
                .id
                .chars()
                .map(|c| if c == '-' { '_' } else { c })
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            let mac_upper = port.device_mac.to_uppercase();
            let info = device_info.get(&mac_upper);
            let target = targets.get(&port.id).copied().flatten();
            let ipv4_addr = target.map(|ip| ip.to_string());
            let ipv6_addr = info.and_then(|i| i.ipv6.clone());
            let kept_v6 = kept_v6_rule(&v6_dests, port);
            let device_zone = mac_zones.get(&mac_upper);
            let resolved_zone = target
                .and_then(|ip| zone_for_ipv4(&cfgs, ip))
                .or_else(|| kept_v6.and_then(|rule| rule.dest.clone()))
                .or_else(|| device_zone.cloned())
                .or_else(|| {
                    let ip = info?.ipv4.as_deref()?.parse().ok()?;
                    zone_for_ipv4(&cfgs, ip)
                });
            let dest_zone = resolved_zone.clone().unwrap_or_else(|| "lan".into());
            // The port forwards into a profile the device is not on.
            let away = resolved_zone
                .as_ref()
                .zip(device_zone)
                .is_some_and(|(port_zone, device_zone)| port_zone != device_zone);

            // IPv4 redirect (DNAT)
            if port.ipv4 {
                // fw4's reflection redirect drops `src_ip` and matches the whole
                // reflection zone, so a source restriction is honored only by
                // declining to reflect. An unresolvable device keeps its
                // WAN-side DNAT on the "lan" guess but is never hairpinned:
                // the hairpin list and same-zone SNAT of a guessed zone are the
                // wrong zone's — and one offline device must not block saving
                // the rest, so refuse nothing.
                let reflect = resolved_zone.is_some() && port.source == "any";
                let redirect = FirewallRedirect {
                    name: port.label.clone(),
                    src: "wan".into(),
                    dest: Some(dest_zone.clone()),
                    target: "DNAT".into(),
                    proto: proto.clone(),
                    src_dport: Some(
                        port.ipv4_public_port
                            .clone()
                            .unwrap_or_else(|| port.ports.clone()),
                    ),
                    dest_ip: ipv4_addr,
                    dest_port: Some(port.ports.clone()),
                    src_ip: if port.source != "any" {
                        Some(port.source.clone())
                    } else {
                        None
                    },
                    enabled: Some(if port.enabled { "1" } else { "0" }.into()),
                    reflection: (!reflect).then_some(false),
                    // Filled by the sync pass below (skipped for '0').
                    reflection_zone: Vec::new(),
                    _pp_id: Some(port.id.clone()),
                    _pp_mac: Some(port.device_mac.clone()),
                    _apf_label: None,
                    _apf_mac: None,
                    _pp_wan_override: (port.enabled && port.override_wan_ports).then(|| "1".into()),
                };
                let section_name = format!("pp_{}", safe_id);
                cfgs["firewall"].append(&redirect, Some(&section_name))?;
            }

            let kept_v6_dest = kept_v6.map(|rule| rule.dest_ip.clone());
            let dest_v6 = if !port.ipv6 {
                None
            } else if away && kept_v6_dest.is_some() {
                kept_v6_dest
            } else {
                // Only an address on the zone's bridge, in its prefixes, is the
                // device's.
                let scope = zone_bridges.get(&dest_zone).and_then(|bridge| {
                    Some((bridge.as_str(), bridge_prefix.get(bridge.as_str())?))
                });
                let elected = scope.and_then(|(bridge, prefixes)| {
                    crate::ipv6_tracker::elected_live_on(&mac_upper, now, bridge, prefixes)
                });
                let resolved = match scope {
                    Some((bridge, prefixes)) => info.and_then(|i| i.ipv6_on(bridge, prefixes)),
                    None => ipv6_addr.clone().filter(|_| assignments.is_empty()),
                };
                v6_dest(elected, resolved.as_deref(), kept_v6_dest.as_deref())
            };
            if ctx.effectful() {
                validate_v6_destination(port, dest_v6.as_deref())?;
            }
            if let Some(dest_v6) = dest_v6 {
                let rule = FirewallRule {
                    name: port.label.clone(),
                    src: "wan".into(),
                    dest: Some(dest_zone.clone()),
                    target: FirewallTarget::ACCEPT,
                    proto: proto.clone(),
                    dest_ip: Some(dest_v6),
                    dest_port: Some(port.ports.clone()),
                    family: Some("ipv6".into()),
                    src_ip: if port.source != "any" {
                        Some(port.source.clone())
                    } else {
                        None
                    },
                    enabled: Some(if port.enabled { "1" } else { "0" }.into()),
                    _pp_id: Some(port.id.clone()),
                    _pp_mac: Some(port.device_mac.clone()),
                    ..Default::default()
                };
                let section_name = format!("pp_{}_v6", safe_id);
                cfgs["firewall"].append(&rule, Some(&section_name))?;
            }
        }

        // One derivation for every hairpin projection: the freshly written
        // published ports and any automatic (PCP/UPnP) forwards alike.
        sync_hairpin(&mut cfgs["firewall"], &ctx.wan_ipv4_addrs())?;

        match dump_all(ctx.uci_root(), cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                crate::activity::log(
                    "published-ports",
                    "updated",
                    false,
                    "Failed to update published ports",
                    Some(&err.to_string()),
                );
                return Err(err.into());
            }
            Ok(()) => {
                drop(port_control_serial);
                if let Some(port_control) = port_control {
                    port_control
                        .displace_sni_routes(&sni_displacement_ranges)
                        .await;
                    // The reload below applies the port-80 admission rule.
                    port_control.sync_sni_rules_before_reload().await;
                }
                if !displaced_auto.is_empty() {
                    tracing::info!(
                        "published-ports: manual rule(s) displaced auto forward(s): {displaced_auto:?}"
                    );
                    if let Some(pc) = crate::port_control::PORT_CONTROL.get() {
                        pc.forget_leases(&displaced_auto);
                    }
                }
                if ctx.effectful() {
                    sync_v6_mac_bind_logged(ctx.uci_root()).await;
                    reload_firewall();
                    if dhcp_modified {
                        reload_dnsmasq();
                    }
                }
                note_v6_rule_macs(
                    req.ports
                        .iter()
                        .filter(|p| p.ipv6 && !p.device_mac.is_empty())
                        .map(|p| p.device_mac.to_uppercase())
                        .collect(),
                );
                crate::activity::log(
                    "published-ports",
                    "updated",
                    true,
                    &format!("Updated published ports ({} rules)", req.ports.len()),
                    None,
                );
                return Ok(PublishedPortsSetResult {
                    pending_wan_port_collisions: Vec::new(),
                });
            }
        }
    }
}

/// What a published port's WAN IPv6 rule holds for its device.
struct KeptV6Rule {
    mac: String,
    dest_ip: String,
    dest: Option<String>,
}

/// `_pp_id` → each published port's WAN IPv6 rule.
fn v6_rule_dests(firewall: &uciedit::Config<'_>) -> HashMap<String, KeptV6Rule> {
    firewall
        .sections
        .iter()
        .filter_map(|section| {
            let rule = section.get::<FirewallRule>().ok()?;
            if !is_pp_v6_rule(&rule) || rule._pp_hairpin.is_some() {
                return None;
            }
            Some((
                rule._pp_id?,
                KeptV6Rule {
                    mac: rule._pp_mac?,
                    dest_ip: rule.dest_ip?,
                    dest: rule.dest,
                },
            ))
        })
        .collect()
}

/// The port's existing IPv6 rule for the same device.
fn kept_v6_rule<'a>(
    v6_dests: &'a HashMap<String, KeptV6Rule>,
    port: &PublishedPortInput,
) -> Option<&'a KeptV6Rule> {
    v6_dests
        .get(&port.id)
        .filter(|rule| !rule.mac.is_empty() && rule.mac.eq_ignore_ascii_case(&port.device_mac))
}

fn v6_dest(
    elected: Option<Ipv6Addr>,
    resolved: Option<&str>,
    kept: Option<&str>,
) -> Option<String> {
    elected
        .map(|addr| addr.to_string())
        .or_else(|| resolved.filter(|addr| is_gua(addr)).map(str::to_string))
        .or_else(|| kept.map(str::to_string))
}

/// Refuses an enabled IPv6 port that has no address for its rule.
fn validate_v6_destination(port: &PublishedPortInput, dest: Option<&str>) -> Result<(), Error> {
    if port.enabled && port.ipv6 && !port.device_mac.is_empty() && dest.is_none() {
        return Err(Error::new(
            eyre!(
                "IPv6 port forward '{}' requires a global IPv6 address for device {} in the \
                 current prefix of its Security Profile, but it has none; connect the device and \
                 try again",
                port.label,
                port.device_mac
            ),
            ErrorKind::MissingDeviceAddress,
        ));
    }
    Ok(())
}

/// Whether an enabled IPv4 port reserves its target for its device: not when
/// the device already holds a reservation in that profile. A target another
/// device has reserved is refused, unless the port already forwarded there.
fn reserves_target(
    dhcp: &uciedit::Config<'_>,
    networks: &[ProfileNetwork],
    port: &PublishedPortInput,
    target: Ipv4Addr,
    stored_dest: Option<Ipv4Addr>,
) -> Result<bool, Error> {
    let mac = port.device_mac.to_uppercase();
    if reservations::reservations_of(dhcp, &mac)
        .iter()
        .any(|r| reservations::same_profile(networks, *r, target))
    {
        return Ok(false);
    }
    match reservations::validate_unclaimed(dhcp, &mac, target) {
        Ok(()) => Ok(true),
        Err(_) if stored_dest == Some(target) => Ok(false),
        Err(err) => Err(Error::new(
            eyre!("published port '{}': {:#}", port.label, err.source),
            ErrorKind::InvalidValue,
        )),
    }
}

/// Each IPv4 port's target, by port id. A stored port keeps the profile of the
/// address it forwards to and follows the device's reservation there; a new
/// one forwards to the device's address on the profile it is on, or without
/// live state, to its only reservation.
fn ipv4_targets(
    cfgs: &Configs,
    networks: &[ProfileNetwork],
    ports: &[PublishedPortInput],
    device_info: &HashMap<String, DeviceNetInfo>,
) -> HashMap<String, Option<Ipv4Addr>> {
    let stored = raw_ports(cfgs);
    ports
        .iter()
        .filter(|port| port.ipv4)
        .map(|port| {
            let mac = port.device_mac.to_uppercase();
            let reserved = reservations::reservations_of(&cfgs["dhcp"], &mac);
            let kept = stored
                .iter()
                .find(|s| s.id == port.id && s.device_mac.eq_ignore_ascii_case(&port.device_mac))
                .and_then(|s| s.dest_ipv4.as_deref()?.parse::<Ipv4Addr>().ok());
            let target = match (kept, device_info.get(&mac)) {
                (Some(dest), _) => Some(
                    reserved
                        .into_iter()
                        .find(|r| reservations::same_profile(networks, *r, dest))
                        .unwrap_or(dest),
                ),
                (None, Some(info)) => info.ipv4.as_deref().and_then(|ip| ip.parse().ok()),
                (None, None) => reservations::active_reservation(&reserved, None),
            };
            (port.id.clone(), target)
        })
        .collect()
}

/// Rejects an enabled port whose device lacks an address the port publishes.
fn validate_device_addresses(
    ports: &[PublishedPortInput],
    targets: &HashMap<String, Option<Ipv4Addr>>,
    device_info: &HashMap<String, DeviceNetInfo>,
    router_has_gua: bool,
    v6_dests: &HashMap<String, KeptV6Rule>,
) -> Result<(), Error> {
    for port in ports {
        if !port.enabled || port.device_mac.is_empty() {
            continue;
        }
        let info = device_info.get(&port.device_mac.to_uppercase());
        let ipv6_addr = info.and_then(|i| i.ipv6.as_ref());
        if port.ipv4 && targets.get(&port.id).copied().flatten().is_none() {
            return Err(Error::new(
                eyre!(
                    "missing IPv4 address for device {} (port forward '{}')",
                    port.device_mac,
                    port.label
                ),
                ErrorKind::MissingDeviceAddress,
            ));
        }
        // An existing rule keeps the address it holds.
        if !port.ipv6 || kept_v6_rule(v6_dests, port).is_some() {
            continue;
        }
        if !router_has_gua {
            return Err(Error::new(eyre!("IPv6 port forward '{}' requires a global IPv6 address, but this router has no global IPv6 prefix (only ULA/link-local, which are not reachable from the internet)", port.label), ErrorKind::MissingDeviceAddress));
        }
        match ipv6_addr {
            Some(addr) if is_gua(addr) => {}
            Some(addr) => {
                return Err(Error::new(eyre!("IPv6 port forward '{}' requires a global IPv6 address for device {}, but it only has a local address ({}); ULA/link-local are not reachable from the internet", port.label, port.device_mac, addr), ErrorKind::MissingDeviceAddress));
            }
            None if info.is_some_and(|i| i.ipv6_link_local_only) => {
                return Err(Error::new(eyre!("IPv6 port forward '{}' requires a global IPv6 address for device {}, but it only has a link-local address; ULA/link-local are not reachable from the internet", port.label, port.device_mac), ErrorKind::MissingDeviceAddress));
            }
            None => {
                return Err(Error::new(eyre!("IPv6 port forward '{}' requires a global IPv6 address for device {}, but it has none; connect the device and try again", port.label, port.device_mac), ErrorKind::MissingDeviceAddress));
            }
        }
    }
    Ok(())
}

fn active_ipv4_ranges(ports: &[PublishedPortInput]) -> Vec<(u16, u16)> {
    ports
        .iter()
        .filter(|port| port.enabled && port.ipv4)
        .filter_map(|port| {
            crate::port_control::parse_port_range(
                port.ipv4_public_port.as_deref().unwrap_or(&port.ports),
            )
        })
        .collect()
}

fn active_sni_conflicting_ranges(ports: &[PublishedPortInput]) -> Vec<(u16, u16)> {
    ports
        .iter()
        .filter(|port| port.enabled && port.ipv4 && !matches!(port.protocol, Protocol::Udp))
        .filter_map(|port| {
            crate::port_control::parse_port_range(
                port.ipv4_public_port.as_deref().unwrap_or(&port.ports),
            )
        })
        .collect()
}

/// Unconfirmed IPv4 forwards overlapping occupied WAN ports.
fn wan_port_collisions(
    firewall: &uciedit::Config<'_>,
    ports: &[PublishedPortInput],
) -> Vec<WanPortCollision> {
    ports
        .iter()
        .filter(|p| p.enabled && p.ipv4 && !p.override_wan_ports)
        .filter_map(|p| {
            let range = crate::port_control::parse_port_range(
                p.ipv4_public_port.as_deref().unwrap_or(&p.ports),
            )?;
            let (tcp, udp) = match p.protocol {
                Protocol::Tcp => (true, false),
                Protocol::Udp => (false, true),
                Protocol::TcpUdp => (true, true),
            };
            let overlaps = crate::port_control::wan_reserved_overlaps(firewall, range, tcp, udp);
            (!overlaps.is_empty()).then(|| {
                let (hostname_routes, router_services): (Vec<_>, Vec<_>) = overlaps
                    .into_iter()
                    .partition(|overlap| overlap.held_by_sni);
                WanPortCollision {
                    id: p.id.clone(),
                    label: p.label.clone(),
                    router_service_ports: router_services
                        .into_iter()
                        .map(|overlap| overlap.ports)
                        .collect(),
                    hostname_route_ports: hostname_routes
                        .into_iter()
                        .map(|overlap| SniPortUse {
                            ports: overlap.ports,
                            hostnames: Vec::new(),
                            devices: Vec::new(),
                        })
                        .collect(),
                }
            })
        })
        .collect()
}

/// Recompute the `dest_ip` of every IPv6 published-port forward against the
/// router's *current* delegated prefix, then reload the firewall if anything
/// changed.
///
/// An IPv6 forward's `dest_ip` is a full GUA and can go stale two ways: the ISP
/// rotates the delegated prefix, or the device renumbers itself (SLAAC devices
/// own their addresses). Fired by the `wan6` hotplug hook on `ifup`/`ifupdate`
/// (forwarded from the CLI to the daemon, where the tracker's live history
/// is) for the former, and by `ipv6_tracker`'s debounce for the latter.
///
/// Each forward resolves on the bridge of its rule's zone, within that bridge's
/// current prefix: a MAC identifies a device only within one profile. The new
/// address is, in order of preference:
///   1. the tracker-elected stable GUA among the addresses the device
///      currently holds there (`elected_live_on`); else
///   2. `prefix ++ suffix` — the offline fallback. The suffix comes from
///      tracker history on that bridge when the elected address is EUI-64
///      (the only class that provably survives a prefix rotation), else from
///      a legacy stored `hostid`; recent history proving the device does
///      *not* use EUI-64 suppresses the legacy hostid, since recombining a
///      prefix-dependent (RFC 7217) suffix would target an address the device
///      will never own.
/// A forward whose device is offline with no usable suffix, or whose bridge
/// has no prefix, is left untouched — it heals on the device's next neighbor
/// event.
///
/// Fail-safe: if the router currently has no global prefix at all (a flap to
/// "none"), nothing is rewritten — the next `ifup` with a real prefix re-runs us.
#[instrument(skip_all)]
pub async fn reconcile(ctx: ServerContext) -> Result<Value, Error> {
    // Configs-only mode can't probe the WAN; there's nothing to reconcile.
    if !ctx.effectful() {
        return Ok(Value::Null);
    }

    let assignments = crate::ssl::read_gua_prefix_assignments().await;
    if assignments.is_empty() {
        tracing::debug!("published-ports reconcile: no global IPv6 prefix; skipping");
        return Ok(Value::Null);
    }
    let bridge_prefix = bridge_prefixes(&assignments);

    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["firewall", "dhcp", "network", "startwrt"],
        )
        .await?;
        let now = chrono::Utc::now().timestamp();
        let networks = reservations::profile_networks(&cfgs, &Lookup::parse(ctx.clone(), &cfgs)?);
        let zone_bridges = zone_devices(&cfgs, &networks);

        // Legacy stored hostids, the offline fallback's last resort.
        let mut legacy_hostids: HashMap<String, String> = HashMap::new();
        cfgs["dhcp"].each::<DhcpHost, Error>(|_, host| {
            if let Some(hostid) = host.hostid.clone() {
                legacy_hostids.insert(host.mac.to_uppercase(), hostid);
            }
        })?;

        // Each IPv6 forward's device: its MAC within its rule's zone.
        let mut targets: HashSet<V6Target> = HashSet::new();
        for section in &cfgs["firewall"].sections {
            if let Ok(rule) = section.get::<FirewallRule>() {
                if is_pp_v6_rule(&rule) {
                    if let Some(mac) = rule._pp_mac.filter(|m| !m.is_empty()) {
                        targets.insert((mac.to_uppercase(), rule.dest.unwrap_or_default()));
                    }
                }
            }
        }
        // Tell the tracker which MACs matter before any early return, so its
        // relevance filter stays honest even when no rules exist.
        note_v6_rule_macs(targets.iter().map(|(mac, _)| mac.clone()).collect());
        if targets.is_empty() {
            return Ok(Value::Null);
        }

        let hints = crate::ipv6_tracker::eui64_suffix_hints(now);
        let mut device_ipv6: HashMap<V6Target, String> = HashMap::new();
        let mut hostids: HashMap<V6Target, String> = HashMap::new();
        let mut recombine: HashMap<V6Target, (Ipv6Addr, u8)> = HashMap::new();
        for target @ (mac, zone) in &targets {
            let Some(bridge) = zone_bridges.get(zone) else {
                continue;
            };
            let Some(prefixes) = bridge_prefix.get(bridge.as_str()) else {
                continue;
            };
            if let Some(gua) = crate::ipv6_tracker::elected_live_on(mac, now, bridge, prefixes) {
                device_ipv6.insert(target.clone(), gua.to_string());
                continue;
            }
            let suffix = match hints.get(&(mac.clone(), bridge.clone())) {
                Some(hint) => hint.clone(),
                None => legacy_hostids.get(mac).cloned(),
            };
            if let Some(suffix) = suffix {
                hostids.insert(target.clone(), suffix);
                recombine.insert(target.clone(), prefixes[0]);
            }
        }

        let changed = rewrite_v6_dest_ips(&mut cfgs, &device_ipv6, &hostids, &recombine)?;
        if changed == 0 {
            return Ok(Value::Null);
        }

        match dump_all(ctx.uci_root(), cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                crate::activity::log(
                    "published-ports",
                    "reconciled",
                    false,
                    "Failed to reconcile IPv6 published ports",
                    Some(&err.to_string()),
                );
                return Err(err.into());
            }
            Ok(()) => {
                sync_v6_mac_bind_logged(ctx.uci_root()).await;
                reload_firewall();
                crate::activity::log(
                    "published-ports",
                    "reconciled",
                    true,
                    &format!("Reconciled {changed} IPv6 published-port rule(s) to new prefix"),
                    None,
                );
                return Ok(Value::Null);
            }
        }
    }
}

/// An IPv6 forward's device: its uppercase MAC and its rule's zone.
type V6Target = (String, String);

/// L3 device → the GUA prefixes assigned to it, in assignment order.
fn bridge_prefixes(assignments: &[(String, Ipv6Addr, u8)]) -> HashMap<&str, Vec<(Ipv6Addr, u8)>> {
    let mut by_bridge: HashMap<&str, Vec<(Ipv6Addr, u8)>> = HashMap::new();
    for (bridge, prefix, len) in assignments {
        by_bridge
            .entry(bridge.as_str())
            .or_default()
            .push((*prefix, *len));
    }
    by_bridge
}

/// In-memory core of [`reconcile`]: rewrite each `pp_*_v6` rule's `dest_ip` to the
/// device's current GUA, returning how many rules changed. Pure (no I/O) so it's
/// unit-testable. For each rule the new address is its target's live GUA
/// (`device_ipv6`) when known, else `recombine[target] ++ hostids[target]`; a
/// rule with neither is left untouched.
fn rewrite_v6_dest_ips(
    cfgs: &mut Configs,
    device_ipv6: &HashMap<V6Target, String>,
    hostids: &HashMap<V6Target, String>,
    recombine: &HashMap<V6Target, (Ipv6Addr, u8)>,
) -> Result<usize, Error> {
    let mut changed = 0usize;
    for section in &mut cfgs["firewall"].sections {
        let Ok(mut rule) = section.get::<FirewallRule>() else {
            continue;
        };
        if !is_pp_v6_rule(&rule) {
            continue;
        }
        let Some(mac) = rule._pp_mac.as_ref().filter(|m| !m.is_empty()) else {
            continue;
        };
        let mac = mac.to_uppercase();
        let target = (mac.clone(), rule.dest.clone().unwrap_or_default());

        // Live address wins; otherwise reconstruct from the pinned suffix in
        // the /64 of the rule's bridge (absent from `recombine` when that
        // bridge is unknown or lost its assignment — leave the rule alone).
        let new_ip = device_ipv6.get(&target).cloned().or_else(|| {
            let &(prefix, prefix_len) = recombine.get(&target)?;
            hostids
                .get(&target)
                .and_then(|suffix| recombine_gua(prefix, prefix_len, suffix))
                .map(|addr| addr.to_string())
        });

        let Some(new_ip) = new_ip else {
            tracing::warn!(
                "published-ports reconcile: cannot determine current IPv6 for {mac} (offline, no hostid); leaving {:?}",
                rule.dest_ip
            );
            continue;
        };

        // Compare parsed addresses so formatting differences don't churn.
        let unchanged = rule
            .dest_ip
            .as_deref()
            .and_then(|s| s.parse::<Ipv6Addr>().ok())
            .zip(new_ip.parse::<Ipv6Addr>().ok())
            .is_some_and(|(a, b)| a == b);
        if unchanged {
            continue;
        }

        rule.dest_ip = Some(new_ip);
        section.set(&rule)?;
        changed += 1;
    }
    Ok(changed)
}

struct DeviceNetInfo {
    /// The reservation in the profile the device is on, else its live address.
    ipv4: Option<String>,
    /// Best usable IPv6 (GUA preferred, ULA fallback). `None` when the device
    /// has no GUA/ULA — either it's genuinely offline, or it's online but only
    /// link-local; `ipv6_link_local_only` disambiguates the two.
    ipv6: Option<String>,
    /// The device is present on the network with only link-local IPv6.
    ipv6_link_local_only: bool,
    /// ARP interface name (e.g. "br-lan.101") for zone resolution
    arp_interface: Option<String>,
    /// `(address, L3 device)` of every IPv6 neighbor entry.
    ipv6_neighbors: Vec<(String, String)>,
}

impl DeviceNetInfo {
    /// The best usable address a neighbor entry on the bridge holds in any of
    /// the prefixes.
    fn ipv6_on(&self, bridge: &str, prefixes: &[(Ipv6Addr, u8)]) -> Option<String> {
        devices::pick_ipv6(
            self.ipv6_neighbors
                .iter()
                .filter(|(addr, device)| {
                    device == bridge
                        && addr.parse().is_ok_and(|a| {
                            prefixes
                                .iter()
                                .any(|&(p, len)| crate::system::addr_in_prefix(a, p, len))
                        })
                })
                .map(|(addr, _)| addr.as_str()),
        )
    }
}

/// Resolve IPv4/IPv6 addresses and ARP interface for devices referenced by published ports.
async fn resolve_device_info(ports: &[PublishedPortInput]) -> HashMap<String, DeviceNetInfo> {
    let macs: HashSet<String> = ports.iter().map(|p| p.device_mac.to_uppercase()).collect();
    resolve_device_info_for_macs(macs).await
}

/// Core of [`resolve_device_info`], keyed directly on uppercased MACs so callers
/// that work from firewall sections (e.g. `reconcile`) can drive it without
/// synthesising `PublishedPortInput`s.
async fn resolve_device_info_for_macs(macs: HashSet<String>) -> HashMap<String, DeviceNetInfo> {
    let mut result: HashMap<String, DeviceNetInfo> = HashMap::new();

    if macs.is_empty() {
        return result;
    }

    let arena = Arena::new();
    let mut reserved: HashMap<String, Vec<Ipv4Addr>> = HashMap::new();
    let mut networks: Vec<ProfileNetwork> = Vec::new();
    if let Ok(cfgs) = parse_all(
        std::path::Path::new("/etc/config"),
        &arena,
        &["dhcp", "network", "startwrt"],
    )
    .await
    {
        reserved = reservations::reservations_by_mac(&cfgs["dhcp"]);
        if let Ok(lookup) = Lookup::parse(ServerContext::default(), &cfgs) {
            networks = reservations::profile_networks(&cfgs, &lookup);
        }
    }

    // Read ARP/neighbor table for dynamic IPs and interface names
    let neigh_output = tokio::process::Command::new("ip")
        .args(["neigh", "show"])
        .invoke(ErrorKind::Network.into())
        .await
        .ok()
        .and_then(|out| String::from_utf8(out).ok())
        .unwrap_or_default();

    let mut arp_ipv4: HashMap<String, String> = HashMap::new();
    let mut arp_ipv6_candidates: HashMap<String, Vec<(String, String)>> = HashMap::new();
    let mut arp_iface: HashMap<String, String> = HashMap::new();

    let neighbors: Vec<devices::ArpEntry> = devices::parse_neigh_output(&neigh_output)
        .into_iter()
        .filter(|entry| macs.contains(&entry.mac))
        .collect();
    // The newest lease across the base file and every per-profile
    // `/tmp/dhcp.leases.dns_*` instance is the IPv4 fallback.
    let (live_ipv4s, lease_ipv4, fdb) = tokio::join!(
        devices::verified_ipv4_neighbors(&neighbors),
        devices::current_lease_ips(),
        devices::get_bridge_fdb(),
    );
    let lease_ipv4 = lease_ipv4.unwrap_or_default();
    for mac in &macs {
        let entries: Vec<&devices::ArpEntry> =
            neighbors.iter().filter(|entry| &entry.mac == mac).collect();
        let learned_on = devices::learned_bridge(
            fdb.get(mac),
            lease_ipv4.get(mac).map(String::as_str),
            &networks,
        );
        let (ipv4, interface) = neighbor_ipv4_and_interface(&entries, &live_ipv4s, learned_on);
        if let Some(ipv4) = ipv4 {
            arp_ipv4.insert(mac.clone(), ipv4);
        }
        if let Some(interface) = interface {
            arp_iface.insert(mac.clone(), interface);
        }
        arp_ipv6_candidates.insert(
            mac.clone(),
            entries
                .iter()
                .filter(|entry| entry.ipv4().is_none())
                .map(|entry| (entry.ip.clone(), entry.interface.clone()))
                .collect(),
        );
    }

    // Pick best IPv6 per MAC: GUA preferred over ULA, link-local excluded
    let arp_ipv6: HashMap<String, String> = arp_ipv6_candidates
        .iter()
        .filter_map(|(mac, candidates)| {
            devices::pick_ipv6(candidates.iter().map(|(ip, _)| ip.as_str()))
                .map(|ip| (mac.clone(), ip))
        })
        .collect();

    // Merge: reservation on the device's profile > ARP > lease
    let now = chrono::Utc::now().timestamp();
    for mac in &macs {
        let live = arp_ipv4.get(mac).or_else(|| lease_ipv4.get(mac)).cloned();
        let subnet = arp_iface
            .get(mac)
            .and_then(|iface| networks.iter().find(|p| p.device == *iface))
            .or_else(|| {
                let ip = live.as_deref()?.parse().ok()?;
                reservations::profile_of(&networks, ip)
            })
            .and_then(|p| p.address);
        let ipv4 = reservations::active_reservation(
            reserved.get(mac).map(Vec::as_slice).unwrap_or_default(),
            subnet,
        )
        .map(|ip| ip.to_string())
        .or(live);
        // The tracker-elected stable GUA beats raw neighbor-table order: the
        // table can surface a rotating RFC 4941 temporary address first, and a
        // rule pinned to one breaks silently when it expires. Fall back to the
        // direct pick when the tracker has no recent history for this MAC.
        let ipv6 = crate::ipv6_tracker::elected_live(mac, now)
            .map(|a| a.to_string())
            .or_else(|| arp_ipv6.get(mac).cloned());
        // No usable (GUA/ULA) address picked, but the neighbor table did have
        // IPv6 candidates for this MAC → they were all link-local. The device
        // is online with only an unreachable address, not merely offline.
        let ipv6_link_local_only =
            ipv6.is_none() && arp_ipv6_candidates.get(mac).is_some_and(|c| !c.is_empty());
        let arp_interface = arp_iface.get(mac).cloned();
        let ipv6_neighbors = arp_ipv6_candidates.remove(mac).unwrap_or_default();
        result.insert(
            mac.clone(),
            DeviceNetInfo {
                ipv4,
                ipv6,
                ipv6_link_local_only,
                arp_interface,
                ipv6_neighbors,
            },
        );
    }

    result
}

/// The IPv4 lookup includes non-LAN neighbors.
fn neighbor_ipv4_and_interface(
    entries: &[&devices::ArpEntry],
    live_ipv4s: &HashSet<String>,
    learned_on: Option<&str>,
) -> (Option<String>, Option<String>) {
    let ipv4 =
        devices::choose_ipv4_entry(entries, live_ipv4s, learned_on).map(|entry| entry.ip.clone());
    let lan_entries = entries
        .iter()
        .copied()
        .filter(|entry| entry.interface.starts_with("br-lan"));
    let interface = devices::placement_entry(lan_entries, live_ipv4s, learned_on)
        .map(|entry| entry.interface.clone());
    (ipv4, interface)
}

/// Firewall zone for a device's neighbor-table interface: VLAN tag (e.g.
/// "br-lan.101" → 101) or, untagged, the LAN's profile → zone. The single
/// resolver for device-zone lookups — manual published ports and automatic
/// (PCP/UPnP) forwards must place a device in the same zone. `cfgs` must
/// contain "startwrt" and "firewall".
pub(crate) fn zone_for_arp_iface(cfgs: &uciedit::Configs, arp_iface: &str) -> Option<String> {
    let vlan_tag = arp_iface
        .split('.')
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok());
    let lookup = Lookup::parse(ServerContext::default(), cfgs).ok()?;
    let profile = match vlan_tag {
        Some(tag) => lookup.from_vlan(tag),
        None => lookup.from_interface(crate::lan::LAN_INTERFACE),
    }?;
    let mut zone = None;
    cfgs["firewall"]
        .each::<FirewallZone, Error>(|_, z| {
            if zone.is_none() && z.network.contains(&profile.interface) {
                zone = Some(z.name.clone());
            }
        })
        .ok();
    zone
}

/// Firewall zone whose subnet contains `ip`: each non-masquerading zone's
/// `network` members are looked up as static interfaces and matched by
/// address and netmask (every profile is a /24 at its gateway; the netmask
/// defaults to /24 when absent). The by-address sibling of
/// [`zone_for_arp_iface`]: it needs no neighbor entry, so an offline device
/// with a static reservation still resolves. `cfgs` must contain "network"
/// and "firewall".
pub(crate) fn zone_for_ipv4(cfgs: &uciedit::Configs, ip: Ipv4Addr) -> Option<String> {
    let mut interface_zone: Vec<(String, String)> = Vec::new();
    for z in cfgs["firewall"]
        .sections
        .iter()
        .filter_map(|s| s.get::<FirewallZone>().ok())
    {
        if z.masq == Some(true) {
            continue;
        }
        for iface in z.network {
            interface_zone.push((iface, z.name.clone()));
        }
    }
    for section in &cfgs["network"].sections {
        let Ok(iface) = section.get::<NetworkInterface>() else {
            continue;
        };
        if iface.proto != InterfaceProto::STATIC {
            continue;
        }
        let Some(addr) = iface.ipv4() else { continue };
        let mask = u32::from(
            iface
                .ipv4_netmask()
                .unwrap_or(Ipv4Addr::new(255, 255, 255, 0)),
        );
        if u32::from(ip) & mask != u32::from(addr) & mask {
            continue;
        }
        let Some(name) = section.name() else { continue };
        if let Some((_, zone)) = interface_zone.iter().find(|(i, _)| *i == name) {
            return Some(zone.clone());
        }
    }
    None
}

/// Resolve MAC addresses to firewall zone names via ARP interface → VLAN tag → profile → zone.
async fn resolve_device_zones(
    uci_root: &std::path::Path,
    device_info: &HashMap<String, DeviceNetInfo>,
) -> HashMap<String, String> {
    let mut mac_zones: HashMap<String, String> = HashMap::new();

    let arena = Arena::new();
    let Ok(cfgs) = parse_all(uci_root, &arena, &["startwrt", "firewall"]).await else {
        return mac_zones;
    };

    for (mac, info) in device_info {
        let Some(ref arp_iface) = info.arp_interface else {
            continue;
        };
        if let Some(zone) = zone_for_arp_iface(&cfgs, arp_iface) {
            mac_zones.insert(mac.clone(), zone);
        }
    }

    mac_zones
}

/// Zones whose clients hairpin into `dest_zone`: that zone itself, every zone
/// a `config forwarding` permits into it, and every zone whose Internet
/// access reaches one of the port's `public` addresses — a forwarding into a
/// masquerading zone, unless the zone's own rules toward it decide otherwise
/// for those addresses ([`egress_verdict`]). A published port is a public
/// resource: a profile that can reach it from the Internet reaches it, and a
/// profile that can already reach the device on the LAN reaches it by its
/// public address too. fw4 defaults to `dest_zone` alone.
///
/// Only names that exist as `config zone` sections are emitted: fw4 treats an
/// unknown name (or a `src '*'` copied from a forwarding) as an invalid
/// `reflection_zone` value and drops the *whole* redirect, WAN-side DNAT
/// included. Masquerading zones are excluded by that property rather than by
/// the name "wan" (an adopted config may spell its upstream differently), and
/// so is the redirect's own `src` zone: reflection substitutes each emitted
/// zone for `src`, and the original ingress side must never be one of them.
/// A `dest_zone` that is no zone gets an empty list.
///
/// fw4 accepts a DNAT'd flow only in the redirect's own `src` and `dest`
/// zones. From any other zone listed here the reflected flow reaches that
/// zone's forward chain, where [`HAIRPIN_ACCEPT`] passes it ahead of the
/// zone policy.
///
/// Cross-zone hairpin is DNAT-only, and that is intentional — don't "fix" it.
/// fw4 places each reflection SNAT in the emitted zone's own srcnat chain,
/// entered only on egress *into* that zone, but a hairpinned flow egresses
/// into the target's zone — so for a cross-zone client the SNAT never fires.
/// The server sees the client's real address and replies via the router (its
/// gateway to the off-link client), where conntrack reverses the DNAT. Only
/// the same-zone SNAT ever matches, and only there is it needed to keep the
/// reply from short-circuiting past the router.
fn hairpin_zones(
    firewall: &uciedit::Config<'_>,
    redirect_src: &str,
    dest_zone: &str,
    public: &[IpAddr],
) -> Vec<String> {
    let mut masq: HashSet<String> = HashSet::new();
    let mut eligible: HashSet<String> = HashSet::new();
    for zone in firewall
        .sections
        .iter()
        .filter_map(|s| s.get::<FirewallZone>().ok())
    {
        if zone.masq == Some(true) {
            masq.insert(zone.name);
        } else if zone.name != redirect_src {
            eligible.insert(zone.name);
        }
    }
    if !eligible.contains(dest_zone) {
        return Vec::new();
    }
    let forwardings: Vec<FirewallForwarding> = firewall
        .sections
        .iter()
        .filter_map(|s| s.get::<FirewallForwarding>().ok())
        .collect();
    let rules: Vec<FirewallRule> = firewall
        .sections
        .iter()
        .filter_map(|s| s.get::<FirewallRule>().ok())
        .collect();
    let has_internet = |zone: &str| {
        forwardings.iter().any(|f| {
            f.src == zone
                && masq.contains(&f.dest)
                && egress_verdict(&rules, zone, &f.dest, public).unwrap_or(true)
        })
    };
    let has_access = |zone: &str| {
        forwardings
            .iter()
            .any(|f| f.src == zone && f.dest == dest_zone)
    };
    eligible
        .into_iter()
        .filter(|z| z == dest_zone || has_access(z) || has_internet(z))
        .collect::<BTreeSet<String>>()
        .into_iter()
        .collect()
}

/// What `zone`'s own rules toward `egress` decide for a flow to one of the
/// `public` addresses, walked in config order as fw4 evaluates them ahead of
/// the forwarding: `Some(true)` at the first covering ACCEPT, `Some(false)`
/// at the first covering REJECT or DROP, `None` when nothing covers and the
/// forwarding decides.
fn egress_verdict(
    rules: &[FirewallRule],
    zone: &str,
    egress: &str,
    public: &[IpAddr],
) -> Option<bool> {
    rules
        .iter()
        .filter(|r| {
            r.src == zone && r.dest.as_deref() == Some(egress) && r.enabled.as_deref() != Some("0")
        })
        .filter(|r| rule_covers(r, public))
        .find_map(|r| match r.target {
            FirewallTarget::ACCEPT => Some(true),
            FirewallTarget::REJECT | FirewallTarget::DROP => Some(false),
            FirewallTarget::MARK | FirewallTarget::NOTRACK => None,
        })
}

/// Whether a rule covers a flow to one of `public`. A rule narrowed by
/// anything but a destination address covers nothing here, and so does a
/// destination this cannot parse (a negation, a range). Without a destination
/// address the rule covers every flow.
fn rule_covers(rule: &FirewallRule, public: &[IpAddr]) -> bool {
    if rule.src_ip.is_some()
        || rule.src_mac.is_some()
        || rule.src_port.is_some()
        || rule.dest_port.is_some()
        || !(rule.proto.is_empty() || rule.proto.iter().any(|p| p == "all"))
    {
        return false;
    }
    let family_ok = |a: &IpAddr| match rule.family.as_deref() {
        None => true,
        Some("ipv4") => a.is_ipv4(),
        Some("ipv6") => a.is_ipv6(),
        Some(_) => false,
    };
    match rule.dest_ip.as_deref().map(str::trim) {
        None | Some("") => rule.family.is_none() || public.iter().any(family_ok),
        Some(dest) => {
            let Ok(net) = dest
                .parse::<IpNet>()
                .or_else(|_| dest.parse::<IpAddr>().map(IpNet::from))
            else {
                return false;
            };
            public.iter().any(|a| family_ok(a) && net.contains(a))
        }
    }
}

/// Re-derive every hairpin projection from the current firewall config: the
/// `reflection_zone` list on each published-port (`_pp_id`) and auto-forward
/// (`_apf_label`) DNAT redirect, and the LAN-side copies of each IPv6
/// published-port rule. An IPv4 redirect is public at the router's WAN
/// addresses (`wan_v4`), an IPv6 rule at its own `dest_ip`. Returns whether
/// anything changed; the caller writes the config and reloads the firewall.
///
/// A redirect with `reflection '0'` gets an empty list: fw4 validates the
/// names before it reads `reflection`.
pub(crate) fn sync_hairpin(
    firewall: &mut uciedit::Config<'_>,
    wan_v4: &[Ipv4Addr],
) -> Result<bool, Error> {
    let public: Vec<IpAddr> = wan_v4.iter().copied().map(IpAddr::V4).collect();
    let mut changed = false;
    for i in 0..firewall.sections.len() {
        let Ok(mut redirect) = firewall.sections[i].get::<FirewallRedirect>() else {
            continue;
        };
        if redirect._pp_id.is_none() && redirect._apf_label.is_none() {
            continue;
        }
        if redirect.reflection == Some(false) {
            if !redirect.reflection_zone.is_empty() {
                redirect.reflection_zone.clear();
                firewall.sections[i].set(&redirect)?;
                changed = true;
            }
            continue;
        }
        let Some(dest) = redirect.dest.clone() else {
            continue;
        };
        let zones = hairpin_zones(firewall, &redirect.src, &dest, &public);
        if redirect.reflection_zone != zones {
            redirect.reflection_zone = zones;
            firewall.sections[i].set(&redirect)?;
            changed = true;
        }
    }
    changed |= sync_hairpin_rules(firewall)?;
    Ok(changed)
}

/// Admits a router service at the router's public address: hostname routes,
/// the HTTP redirect in front of them, or an inbound VPN's listen port.
fn is_public_router_service(rule: &FirewallRule) -> bool {
    rule.src == crate::profiles::DEFAULT_WAN_ZONE
        && rule.target == FirewallTarget::ACCEPT
        && rule._pp_hairpin.is_none()
        && (rule._apf_label.as_deref() == Some(crate::port_control::KIND_SNI)
            || crate::vpn_server::is_wireguard_rule(rule))
}

/// Rebuilds the LAN-side copies of WAN admission rules wholesale; nothing
/// else maintains them.
///
/// IPv6 has no DNAT to reflect, so each unrestricted `pp_*_v6` WAN rule is
/// copied once per hairpin zone (its own excluded — same-zone traffic never
/// crosses the router) with only `src` changed. Each public router service
/// is copied once per non-masquerading zone, which reaches it at the public
/// address as the Internet does.
pub(crate) fn sync_hairpin_rules(firewall: &mut uciedit::Config<'_>) -> Result<bool, Error> {
    let lan_zones: Vec<String> = firewall
        .sections
        .iter()
        .filter_map(|s| s.get::<FirewallZone>().ok())
        .filter(|zone| zone.masq != Some(true))
        .map(|zone| zone.name)
        .collect::<BTreeSet<String>>()
        .into_iter()
        .collect();
    let mut desired: Vec<(String, FirewallRule)> = Vec::new();
    for section in &firewall.sections {
        let Ok(rule) = section.get::<FirewallRule>() else {
            continue;
        };
        if is_public_router_service(&rule) {
            let stem = section
                .name()
                .map(|name| name.into_owned())
                .unwrap_or_else(|| uci_name_fragment(&rule.name));
            for zone in lan_zones.iter().filter(|zone| **zone != rule.src) {
                let copy = FirewallRule {
                    name: format!("{} from {zone}", rule.name),
                    src: zone.clone(),
                    _apf_label: None,
                    _pp_hairpin: Some("1".into()),
                    ..rule.clone()
                };
                desired.push((format!("{stem}_{}", uci_name_fragment(zone)), copy));
            }
            continue;
        }
        if !is_pp_v6_rule(&rule) || rule._pp_hairpin.is_some() || rule.src_ip.is_some() {
            continue;
        }
        let (Some(dest), Some(name)) = (rule.dest.clone(), section.name()) else {
            continue;
        };
        let stem = name.strip_suffix("_v6").unwrap_or(&name).to_string();
        let public: Vec<IpAddr> = rule
            .dest_ip
            .as_deref()
            .and_then(|a| a.parse::<Ipv6Addr>().ok())
            .map(IpAddr::V6)
            .into_iter()
            .collect();
        for zone in hairpin_zones(firewall, &rule.src, &dest, &public) {
            if zone == dest {
                continue;
            }
            let copy = FirewallRule {
                src: zone.clone(),
                _pp_hairpin: Some("1".into()),
                ..rule.clone()
            };
            desired.push((format!("{stem}_v6_{}", uci_name_fragment(&zone)), copy));
        }
    }
    let existing: Vec<(String, FirewallRule)> = firewall
        .sections
        .iter()
        .filter_map(|s| {
            let rule = s.get::<FirewallRule>().ok()?;
            rule._pp_hairpin.as_ref()?;
            Some((s.name()?.to_string(), rule))
        })
        .collect();
    if existing == desired {
        return Ok(false);
    }
    firewall.sections.retain(|s| {
        s.get::<FirewallRule>()
            .ok()
            .is_none_or(|r| r._pp_hairpin.is_none())
    });
    for (name, rule) in &desired {
        firewall.append(rule, Some(name))?;
    }
    Ok(true)
}

fn uci_name_fragment(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

/// Rewrites the hairpin projections and nothing else; the caller reloads the
/// firewall. Run by the WAN-schedule crontab between its `uci commit` and
/// its firewall reload, where the blackout REJECT it just wrote must also
/// take the hairpin away, and by the `wan` hotplug hook, where a new WAN
/// address changes which Whitelist and Blacklist entries cover it.
pub async fn sync_hairpin_cmd<C: CtrlContext>(ctx: C) -> Result<Value, Error> {
    let wan_v4 = ctx.wan_ipv4_addrs();
    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, &["firewall"]).await?;
        if !sync_hairpin(&mut cfgs["firewall"], &wan_v4)? {
            return Ok(Value::Null);
        }
        match dump_all(ctx.uci_root(), cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(e) => return Err(e.into()),
            Ok(()) => return Ok(Value::Null),
        }
    }
}

/// fw4 loads every file here into its top-level `forward` chain, ahead of
/// zone dispatch.
const HAIRPIN_ACCEPT_PATH: &str =
    "/usr/share/nftables.d/chain-pre/forward/10-startwrt-hairpin-accept.nft";

/// Passes a hairpinned flow through the client zone's forward chain, which
/// fw4 only does in the redirect's own `src` and `dest` zones. Any future
/// DNAT into the LAN inherits it; which zones hold a reflected DNAT at all is
/// decided per redirect by `reflection_zone`.
const HAIRPIN_ACCEPT: &str = "\
# A published port is a public resource, reachable at the router's public
# address from every Security Profile that could reach it from the Internet
# or can already reach the device on the LAN. Which of those zones hold the
# reflected DNAT for a redirect is decided by its `reflection_zone` list
# (startwrt published-ports); fw4 accepts a DNAT'd flow only in the
# redirect's own src and dest zones, so the reflected flow from any other
# zone reaches that zone's forward chain and needs this accept ahead of the
# zone policy. Every DNAT'd flow matches: the only DNAT into the LAN is a
# published port or an automatic (PCP/UPnP) forward.
ct status dnat accept comment \"!startwrt: Accept hairpinned port forwards\"
";

/// Installs [`HAIRPIN_ACCEPT`] if it is missing or stale. Returns whether it
/// wrote.
async fn ensure_hairpin_accept() -> Result<bool, Error> {
    let current = tokio::fs::read_to_string(HAIRPIN_ACCEPT_PATH)
        .await
        .is_ok_and(|c| c == HAIRPIN_ACCEPT);
    if current {
        return Ok(false);
    }
    let dir = std::path::Path::new(HAIRPIN_ACCEPT_PATH)
        .parent()
        .expect("nft include path has a directory");
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| Error::new(eyre!("mkdir {}: {e}", dir.display()), ErrorKind::Filesystem))?;
    tokio::fs::write(HAIRPIN_ACCEPT_PATH, HAIRPIN_ACCEPT)
        .await
        .map_err(|e| {
            Error::new(
                eyre!("write {HAIRPIN_ACCEPT_PATH}: {e}"),
                ErrorKind::Filesystem,
            )
        })?;
    Ok(true)
}

/// Loaded by fw4 in the same transaction as the rules it guards.
const V6_MAC_BIND_PATH: &str = "/usr/share/nftables.d/ruleset-pre/11-startwrt-pp-v6-bind.nft";

/// Renders the bridge table that sends traffic for each enabled IPv6 published
/// port's address only to the MAC the port was published for.
fn v6_mac_bind_ruleset(firewall: &uciedit::Config<'_>) -> String {
    let mut bindings: BTreeMap<Ipv6Addr, BTreeSet<String>> = BTreeMap::new();
    for section in &firewall.sections {
        let Ok(rule) = section.get::<FirewallRule>() else {
            continue;
        };
        if !is_pp_v6_rule(&rule) || rule.enabled.as_deref() == Some("0") {
            continue;
        }
        let Some(addr) = rule.dest_ip.as_deref().and_then(|s| s.parse().ok()) else {
            continue;
        };
        let Some(mac) = rule._pp_mac.filter(|m| validate_mac(m)) else {
            continue;
        };
        bindings
            .entry(addr)
            .or_default()
            .insert(mac.to_ascii_lowercase());
    }

    let mut out = String::from(
        "# Generated by startwrt from the pp_*_v6 rules in /etc/config/firewall.\n\
         table bridge startwrt_pp_v6_bind\n\
         delete table bridge startwrt_pp_v6_bind\n\
         table bridge startwrt_pp_v6_bind {\n\
         \tchain output {\n\
         \t\ttype filter hook output priority filter; policy accept;\n",
    );
    for (addr, macs) in &bindings {
        let macs: Vec<&str> = macs.iter().map(String::as_str).collect();
        out.push_str(&format!(
            "\t\tether type ip6 @nh,192,128 {:#034x} ether daddr != {{ {} }} counter drop\n",
            u128::from(*addr),
            macs.join(", "),
        ));
    }
    out.push_str("\t}\n}\n");
    out
}

/// Re-renders [`V6_MAC_BIND_PATH`] from the firewall config on disk. Takes
/// effect on the next firewall reload. Returns whether it wrote.
pub(crate) async fn sync_v6_mac_bind(uci_root: impl AsRef<std::path::Path>) -> Result<bool, Error> {
    sync_v6_mac_bind_file(uci_root.as_ref(), std::path::Path::new(V6_MAC_BIND_PATH)).await
}

async fn sync_v6_mac_bind_file(
    uci_root: &std::path::Path,
    path: &std::path::Path,
) -> Result<bool, Error> {
    sync_nft_include(uci_root, path, &["firewall"], |cfgs| {
        v6_mac_bind_ruleset(&cfgs["firewall"])
    })
    .await
}

/// Writes `render`'s output from the named configs on disk to an nft include,
/// atomically. Returns whether it wrote.
pub(crate) async fn sync_nft_include(
    uci_root: &std::path::Path,
    path: &std::path::Path,
    configs: &[&str],
    render: impl FnOnce(&uciedit::Configs<'_>) -> String,
) -> Result<bool, Error> {
    let dir = path.parent().expect("nft include path has a directory");
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| Error::new(eyre!("mkdir {}: {e}", dir.display()), ErrorKind::Filesystem))?;
    // A stable inode serializes CLI and daemon writers across atomic renames.
    let lock_path = path.with_extension("lock");
    let _lock = tokio::task::spawn_blocking(move || {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)?;
        fd_lock_rs::FdLock::lock(file, fd_lock_rs::LockType::Exclusive, true).map_err(|e| {
            Error::new(
                eyre!("lock {}: {e}", lock_path.display()),
                ErrorKind::Filesystem,
            )
        })
    })
    .await
    .map_err(|e| Error::new(eyre!("lock task panicked: {e}"), ErrorKind::Incoherent))??;
    let bytes = uciedit::read_all(uci_root, configs).await?;
    let ruleset = {
        let arena = Arena::new();
        let cfgs = bytes.parse(&arena)?;
        render(&cfgs)
    };
    if tokio::fs::read_to_string(path)
        .await
        .is_ok_and(|c| c == ruleset)
    {
        return Ok(false);
    }
    // A torn include fails the whole ruleset.
    let tmp = path.with_extension("nft.tmp");
    tokio::fs::write(&tmp, &ruleset)
        .await
        .map_err(|e| Error::new(eyre!("write {}: {e}", tmp.display()), ErrorKind::Filesystem))?;
    tokio::fs::rename(&tmp, path).await.map_err(|e| {
        Error::new(
            eyre!("rename {}: {e}", path.display()),
            ErrorKind::Filesystem,
        )
    })?;
    Ok(true)
}

/// [`sync_v6_mac_bind`] ahead of a reload the caller makes regardless.
pub(crate) async fn sync_v6_mac_bind_logged(uci_root: impl AsRef<std::path::Path>) {
    if let Err(e) = sync_v6_mac_bind(uci_root).await {
        tracing::error!("published-ports: IPv6 MAC binding not updated: {e}");
    }
}

/// Boot heal: install the hairpin accept and the IPv6 MAC binding
/// (daemon-side so OTA-updated routers converge on first boot) and re-derive
/// every hairpin projection — a router that carried published ports before
/// the sync existed, or whose config was edited by hand, can hold stale lists,
/// including names of deleted zones that fw4 rejects whole redirects over.
/// Reloads the firewall once, only if something changed.
pub async fn heal_published_ports(uci_root: impl AsRef<std::path::Path>) -> Result<(), Error> {
    let installed = ensure_hairpin_accept().await.unwrap_or_else(|e| {
        tracing::error!("published-ports: hairpin accept not installed: {e}");
        false
    });
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root.as_ref(), &arena, &["firewall"]).await?;
    let changed = sync_hairpin(&mut cfgs["firewall"], &crate::system::wan_ipv4_addrs())?;
    if changed {
        dump_all(uci_root.as_ref(), cfgs).await?;
    }
    drop(arena);
    let bound = sync_v6_mac_bind(uci_root.as_ref())
        .await
        .unwrap_or_else(|e| {
            tracing::error!("published-ports: IPv6 MAC binding not installed: {e}");
            false
        });
    if installed || changed || bound {
        tracing::info!(
            "published-ports: firewall state healed (hairpin accept installed: {installed}, projections rewritten: {changed}, IPv6 MAC binding rewritten: {bound}); reloading firewall"
        );
        reload_firewall();
    }
    Ok(())
}

/// Apply firewall config changes.
///
/// `reload` renders the ruleset and hands it to a single `nft -f` transaction
/// (`table` / `flush table` / `table {…}`), so the change lands atomically and a
/// bad ruleset aborts leaving the old one live. `restart` instead runs `stop`
/// — `nft delete table inet fw4` — and then `start`, as two separate
/// invocations: in between, the router has no firewall and no NAT at all. Every
/// published-port change used to open that window.
///
/// `fw4 reload` refuses to run when the firewall isn't loaded (it requires
/// existing state), which is the one case `restart` handled and this doesn't —
/// so fall back to it there, and only there.
pub(crate) fn reload_firewall() {
    tokio::spawn(async {
        if let Err(e) = reload_firewall_wait().await {
            tracing::error!("failed to activate firewall changes: {e}");
        }
    });
}

pub(crate) async fn reload_firewall_wait() -> Result<(), Error> {
    match crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/firewall").arg("reload"))
        .await
    {
        Ok(status) if status.success() => return Ok(()),
        Ok(status) => {
            tracing::warn!("firewall reload exited {status}; falling back to restart")
        }
        Err(e) => tracing::warn!("could not reload firewall ({e}); falling back to restart"),
    }
    let status =
        crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/firewall").arg("restart"))
            .await?;
    if status.success() {
        Ok(())
    } else {
        Err(Error::new(
            eyre!("firewall restart exited {status}"),
            ErrorKind::Network,
        ))
    }
}

pub(crate) fn reload_dnsmasq() {
    crate::devices::reload_dnsmasq();
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use rpc_toolkit::Context;
    use tokio::runtime::Runtime;

    use super::*;
    use crate::utils::DeserializeStdin;
    use crate::CtrlContext;

    #[tokio::test]
    async fn a_neighbor_resolves_to_the_zone_of_its_vlans_profile() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("startwrt"),
            "config profile 'lan'\n\toption fullname 'Admin'\n\toption interface 'lan'\n\toption vlan_tag '10'\n\n\
             config profile 'guest'\n\toption fullname 'Guest'\n\toption interface 'guest'\n\toption vlan_tag '101'\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("firewall"),
            "config zone\n\toption name 'lan'\n\tlist network 'lan'\n\toption input 'ACCEPT'\n\
             \toption output 'ACCEPT'\n\toption forward 'ACCEPT'\n\n\
             config zone\n\toption name 'vlan_guest'\n\tlist network 'guest'\n\toption input 'ACCEPT'\n\
             \toption output 'ACCEPT'\n\toption forward 'ACCEPT'\n",
        )
        .unwrap();
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["startwrt", "firewall"])
            .await
            .unwrap();
        assert_eq!(
            zone_for_arp_iface(&cfgs, "br-lan.10").as_deref(),
            Some("lan")
        );
        assert_eq!(zone_for_arp_iface(&cfgs, "br-lan").as_deref(), Some("lan"));
        assert_eq!(
            zone_for_arp_iface(&cfgs, "br-lan.101").as_deref(),
            Some("vlan_guest")
        );
        assert_eq!(zone_for_arp_iface(&cfgs, "br-lan.1"), None);
    }

    #[derive(Clone)]
    struct TestContext(PathBuf);

    impl Context for TestContext {
        fn runtime(&self) -> Option<Arc<Runtime>> {
            None
        }
    }

    impl CtrlContext for TestContext {
        fn uci_root(&self) -> PathBuf {
            self.0.clone()
        }
        fn effectful(&self) -> bool {
            false
        }
    }

    fn setup_firewall(dir: &std::path::Path, content: &str) {
        std::fs::write(dir.join("firewall"), content).unwrap();
    }

    // ── is_gua tests ──

    #[test]
    fn test_is_gua() {
        // Global Unicast (2000::/3) — the only WAN-reachable scope.
        assert!(is_gua("2001:db8::1"));
        assert!(is_gua("2606:4700::1111"));
        assert!(is_gua("3fff::1")); // upper edge of 2000::/3
        assert!(is_gua("2001:DB8::1")); // case-insensitive (parsed, not string-matched)

        // Not global.
        assert!(!is_gua("fd00::1")); // ULA
        assert!(!is_gua("fc00::1")); // ULA
        assert!(!is_gua("fe80::1")); // link-local
        assert!(!is_gua("::1")); // loopback
        assert!(!is_gua("::")); // unspecified
        assert!(!is_gua("1fff::1")); // just below 2000::/3
        assert!(!is_gua("4000::1")); // just above 2000::/3
                                     // Regression: the old prefix-string heuristic wrongly classified
                                     // deprecated site-local (fec0::/10) as global; the parsed range check
                                     // correctly rejects it.
        assert!(!is_gua("fec0::1"));

        // Garbage never parses → not global.
        assert!(!is_gua("not-an-ip"));
        assert!(!is_gua(""));
    }

    // ── recombine_gua tests ──

    #[test]
    fn test_recombine_gua() {
        let p: Ipv6Addr = "2001:db8:abcd::".parse().unwrap();

        // /64: high 64 from prefix, low 64 from the hostid suffix.
        assert_eq!(
            recombine_gua(p, 64, "dead:beef:0:50").unwrap(),
            "2001:db8:abcd:0:dead:beef:0:50"
                .parse::<Ipv6Addr>()
                .unwrap()
        );
        // Short suffix (just the last hextet).
        assert_eq!(
            recombine_gua(p, 64, "50").unwrap(),
            "2001:db8:abcd::50".parse::<Ipv6Addr>().unwrap()
        );

        // A rotated prefix keeps the same suffix → new address.
        let p2: Ipv6Addr = "2001:db8:9999::".parse().unwrap();
        assert_eq!(
            recombine_gua(p2, 64, "50").unwrap(),
            "2001:db8:9999::50".parse::<Ipv6Addr>().unwrap()
        );

        // Non-/64 boundary (/48): the prefix supplies the top 3 hextets and the
        // hostid (lower 64 bits) supplies the rest — proving the mask width is
        // honored rather than hard-coded to /64.
        assert_eq!(
            recombine_gua("2001:db8:abcd::".parse().unwrap(), 48, "dead:beef:0:50").unwrap(),
            "2001:db8:abcd:0:dead:beef:0:50"
                .parse::<Ipv6Addr>()
                .unwrap()
        );

        // Garbage suffix → None.
        assert!(recombine_gua(p, 64, "not-a-suffix").is_none());
        assert!(recombine_gua(p, 200, "50").is_none());
    }

    // ── rewrite_v6_dest_ips / reconcile tests ──

    const V6_FW: &str = "\
config redirect 'pp_a'
\toption name 'NAS v4'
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

config rule 'pp_a_v6'
\toption name 'NAS v6'
\toption src 'wan'
\toption dest 'lan'
\toption target 'ACCEPT'
\tlist proto 'tcp'
\toption dest_port '443'
\toption dest_ip '2001:db8:abcd:0:dead:beef:0:50'
\toption family 'ipv6'
\toption enabled '1'
\toption _pp_id 'a'
\toption _pp_mac 'AA:AA:AA:AA:AA:AA'
";

    async fn rewrite_fixture(
        fw: &str,
        prefix: &str,
        device_ipv6: &[(&str, &str)],
        hostids: &[(&str, &str)],
    ) -> (usize, String) {
        // Single-prefix router: every hostid MAC recombines with that prefix,
        // mirroring reconcile's sole-assignment fallback.
        let recombine: Vec<(&str, &str)> = hostids.iter().map(|&(m, _)| (m, prefix)).collect();
        rewrite_fixture_multi(fw, device_ipv6, hostids, &recombine).await
    }

    async fn rewrite_fixture_multi(
        fw: &str,
        device_ipv6: &[(&str, &str)],
        hostids: &[(&str, &str)],
        recombine: &[(&str, &str)],
    ) -> (usize, String) {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(dir.path(), fw);
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["firewall", "dhcp"])
            .await
            .unwrap();
        // V6_FW's rule forwards into "lan".
        let target = |mac: &str| (mac.to_string(), "lan".to_string());
        let dev: HashMap<V6Target, String> = device_ipv6
            .iter()
            .map(|(m, a)| (target(m), a.to_string()))
            .collect();
        let hid: HashMap<V6Target, String> = hostids
            .iter()
            .map(|(m, s)| (target(m), s.to_string()))
            .collect();
        let rec: HashMap<V6Target, (Ipv6Addr, u8)> = recombine
            .iter()
            .map(|(m, p)| (target(m), (p.parse().unwrap(), 64)))
            .collect();
        let changed = rewrite_v6_dest_ips(&mut cfgs, &dev, &hid, &rec).unwrap();
        dump_all(dir.path(), cfgs).await.unwrap();
        let content = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        (changed, content)
    }

    #[tokio::test]
    async fn reconcile_reconstructs_from_hostid_when_offline() {
        // Prefix rotated to 2001:db8:9999::/64; device offline (no live addr) but
        // has a pinned hostid → dest_ip rebuilt from prefix + suffix.
        let (changed, content) = rewrite_fixture(
            V6_FW,
            "2001:db8:9999::",
            &[],
            &[("AA:AA:AA:AA:AA:AA", "dead:beef:0:50")],
        )
        .await;
        assert_eq!(changed, 1);
        assert!(
            content.contains("option dest_ip '2001:db8:9999:0:dead:beef:0:50'"),
            "v6 rule should be rebuilt to the new prefix, got:\n{content}"
        );
        // IPv4 redirect must be untouched.
        assert!(content.contains("option dest_ip '192.168.1.50'"));
    }

    #[tokio::test]
    async fn reconcile_prefers_live_address() {
        // Live neighbor address wins over hostid reconstruction.
        let (changed, content) = rewrite_fixture(
            V6_FW,
            "2001:db8:9999::",
            &[("AA:AA:AA:AA:AA:AA", "2001:db8:9999::abcd")],
            &[("AA:AA:AA:AA:AA:AA", "dead:beef:0:50")],
        )
        .await;
        assert_eq!(changed, 1);
        assert!(
            content.contains("option dest_ip '2001:db8:9999::abcd'"),
            "got:\n{content}"
        );
    }

    #[tokio::test]
    async fn reconcile_noop_when_already_current() {
        // Prefix unchanged → nothing rewritten, no churn.
        let (changed, _content) = rewrite_fixture(
            V6_FW,
            "2001:db8:abcd::",
            &[],
            &[("AA:AA:AA:AA:AA:AA", "dead:beef:0:50")],
        )
        .await;
        assert_eq!(changed, 0);
    }

    #[tokio::test]
    async fn reconcile_leaves_rule_when_no_source() {
        // Device offline and no hostid → rule left as-is rather than wiped.
        let (changed, content) = rewrite_fixture(V6_FW, "2001:db8:9999::", &[], &[]).await;
        assert_eq!(changed, 0);
        assert!(content.contains("option dest_ip '2001:db8:abcd:0:dead:beef:0:50'"));
    }

    /// The same MAC's forward into another zone is another device's.
    #[tokio::test]
    async fn reconcile_resolves_each_rule_in_its_own_zone() {
        let guest_rule = V6_FW
            .split("config rule 'pp_a_v6'")
            .nth(1)
            .unwrap()
            .replace("'lan'", "'vlan_guest'")
            .replace("_pp_id 'a'", "_pp_id 'b'");
        let fw = format!("{V6_FW}\nconfig rule 'pp_b_v6'{guest_rule}");
        let (changed, content) = rewrite_fixture(
            &fw,
            "2001:db8:9999::",
            &[("AA:AA:AA:AA:AA:AA", "2001:db8:9999::abcd")],
            &[],
        )
        .await;
        assert_eq!(changed, 1);
        assert_eq!(
            content
                .matches("option dest_ip '2001:db8:9999::abcd'")
                .count(),
            1,
            "{content}"
        );
        assert!(content.contains("option dest_ip '2001:db8:abcd:0:dead:beef:0:50'"));
    }

    #[tokio::test]
    async fn reconcile_leaves_rule_when_device_bridge_unknown() {
        // A hostid exists but the device's bridge (and so its /64) can't be
        // determined on a multi-prefix router: recombining with some other
        // bridge's /64 would target an address the device never owns, so the
        // rule must be left untouched instead.
        let (changed, content) = rewrite_fixture_multi(
            V6_FW,
            &[],
            &[("AA:AA:AA:AA:AA:AA", "dead:beef:0:50")],
            &[], // no recombine prefix resolved for this MAC
        )
        .await;
        assert_eq!(changed, 0);
        assert!(content.contains("option dest_ip '2001:db8:abcd:0:dead:beef:0:50'"));
    }

    // ── compute_status stale-prefix tests ──

    fn raw_v6_port(ipv4: bool, dest_ipv6: Option<&str>) -> RawPort {
        RawPort {
            id: "x".into(),
            enabled: true,
            label: "X".into(),
            device_mac: "AA:AA:AA:AA:AA:AA".into(),
            ports: "443".into(),
            protocol: Protocol::Tcp,
            ipv4,
            ipv6: true,
            ipv4_public_port: None,
            source: "any".into(),
            override_wan_ports: false,
            dest_ipv6: dest_ipv6.map(str::to_string),
            dest_ipv4: None,
            dest_zone: None,
        }
    }

    fn online_device(ipv4: Option<&str>, ipv6: Option<&str>) -> Device {
        Device {
            mac: Some("AA:AA:AA:AA:AA:AA".into()),
            name: "Dev".into(),
            custom_name: None,
            hostname: None,
            status: DeviceStatus::Online,
            connection: None,
            ipv4: ipv4.map(str::to_string),
            ipv6: ipv6.map(str::to_string),
            ipv4_static: false,
            ipv4_reservations: Vec::new(),
            profile_network: None,
            allow_auto_port_forward: false,
            auto_port_forward_requests: Vec::new(),
            allow_dns_injection: false,
            dns_injection_requested: false,
            allow_router_advertisements: false,
            security_profile: None,
            speed: None,
            data_usage: None,
        }
    }

    fn on_guest(mut dev: Device) -> Device {
        dev.security_profile = Some("Guest".into());
        dev.profile_network = Some("192.168.101.1/24".into());
        dev
    }

    #[test]
    fn status_inactive_for_a_port_of_another_profile() {
        let dev = on_guest(online_device(
            Some("192.168.101.20"),
            Some("2001:db8:abcd::99"),
        ));
        let both = raw_v6_port(true, Some("2001:db8:abcd::99"));
        let (status, reason) = compute_status(&both, Some(&dev), true, Some("Admin"));
        assert!(
            matches!(status, PublishedPortStatus::Inactive),
            "{status:?}"
        );
        assert_eq!(
            reason.as_deref(),
            Some("Applies when the device is on the Admin profile")
        );
        let (status, _) = compute_status(&both, Some(&dev), false, Some("Admin"));
        assert!(
            matches!(status, PublishedPortStatus::Inactive),
            "{status:?}"
        );

        let (status, _) = compute_status(&both, Some(&dev), true, Some("Guest"));
        assert!(matches!(status, PublishedPortStatus::Active), "{status:?}");
    }

    #[test]
    fn status_of_an_unplaced_or_offline_device_is_not_inactive() {
        let port = RawPort {
            ipv6: false,
            ..raw_v6_port(true, None)
        };
        let unplaced = online_device(Some("192.168.1.50"), None);
        let (status, _) = compute_status(&port, Some(&unplaced), true, Some("Admin"));
        assert!(matches!(status, PublishedPortStatus::Active), "{status:?}");

        let mut offline = on_guest(online_device(Some("192.168.101.20"), None));
        offline.status = DeviceStatus::Offline;
        let (status, _) = compute_status(&port, Some(&offline), true, Some("Admin"));
        assert!(matches!(status, PublishedPortStatus::Paused), "{status:?}");
    }

    #[test]
    fn status_error_when_ipv4_is_missing_and_v6_prefix_is_stale() {
        let dev = online_device(None, Some("2001:db8:9999::99"));
        let port = raw_v6_port(true, Some("2001:db8:abcd::99"));

        let (status, _) = compute_status(&port, Some(&dev), true, None);
        assert!(matches!(status, PublishedPortStatus::Error), "{status:?}");
    }

    #[test]
    fn status_active_when_v6_prefix_matches() {
        // Same /64, different suffix → still in the live prefix, not stale.
        let port = raw_v6_port(false, Some("2001:db8:abcd::50"));
        let dev = online_device(None, Some("2001:db8:abcd::99"));
        let (status, _) = compute_status(&port, Some(&dev), true, None);
        assert!(matches!(status, PublishedPortStatus::Active));
    }

    #[test]
    fn status_error_when_v6_only_prefix_rotated() {
        // Rule on the old /64, device on a new /64 → stranded, v6-only → Error.
        let port = raw_v6_port(false, Some("2001:db8:abcd::50"));
        let dev = online_device(None, Some("2001:db8:9999::50"));
        let (status, reason) = compute_status(&port, Some(&dev), true, None);
        assert!(matches!(status, PublishedPortStatus::Error));
        assert_eq!(reason.as_deref(), Some("IPv6 address out of date"));
    }

    #[test]
    fn status_partial_when_dualstack_prefix_rotated() {
        // Dual-stack: v4 still works, only v6 stranded → Partial.
        let port = raw_v6_port(true, Some("2001:db8:abcd::50"));
        let dev = online_device(Some("192.168.1.50"), Some("2001:db8:9999::50"));
        let (status, reason) = compute_status(&port, Some(&dev), true, None);
        assert!(matches!(status, PublishedPortStatus::Partial));
        assert_eq!(reason.as_deref(), Some("IPv6 address out of date"));
    }

    #[test]
    fn status_not_stale_against_ula() {
        // Device only has a ULA (no GUA): the stale check must not fire (it's a
        // ULA-availability situation, not a rotated prefix).
        let port = raw_v6_port(false, Some("2001:db8:abcd::50"));
        let dev = online_device(None, Some("fd00:abcd::50"));
        let (status, _) = compute_status(&port, Some(&dev), true, None);
        // has_ipv6 is true (ULA present), GUA stale check skipped → Active.
        assert!(matches!(status, PublishedPortStatus::Active));
    }

    #[test]
    fn status_reports_router_without_gua() {
        let dev = online_device(Some("192.168.1.50"), Some("fd00:abcd::50"));
        let (status, reason) = compute_status(
            &raw_v6_port(true, Some("2001:db8:abcd::50")),
            Some(&dev),
            false,
            None,
        );
        assert!(matches!(status, PublishedPortStatus::Partial));
        assert_eq!(reason.as_deref(), Some("Router has no global IPv6 address"));
        let (status, reason) = compute_status(
            &raw_v6_port(false, Some("2001:db8:abcd::50")),
            Some(&dev),
            false,
            None,
        );
        assert!(matches!(status, PublishedPortStatus::Error));
        assert_eq!(reason.as_deref(), Some("Router has no global IPv6 address"));
    }

    // ── extract_ports tests ──

    #[tokio::test]
    async fn extract_empty_firewall() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(
            dir.path(),
            "\
config defaults
\toption input 'REJECT'
",
        );
        let arena = Arena::new();
        let ports = extract_ports(&arena, dir.path()).await.unwrap();
        assert!(ports.is_empty());
    }

    #[tokio::test]
    async fn extract_ipv4_only() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(
            dir.path(),
            "\
config redirect 'pp_abc123'
\toption name 'Web Server'
\toption src 'wan'
\toption dest 'lan'
\toption target 'DNAT'
\tlist proto 'tcp'
\toption src_dport '80'
\toption dest_port '80'
\toption enabled '1'
\toption _pp_id 'abc123'
\toption _pp_mac 'AA:BB:CC:DD:EE:FF'
",
        );
        let arena = Arena::new();
        let ports = extract_ports(&arena, dir.path()).await.unwrap();
        assert_eq!(ports.len(), 1);
        assert!(ports[0].ipv4);
        assert!(!ports[0].ipv6);
        assert_eq!(ports[0].id, "abc123");
        assert_eq!(ports[0].label, "Web Server");
        assert_eq!(ports[0].device_mac, "AA:BB:CC:DD:EE:FF");
    }

    #[tokio::test]
    async fn extract_ipv6_only() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(
            dir.path(),
            "\
config rule 'pp_abc123_v6'
\toption name 'Web Server v6'
\toption src 'wan'
\toption dest 'lan'
\toption target 'ACCEPT'
\tlist proto 'tcp'
\toption dest_port '80'
\toption family 'ipv6'
\toption enabled '1'
\toption _pp_id 'abc123'
\toption _pp_mac 'AA:BB:CC:DD:EE:FF'
",
        );
        let arena = Arena::new();
        let ports = extract_ports(&arena, dir.path()).await.unwrap();
        assert_eq!(ports.len(), 1);
        assert!(!ports[0].ipv4);
        assert!(ports[0].ipv6);
        assert_eq!(ports[0].id, "abc123");
    }

    #[tokio::test]
    async fn extract_paired_ipv4_ipv6() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(
            dir.path(),
            "\
config redirect 'pp_abc123'
\toption name 'Web Server'
\toption src 'wan'
\toption dest 'lan'
\toption target 'DNAT'
\tlist proto 'tcp'
\toption src_dport '80'
\toption dest_port '80'
\toption enabled '1'
\toption _pp_id 'abc123'
\toption _pp_mac 'AA:BB:CC:DD:EE:FF'

config rule 'pp_abc123_v6'
\toption name 'Web Server v6'
\toption src 'wan'
\toption dest 'lan'
\toption target 'ACCEPT'
\tlist proto 'tcp'
\toption dest_port '80'
\toption family 'ipv6'
\toption enabled '1'
\toption _pp_id 'abc123'
\toption _pp_mac 'AA:BB:CC:DD:EE:FF'
",
        );
        let arena = Arena::new();
        let ports = extract_ports(&arena, dir.path()).await.unwrap();
        assert_eq!(ports.len(), 1);
        assert!(ports[0].ipv4);
        assert!(ports[0].ipv6);
        assert_eq!(ports[0].id, "abc123");
    }

    #[tokio::test]
    async fn extract_legacy_no_pp_id() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(
            dir.path(),
            "\
config redirect 'pp_foo'
\toption name 'Legacy Port'
\toption src 'wan'
\toption dest 'lan'
\toption target 'DNAT'
\tlist proto 'tcp'
\toption src_dport '443'
\toption dest_port '443'
",
        );
        let arena = Arena::new();
        let ports = extract_ports(&arena, dir.path()).await.unwrap();
        assert_eq!(ports.len(), 1);
        assert_eq!(ports[0].id, "foo");
    }

    #[tokio::test]
    async fn extract_legacy_unnamed_ignored() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(
            dir.path(),
            "\
config redirect
\toption name 'Unnamed Port'
\toption src 'wan'
\toption dest 'lan'
\toption target 'DNAT'
\tlist proto 'tcp'
\toption src_dport '8080'
\toption dest_port '8080'
",
        );
        let arena = Arena::new();
        let ports = extract_ports(&arena, dir.path()).await.unwrap();
        // Redirects without pp_ prefix or _pp_id are not published ports
        assert!(ports.is_empty());
    }

    #[tokio::test]
    async fn extract_ignores_standard_firewall_rules() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(
            dir.path(),
            "\
config rule 'Allow_DHCPv6'
\toption name 'Allow-DHCPv6'
\toption src 'wan'
\toption proto 'udp'
\toption dest_port '546'
\toption family 'ipv6'
\toption target 'ACCEPT'

config rule 'Allow_MLD'
\toption name 'Allow-MLD'
\toption src 'wan'
\toption proto 'icmp'
\toption family 'ipv6'
\toption target 'ACCEPT'

config rule 'Allow_ICMPv6_Forward'
\toption name 'Allow-ICMPv6-Forward'
\toption src 'wan'
\toption dest '*'
\toption proto 'icmp'
\toption family 'ipv6'
\toption target 'ACCEPT'
",
        );
        let arena = Arena::new();
        let ports = extract_ports(&arena, dir.path()).await.unwrap();
        assert!(
            ports.is_empty(),
            "standard firewall rules should not appear as published ports"
        );
    }

    #[tokio::test]
    async fn extract_ignores_ghost_entries_with_empty_mac() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(
            dir.path(),
            "\
config redirect 'cfg0a0a0a'
\toption name 'Allow-DHCPv6'
\toption src 'wan'
\toption dest 'lan'
\toption target 'DNAT'
\tlist proto 'udp'
\toption src_dport '546'
\toption dest_port '546'
\toption enabled '1'
\toption _pp_id 'ghost1'
\toption _pp_mac ''

config rule 'cfg0b0b0b'
\toption name 'Allow-DHCPv6 v6'
\toption src 'wan'
\toption dest 'lan'
\toption target 'ACCEPT'
\tlist proto 'udp'
\toption dest_port '546'
\toption family 'ipv6'
\toption enabled '1'
\toption _pp_id 'ghost1'
\toption _pp_mac ''
",
        );
        let arena = Arena::new();
        let ports = extract_ports(&arena, dir.path()).await.unwrap();
        assert!(
            ports.is_empty(),
            "ghost entries with empty _pp_mac should be ignored"
        );
    }

    #[tokio::test]
    async fn extract_disabled() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(
            dir.path(),
            "\
config redirect 'pp_dis1'
\toption name 'Disabled Port'
\toption src 'wan'
\toption dest 'lan'
\toption target 'DNAT'
\tlist proto 'tcp'
\toption src_dport '22'
\toption dest_port '22'
\toption enabled '0'
\toption _pp_id 'dis1'
\toption _pp_mac 'AA:BB:CC:DD:EE:FF'
",
        );
        let arena = Arena::new();
        let ports = extract_ports(&arena, dir.path()).await.unwrap();
        assert_eq!(ports.len(), 1);
        assert!(!ports[0].enabled);
    }

    #[tokio::test]
    async fn extract_public_port_differs() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(
            dir.path(),
            "\
config redirect 'pp_pub1'
\toption name 'Custom Public Port'
\toption src 'wan'
\toption dest 'lan'
\toption target 'DNAT'
\tlist proto 'tcp'
\toption src_dport '9090'
\toption dest_port '80'
\toption enabled '1'
\toption _pp_id 'pub1'
\toption _pp_mac 'AA:BB:CC:DD:EE:FF'
",
        );
        let arena = Arena::new();
        let ports = extract_ports(&arena, dir.path()).await.unwrap();
        assert_eq!(ports.len(), 1);
        assert_eq!(ports[0].ipv4_public_port.as_deref(), Some("9090"));
    }

    #[tokio::test]
    async fn extract_public_port_same() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(
            dir.path(),
            "\
config redirect 'pp_pub2'
\toption name 'Same Public Port'
\toption src 'wan'
\toption dest 'lan'
\toption target 'DNAT'
\tlist proto 'tcp'
\toption src_dport '80'
\toption dest_port '80'
\toption enabled '1'
\toption _pp_id 'pub2'
\toption _pp_mac 'AA:BB:CC:DD:EE:FF'
",
        );
        let arena = Arena::new();
        let ports = extract_ports(&arena, dir.path()).await.unwrap();
        assert_eq!(ports.len(), 1);
        assert!(ports[0].ipv4_public_port.is_none());
    }

    // ── set() tests ──

    fn make_port(id: &str, ipv4: bool, ipv6: bool) -> PublishedPortInput {
        PublishedPortInput {
            id: id.to_string(),
            enabled: true,
            label: format!("Port {}", id),
            device_mac: "AA:BB:CC:DD:EE:FF".to_string(),
            ports: "80".to_string(),
            protocol: Protocol::Tcp,
            ipv4,
            ipv6,
            ipv4_public_port: None,
            source: "any".to_string(),
            override_wan_ports: false,
        }
    }

    #[tokio::test]
    async fn set_creates_redirect_and_rule() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(dir.path(), "");
        let ctx = TestContext(dir.path().to_path_buf());

        set(
            ctx,
            DeserializeStdin(PublishedPortsSetRequest {
                ports: vec![make_port("test1", true, false)],
            }),
        )
        .await
        .unwrap();

        let arena = Arena::new();
        let ports = extract_ports(&arena, dir.path()).await.unwrap();
        assert_eq!(ports.len(), 1);
        assert!(ports[0].ipv4);
        assert_eq!(ports[0].id, "test1");

        // Verify section names in raw config
        let content = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(
            content.contains("config redirect pp_test1"),
            "missing redirect section"
        );
    }

    #[tokio::test]
    async fn set_replaces_existing() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(
            dir.path(),
            "\
config redirect 'pp_old1'
\toption name 'Old Port'
\toption src 'wan'
\toption dest 'lan'
\toption target 'DNAT'
\tlist proto 'tcp'
\toption src_dport '22'
\toption dest_port '22'
\toption _pp_id 'old1'
\toption _pp_mac 'AA:BB:CC:DD:EE:FF'
",
        );
        let ctx = TestContext(dir.path().to_path_buf());

        set(
            ctx,
            DeserializeStdin(PublishedPortsSetRequest {
                ports: vec![make_port("new1", true, false)],
            }),
        )
        .await
        .unwrap();

        let arena = Arena::new();
        let ports = extract_ports(&arena, dir.path()).await.unwrap();
        assert_eq!(ports.len(), 1);
        assert_eq!(ports[0].id, "new1");

        let content = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(
            !content.contains("pp_old1"),
            "old section should be removed"
        );
    }

    #[tokio::test]
    async fn set_clears_all() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(
            dir.path(),
            "\
config redirect 'pp_del1'
\toption name 'To Delete'
\toption src 'wan'
\toption dest 'lan'
\toption target 'DNAT'
\tlist proto 'tcp'
\toption src_dport '80'
\toption dest_port '80'
\toption _pp_id 'del1'
\toption _pp_mac 'AA:BB:CC:DD:EE:FF'
",
        );
        let ctx = TestContext(dir.path().to_path_buf());

        set(
            ctx,
            DeserializeStdin(PublishedPortsSetRequest { ports: vec![] }),
        )
        .await
        .unwrap();

        let arena = Arena::new();
        let ports = extract_ports(&arena, dir.path()).await.unwrap();
        assert!(ports.is_empty());
    }

    #[tokio::test]
    async fn set_disabled_port() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(dir.path(), "");
        let ctx = TestContext(dir.path().to_path_buf());

        let mut port = make_port("dis1", true, true);
        port.enabled = false;

        set(
            ctx,
            DeserializeStdin(PublishedPortsSetRequest { ports: vec![port] }),
        )
        .await
        .unwrap();

        let arena = Arena::new();
        let ports = extract_ports(&arena, dir.path()).await.unwrap();
        assert_eq!(ports.len(), 1);
        assert!(!ports[0].enabled);

        let content = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(
            content.contains("option enabled '0'"),
            "expected 'option enabled 0' in:\n{content}"
        );
    }

    #[tokio::test]
    async fn set_custom_public_port() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(dir.path(), "");
        let ctx = TestContext(dir.path().to_path_buf());

        let mut port = make_port("pub1", true, false);
        port.ipv4_public_port = Some("9090".to_string());

        set(
            ctx,
            DeserializeStdin(PublishedPortsSetRequest { ports: vec![port] }),
        )
        .await
        .unwrap();

        let content = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(
            content.contains("option src_dport '9090'"),
            "public port should be 9090"
        );
        assert!(
            content.contains("option dest_port '80'"),
            "internal port should be 80"
        );

        let arena = Arena::new();
        let ports = extract_ports(&arena, dir.path()).await.unwrap();
        assert_eq!(ports[0].ipv4_public_port.as_deref(), Some("9090"));
    }

    #[tokio::test]
    async fn set_source_restriction() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(dir.path(), "");
        let ctx = TestContext(dir.path().to_path_buf());

        let mut port = make_port("src1", true, true);
        port.source = "10.0.0.0/24".to_string();

        set(
            ctx.clone(),
            DeserializeStdin(PublishedPortsSetRequest { ports: vec![port] }),
        )
        .await
        .unwrap();

        let content = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(content.contains("src_ip"), "expected src_ip in:\n{content}");
        assert!(
            content.contains("10.0.0.0/24"),
            "expected source CIDR in:\n{content}"
        );

        // Now test with "any" — no src_ip
        let port_any = make_port("src2", true, false);
        set(
            ctx,
            DeserializeStdin(PublishedPortsSetRequest {
                ports: vec![port_any],
            }),
        )
        .await
        .unwrap();

        let content = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(
            !content.contains("src_ip"),
            "source 'any' should not produce src_ip"
        );
    }

    // ── IPv6 rules for offline devices ──

    const KEPT_V6_FW: &str = "\
config redirect 'pp_a'
\toption name 'Port a'
\toption src 'wan'
\toption dest 'lan'
\toption target 'DNAT'
\tlist proto 'tcp'
\toption src_dport '80'
\toption dest_port '80'
\toption _pp_id 'a'
\toption _pp_mac 'AA:BB:CC:DD:EE:FF'

config rule 'pp_a_v6'
\toption name 'Port a'
\toption src 'wan'
\toption dest 'lan'
\toption target 'ACCEPT'
\tlist proto 'tcp'
\toption dest_port '80'
\toption dest_ip '2001:db8::50'
\toption family 'ipv6'
\toption enabled '1'
\toption _pp_id 'a'
\toption _pp_mac 'AA:BB:CC:DD:EE:FF'

config rule 'pp_v6only_v6'
\toption name 'Port v6only'
\toption src 'wan'
\toption dest 'lan'
\toption target 'ACCEPT'
\tlist proto 'tcp'
\toption dest_port '80'
\toption dest_ip '2001:db8::60'
\toption family 'ipv6'
\toption enabled '1'
\toption _pp_id 'v6only'
\toption _pp_mac 'aa:bb:cc:dd:ee:ff'
";

    async fn set_ports(dir: &std::path::Path, ports: Vec<PublishedPortInput>) -> Vec<RawPort> {
        set(
            TestContext(dir.to_path_buf()),
            DeserializeStdin(PublishedPortsSetRequest { ports }),
        )
        .await
        .unwrap();
        let arena = Arena::new();
        let mut ports = extract_ports(&arena, dir).await.unwrap();
        ports.sort_by(|a, b| a.id.cmp(&b.id));
        ports
    }

    #[tokio::test]
    async fn set_keeps_v6_rule_of_offline_device() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(dir.path(), KEPT_V6_FW);
        let mut edited = make_port("a", true, true);
        edited.ports = "8080".into();

        let ports = set_ports(dir.path(), vec![edited, make_port("v6only", false, true)]).await;

        assert_eq!(ports.len(), 2);
        assert!(ports[0].ipv4 && ports[0].ipv6);
        assert_eq!(ports[0].ports, "8080");
        assert_eq!(ports[0].dest_ipv6.as_deref(), Some("2001:db8::50"));
        assert_eq!(ports[1].id, "v6only");
        assert!(ports[1].ipv6);
        assert_eq!(ports[1].dest_ipv6.as_deref(), Some("2001:db8::60"));
    }

    #[tokio::test]
    async fn set_keeps_v6_only_port_when_another_port_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(dir.path(), KEPT_V6_FW);

        let ports = set_ports(
            dir.path(),
            vec![
                make_port("a", true, true),
                make_port("v6only", false, true),
                make_port("new", true, false),
            ],
        )
        .await;

        let v6only = ports.iter().find(|p| p.id == "v6only").unwrap();
        assert!(!v6only.ipv4 && v6only.ipv6);
        assert_eq!(v6only.dest_ipv6.as_deref(), Some("2001:db8::60"));
    }

    #[tokio::test]
    async fn set_drops_kept_address_when_device_changes() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(dir.path(), KEPT_V6_FW);
        let mut moved = make_port("v6only", false, true);
        moved.device_mac = "11:22:33:44:55:66".into();

        let ports = set_ports(dir.path(), vec![make_port("a", true, true), moved]).await;

        assert!(ports.iter().all(|p| p.id != "v6only"));
    }

    #[tokio::test]
    async fn set_keeps_v6_rule_zone_of_offline_device() {
        let dir = tempfile::tempdir().unwrap();
        let fw = KEPT_V6_FW.replacen(
            "\toption dest 'lan'\n\toption target 'ACCEPT'\n\tlist proto 'tcp'\n\toption dest_port '80'\n\toption dest_ip '2001:db8::60'",
            "\toption dest 'guest'\n\toption target 'ACCEPT'\n\tlist proto 'tcp'\n\toption dest_port '80'\n\toption dest_ip '2001:db8::60'",
            1,
        );
        assert_ne!(fw, KEPT_V6_FW);
        setup_firewall(dir.path(), &fw);

        set_ports(
            dir.path(),
            vec![make_port("a", true, true), make_port("v6only", false, true)],
        )
        .await;

        let content = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        let arena = Arena::new();
        let cfg = uciedit::Config::parse_str(&arena, &content).unwrap();
        let dest_of = |name: &str| {
            cfg.sections
                .iter()
                .find(|s| s.name().as_deref() == Some(name))
                .and_then(|s| s.get::<FirewallRule>().ok())
                .and_then(|r| r.dest)
        };
        assert_eq!(dest_of("pp_v6only_v6").as_deref(), Some("guest"));
        assert_eq!(dest_of("pp_a_v6").as_deref(), Some("lan"));
    }

    fn v6_dests_of(fw: &str) -> HashMap<String, KeptV6Rule> {
        let arena = Arena::new();
        let cfg = uciedit::Config::parse_str(&arena, fw).unwrap();
        v6_rule_dests(&cfg)
    }

    #[test]
    fn neighbor_placement_prefers_the_verified_current_profile() {
        let neighbors = devices::parse_neigh_output(
            "192.168.1.50 dev br-lan.1 lladdr aa:bb:cc:dd:ee:ff DELAY\n\
             192.168.101.20 dev br-lan.101 lladdr aa:bb:cc:dd:ee:ff STALE\n",
        );
        let entries: Vec<&devices::ArpEntry> = neighbors.iter().collect();
        let live = HashSet::from(["192.168.101.20".to_string()]);
        let (ipv4, interface) = neighbor_ipv4_and_interface(&entries, &live, None);
        assert_eq!(ipv4.as_deref(), Some("192.168.101.20"));
        assert_eq!(interface.as_deref(), Some("br-lan.101"));
    }

    #[test]
    fn neighbor_placement_prefers_reachable_over_the_first_entry() {
        let neighbors = devices::parse_neigh_output(
            "192.168.1.50 dev br-lan.1 lladdr aa:bb:cc:dd:ee:ff STALE\n\
             192.168.101.20 dev br-lan.101 lladdr aa:bb:cc:dd:ee:ff REACHABLE\n",
        );
        let entries: Vec<&devices::ArpEntry> = neighbors.iter().collect();
        let (ipv4, interface) = neighbor_ipv4_and_interface(&entries, &HashSet::new(), None);
        assert_eq!(ipv4.as_deref(), Some("192.168.101.20"));
        assert_eq!(interface.as_deref(), Some("br-lan.101"));
    }

    #[test]
    fn neighbor_placement_breaks_a_tie_with_the_learned_bridge() {
        // A device that answers no ping leaves both entries STALE after a move.
        let neighbors = devices::parse_neigh_output(
            "192.168.1.50 dev br-lan.1 lladdr aa:bb:cc:dd:ee:ff STALE\n\
             192.168.101.20 dev br-lan.101 lladdr aa:bb:cc:dd:ee:ff STALE\n",
        );
        let entries: Vec<&devices::ArpEntry> = neighbors.iter().collect();
        let (ipv4, interface) =
            neighbor_ipv4_and_interface(&entries, &HashSet::new(), Some("br-lan.101"));
        assert_eq!(ipv4.as_deref(), Some("192.168.101.20"));
        assert_eq!(interface.as_deref(), Some("br-lan.101"));
    }

    #[test]
    fn neighbor_placement_without_ipv4_skips_a_stale_old_profile_entry() {
        let neighbors = devices::parse_neigh_output(
            "fe80::1 dev br-lan.1 lladdr aa:bb:cc:dd:ee:ff router STALE\n\
             fe80::1 dev br-lan.101 lladdr aa:bb:cc:dd:ee:ff router REACHABLE\n",
        );
        let entries: Vec<&devices::ArpEntry> = neighbors.iter().collect();
        let (ipv4, interface) = neighbor_ipv4_and_interface(&entries, &HashSet::new(), None);
        assert_eq!(ipv4, None);
        assert_eq!(interface.as_deref(), Some("br-lan.101"));
    }

    #[test]
    fn a_fresh_target_another_device_reserved_is_refused() {
        let arena = Arena::new();
        let dhcp = uciedit::Config::parse_str(
            &arena,
            "config host\n\toption mac '11:22:33:44:55:66'\n\toption name 'tv'\n\toption ip '192.168.1.50'\n",
        )
        .unwrap();
        let networks = vec![ProfileNetwork {
            vlan: 1,
            interface: "lan".into(),
            device: "br-lan.1".into(),
            name: "Admin".into(),
            address: Some("192.168.1.1/24".parse().unwrap()),
        }];
        let port = make_port("p", true, false);
        let taken: Ipv4Addr = "192.168.1.50".parse().unwrap();
        let err = reserves_target(&dhcp, &networks, &port, taken, None).expect_err("refused");
        assert!(err.to_string().contains("tv"), "{err}");
        assert!(!reserves_target(&dhcp, &networks, &port, taken, Some(taken)).unwrap());
        let free: Ipv4Addr = "192.168.1.51".parse().unwrap();
        assert!(reserves_target(&dhcp, &networks, &port, free, None).unwrap());
    }

    /// Targets each IPv4 port at its device's address.
    fn validate_device_addresses(
        ports: &[PublishedPortInput],
        device_info: &HashMap<String, DeviceNetInfo>,
        router_has_gua: bool,
        v6_dests: &HashMap<String, KeptV6Rule>,
    ) -> Result<(), Error> {
        let targets = ports
            .iter()
            .filter(|p| p.ipv4)
            .map(|p| {
                let target = device_info
                    .get(&p.device_mac.to_uppercase())
                    .and_then(|i| i.ipv4.as_deref()?.parse().ok());
                (p.id.clone(), target)
            })
            .collect();
        super::validate_device_addresses(ports, &targets, device_info, router_has_gua, v6_dests)
    }

    const PROFILE_FILES: [(&str, &str); 3] = [
        (
            "startwrt",
            "config profile lan\n\toption fullname 'Admin'\n\toption interface 'lan'\n\toption vlan_tag '1'\n\nconfig profile guest\n\toption fullname 'Guest'\n\toption interface 'guest'\n\toption vlan_tag '101'\n",
        ),
        (
            "network",
            "config interface 'lan'\n\toption device 'br-lan.1'\n\toption proto 'static'\n\toption ipaddr '192.168.1.1'\n\toption netmask '255.255.255.0'\n\nconfig interface 'guest'\n\toption device 'br-lan.101'\n\toption proto 'static'\n\toption ipaddr '192.168.101.1'\n\toption netmask '255.255.255.0'\n",
        ),
        (
            "dhcp",
            "config host 'host_aabbccddeeff'\n\toption mac 'AA:BB:CC:DD:EE:FF'\n\toption ip '192.168.1.50'\n\nconfig host 'host_aabbccddeeff_2'\n\toption mac 'AA:BB:CC:DD:EE:FF'\n\toption ip '192.168.101.60'\n",
        ),
    ];

    fn port_profile_dir(firewall: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, content) in PROFILE_FILES {
            std::fs::write(dir.path().join(name), content).unwrap();
        }
        setup_firewall(dir.path(), firewall);
        dir
    }

    const ADMIN_PORT: &str = "config zone\n\toption name 'lan'\n\tlist network 'lan'\n\nconfig zone\n\toption name 'guest'\n\tlist network 'guest'\n\nconfig redirect 'pp_p'\n\toption name 'Port p'\n\toption src 'wan'\n\toption dest 'lan'\n\toption target 'DNAT'\n\tlist proto 'tcp'\n\toption src_dport '80'\n\toption dest_port '80'\n\toption dest_ip '192.168.1.50'\n\toption enabled '1'\n\toption _pp_id 'p'\n\toption _pp_mac 'AA:BB:CC:DD:EE:FF'\n";

    #[tokio::test]
    async fn an_edited_port_keeps_its_profile() {
        let dir = port_profile_dir(ADMIN_PORT);
        let edited = PublishedPortInput {
            ports: "81".into(),
            ..make_port("p", true, false)
        };
        let ports = set_ports(dir.path(), vec![edited, make_port("q", true, false)]).await;
        let p = ports.iter().find(|p| p.id == "p").unwrap();
        assert_eq!(p.dest_ipv4.as_deref(), Some("192.168.1.50"));
        assert_eq!(p.dest_zone.as_deref(), Some("lan"));
        assert_eq!(p.ports, "81");
    }

    #[tokio::test]
    async fn a_kept_port_follows_its_profiles_reservation() {
        let dir = port_profile_dir(&ADMIN_PORT.replace("192.168.1.50", "192.168.1.49"));
        let ports = set_ports(dir.path(), vec![make_port("p", true, false)]).await;
        assert_eq!(ports[0].dest_ipv4.as_deref(), Some("192.168.1.50"));
    }

    #[tokio::test]
    async fn leaving_devices_are_those_with_settings_in_the_profile() {
        let dir = port_profile_dir(ADMIN_PORT);
        let arena = Arena::new();
        let cfgs = parse_all(
            dir.path(),
            &arena,
            &["dhcp", "firewall", "network", "startwrt"],
        )
        .await
        .unwrap();
        let lookup = Lookup::parse(TestContext(dir.path().to_path_buf()), &cfgs).unwrap();
        let leaving = HashMap::from([
            ("AA:BB:CC:DD:EE:FF".to_string(), "Admin".to_string()),
            ("11:22:33:44:55:66".to_string(), "Admin".to_string()),
        ]);
        let names = HashMap::from([("AA:BB:CC:DD:EE:FF".to_string(), "nas".to_string())]);
        let found = devices_leaving_profile(&cfgs, &lookup, &leaving, &names);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].mac, "AA:BB:CC:DD:EE:FF");
        assert_eq!(found[0].name.as_deref(), Some("nas"));
        assert_eq!(found[0].profile, "Admin");

        let elsewhere = HashMap::from([("AA:BB:CC:DD:EE:FF".to_string(), "Kids".to_string())]);
        assert!(devices_leaving_profile(&cfgs, &lookup, &elsewhere, &names).is_empty());
    }

    #[test]
    fn a_ports_profile_comes_from_its_address_else_its_zone() {
        let networks = vec![ProfileNetwork {
            vlan: 1,
            interface: "lan".into(),
            device: "br-lan.1".into(),
            name: "Admin".into(),
            address: Some("192.168.1.1/24".parse().unwrap()),
        }];
        let zones = HashMap::from([("guest".to_string(), "Guest".to_string())]);
        let mut port = RawPort {
            dest_ipv4: Some("192.168.1.50".into()),
            dest_zone: Some("guest".into()),
            ..raw_v6_port(true, None)
        };
        assert_eq!(port_profile(&port, &networks, &zones), Some("Admin"));
        port.dest_ipv4 = None;
        assert_eq!(port_profile(&port, &networks, &zones), Some("Guest"));
    }

    fn offline_device() -> HashMap<String, DeviceNetInfo> {
        HashMap::from([(
            "AA:BB:CC:DD:EE:FF".to_string(),
            DeviceNetInfo {
                ipv4: Some("192.168.1.50".into()),
                ipv6: None,
                ipv6_link_local_only: false,
                arp_interface: None,
                ipv6_neighbors: Vec::new(),
            },
        )])
    }

    #[test]
    fn a_fallback_address_comes_from_the_bridge_and_prefix() {
        let info = DeviceNetInfo {
            ipv6_neighbors: vec![
                ("2001:db8:1::66".into(), "br-lan.20".into()),
                ("2001:db8:20::5".into(), "br-lan.1".into()),
                ("fe80::1".into(), "br-lan.1".into()),
                ("2001:db8:1::50".into(), "br-lan.1".into()),
            ],
            ..offline_device().remove("AA:BB:CC:DD:EE:FF").unwrap()
        };
        let lan: (Ipv6Addr, u8) = ("2001:db8:1::".parse().unwrap(), 64);
        let guest: (Ipv6Addr, u8) = ("2001:db8:20::".parse().unwrap(), 64);
        assert_eq!(
            info.ipv6_on("br-lan.1", &[lan]).as_deref(),
            Some("2001:db8:1::50")
        );
        assert_eq!(info.ipv6_on("br-lan.20", &[guest]), None);
    }

    #[test]
    fn a_scoped_endpoint_never_falls_back_to_another_profiles_address() {
        let assignments = vec![("br-lan.1".into(), "2001:db8:1::".parse().unwrap(), 64)];
        let guest = "2001:db8:20::50";
        assert_eq!(
            published_ipv6_endpoint(None, Some(guest), &assignments),
            None
        );
        let admin = "2001:db8:1::50";
        assert_eq!(
            published_ipv6_endpoint(Some(admin.parse().unwrap()), Some(guest), &assignments)
                .as_deref(),
            Some(admin)
        );
        assert_eq!(
            published_ipv6_endpoint(None, Some(guest), &[]).as_deref(),
            Some(guest)
        );
    }

    #[test]
    fn validate_rejects_new_v6_intent_without_a_scoped_destination() {
        let info = DeviceNetInfo {
            ipv6: Some("2001:db8:1::50".into()),
            ipv6_neighbors: vec![("2001:db8:1::50".into(), "br-lan.1".into())],
            ..offline_device().remove("AA:BB:CC:DD:EE:FF").unwrap()
        };
        let current_prefix = ("2001:db8:2::".parse().unwrap(), 64);
        let resolved = info.ipv6_on("br-lan.1", &[current_prefix]);
        let dest = v6_dest(None, resolved.as_deref(), None);
        let port = make_port("new", false, true);
        let err = validate_v6_destination(&port, dest.as_deref()).unwrap_err();
        assert_eq!(err.kind, ErrorKind::MissingDeviceAddress);

        let kept = v6_dest(None, resolved.as_deref(), Some("2001:db8:1::50"));
        validate_v6_destination(&port, kept.as_deref()).unwrap();
        let disabled = PublishedPortInput {
            enabled: false,
            ..port
        };
        validate_v6_destination(&disabled, None).unwrap();
    }

    #[test]
    fn validate_rejects_new_v6_port_for_device_without_gua() {
        let err = validate_device_addresses(
            &[make_port("new", true, true)],
            &offline_device(),
            true,
            &v6_dests_of(KEPT_V6_FW),
        )
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::MissingDeviceAddress);
    }

    #[test]
    fn validate_rejects_v6_port_moved_to_device_without_gua() {
        let mut moved = make_port("v6only", false, true);
        moved.device_mac = "11:22:33:44:55:66".into();
        let err =
            validate_device_addresses(&[moved], &HashMap::new(), true, &v6_dests_of(KEPT_V6_FW))
                .unwrap_err();
        assert_eq!(err.kind, ErrorKind::MissingDeviceAddress);
    }

    #[test]
    fn validate_accepts_kept_v6_port_for_offline_device() {
        validate_device_addresses(
            &[make_port("a", true, true), make_port("v6only", false, true)],
            &offline_device(),
            true,
            &v6_dests_of(KEPT_V6_FW),
        )
        .unwrap();
    }

    #[test]
    fn validate_accepts_kept_v6_port_for_device_with_stale_local_ipv6() {
        let ula = HashMap::from([(
            "AA:BB:CC:DD:EE:FF".to_string(),
            DeviceNetInfo {
                ipv6: Some("fd00::50".into()),
                ..offline_device().remove("AA:BB:CC:DD:EE:FF").unwrap()
            },
        )]);
        let link_local = HashMap::from([(
            "AA:BB:CC:DD:EE:FF".to_string(),
            DeviceNetInfo {
                ipv6_link_local_only: true,
                ..offline_device().remove("AA:BB:CC:DD:EE:FF").unwrap()
            },
        )]);
        let kept = v6_dests_of(KEPT_V6_FW);
        for devices in [&ula, &link_local] {
            validate_device_addresses(&[make_port("a", true, true)], devices, true, &kept).unwrap();
            let err =
                validate_device_addresses(&[make_port("new", true, true)], devices, true, &kept)
                    .unwrap_err();
            assert_eq!(err.kind, ErrorKind::MissingDeviceAddress);
        }
    }

    #[test]
    fn validate_router_without_gua_rejects_only_new_v6_ports() {
        let kept = v6_dests_of(KEPT_V6_FW);
        validate_device_addresses(
            &[
                make_port("a", true, true),
                make_port("v6only", false, true),
                make_port("new", true, false),
            ],
            &offline_device(),
            false,
            &kept,
        )
        .unwrap();
        let err = validate_device_addresses(
            &[make_port("new", true, true)],
            &offline_device(),
            false,
            &kept,
        )
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::MissingDeviceAddress);
    }

    #[test]
    fn v6_dest_prefers_live_address_over_kept() {
        let elected: Ipv6Addr = "2001:db8:1::5".parse().unwrap();
        assert_eq!(
            v6_dest(Some(elected), Some("2001:db8:2::5"), Some("2001:db8::50")).as_deref(),
            Some("2001:db8:1::5")
        );
        assert_eq!(
            v6_dest(None, Some("2001:db8:2::5"), Some("2001:db8::50")).as_deref(),
            Some("2001:db8:2::5")
        );
        assert_eq!(
            v6_dest(None, Some("fd00::5"), Some("2001:db8::50")).as_deref(),
            Some("2001:db8::50")
        );
        assert_eq!(v6_dest(None, Some("fd00::5"), None), None);
    }

    // ── NAT reflection scoping ──

    /// Interface addresses matching the FORWARDINGS zones: `lan`, `guest`,
    /// and `iot` are /24s at .1.1/.101.1/.102.1; the WAN is not static.
    const NETWORK: &str = "\
config interface 'lan'
\toption device 'br-lan'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption netmask '255.255.255.0'

config interface 'guest'
\toption device 'br-lan.101'
\toption proto 'static'
\toption ipaddr '192.168.101.1'
\toption netmask '255.255.255.0'

config interface 'iot'
\toption device 'br-lan.102'
\toption proto 'static'
\toption ipaddr '192.168.102.1'
\toption netmask '255.255.255.0'

config interface 'wan'
\toption device 'eth1'
\toption proto 'dhcp'
";

    /// Give `make_port`'s device a resolvable zone: the interface subnets
    /// plus a static reservation at `ip`. Tests are never effectful, so the
    /// reservation is the only address source the resolver can see.
    fn seed_device(dir: &std::path::Path, ip: &str) {
        std::fs::write(dir.join("network"), NETWORK).unwrap();
        std::fs::write(
            dir.join("dhcp"),
            format!("config host\n\toption mac 'AA:BB:CC:DD:EE:FF'\n\toption ip '{ip}'\n"),
        )
        .unwrap();
    }

    /// Firewall seeded the way a three-profile setup would be: zones for the
    /// admin `lan`, `lan_guest`, `lan_iot`, and a masquerading `wan`, plus the
    /// `config forwarding` sections such a setup would carry: `lan_guest` and
    /// `lan_iot` may reach `lan`, and nothing forwards *from* `wan`.
    const FORWARDINGS: &str = "\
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

config zone 'z_iot'
\toption name 'lan_iot'
\tlist network 'iot'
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

config forwarding 'fwd_guest_lan'
\toption src 'lan_guest'
\toption dest 'lan'

config forwarding 'fwd_iot_lan'
\toption src 'lan_iot'
\toption dest 'lan'

config forwarding 'fwd_guest_wan'
\toption src 'lan_guest'
\toption dest 'wan'

config forwarding 'fwd_lan_wan'
\toption src 'lan'
\toption dest 'wan'
";

    #[test]
    fn hairpin_zones_cover_access_and_internet() {
        let arena = Arena::new();
        let cfg = uciedit::Config::parse_str(&arena, FORWARDINGS).unwrap();
        assert_eq!(
            hairpin_zones(&cfg, "wan", "lan", &[]),
            vec!["lan".to_string(), "lan_guest".into(), "lan_iot".into()],
        );
        // Nothing forwards into lan_iot; lan and lan_guest qualify by their
        // Internet access alone.
        assert_eq!(
            hairpin_zones(&cfg, "wan", "lan_iot", &[]),
            vec!["lan".to_string(), "lan_guest".into(), "lan_iot".into()]
        );
    }

    #[test]
    fn hairpin_zones_internet_ground_needs_live_egress() {
        // Eight profiles, all publishing into lan, the router's WAN address
        // being 203.0.113.7: Blacklist keeps its WAN forwarding and only
        // per-destination rejects; Whitelist keeps the forwarding behind a
        // catch-all reject; a blackout window adds an unqualified reject; WAN
        // None has no forwarding at all; a disabled reject cancels nothing; a
        // Whitelist naming the WAN address (or a range holding it) accepts
        // ahead of its catch-all; a Blacklist naming it rejects.
        let content = "\
config zone 'z_lan'
\toption name 'lan'
\tlist network 'lan'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config zone 'z_bl'
\toption name 'lan_bl'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config zone 'z_wl'
\toption name 'lan_wl'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config zone 'z_sched'
\toption name 'lan_sched'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config zone 'z_none'
\toption name 'lan_none'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config zone 'z_off'
\toption name 'lan_off'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config zone 'z_wlr'
\toption name 'lan_wlr'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config zone 'z_wlc'
\toption name 'lan_wlc'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config zone 'z_blr'
\toption name 'lan_blr'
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
\toption src 'lan_bl'
\toption dest 'wan'

config rule
\toption name 'WAN-BL-Guest-1.2.3.4'
\toption src 'lan_bl'
\toption dest 'wan'
\toption dest_ip '1.2.3.4'
\tlist proto 'all'
\toption target 'REJECT'

config forwarding
\toption src 'lan_wl'
\toption dest 'wan'

config rule
\toption name 'WAN-WL-Guest-reject'
\toption src 'lan_wl'
\toption dest 'wan'
\tlist proto 'all'
\toption target 'REJECT'

config forwarding
\toption src 'lan_sched'
\toption dest 'wan'

config rule 'sched_sched'
\toption name 'WAN-Schedule-sched'
\toption src 'lan_sched'
\toption dest 'wan'
\toption target 'REJECT'

config forwarding
\toption src 'lan_off'
\toption dest 'wan'

config rule
\toption name 'disabled'
\toption src 'lan_off'
\toption dest 'wan'
\toption target 'REJECT'
\toption enabled '0'

config forwarding
\toption src 'lan_wlr'
\toption dest 'wan'

config rule
\toption name 'WAN-WL-Router-203.0.113.7'
\toption src 'lan_wlr'
\toption dest 'wan'
\toption dest_ip '203.0.113.7'
\tlist proto 'all'
\toption target 'ACCEPT'

config rule
\toption name 'WAN-WL-Router-reject'
\toption src 'lan_wlr'
\toption dest 'wan'
\tlist proto 'all'
\toption target 'REJECT'

config forwarding
\toption src 'lan_wlc'
\toption dest 'wan'

config rule
\toption name 'WAN-WL-Range-203.0.113.0/24'
\toption src 'lan_wlc'
\toption dest 'wan'
\toption dest_ip '203.0.113.0/24'
\tlist proto 'all'
\toption target 'ACCEPT'

config rule
\toption name 'WAN-WL-Range-reject'
\toption src 'lan_wlc'
\toption dest 'wan'
\tlist proto 'all'
\toption target 'REJECT'

config forwarding
\toption src 'lan_blr'
\toption dest 'wan'

config rule
\toption name 'WAN-BL-Router-203.0.113.7'
\toption src 'lan_blr'
\toption dest 'wan'
\toption dest_ip '203.0.113.7'
\tlist proto 'all'
\toption target 'REJECT'
";
        let arena = Arena::new();
        let cfg = uciedit::Config::parse_str(&arena, content).unwrap();
        let wan: [IpAddr; 1] = ["203.0.113.7".parse().unwrap()];
        assert_eq!(
            hairpin_zones(&cfg, "wan", "lan", &wan),
            vec![
                "lan".to_string(),
                "lan_bl".into(),
                "lan_off".into(),
                "lan_wlc".into(),
                "lan_wlr".into(),
            ],
        );
        // With the WAN address unknown, an address entry covers nothing: a
        // Whitelist falls to its catch-all and a Blacklist to its forwarding.
        assert_eq!(
            hairpin_zones(&cfg, "wan", "lan", &[]),
            vec![
                "lan".to_string(),
                "lan_bl".into(),
                "lan_blr".into(),
                "lan_off".into()
            ],
        );
        // A different WAN address: neither entry covers it.
        let other: [IpAddr; 1] = ["198.51.100.9".parse().unwrap()];
        assert_eq!(
            hairpin_zones(&cfg, "wan", "lan", &other),
            vec![
                "lan".to_string(),
                "lan_bl".into(),
                "lan_blr".into(),
                "lan_off".into()
            ],
        );
    }

    /// A rule narrowed by anything but a destination address decides
    /// nothing, and neither does a destination that does not parse.
    #[test]
    fn rule_covers_only_address_qualified_rules() {
        let wan: [IpAddr; 1] = ["203.0.113.7".parse().unwrap()];
        let base = FirewallRule {
            src: "z".into(),
            dest: Some("wan".into()),
            target: FirewallTarget::REJECT,
            ..Default::default()
        };
        assert!(rule_covers(&base, &wan));
        assert!(rule_covers(&base, &[]));
        for narrowed in [
            FirewallRule {
                dest_port: Some("443".into()),
                ..base.clone()
            },
            FirewallRule {
                src_mac: Some("AA:BB:CC:DD:EE:FF".into()),
                ..base.clone()
            },
            FirewallRule {
                proto: vec!["tcp".into()],
                ..base.clone()
            },
            FirewallRule {
                dest_ip: Some("!203.0.113.7".into()),
                ..base.clone()
            },
            FirewallRule {
                dest_ip: Some("203.0.113.1-203.0.113.9".into()),
                ..base.clone()
            },
            FirewallRule {
                family: Some("ipv6".into()),
                ..base.clone()
            },
        ] {
            assert!(!rule_covers(&narrowed, &wan), "{narrowed:?}");
        }
        assert!(rule_covers(
            &FirewallRule {
                family: Some("ipv4".into()),
                ..base.clone()
            },
            &wan
        ));
    }

    #[test]
    fn hairpin_zones_skip_nonzones_and_masq_sources() {
        // Hazards an adopted config can carry: a forwarding from a name that
        // is no zone, a wildcard src (legal fw4), and one from a masquerading
        // (WAN-like) zone. None may reach the list — fw4 rejects an unknown
        // name by dropping the whole redirect, and a masq'd zone is the WAN
        // side by definition.
        let hazards = format!(
            "{FORWARDINGS}
config zone 'z_upstream'
\toption name 'upstream'
\tlist network 'wan2'
\toption input 'REJECT'
\toption output 'ACCEPT'
\toption forward 'REJECT'
\toption masq '1'

config forwarding
\toption src 'ghost'
\toption dest 'lan'

config forwarding
\toption src '*'
\toption dest 'lan'

config forwarding
\toption src 'upstream'
\toption dest 'lan'
"
        );
        let arena = Arena::new();
        let cfg = uciedit::Config::parse_str(&arena, &hazards).unwrap();
        assert_eq!(
            hairpin_zones(&cfg, "wan", "lan", &[]),
            vec!["lan".to_string(), "lan_guest".into(), "lan_iot".into()],
        );
        // A dest that is not an existing zone gets no list at all (fw4 would
        // reject the section on its `dest` before reflection matters).
        assert_eq!(
            hairpin_zones(&cfg, "wan", "ghost", &[]),
            Vec::<String>::new()
        );
        // A masquerading zone spelled otherwise still counts as an egress:
        // lan_iot has no Access to lan_guest and no `wan` forwarding.
        assert_eq!(
            hairpin_zones(&cfg, "wan", "lan_guest", &[]),
            vec!["lan".to_string(), "lan_guest".into()],
        );
        let alt = format!(
            "{hazards}
config forwarding
\toption src 'lan_iot'
\toption dest 'upstream'
"
        );
        let cfg = uciedit::Config::parse_str(&arena, &alt).unwrap();
        assert_eq!(
            hairpin_zones(&cfg, "wan", "lan_guest", &[]),
            vec!["lan".to_string(), "lan_guest".into(), "lan_iot".into()],
        );
    }

    #[tokio::test]
    async fn set_scopes_hairpin_to_eligible_zones() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(dir.path(), FORWARDINGS);
        seed_device(dir.path(), "192.168.1.50");
        let ctx = TestContext(dir.path().to_path_buf());

        set(
            ctx,
            DeserializeStdin(PublishedPortsSetRequest {
                ports: vec![make_port("refl1", true, false)],
            }),
        )
        .await
        .unwrap();

        let content = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(
            content.contains("option dest 'lan'"),
            "reserved 192.168.1.50 must resolve to the lan zone:\n{content}"
        );
        for zone in ["lan", "lan_guest", "lan_iot"] {
            assert!(
                content.contains(&format!("list reflection_zone '{zone}'\n")),
                "missing reflection_zone {zone} in:\n{content}"
            );
        }
        assert!(
            !content.contains("list reflection_zone 'wan'"),
            "wan must never be a reflection zone:\n{content}"
        );
        assert!(
            !content.contains("option reflection "),
            "unrestricted port should leave fw4's reflection default:\n{content}"
        );
    }

    #[tokio::test]
    async fn set_source_restriction_disables_reflection() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(dir.path(), FORWARDINGS);
        seed_device(dir.path(), "192.168.1.50");
        let ctx = TestContext(dir.path().to_path_buf());

        let mut port = make_port("refl2", true, false);
        port.source = "203.0.113.0/24".to_string();

        set(
            ctx,
            DeserializeStdin(PublishedPortsSetRequest { ports: vec![port] }),
        )
        .await
        .unwrap();

        let content = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(
            content.contains("option reflection '0'"),
            "source-restricted port must disable reflection:\n{content}"
        );
        assert!(
            !content.contains("list reflection_zone"),
            "no reflection means no reflection zones:\n{content}"
        );
        assert!(
            !content.contains("_pp_hairpin"),
            "a restricted port gets no LAN-side IPv6 copies:\n{content}"
        );
    }

    #[tokio::test]
    async fn set_resolves_dest_zone_from_subnet() {
        let dir = tempfile::tempdir().unwrap();
        // lan may also reach the guest zone (Admin has Access All); iot has
        // neither Access to it nor Internet access, so a guest-zone port must
        // list lan_guest + lan and never lan_iot — the eligible set of the
        // *resolved* zone, not lan's.
        setup_firewall(
            dir.path(),
            &format!(
                "{FORWARDINGS}
config forwarding 'fwd_lan_guest'
\toption src 'lan'
\toption dest 'lan_guest'
"
            ),
        );
        seed_device(dir.path(), "192.168.101.50");
        let ctx = TestContext(dir.path().to_path_buf());

        set(
            ctx,
            DeserializeStdin(PublishedPortsSetRequest {
                ports: vec![make_port("refl3", true, false)],
            }),
        )
        .await
        .unwrap();

        let content = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(
            content.contains("option dest 'lan_guest'"),
            "a device in the guest subnet must land in the guest zone:\n{content}"
        );
        for zone in ["lan_guest", "lan"] {
            assert!(
                content.contains(&format!("list reflection_zone '{zone}'\n")),
                "missing reflection_zone {zone} in:\n{content}"
            );
        }
        assert!(
            !content.contains("list reflection_zone 'lan_iot'"),
            "lan_iot has no access to the guest zone:\n{content}"
        );
    }

    #[tokio::test]
    async fn set_unresolvable_device_zone_disables_reflection() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(dir.path(), FORWARDINGS);
        // No neighbor entry (tests are never effectful), no reservation, no
        // interface subnets: the device's zone cannot be known.
        let ctx = TestContext(dir.path().to_path_buf());

        set(
            ctx,
            DeserializeStdin(PublishedPortsSetRequest {
                ports: vec![make_port("refl4", true, false)],
            }),
        )
        .await
        .unwrap();

        let content = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(
            content.contains("option dest 'lan'"),
            "an unresolvable device keeps the lan guess for its WAN DNAT:\n{content}"
        );
        assert!(
            content.contains("option reflection '0'"),
            "never reflect into a guessed zone:\n{content}"
        );
        assert!(
            !content.contains("list reflection_zone"),
            "no reflection means no reflection zones:\n{content}"
        );
    }

    #[test]
    fn sync_clears_reflection_zones_on_reflection_off_redirect() {
        // fw4 validates `reflection_zone` names before it reads `reflection`,
        // so a stale name on a reflection-off redirect still drops it whole.
        let arena = Arena::new();
        let content = format!(
            "{FORWARDINGS}
config redirect 'pp_off'
\toption name 'Restricted'
\toption src 'wan'
\toption dest 'lan'
\toption target 'DNAT'
\tlist proto 'tcp'
\toption src_dport '443'
\toption dest_ip '192.168.1.50'
\toption dest_port '443'
\toption src_ip '203.0.113.0/24'
\toption reflection '0'
\toption _pp_id 'off'
\toption _pp_mac 'AA:BB:CC:DD:EE:FF'
\tlist reflection_zone 'lan'
\tlist reflection_zone 'vlan_gone'
"
        );
        let mut cfg = uciedit::Config::parse_str(&arena, &content).unwrap();
        assert!(sync_hairpin(&mut cfg, &[]).unwrap());
        let redirect = cfg
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("pp_off"))
            .unwrap()
            .get::<FirewallRedirect>()
            .unwrap();
        assert_eq!(redirect.reflection, Some(false));
        assert!(redirect.reflection_zone.is_empty());
        // Already clean: nothing to write.
        assert!(!sync_hairpin(&mut cfg, &[]).unwrap());
    }

    const V6_RULE: &str = "\
config rule 'pp_x_v6'
\toption name 'Server'
\toption src 'wan'
\toption dest 'lan'
\toption target 'ACCEPT'
\tlist proto 'tcp'
\toption dest_ip '2001:db8::10'
\toption dest_port '8443'
\toption family 'ipv6'
\toption enabled '1'
\toption _pp_id 'x'
\toption _pp_mac 'AA:BB:CC:DD:EE:FF'
";

    fn v6_copies(cfg: &uciedit::Config<'_>) -> Vec<(String, String)> {
        cfg.sections
            .iter()
            .filter_map(|s| {
                let r = s.get::<FirewallRule>().ok()?;
                r._pp_hairpin.as_ref()?;
                Some((s.name()?.to_string(), r.src))
            })
            .collect()
    }

    /// Every hairpin zone but the target's own gets a copy of the WAN rule
    /// that differs only in `src`; the set follows the zones as they change,
    /// a stale copy is dropped, and a clean config is left alone.
    #[test]
    fn sync_rebuilds_v6_copies_from_hairpin_zones() {
        let arena = Arena::new();
        let content = format!(
            "{FORWARDINGS}
{V6_RULE}
config rule 'pp_x_v6_vlan_gone'
\toption name 'Server'
\toption src 'vlan_gone'
\toption dest 'lan'
\toption target 'ACCEPT'
\tlist proto 'tcp'
\toption dest_ip '2001:db8::10'
\toption dest_port '8443'
\toption family 'ipv6'
\toption _pp_id 'x'
\toption _pp_mac 'AA:BB:CC:DD:EE:FF'
\toption _pp_hairpin '1'
"
        );
        let mut cfg = uciedit::Config::parse_str(&arena, &content).unwrap();
        assert!(sync_hairpin(&mut cfg, &[]).unwrap());
        assert_eq!(
            v6_copies(&cfg),
            vec![
                ("pp_x_v6_lan_guest".to_string(), "lan_guest".to_string()),
                ("pp_x_v6_lan_iot".to_string(), "lan_iot".to_string()),
            ]
        );
        let copy = cfg
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("pp_x_v6_lan_guest"))
            .unwrap()
            .get::<FirewallRule>()
            .unwrap();
        let wan = cfg
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("pp_x_v6"))
            .unwrap()
            .get::<FirewallRule>()
            .unwrap();
        assert_eq!(
            FirewallRule {
                src: "wan".into(),
                _pp_hairpin: None,
                ..copy
            },
            wan,
            "a copy differs from the WAN rule only in src and the marker"
        );
        assert!(!sync_hairpin(&mut cfg, &[]).unwrap(), "already current");

        // Guest loses both Access to lan and its Internet access.
        cfg.sections.retain(|s| {
            !matches!(
                s.name().as_deref(),
                Some("fwd_guest_lan") | Some("fwd_guest_wan")
            )
        });
        assert!(sync_hairpin(&mut cfg, &[]).unwrap());
        assert_eq!(
            v6_copies(&cfg),
            vec![("pp_x_v6_lan_iot".to_string(), "lan_iot".to_string())]
        );
    }

    #[test]
    fn sync_copies_public_router_services_to_every_lan_zone() {
        let arena = Arena::new();
        let content = format!(
            "{FORWARDINGS}
config zone 'z_vpn'
\toption name 'vpn_wg_x'
\tlist network 'wg_x'
\toption input 'REJECT'
\toption output 'ACCEPT'
\toption forward 'REJECT'
\toption masq '1'

config rule 'apf_sni_443'
\toption name 'SNI demux (hostname routes)'
\toption src 'wan'
\tlist proto 'tcp'
\toption dest_ip '203.0.113.7'
\toption dest_port '443'
\toption target 'ACCEPT'
\toption family 'ipv4'
\toption enabled '1'
\toption _apf_label 'SNI'

config rule 'allow_wireguard_wg_guest'
\toption name 'Allow-WireGuard-wg_guest'
\toption src 'wan'
\toption dest_port '51820'
\tlist proto 'udp'
\toption target 'ACCEPT'

config rule 'startwrt_remote_443'
\toption name 'startwrt_remote_443'
\toption src 'wan'
\toption dest_port '443'
\tlist proto 'tcp'
\toption target 'ACCEPT'
"
        );
        let mut cfg = uciedit::Config::parse_str(&arena, &content).unwrap();
        assert!(sync_hairpin_rules(&mut cfg).unwrap());
        assert_eq!(
            v6_copies(&cfg),
            [
                ("apf_sni_443_lan", "lan"),
                ("apf_sni_443_lan_guest", "lan_guest"),
                ("apf_sni_443_lan_iot", "lan_iot"),
                ("allow_wireguard_wg_guest_lan", "lan"),
                ("allow_wireguard_wg_guest_lan_guest", "lan_guest"),
                ("allow_wireguard_wg_guest_lan_iot", "lan_iot"),
            ]
            .map(|(name, src)| (name.to_string(), src.to_string()))
        );
        let copy = cfg
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("apf_sni_443_lan_guest"))
            .unwrap()
            .get::<FirewallRule>()
            .unwrap();
        assert_eq!(copy.name, "SNI demux (hostname routes) from lan_guest");
        assert_eq!(copy._apf_label, None);
        assert_eq!(copy.dest_ip.as_deref(), Some("203.0.113.7"));
        assert_eq!(copy.dest_port.as_deref(), Some("443"));
        assert!(!sync_hairpin_rules(&mut cfg).unwrap(), "already current");

        cfg.sections
            .retain(|s| s.name().as_deref() != Some("apf_sni_443"));
        assert!(sync_hairpin_rules(&mut cfg).unwrap());
        assert_eq!(
            v6_copies(&cfg),
            [
                ("allow_wireguard_wg_guest_lan", "lan"),
                ("allow_wireguard_wg_guest_lan_guest", "lan_guest"),
                ("allow_wireguard_wg_guest_lan_iot", "lan_iot"),
            ]
            .map(|(name, src)| (name.to_string(), src.to_string()))
        );
    }

    /// An IPv6 rule is public at the device's own address, so a Whitelist
    /// naming that address earns the zone a copy and a Blacklist naming it
    /// loses one; the router's WAN IPv4 address plays no part.
    #[test]
    fn v6_copies_follow_entries_on_the_device_address() {
        let arena = Arena::new();
        let content = format!(
            "{FORWARDINGS}{V6_RULE}
config zone 'z_wl'
\toption name 'lan_wl'
\tlist network 'wl'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config forwarding
\toption src 'lan_wl'
\toption dest 'wan'

config rule
\toption name 'WAN-WL-Wl-2001:db8::10'
\toption src 'lan_wl'
\toption dest 'wan'
\toption dest_ip '2001:db8::10'
\tlist proto 'all'
\toption target 'ACCEPT'

config rule
\toption name 'WAN-WL-Wl-reject'
\toption src 'lan_wl'
\toption dest 'wan'
\tlist proto 'all'
\toption target 'REJECT'

config zone 'z_bl'
\toption name 'lan_bl'
\tlist network 'bl'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config forwarding
\toption src 'lan_bl'
\toption dest 'wan'

config rule
\toption name 'WAN-BL-Bl-2001:db8::/64'
\toption src 'lan_bl'
\toption dest 'wan'
\toption dest_ip '2001:db8::/64'
\tlist proto 'all'
\toption target 'REJECT'
"
        );
        let mut cfg = uciedit::Config::parse_str(&arena, &content).unwrap();
        let wan: [Ipv4Addr; 1] = ["203.0.113.7".parse().unwrap()];
        assert!(sync_hairpin(&mut cfg, &wan).unwrap());
        assert_eq!(
            v6_copies(&cfg),
            vec![
                ("pp_x_v6_lan_guest".to_string(), "lan_guest".to_string()),
                ("pp_x_v6_lan_iot".to_string(), "lan_iot".to_string()),
                ("pp_x_v6_lan_wl".to_string(), "lan_wl".to_string()),
            ]
        );
    }

    #[test]
    fn sync_makes_no_v6_copies_for_restricted_rule() {
        let arena = Arena::new();
        let content = format!("{FORWARDINGS}{V6_RULE}\toption src_ip '2001:db8:beef::/48'\n");
        let mut cfg = uciedit::Config::parse_str(&arena, &content).unwrap();
        assert!(!sync_hairpin(&mut cfg, &[]).unwrap());
        assert!(v6_copies(&cfg).is_empty());
    }

    /// The copies are firewall plumbing, not ports: `list` sees one port.
    #[tokio::test]
    async fn v6_copies_are_invisible_to_list() {
        let dir = tempfile::tempdir().unwrap();
        let arena = Arena::new();
        let content = format!("{FORWARDINGS}{V6_RULE}");
        let mut cfg = uciedit::Config::parse_str(&arena, &content).unwrap();
        assert!(sync_hairpin(&mut cfg, &[]).unwrap());
        std::fs::write(dir.path().join("firewall"), cfg.dump_str()).unwrap();

        let ports = extract_ports(&arena, dir.path()).await.unwrap();
        assert_eq!(ports.len(), 1);
        assert!(ports[0].ipv6 && !ports[0].ipv4);
    }

    // ── uuid_v4 tests ──

    #[test]
    fn uuid_v4_format() {
        let a = uuid_v4();
        let b = uuid_v4();
        assert_ne!(a, b, "two UUIDs should differ");

        for id in [&a, &b] {
            let parts: Vec<&str> = id.split('-').collect();
            assert_eq!(parts.len(), 5, "UUID should have 5 parts: {}", id);
            assert_eq!(parts[0].len(), 8, "part 0 length");
            assert_eq!(parts[1].len(), 4, "part 1 length");
            assert_eq!(parts[2].len(), 4, "part 2 length");
            assert_eq!(parts[3].len(), 4, "part 3 length");
            assert_eq!(parts[4].len(), 12, "part 4 length");
            assert!(
                id.chars().all(|c| c.is_ascii_hexdigit() || c == '-'),
                "UUID contains invalid chars: {}",
                id
            );
        }
    }

    #[test]
    fn uuid_v4_version_bits() {
        let id = uuid_v4();
        let parts: Vec<&str> = id.split('-').collect();
        // Third group starts with version nibble
        let version_nibble = u8::from_str_radix(&parts[2][..1], 16).unwrap();
        assert_eq!(version_nibble, 4, "version nibble should be 4");
        // Fourth group starts with variant bits (8, 9, a, or b)
        let variant_nibble = u8::from_str_radix(&parts[3][..1], 16).unwrap();
        assert!(
            (0x8..=0xb).contains(&variant_nibble),
            "variant nibble should be 8-b, got {:x}",
            variant_nibble
        );
    }

    #[tokio::test]
    async fn set_sanitizes_section_name() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(dir.path(), "");
        let ctx = TestContext(dir.path().to_path_buf());

        set(
            ctx,
            DeserializeStdin(PublishedPortsSetRequest {
                ports: vec![make_port("a-b-c", true, false)],
            }),
        )
        .await
        .unwrap();

        let content = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        // Section names must use underscores (hyphens are illegal in UCI names)
        assert!(
            content.contains("config redirect pp_a_b_c"),
            "section name should have underscores, not hyphens, in:\n{content}"
        );
        // But the _pp_id option value preserves the original hyphenated ID
        assert!(
            content.contains("option _pp_id 'a-b-c'"),
            "_pp_id should preserve original ID in:\n{content}"
        );
    }

    /// The WAN-input ACCEPT rules the router writes for its own services:
    /// Remote Access in `default` (behind-NAT) mode — src_ip-scoped, one
    /// family per rule — plus an unscoped SSH rule (`always` shape), a
    /// WireGuard listen rule (UDP), an IPv6-only twin, and a disabled rule.
    const ROUTER_SERVICE_RULES: &str = "config rule 'startwrt_remote_443_a'
\toption name 'startwrt_remote_443_a'
\toption src 'wan'
\toption src_ip '192.168.0.0/16'
\toption dest_port '443'
\tlist proto 'tcp'
\toption target 'ACCEPT'
\toption family 'ipv4'

config rule 'startwrt_remote_22'
\toption name 'startwrt_remote_22'
\toption src 'wan'
\toption dest_port '22'
\tlist proto 'tcp'
\toption target 'ACCEPT'

config rule 'allow_wireguard_vpn0'
\toption name 'Allow-WireGuard-vpn0'
\toption src 'wan'
\toption dest_port '51820'
\tlist proto 'udp'
\toption target 'ACCEPT'

config rule 'remote_v6_only'
\toption name 'remote_v6_only'
\toption src 'wan'
\toption dest_port '8443'
\tlist proto 'tcp'
\toption target 'ACCEPT'
\toption family 'ipv6'

config rule 'disabled_rule'
\toption name 'disabled_rule'
\toption src 'wan'
\toption dest_port '9000'
\tlist proto 'tcp'
\toption target 'ACCEPT'
\toption enabled '0'

config rule 'apf_sni_443'
\toption name 'SNI demux (hostname routes)'
\toption src 'wan'
\toption dest_port '443'
\tlist proto 'tcp'
\toption target 'ACCEPT'
\toption _apf_label 'SNI'

config rule 'apf_sni_8444'
\toption name 'SNI demux (hostname routes)'
\toption src 'wan'
\toption dest_port '8444'
\tlist proto 'tcp'
\toption target 'ACCEPT'
\toption _apf_label 'SNI'
";

    async fn collisions_for(ports: Vec<PublishedPortInput>) -> Vec<WanPortCollision> {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(dir.path(), ROUTER_SERVICE_RULES);
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["firewall"]).await.unwrap();
        wan_port_collisions(&cfgs["firewall"], &ports)
    }

    #[test]
    fn sni_displacement_requires_tcp() {
        let tcp = make_input(|port| {
            port.ports = "443".into();
            port.protocol = Protocol::Tcp;
        });
        let udp = make_input(|port| {
            port.ports = "8443".into();
            port.protocol = Protocol::Udp;
        });
        assert_eq!(active_sni_conflicting_ranges(&[tcp, udp]), vec![(443, 443)]);
    }

    #[tokio::test]
    async fn router_collision_detected_for_remote_access_and_vpn() {
        // TCP 443 hits the (src_ip-scoped, behind-NAT-mode) remote rule: the
        // DNAT has no source scoping, so the scoped rule still loses.
        let hits = collisions_for(vec![make_input(|p| p.ports = "443".into())]).await;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "valid-id");
        assert_eq!(hits[0].router_service_ports, vec!["443"]);

        // A range sweeping several router ports reports each of them; the
        // external range is what counts when it differs from the device port.
        let hits = collisions_for(vec![make_input(|p| {
            p.ports = "8000-8010".into();
            p.ipv4_public_port = Some("20-52000".into());
            p.protocol = Protocol::TcpUdp;
        })])
        .await;
        assert_eq!(hits[0].router_service_ports, vec!["443", "22", "51820"]);
    }

    #[tokio::test]
    async fn sni_admit_rules_are_reported_as_hostname_holders() {
        let hits = collisions_for(vec![make_input(|p| p.ports = "8444".into())]).await;
        assert_eq!(hits.len(), 1);
        assert!(hits[0].router_service_ports.is_empty());
        assert_eq!(hits[0].hostname_route_ports.len(), 1);
        assert_eq!(hits[0].hostname_route_ports[0].ports, "8444");
        assert!(hits[0].hostname_route_ports[0].hostnames.is_empty());
        assert!(hits[0].hostname_route_ports[0].devices.is_empty());

        let hits = collisions_for(vec![make_input(|p| p.ports = "443".into())]).await;
        assert_eq!(hits[0].router_service_ports, vec!["443"]);
        assert_eq!(hits[0].hostname_route_ports.len(), 1);
        assert_eq!(hits[0].hostname_route_ports[0].ports, "443");
    }

    #[tokio::test]
    async fn router_collision_respects_transport_and_flags() {
        // UDP-only on 443 shares no transport with the TCP remote rule; TCP
        // on the WireGuard port shares none with its UDP rule.
        assert!(collisions_for(vec![make_input(|p| {
            p.ports = "443".into();
            p.protocol = Protocol::Udp;
        })])
        .await
        .is_empty());
        assert!(collisions_for(vec![make_input(|p| {
            p.ports = "51820".into();
            p.protocol = Protocol::Tcp;
        })])
        .await
        .is_empty());
        // UDP on the WireGuard port does collide.
        assert_eq!(
            collisions_for(vec![make_input(|p| {
                p.ports = "51820".into();
                p.protocol = Protocol::Udp;
            })])
            .await[0]
                .router_service_ports,
            vec!["51820"]
        );

        // IPv6-only and disabled rules never reserve; neither does anything
        // for a disabled, IPv6-only, or already-overridden port.
        assert!(
            collisions_for(vec![make_input(|p| p.ports = "8443".into())])
                .await
                .is_empty()
        );
        assert!(
            collisions_for(vec![make_input(|p| p.ports = "9000".into())])
                .await
                .is_empty()
        );
        assert!(collisions_for(vec![make_input(|p| {
            p.ports = "443".into();
            p.enabled = false;
        })])
        .await
        .is_empty());
        assert!(collisions_for(vec![make_input(|p| {
            p.ports = "443".into();
            p.ipv4 = false;
            p.ipv6 = true;
        })])
        .await
        .is_empty());
        assert!(collisions_for(vec![make_input(|p| {
            p.ports = "443".into();
            p.override_wan_ports = true;
        })])
        .await
        .is_empty());
    }

    #[tokio::test]
    async fn set_persists_wan_override_only_while_enabled() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(dir.path(), "");
        let ctx = TestContext(dir.path().to_path_buf());

        set(
            ctx,
            DeserializeStdin(PublishedPortsSetRequest {
                ports: vec![make_input(|p| {
                    p.ports = "443".into();
                    p.override_wan_ports = true;
                })],
            }),
        )
        .await
        .unwrap();

        let content = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(
            content.contains("option _pp_wan_override '1'"),
            "override not persisted: {content}"
        );
        let arena = Arena::new();
        let ports = extract_ports(&arena, dir.path()).await.unwrap();
        assert!(ports[0].override_wan_ports);

        set(
            TestContext(dir.path().to_path_buf()),
            DeserializeStdin(PublishedPortsSetRequest {
                ports: vec![make_input(|p| {
                    p.enabled = false;
                    p.ports = "443".into();
                    p.override_wan_ports = true;
                })],
            }),
        )
        .await
        .unwrap();

        let content = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(!content.contains("_pp_wan_override"));
        let arena = Arena::new();
        let ports = extract_ports(&arena, dir.path()).await.unwrap();
        assert!(!ports[0].override_wan_ports);
    }

    // ── Validation tests ──

    fn make_input(overrides: impl FnOnce(&mut PublishedPortInput)) -> PublishedPortInput {
        let mut p = make_port("valid-id", true, false);
        overrides(&mut p);
        p
    }

    fn assert_validation_fails(port: PublishedPortInput, expected_field: &str) {
        let err = validate_inputs(&[port]).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains(expected_field),
            "expected error about '{expected_field}', got: {msg}"
        );
    }

    #[test]
    fn validate_rejects_invalid_id() {
        assert_validation_fails(make_input(|p| p.id = "has spaces".into()), "id");
        assert_validation_fails(make_input(|p| p.id = "has.dots".into()), "id");
        assert_validation_fails(make_input(|p| p.id = "".into()), "id");
        assert_validation_fails(make_input(|p| p.id = "has/slash".into()), "id");
    }

    #[test]
    fn validate_accepts_valid_id() {
        validate_inputs(&[make_input(|p| p.id = "abc-123".into())]).unwrap();
        validate_inputs(&[make_input(|p| p.id = "ABC".into())]).unwrap();
        validate_inputs(&[make_input(|p| p.id = "a".into())]).unwrap();
    }

    #[test]
    fn validate_rejects_empty_label() {
        assert_validation_fails(make_input(|p| p.label = "".into()), "label");
        assert_validation_fails(make_input(|p| p.label = "   ".into()), "label");
    }

    #[test]
    fn validate_rejects_invalid_mac() {
        assert_validation_fails(
            make_input(|p| p.device_mac = "not-a-mac".into()),
            "device_mac",
        );
        assert_validation_fails(
            make_input(|p| p.device_mac = "AA:BB:CC:DD:EE".into()),
            "device_mac",
        );
        assert_validation_fails(
            make_input(|p| p.device_mac = "GG:BB:CC:DD:EE:FF".into()),
            "device_mac",
        );
    }

    #[test]
    fn validate_accepts_valid_mac() {
        validate_inputs(&[make_input(|p| p.device_mac = "aa:bb:cc:dd:ee:ff".into())]).unwrap();
        validate_inputs(&[make_input(|p| p.device_mac = "AA:BB:CC:DD:EE:FF".into())]).unwrap();
    }

    #[test]
    fn validate_allows_empty_mac() {
        // Disabled ports may have empty MAC
        validate_inputs(&[make_input(|p| p.device_mac = "".into())]).unwrap();
    }

    #[test]
    fn validate_rejects_invalid_ports() {
        assert_validation_fails(make_input(|p| p.ports = "0".into()), "ports");
        assert_validation_fails(make_input(|p| p.ports = "99999".into()), "ports");
        assert_validation_fails(make_input(|p| p.ports = "abc".into()), "ports");
        assert_validation_fails(make_input(|p| p.ports = "".into()), "ports");
        assert_validation_fails(make_input(|p| p.ports = "100-50".into()), "ports");
        // start > end
    }

    #[test]
    fn validate_accepts_valid_ports() {
        validate_inputs(&[make_input(|p| p.ports = "80".into())]).unwrap();
        validate_inputs(&[make_input(|p| p.ports = "1".into())]).unwrap();
        validate_inputs(&[make_input(|p| p.ports = "65535".into())]).unwrap();
        validate_inputs(&[make_input(|p| p.ports = "80-443".into())]).unwrap();
    }

    #[test]
    fn validate_rejects_invalid_public_port() {
        assert_validation_fails(
            make_input(|p| p.ipv4_public_port = Some("0".into())),
            "ipv4_public_port",
        );
        assert_validation_fails(
            make_input(|p| p.ipv4_public_port = Some("abc".into())),
            "ipv4_public_port",
        );
    }

    #[test]
    fn validate_accepts_valid_public_port() {
        validate_inputs(&[make_input(|p| p.ipv4_public_port = Some("8080".into()))]).unwrap();
        validate_inputs(&[make_input(|p| p.ipv4_public_port = None)]).unwrap();
    }

    #[test]
    fn validate_rejects_invalid_source() {
        assert_validation_fails(make_input(|p| p.source = "".into()), "source");
        assert_validation_fails(make_input(|p| p.source = "not-an-ip".into()), "source");
        assert_validation_fails(make_input(|p| p.source = "10.0.0.0/33".into()), "source");
    }

    #[test]
    fn validate_accepts_valid_source() {
        validate_inputs(&[make_input(|p| p.source = "any".into())]).unwrap();
        validate_inputs(&[make_input(|p| p.source = "10.0.0.0/24".into())]).unwrap();
        validate_inputs(&[make_input(|p| p.source = "192.168.1.1".into())]).unwrap();
    }

    #[tokio::test]
    async fn set_rejects_invalid_input() {
        let dir = tempfile::tempdir().unwrap();
        setup_firewall(dir.path(), "");
        let ctx = TestContext(dir.path().to_path_buf());

        let result = set(
            ctx,
            DeserializeStdin(PublishedPortsSetRequest {
                ports: vec![make_input(|p| p.ports = "0".into())],
            }),
        )
        .await;
        assert!(result.is_err());
    }

    // ── v6_mac_bind_ruleset tests ──

    fn pp_v6_rule(name: &str, dest_ip: &str, mac: &str, extra: &str) -> String {
        format!(
            "config rule '{name}'
\toption name '{name}'
\toption src 'wan'
\toption dest 'lan'
\toption family 'ipv6'
\toption dest_ip '{dest_ip}'
\toption dest_port '443'
\tlist proto 'tcp'
\toption target 'ACCEPT'
\toption _pp_id '{name}'
\toption _pp_mac '{mac}'
{extra}"
        )
    }

    fn bind_lines(content: &str) -> Vec<String> {
        let arena = Arena::new();
        let cfg = uciedit::Config::parse_str(&arena, content).unwrap();
        v6_mac_bind_ruleset(&cfg)
            .lines()
            .filter(|l| l.contains("counter drop"))
            .map(|l| l.trim().to_string())
            .collect()
    }

    #[test]
    fn v6_mac_bind_pins_address_to_rule_mac() {
        let lines = bind_lines(&pp_v6_rule(
            "pp_a_v6",
            "2001:db8::1",
            "AA:BB:CC:DD:EE:FF",
            "",
        ));
        assert_eq!(
            lines,
            ["ether type ip6 @nh,192,128 0x20010db8000000000000000000000001 ether daddr != { aa:bb:cc:dd:ee:ff } counter drop"]
        );
    }

    #[test]
    fn v6_mac_bind_merges_macs_sharing_an_address() {
        // Two MACs on one address must each pass; separate rules would drop both.
        let content = [
            pp_v6_rule("pp_a_v6", "2001:db8::1", "AA:BB:CC:DD:EE:FF", ""),
            pp_v6_rule("pp_b_v6", "2001:db8:0::1", "11:22:33:44:55:66", ""),
            pp_v6_rule("pp_c_v6", "2001:db8::1", "aa:bb:cc:dd:ee:ff", ""),
        ]
        .concat();
        assert_eq!(
            bind_lines(&content),
            ["ether type ip6 @nh,192,128 0x20010db8000000000000000000000001 ether daddr != { 11:22:33:44:55:66, aa:bb:cc:dd:ee:ff } counter drop"]
        );
    }

    #[test]
    fn v6_mac_bind_skips_disabled_unparseable_and_foreign_rules() {
        let content = [
            pp_v6_rule(
                "pp_off_v6",
                "2001:db8::2",
                "AA:BB:CC:DD:EE:FF",
                "\toption enabled '0'\n",
            ),
            pp_v6_rule("pp_cidr_v6", "2001:db8::/64", "AA:BB:CC:DD:EE:FF", ""),
            pp_v6_rule("pp_badmac_v6", "2001:db8::3", "not-a-mac", ""),
            "config rule 'user'
\toption name 'user'
\toption src 'wan'
\toption family 'ipv6'
\toption dest_ip '2001:db8::4'
\toption target 'ACCEPT'
"
            .to_string(),
        ]
        .concat();
        assert!(bind_lines(&content).is_empty());
    }

    #[test]
    fn v6_mac_bind_empty_config_still_replaces_the_table() {
        let arena = Arena::new();
        let cfg = uciedit::Config::parse_str(&arena, "").unwrap();
        let ruleset = v6_mac_bind_ruleset(&cfg);
        assert!(ruleset.contains("delete table bridge startwrt_pp_v6_bind\n"));
        assert!(ruleset.contains("type filter hook output priority filter; policy accept;"));
        assert!(!ruleset.contains("counter drop"));
    }

    #[tokio::test]
    async fn v6_mac_bind_file_updates_only_when_changed() {
        let dir = tempfile::tempdir().unwrap();
        let firewall = dir.path().join("firewall");
        let include = dir.path().join("ruleset-pre/bind.nft");
        tokio::fs::write(
            &firewall,
            pp_v6_rule("pp_a_v6", "2001:db8::1", "aa:bb:cc:dd:ee:ff", ""),
        )
        .await
        .unwrap();

        assert!(sync_v6_mac_bind_file(dir.path(), &include).await.unwrap());
        assert!(!sync_v6_mac_bind_file(dir.path(), &include).await.unwrap());
        assert!(tokio::fs::read_to_string(&include)
            .await
            .unwrap()
            .contains("ether daddr != { aa:bb:cc:dd:ee:ff } counter drop"));

        tokio::fs::write(&firewall, "").await.unwrap();
        assert!(sync_v6_mac_bind_file(dir.path(), &include).await.unwrap());
        assert!(!tokio::fs::read_to_string(&include)
            .await
            .unwrap()
            .contains("counter drop"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v6_mac_bind_file_serializes_concurrent_syncs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let include = root.join("ruleset-pre/bind.nft");
        tokio::fs::write(
            root.join("firewall"),
            pp_v6_rule("pp_a_v6", "2001:db8::1", "aa:bb:cc:dd:ee:ff", ""),
        )
        .await
        .unwrap();
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..32 {
            let root = root.clone();
            let include = include.clone();
            tasks.spawn(async move { sync_v6_mac_bind_file(&root, &include).await });
        }
        let mut writes = 0;
        while let Some(result) = tasks.join_next().await {
            writes += usize::from(result.unwrap().unwrap());
        }
        assert_eq!(writes, 1);
        assert!(tokio::fs::read_to_string(&include)
            .await
            .unwrap()
            .contains("ether daddr != { aa:bb:cc:dd:ee:ff } counter drop"));
    }
}
