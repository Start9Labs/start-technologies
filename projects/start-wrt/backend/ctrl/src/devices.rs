use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rpc_toolkit::{from_fn_async, from_fn_async_local, HandlerExt as _, ParentHandler};
use serde::{Deserialize, Serialize};
use uciedit::openwrt::{DhcpHost, FirewallRedirect};
use uciedit::{dump_all, parse_all, Arena, Configs, Line, TypedSection};

use crate::error::ErrorKind;
use crate::invoke::Invoke;
use crate::permissions::Permission;
use crate::prelude::*;
use crate::profiles::Lookup;
use crate::reservations::{self, profile_networks, ProfileNetwork};
use crate::utils::{DeserializeStdin, HandlerExtSerde};
use crate::wg::{self, WgPeerStats};
use crate::{CliContext, CtrlContext, Error, ServerContext};

pub fn devices<C: CtrlContext>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "list",
            from_fn_async_local(list)
                .with_display_serializable()
                .with_call_remote::<CliContext>(),
        )
        .subcommand("update", from_fn_async_local(update::<C>).no_display())
        .subcommand(
            "set-auto-forward",
            from_fn_async_local(crate::port_control::set_auto_forward::<C>).no_display(),
        )
        .subcommand(
            "set-dns-injection",
            from_fn_async_local(crate::dns_inject::set_dns_injection::<C>).no_display(),
        )
        .subcommand(
            "set-router-advertisements",
            from_fn_async_local(crate::lan_guard::set_router_advertisements::<C>).no_display(),
        )
        .subcommand("forget", from_fn_async_local(forget::<C>).no_display())
        .subcommand(
            "data-usage",
            from_fn_async(data_usage)
                .with_display_serializable()
                .with_call_remote::<CliContext>(),
        )
}

// --- Types ---

#[derive(Debug, Serialize, Deserialize, Clone, visit_rs::VisitVariants)]
#[serde(rename_all = "lowercase")]
pub enum DeviceStatus {
    Online,
    Offline,
}
rpc_toolkit::reflect_ts!(DeviceStatus);

#[derive(Debug, Serialize, Deserialize, Clone, visit_rs::VisitFields)]
pub struct Device {
    pub mac: Option<String>,
    /// Fully-resolved display name: UCI static name → live DHCP hostname →
    /// remembered hostname (cache) → `device-<mac>` placeholder.
    pub name: String,
    /// The UCI static name; `None` when `name` is resolved from elsewhere.
    /// What the rename form edits.
    pub custom_name: Option<String>,
    /// Raw DHCP lease hostname (may be "*").
    pub hostname: Option<String>,
    pub status: DeviceStatus,
    pub connection: Option<String>,
    /// The reservation DHCP applies, otherwise the live address.
    pub ipv4: Option<String>,
    pub ipv6: Option<String>,
    /// `ipv4` is a reservation DHCP applies.
    pub ipv4_static: bool,
    /// Every IPv4 reservation, at most one per profile.
    pub ipv4_reservations: Vec<Ipv4Reservation>,
    /// The router's address on the device's profile, with its prefix length.
    pub profile_network: Option<String>,
    /// Whether this device may auto-create port forwards via PCP/UPnP on the
    /// profile it is on (default off; set via `devices set-auto-forward`).
    /// False on a profile whose WAN Access is None.
    pub allow_auto_port_forward: bool,
    /// External ports or ranges (`443`, `5000-5009`) the router refused to
    /// open for this device for lack of that permission in the last half hour.
    pub auto_port_forward_requests: Vec<String>,
    /// Whether this device may publish DNS records into the router's resolver
    /// from the profile it is on (`devices set-dns-injection`;
    /// `vpn-server peer-set-dns-injection` for a VPN peer).
    pub allow_dns_injection: bool,
    /// Whether the router refused this device's DNS records for lack of that
    /// permission in the last half hour.
    pub dns_injection_requested: bool,
    /// Whether the router forwards this device's IPv6 router advertisements
    /// to the rest of the profile it is on (`devices set-router-advertisements`).
    /// Always false for a VPN peer.
    pub allow_router_advertisements: bool,
    pub security_profile: Option<String>,
    pub speed: Option<SpeedData>,
    pub data_usage: Option<f64>,
}
rpc_toolkit::reflect_ts!(Device);

#[derive(Debug, Serialize, Deserialize, Clone, visit_rs::VisitFields)]
pub struct Ipv4Reservation {
    pub ipv4: String,
    /// The profile whose subnet holds it; `None` when no profile's does.
    pub profile: Option<String>,
    /// DHCP gives it to the device on the profile it is on.
    pub active: bool,
}
rpc_toolkit::reflect_ts!(Ipv4Reservation);

#[derive(Debug, Serialize, Deserialize, Clone, visit_rs::VisitFields)]
pub struct SpeedData {
    pub up: f64,
    pub down: f64,
}
rpc_toolkit::reflect_ts!(SpeedData);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct DeviceUpdateReq {
    pub mac: String,
    /// Absent leaves the assigned name untouched; empty clears it. Otherwise
    /// it must pass [`validate_device_name`].
    #[serde(default)]
    pub name: Option<String>,
    /// On: `ipv4` becomes the reservation in the profile whose subnet holds it.
    /// Off: the reservation `ipv4` names is deleted; with `ipv4` empty, the one
    /// in the profile the device is on.
    pub ipv4_static: bool,
    pub ipv4: String,
    /// Reservations to delete, by address.
    #[serde(default)]
    pub remove_ipv4_reservations: Vec<String>,
}
rpc_toolkit::reflect_ts!(DeviceUpdateReq);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct DeviceMacReq {
    pub mac: String,
}
rpc_toolkit::reflect_ts!(DeviceMacReq);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitVariants)]
#[serde(rename_all = "lowercase")]
pub enum DataUsagePeriod {
    Week,
    Month,
    #[serde(rename = "3months")]
    ThreeMonths,
}
rpc_toolkit::reflect_ts!(DataUsagePeriod);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct DataUsageReq {
    pub mac: String,
    pub period: DataUsagePeriod,
}
rpc_toolkit::reflect_ts!(DataUsageReq);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct DataUsagePoint {
    pub timestamp: u64,
    pub upload: u64,
    pub download: u64,
}
rpc_toolkit::reflect_ts!(DataUsagePoint);

// --- Traffic cache for speed computation ---

#[derive(Clone)]
struct TrafficSnapshot {
    timestamp: Instant,
    rx_bytes: u64,
    tx_bytes: u64,
}

static TRAFFIC_CACHE: Mutex<Option<HashMap<String, TrafficSnapshot>>> = Mutex::new(None);

/// Per-MAC mDNS attempt history for this daemon run. A device that answers is
/// persisted to the name cache and never re-attempted (the `already_named`
/// gate); one that stays silent is retried on the [`MDNS_BACKOFF`] schedule —
/// [`MDNS_MAX_ATTEMPTS`] attempts total — then left alone until daemon
/// restart. A single attempt is a bad sampler: it usually fires the moment
/// the device first appears (its mDNS responder may not be up yet) or in the
/// reassociation chaos right after a router reboot, and sleeping devices
/// don't answer at all; the schedule's early rungs cover startup lag, the
/// late ones cover sleepers. `Instant`, not wall time: routers boot with a
/// wrong clock and NTP-jump minutes later, which would garble the backoff.
static MDNS_ATTEMPTS: Mutex<Option<HashMap<String, MdnsAttempts>>> = Mutex::new(None);

#[derive(Clone, Copy)]
struct MdnsAttempts {
    count: u8,
    last: Instant,
}

/// Backoff before the next attempt, indexed by attempts already made (so
/// `MDNS_BACKOFF[0]` gates attempt 2). RFC 6762 §5.2-style doubling — the
/// mDNS spec's own retry shape for an unanswered standing query — stretched
/// across ~31 h; unlike a standing query we cap total attempts, because many
/// devices simply have no responder and each attempt spawns `avahi-resolve`.
const MDNS_BACKOFF: [Duration; 5] = [
    Duration::from_secs(60),
    Duration::from_secs(10 * 60),
    Duration::from_secs(60 * 60),
    Duration::from_secs(6 * 60 * 60),
    Duration::from_secs(24 * 60 * 60),
];
const MDNS_MAX_ATTEMPTS: u8 = MDNS_BACKOFF.len() as u8 + 1;

/// Whether a still-unnamed device is due another mDNS attempt, given how many
/// attempts it has had and how long ago the last one was.
fn mdns_retry_eligible(prior: Option<(u8, Duration)>) -> bool {
    match prior {
        None => true,
        Some((count, _)) if count >= MDNS_MAX_ATTEMPTS => false,
        // count >= 1 here: an entry only exists once an attempt has been made.
        Some((count, elapsed)) => elapsed >= MDNS_BACKOFF[usize::from(count) - 1],
    }
}

// --- Helpers ---

pub(crate) struct ArpEntry {
    pub(crate) ip: String,
    pub(crate) mac: String,
    pub(crate) interface: String,
    pub(crate) state: String,
}

impl ArpEntry {
    pub(crate) fn ipv4(&self) -> Option<&str> {
        (!self.ip.contains(':')).then_some(self.ip.as_str())
    }

    fn has_usable_nud_state(&self) -> bool {
        matches!(
            self.state.as_str(),
            "REACHABLE" | "STALE" | "DELAY" | "PROBE"
        )
    }
}

pub(crate) struct DhcpLease {
    pub(crate) mac: String,
    pub(crate) ip: String,
    /// `*` when the device sent none.
    pub(crate) hostname: String,
    /// Unix expiry from the lease file; dnsmasq writes `0` for a lease that
    /// never expires.
    pub(crate) expires: u64,
    /// dnsmasq instance whose lease file holds it; unset when no running
    /// instance owns that file.
    pub(crate) instance: Option<String>,
}

impl DhcpLease {
    /// The hostname the device sent. None for `*` or empty.
    pub(crate) fn sent_hostname(&self) -> Option<&str> {
        Some(self.hostname.as_str()).filter(|h| *h != "*" && !h.is_empty())
    }
}

/// Placeholder name for a device no source could name at all — not even a
/// vendor label. `device-<last 6 hex chars>` (kept identical to the frontend's
/// prior name generator; suffix shared with `device_ident`'s labels).
fn fallback_name(mac: &str) -> String {
    format!("device-{}", crate::device_ident::mac_suffix(mac))
}

/// Parse a 32-char hex IPv6 address from /proc/net/if_inet6 into standard notation.
fn parse_proc_ipv6_addr(hex: &str) -> Option<String> {
    if hex.len() != 32 {
        return None;
    }
    let mut bytes = [0u8; 16];
    for i in 0..16 {
        bytes[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(std::net::Ipv6Addr::from(bytes).to_string())
}

/// Parse `ip neigh show` output (`IP dev IFACE lladdr MAC [FLAGS] STATE`) into entries,
/// MAC uppercased, on every interface. Entries without an lladdr
/// (FAILED/INCOMPLETE) are skipped. The single parser for the whole crate —
/// callers apply their own interface filter.
pub(crate) fn parse_neigh_output(output: &str) -> Vec<ArpEntry> {
    let mut entries = Vec::new();
    for line in output.lines() {
        if let Some((ip, rest)) = line.split_once(" dev ") {
            if let Some((iface, rest)) = rest.split_once(" lladdr ") {
                let mut rest_parts = rest.split_whitespace();
                if let Some(mac) = rest_parts.next() {
                    let state = rest_parts.last().unwrap_or("UNKNOWN");
                    entries.push(ArpEntry {
                        ip: ip.trim().to_string(),
                        mac: mac.to_uppercase(),
                        interface: iface.trim().to_string(),
                        state: state.to_string(),
                    });
                }
            }
        }
    }
    entries
}

/// Neighbor-table entries on the LAN bridges this module manages devices for.
fn parse_arp_output(output: &str) -> Vec<ArpEntry> {
    parse_neigh_output(output)
        .into_iter()
        .filter(|e| e.interface.starts_with("br-lan"))
        .collect()
}

pub(crate) fn parse_dhcp_lease(line: &str) -> Option<DhcpLease> {
    let mut fields = line.split_whitespace();
    Some(DhcpLease {
        expires: fields.next()?.parse().unwrap_or(0),
        mac: fields.next()?.to_uppercase(),
        ip: fields.next()?.to_string(),
        hostname: fields.next()?.to_string(),
        instance: None,
    })
}

fn parse_dhcp_leases(output: &str) -> Vec<DhcpLease> {
    output.lines().filter_map(parse_dhcp_lease).collect()
}

/// A lease that never expires (`0`) ranks above every other.
pub(crate) fn lease_rank(lease: &DhcpLease) -> u64 {
    match lease.expires {
        0 => u64::MAX,
        expires => expires,
    }
}

/// MAC (uppercase) → the IPv4 of its newest unexpired lease across every lease
/// file. A device that changed profile also holds its old profile's lease
/// until that expires.
///
/// `None` when no lease file exists at all: the caller cannot then tell "this
/// device holds no lease" from "the leases are unreadable", and must not act on
/// the difference. Used by port-control to bind a forward to the address
/// assignment behind it.
pub(crate) async fn current_lease_ips() -> Option<HashMap<String, String>> {
    Some(newest_lease_ips(current_leases().await?))
}

fn newest_lease_ips(leases: Vec<DhcpLease>) -> HashMap<String, String> {
    let mut newest: HashMap<String, DhcpLease> = HashMap::new();
    for lease in leases {
        if newest
            .get(&lease.mac)
            .is_none_or(|held| lease_rank(&lease) > lease_rank(held))
        {
            newest.insert(lease.mac.clone(), lease);
        }
    }
    newest
        .into_iter()
        .map(|(mac, lease)| (mac, lease.ip))
        .collect()
}

/// Every unexpired lease across every lease file; `None` as for
/// [`current_lease_ips`].
pub(crate) async fn current_leases() -> Option<Vec<DhcpLease>> {
    let files = dhcp_lease_files().await;
    if files.is_empty() {
        return None;
    }
    let instances = dnsmasq_instance_option("dhcp-leasefile")
        .into_iter()
        .map(|(instance, file)| (std::path::PathBuf::from(file), instance))
        .collect();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    Some(read_current_leases(&files, &instances, now).await)
}

async fn read_current_leases(
    files: &[std::path::PathBuf],
    instances: &HashMap<std::path::PathBuf, String>,
    now: u64,
) -> Vec<DhcpLease> {
    let mut leases = Vec::new();
    for file in files {
        let Ok(content) = tokio::fs::read_to_string(file).await else {
            continue;
        };
        for mut lease in parse_dhcp_leases(&content) {
            if lease.expires == 0 || lease.expires > now {
                lease.instance = instances.get(file).cloned();
                leases.push(lease);
            }
        }
    }
    leases
}

/// Holds the main dnsmasq instance's `dhcp.leases` and each profile
/// instance's `dhcp.leases.dns_<interface>`.
const DHCP_LEASES_DIR: &str = "/tmp";
const DHCP_LEASES_PREFIX: &str = "dhcp.leases";

/// Enumerate every dnsmasq lease file: the base `/tmp/dhcp.leases` plus any
/// per-profile `/tmp/dhcp.leases.dns_*`. Empty if `/tmp` can't be read.
pub(crate) async fn dhcp_lease_files() -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    if let Ok(mut dir) = tokio::fs::read_dir(DHCP_LEASES_DIR).await {
        while let Ok(Some(entry)) = dir.next_entry().await {
            if entry
                .file_name()
                .to_str()
                .map_or(false, |n| n.starts_with(DHCP_LEASES_PREFIX))
            {
                files.push(entry.path());
            }
        }
    }
    files
}

const DNSMASQ_GENERATED_DIR: &str = "/var/etc";
const DNSMASQ_RUN_DIR: &str = "/var/run/dnsmasq";

/// Each running dnsmasq instance's value for `option`, read from the config
/// OpenWrt generates for it. A removed instance leaves its config behind but
/// not its pid file. Instances without the option are omitted.
pub(crate) fn dnsmasq_instance_option(option: &str) -> Vec<(String, String)> {
    dnsmasq_instance_option_in(
        std::path::Path::new(DNSMASQ_GENERATED_DIR),
        std::path::Path::new(DNSMASQ_RUN_DIR),
        option,
    )
}

/// Includes stopped instances whose drop-ins survive a restart.
pub(crate) fn generated_dnsmasq_instance_option(option: &str) -> Vec<(String, String)> {
    generated_dnsmasq_instance_option_in(std::path::Path::new(DNSMASQ_GENERATED_DIR), option)
}

fn generated_dnsmasq_instance_option_in(
    dir: &std::path::Path,
    option: &str,
) -> Vec<(String, String)> {
    generated_dnsmasq_configs_in(dir)
        .into_iter()
        .filter_map(|(instance, contents)| {
            Some((
                instance,
                dnsmasq_option_value(&contents, option)?.to_string(),
            ))
        })
        .collect()
}

fn dnsmasq_instance_option_in(
    dir: &std::path::Path,
    run_dir: &std::path::Path,
    option: &str,
) -> Vec<(String, String)> {
    generated_dnsmasq_instance_option_in(dir, option)
        .into_iter()
        .filter(|(instance, _)| run_dir.join(format!("dnsmasq.{instance}.pid")).exists())
        .collect()
}

/// Each generated `dnsmasq.conf.<instance>` in `dir` with its contents.
fn generated_dnsmasq_configs_in(dir: &std::path::Path) -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(instance) = name
            .to_str()
            .and_then(|name| name.strip_prefix("dnsmasq.conf."))
            .filter(|instance| !instance.is_empty() && !instance.contains('.'))
        else {
            continue;
        };
        if let Ok(contents) = std::fs::read_to_string(entry.path()) {
            found.push((instance.to_string(), contents));
        }
    }
    found
}

fn dnsmasq_option_value<'a>(contents: &'a str, option: &str) -> Option<&'a str> {
    let prefix = format!("{option}=");
    contents.lines().find_map(|line| line.strip_prefix(&prefix))
}

/// The hosts files every dnsmasq instance reads, the router's own name among
/// them.
pub(crate) const DNSMASQ_HOSTS_DIR: &str = "/tmp/hosts";
const DNSMASQ_STAMP_DIR: &str = "/var/run";

/// Purges what the init script generated for `dns_*` instances whose UCI
/// section is gone, then reloads dnsmasq. The init script never removes them,
/// and every instance reads the shared hosts directory, so a removed profile's
/// gateway kept answering for the router's name.
pub(crate) async fn reload_dnsmasq_now() {
    if let Err(e) = reload_dnsmasq_checked().await {
        tracing::error!("{e}");
    }
}

pub(crate) async fn reload_dnsmasq_checked() -> Result<(), Error> {
    purge_removed_dnsmasq_instances().await;
    let status =
        crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/dnsmasq").arg("reload"))
            .await
            .map_err(|e| Error::new(eyre!("failed to reload dnsmasq: {e}"), ErrorKind::Network))?;
    if !status.success() {
        return Err(Error::new(
            eyre!("dnsmasq reload failed: {status}"),
            ErrorKind::Network,
        ));
    }
    Ok(())
}

async fn purge_removed_dnsmasq_instances() {
    let configured = crate::port_control::uci_task(|| async {
        let arena = Arena::new();
        let cfgs = parse_all(std::path::Path::new("/etc/config"), &arena, &["dhcp"]).await?;
        Ok(cfgs["dhcp"]
            .sections
            .iter()
            .filter(|s| s.ty() == "dnsmasq")
            .filter_map(|s| s.name().map(|n| n.to_string()))
            .collect::<std::collections::BTreeSet<String>>())
    })
    .await;
    match configured {
        Ok(configured) => purge_removed_dnsmasq_instances_in(
            std::path::Path::new(DNSMASQ_GENERATED_DIR),
            std::path::Path::new(DNSMASQ_HOSTS_DIR),
            std::path::Path::new(DNSMASQ_STAMP_DIR),
            &configured,
        ),
        Err(e) => tracing::warn!("dnsmasq sections unreadable, stale instances kept: {e}"),
    }
}

/// Only `dns_*` instances are StartWRT's to remove; OpenWrt's unnamed section
/// has a generated name.
fn purge_removed_dnsmasq_instances_in(
    dir: &std::path::Path,
    hosts_dir: &std::path::Path,
    stamp_dir: &std::path::Path,
    configured: &std::collections::BTreeSet<String>,
) {
    for (instance, contents) in generated_dnsmasq_configs_in(dir) {
        if !instance.starts_with("dns_") || configured.contains(&instance) {
            continue;
        }
        if let Some(lease_file) = dnsmasq_option_value(&contents, "dhcp-leasefile") {
            let _ = std::fs::remove_file(lease_file);
        }
        if let Some(conf_dir) = dnsmasq_option_value(&contents, "conf-dir") {
            let _ = std::fs::remove_dir_all(conf_dir);
        }
        let _ = std::fs::remove_file(hosts_dir.join(format!("dhcp.{instance}")));
        let stamp_prefix = format!("dnsmasq.{instance}.");
        if let Ok(entries) = std::fs::read_dir(stamp_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with(&stamp_prefix) && name.ends_with(".dhcp") {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        let _ = std::fs::remove_file(dir.join(format!("dnsmasq.conf.{instance}")));
    }
}

fn lease_file_without(content: &str, mac: &str) -> String {
    let kept: Vec<&str> = content
        .lines()
        .filter(|line| {
            line.split_whitespace()
                .nth(1)
                .map_or(true, |m| !m.eq_ignore_ascii_case(mac))
        })
        .collect();
    let mut filtered = kept.join("\n");
    if content.ends_with('\n') && !filtered.is_empty() {
        filtered.push('\n');
    }
    filtered
}

/// Read and concatenate the contents of every dnsmasq lease file. Unreadable
/// files are skipped. The result feeds straight into `parse_dhcp_leases`.
pub(crate) async fn read_all_dhcp_leases() -> String {
    let mut out = String::new();
    for path in dhcp_lease_files().await {
        if let Ok(content) = tokio::fs::read_to_string(&path).await {
            out.push_str(&content);
            if !content.ends_with('\n') {
                out.push('\n');
            }
        }
    }
    out
}

/// Run a command and return its stdout, or empty string on failure.
async fn run_cmd(cmd: &str, args: &[&str]) -> String {
    tokio::process::Command::new(cmd)
        .args(args)
        .invoke(ErrorKind::Network.into())
        .await
        .ok()
        .and_then(|out| String::from_utf8(out).ok())
        .unwrap_or_default()
}

/// Parse conntrack output and sum bytes per MAC address.
/// Returns HashMap<MAC, (rx_bytes, tx_bytes)>.
///
/// Each conntrack line has two directions:
///   Direction 1 (src=local): bytes= is tx from the local device
///   Direction 2 (src=remote): bytes= is rx by the local device
fn conntrack_bytes_by_mac(
    content: &str,
    ip_to_mac: &HashMap<String, String>,
) -> HashMap<String, (u64, u64)> {
    let mut result: HashMap<String, (u64, u64)> = HashMap::new();

    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        // Parse all src= and bytes= fields. A conntrack line has two halves,
        // each with src=, dst=, bytes= fields. We collect them in order.
        let mut srcs: Vec<&str> = Vec::new();
        let mut bytes_vals: Vec<u64> = Vec::new();

        for token in line.split_whitespace() {
            if let Some(val) = token.strip_prefix("src=") {
                srcs.push(val);
            } else if let Some(val) = token.strip_prefix("bytes=") {
                if let Ok(b) = val.parse::<u64>() {
                    bytes_vals.push(b);
                }
            }
        }

        // We need exactly 2 src values and 2 bytes values
        if srcs.len() < 2 || bytes_vals.len() < 2 {
            continue;
        }

        let local_ip = srcs[0]; // direction 1 src = local device
        let tx_bytes = bytes_vals[0]; // direction 1 bytes = tx
        let rx_bytes = bytes_vals[1]; // direction 2 bytes = rx

        if let Some(mac) = ip_to_mac.get(local_ip) {
            let entry = result.entry(mac.clone()).or_insert((0, 0));
            entry.0 += rx_bytes;
            entry.1 += tx_bytes;
        }
    }

    result
}

/// Parse nlbw JSON output. Returns Vec<(mac, rx_bytes, tx_bytes)>.
fn parse_nlbw_json(output: &str) -> Vec<(String, u64, u64)> {
    let parsed: serde_json::Value = match serde_json::from_str(output) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };

    let columns = match parsed.get("columns").and_then(|c| c.as_array()) {
        Some(c) => c,
        None => return Vec::new(),
    };
    let data = match parsed.get("data").and_then(|d| d.as_array()) {
        Some(d) => d,
        None => return Vec::new(),
    };

    let mac_idx = columns.iter().position(|c| c.as_str() == Some("mac"));
    let rx_idx = columns.iter().position(|c| c.as_str() == Some("rx_bytes"));
    let tx_idx = columns.iter().position(|c| c.as_str() == Some("tx_bytes"));

    let (mac_idx, rx_idx, tx_idx) = match (mac_idx, rx_idx, tx_idx) {
        (Some(m), Some(r), Some(t)) => (m, r, t),
        _ => return Vec::new(),
    };

    let mut results = Vec::new();
    for row in data {
        if let Some(row) = row.as_array() {
            let mac = row
                .get(mac_idx)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_uppercase();
            let rx = row.get(rx_idx).and_then(|v| v.as_u64()).unwrap_or(0);
            let tx = row.get(tx_idx).and_then(|v| v.as_u64()).unwrap_or(0);
            if !mac.is_empty() {
                results.push((mac, rx, tx));
            }
        }
    }
    results
}

/// The connection label of each station hostapd lists, by MAC, and the names
/// of the access points hostapd serves.
pub(crate) async fn get_wifi_clients() -> (HashMap<String, String>, HashSet<String>) {
    let mut access_points = HashSet::new();
    let mut stations = HashMap::new();
    let ubus_list = run_cmd("ubus", &["list"]).await;
    for object in ubus_list.lines() {
        let Some(access_point) = object.strip_prefix("hostapd.") else {
            continue;
        };
        access_points.insert(access_point.to_string());
        let reply = run_cmd("ubus", &["call", object, "get_clients"]).await;
        merge_station_bands(&mut stations, &reply);
    }
    let bands = stations
        .into_iter()
        .map(|(mac, (_, band))| (mac, band.to_string()))
        .collect();
    (bands, access_points)
}

/// How far a station has joined an access point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Joined {
    Listed,
    Associated,
    Authorized,
}

/// Keeps the band of the access point each station has joined furthest.
fn merge_station_bands(stations: &mut HashMap<String, (Joined, &'static str)>, get_clients: &str) {
    let Ok(reply) = serde_json::from_str::<serde_json::Value>(get_clients) else {
        return;
    };
    let Some(clients) = reply.get("clients").and_then(|c| c.as_object()) else {
        return;
    };
    let band = wifi_band_label(reply.get("freq").and_then(|freq| freq.as_u64()));
    for (mac, station) in clients {
        let joined = if station.get("authorized").and_then(|flag| flag.as_bool()) == Some(true) {
            Joined::Authorized
        } else if station.get("assoc").and_then(|flag| flag.as_bool()) == Some(true) {
            Joined::Associated
        } else {
            Joined::Listed
        };
        let mac = mac.to_uppercase();
        if stations.get(&mac).is_none_or(|(held, _)| joined > *held) {
            stations.insert(mac, (joined, band));
        }
    }
}

/// Whether a bridge port carries an access point's stations: the access point
/// itself or a profile VLAN of it, `<ap>-<name>`.
fn serves_wifi_stations(port: &str, access_points: &HashSet<String>) -> bool {
    access_points.contains(port)
        || port
            .match_indices('-')
            .any(|(at, _)| access_points.contains(&port[..at]))
}

/// Connection label for an access point's operating frequency in MHz.
pub(crate) fn wifi_band_label(freq: Option<u64>) -> &'static str {
    match freq.and_then(crate::wifi::frequency_band) {
        Some("2g") => "Wi-Fi 2.4GHz",
        Some("5g") => "Wi-Fi 5GHz",
        Some("6g") => "Wi-Fi 6GHz",
        _ => "Wi-Fi",
    }
}

pub struct FdbEntry {
    /// The port of the first entry.
    pub port: String,
    /// Every port an entry names.
    pub ports: BTreeSet<String>,
    /// Unset when no entry carries a VLAN or the entries disagree.
    pub vlan: Option<u16>,
    /// Every VLAN an entry carries.
    pub vlans: BTreeSet<u16>,
}

impl FdbEntry {
    /// The VLANs the entries carry; for untagged entries, that of the profile
    /// on the bare LAN bridge.
    pub(crate) fn vlans_on(&self, networks: &[ProfileNetwork]) -> BTreeSet<u16> {
        if !self.vlans.is_empty() {
            return self.vlans.clone();
        }
        networks
            .iter()
            .filter(|p| p.device == "br-lan")
            .map(|p| p.vlan)
            .collect()
    }

    /// The one VLAN [`Self::vlans_on`] yields.
    pub(crate) fn sole_vlan_on(&self, networks: &[ProfileNetwork]) -> Option<u16> {
        let vlans = self.vlans_on(networks);
        (vlans.len() == 1).then(|| vlans.first().copied()).flatten()
    }
}

/// Map each MAC the LAN bridge has learned to its bridge port and VLAN.
/// Only dynamic (learned) entries are included — permanent/self-only entries
/// (multicast groups, etc.) are skipped.
pub async fn get_bridge_fdb() -> HashMap<String, FdbEntry> {
    parse_bridge_fdb(&run_cmd("bridge", &["fdb", "show", "br", "br-lan"]).await)
}

pub(crate) fn parse_bridge_fdb(output: &str) -> HashMap<String, FdbEntry> {
    let mut fdb: HashMap<String, FdbEntry> = HashMap::new();
    for line in output.lines() {
        if line.contains("permanent") {
            continue;
        }
        // Only bridge-level entries (not lower-device "self" entries).
        if !line.contains("master") {
            continue;
        }
        // Format: MAC dev PORT [vlan VLAN] master BRIDGE [offloaded] [...]
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 4 && parts[1] == "dev" {
            let entry = fdb
                .entry(parts[0].to_uppercase())
                .or_insert_with(|| FdbEntry {
                    port: parts[2].to_string(),
                    ports: BTreeSet::new(),
                    vlan: None,
                    vlans: BTreeSet::new(),
                });
            entry.ports.insert(parts[2].to_string());
            if let Some(vlan) = parts
                .windows(2)
                .find(|w| w[0] == "vlan")
                .and_then(|w| w[1].parse::<u16>().ok())
            {
                entry.vlans.insert(vlan);
            }
        }
    }
    for entry in fdb.values_mut() {
        entry.vlan = match entry.vlans.len() {
            1 => entry.vlans.first().copied(),
            _ => None,
        };
    }
    fdb
}

// --- VPN peer types and helpers ---

/// VPN server metadata stored in /etc/config/startwrt (mirrors vpn_server.rs UciVpnServer)
#[derive(Debug, TypedSection)]
#[uci(ty = "vpn_server")]
struct UciVpnServer {
    pub interface: String,
    pub profile_interface: String,
    pub label: String,
    pub listen_port: u16,
    pub endpoint: String,
}

/// Metadata about a VPN server needed for device discovery
struct VpnServerInfo {
    wg_interface: String,
    label: String,
    profile_fullname: String,
}

/// A configured VPN peer from UCI
struct VpnPeerConfig {
    public_key: String,
    name: String,
    ip: Option<String>,
    allow_dns_injection: bool,
}

/// Collect VPN server info from already-parsed UCI configs
fn get_vpn_server_info(cfgs: &Configs, lookup: &Lookup) -> Vec<VpnServerInfo> {
    cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|section| section.get::<UciVpnServer>().ok())
        .filter_map(|meta| {
            let profile_id = lookup.from_interface(&meta.profile_interface)?;
            Some(VpnServerInfo {
                wg_interface: meta.interface.clone(),
                label: meta.label.clone(),
                profile_fullname: profile_id.fullname.clone(),
            })
        })
        .collect()
}

/// Get configured peers for a WireGuard interface from UCI (mirrors vpn_server.rs logic)
fn get_vpn_peer_configs(cfgs: &Configs, wg_interface: &str) -> Vec<VpnPeerConfig> {
    let peer_type = format!("wireguard_{}", wg_interface);

    cfgs["network"]
        .sections
        .iter()
        .filter(|section| section.ty() == peer_type)
        .filter_map(|section| {
            let mut public_key = String::new();
            let mut ip = None;
            let mut description = None;

            for line in &section.lines {
                match line {
                    Line::Option { option, value, .. } => match option.as_str().as_ref() {
                        "public_key" => public_key = value.as_str().to_string(),
                        "description" => description = Some(value.as_str().to_string()),
                        _ => {}
                    },
                    Line::List { list, item, .. } => {
                        if list.as_str() == "allowed_ips" {
                            // Capture the v4 host from "x.x.x.x/32"; ignore the v6
                            // "<ula>/128" entry so it doesn't clobber the IPv4
                            // (mirrors get_peers_for_interface in vpn_server.rs).
                            if let Some(ip_part) = item.as_str().split('/').next() {
                                if ip_part.parse::<std::net::Ipv4Addr>().is_ok() {
                                    ip = Some(ip_part.to_string());
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }

            if public_key.is_empty() {
                return None;
            }

            Some(VpnPeerConfig {
                public_key,
                name: description.unwrap_or_else(|| section.name().unwrap_or_default().to_string()),
                ip,
                allow_dns_injection: crate::dns_inject::peer_allows_dns_inject(section),
            })
        })
        .collect()
}

/// Query all WireGuard interfaces and return active peer data.
/// Returns Vec<(wg_interface_name, Vec<WgPeerStats>)>.
async fn query_wg_active_peers(wg_interfaces: &[String]) -> Vec<(String, Vec<WgPeerStats>)> {
    let mut results = Vec::new();
    for iface in wg_interfaces {
        let output = run_cmd("wg", &["show", iface, "dump"]).await;
        let peers = wg::parse_dump(&output);
        results.push((iface.clone(), peers));
    }
    results
}

pub(crate) fn reload_dnsmasq() {
    tokio::spawn(reload_dnsmasq_now());
}

#[allow(dead_code)]
fn reload_firewall_and_dnsmasq() {
    tokio::spawn(async {
        let _ = crate::run_quiet_async(
            tokio::process::Command::new("/etc/init.d/firewall").arg("reload"),
        )
        .await;
        let _ = crate::run_quiet_async(
            tokio::process::Command::new("/etc/init.d/dnsmasq").arg("reload"),
        )
        .await;
    });
}

/// Remove a device's ARP entries and DHCP lease so it disappears from
/// `devices.list`, then reloads dnsmasq to apply the UCI host removal. If the
/// device is still connected, it will reappear after its next network
/// activity.
///
/// A running instance rewrites its lease file from memory, so each instance
/// holding the lease is stopped before its file is edited.
async fn flush_device_from_network(mac: &str) {
    let mac = mac.to_uppercase();

    // Delete ARP neighbor entries for this MAC
    let arp_output = run_cmd("ip", &["neigh", "show"]).await;
    for entry in parse_arp_output(&arp_output) {
        if entry.mac == mac {
            let _ = tokio::process::Command::new("ip")
                .args(["neigh", "del", &entry.ip, "dev", &entry.interface])
                .invoke(ErrorKind::Network.into())
                .await;
        }
    }

    // A full `stop` unregisters dnsmasq's interface triggers; stopping an
    // instance by name leaves them in place.
    for (instance, path) in dnsmasq_instance_option("dhcp-leasefile") {
        let Ok(content) = tokio::fs::read_to_string(&path).await else {
            continue;
        };
        if lease_file_without(&content, &mac) != content {
            let _ = crate::run_quiet_async(
                tokio::process::Command::new("/etc/init.d/dnsmasq").args(["stop", &instance]),
            )
            .await;
        }
    }

    for path in dhcp_lease_files().await {
        if let Ok(content) = tokio::fs::read_to_string(&path).await {
            let filtered = lease_file_without(&content, &mac);
            if filtered != content {
                let _ = tokio::fs::write(&path, filtered).await;
            }
        }
    }

    // Starts the stopped instances and restarts the rest for the host removal.
    let _ =
        crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/dnsmasq").arg("reload"))
            .await;
}

// --- Handlers ---

/// A device's status and, while it is online, how it is connected.
/// `behind_access_point` names the connection, not whether it is online.
fn presence(
    wifi_band: Option<&String>,
    behind_access_point: Option<&String>,
    fdb: Option<&FdbEntry>,
    access_points: &HashSet<String>,
    unreachable: bool,
    neighbors: &[&ArpEntry],
) -> (DeviceStatus, Option<String>) {
    if let Some(band) = wifi_band {
        return (DeviceStatus::Online, Some(band.clone()));
    }
    let mut wifi_port = false;
    let mut wired_port = false;
    for port in fdb.into_iter().flat_map(|entry| &entry.ports) {
        if serves_wifi_stations(port, access_points) {
            wifi_port = true;
        } else {
            wired_port = true;
        }
    }
    let neighbor_alive = neighbors.iter().any(|entry| entry.has_usable_nud_state());
    // Either of mixed Wi-Fi and wired entries may be the stale one.
    let ethernet = if wifi_port {
        wired_port && neighbor_alive
    } else {
        wired_port || neighbor_alive
    };
    if ethernet && !unreachable {
        let connection = behind_access_point
            .cloned()
            .unwrap_or_else(|| "Ethernet".to_string());
        (DeviceStatus::Online, Some(connection))
    } else {
        (DeviceStatus::Offline, None)
    }
}

/// Identify non-WiFi MACs that need reachability verification.
///
/// Returns:
/// - `probe_targets`: IPv4 (ip, mac, interface) triples to ping-probe.
///   The interface is included so pings are bound to the correct LAN segment
///   and can't leak to WAN when subnets overlap.
/// - `ipv6_only_macs`: MACs with only IPv6 neighbor entries (no IPv4 to
///   probe); the IPv6 verification pass decides whether they are present.
///
/// Active WiFi clients are skipped entirely — hostapd is authoritative.
fn non_wifi_probe_candidates(
    arp_entries: &[ArpEntry],
    wifi_clients: &HashMap<String, String>,
) -> (
    Vec<(String, String, String)>,
    std::collections::HashSet<String>,
) {
    // Collect MACs that have any REACHABLE entry.
    let reachable_macs: std::collections::HashSet<&str> = arp_entries
        .iter()
        .filter(|e| e.state == "REACHABLE" && e.ipv4().is_some())
        .map(|e| e.mac.as_str())
        .collect();

    // Track which non-WiFi MACs have any alive neighbor entry, and which
    // of those have at least one IPv4 address we can probe.
    let mut alive_non_wifi_macs = std::collections::HashSet::new();
    let mut has_ipv4 = std::collections::HashSet::new();

    let mut targets = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for entry in arp_entries {
        // Skip WiFi clients (hostapd is authoritative for them).
        if wifi_clients.contains_key(&entry.mac) {
            continue;
        }
        if !entry.has_usable_nud_state() {
            continue;
        }
        alive_non_wifi_macs.insert(entry.mac.clone());
        if entry.ipv4().is_none() {
            continue;
        }
        has_ipv4.insert(entry.mac.clone());
        match entry.state.as_str() {
            // STALE/DELAY/PROBE non-WiFi entries need probing, unless they
            // also have a REACHABLE IPv4 entry (kernel already confirmed them).
            // DELAY and PROBE are intermediate states triggered when the kernel
            // attempts ARP resolution (e.g. from a previous ping probe). If we
            // don't probe these, the device slips through as "Online Ethernet"
            // because the status check counts them as alive but
            // unreachable_macs never flagged them.
            "STALE" | "DELAY" | "PROBE" if reachable_macs.contains(entry.mac.as_str()) => continue,
            "STALE" | "DELAY" | "PROBE" => {}
            // REACHABLE entries are normally trusted, but if the MAC was
            // recently a WiFi client (not in hostapd anymore, not in
            // wifi_clients), the kernel's REACHABLE state is stale — probe it.
            "REACHABLE" => {}
            _ => continue,
        }
        // One probe per IP is enough.
        if seen.insert(entry.ip.clone()) {
            targets.push((entry.ip.clone(), entry.mac.clone(), entry.interface.clone()));
        }
    }

    let ipv6_only = alive_non_wifi_macs.difference(&has_ipv4).cloned().collect();

    (targets, ipv6_only)
}

/// Ping candidate IPs concurrently. Returns:
/// - `unreachable_macs`: MACs whose *every* probed IP failed to reply (a MAC is
///   only unreachable if ALL of its probed IPs failed).
/// - `live_ipv4s`: the individual IPv4 addresses that *did* reply. This is the
///   ground truth `choose_ipv4_entry` uses to pick the right address when one
///   MAC has neighbor entries on several VLANs — e.g. a device that just roamed
///   profiles, leaving a stale entry on its old bridge.
/// Each target includes the interface to bind to (`-I`), ensuring pings stay
/// on the correct LAN segment and don't leak to WAN on overlapping subnets.
async fn ping_unreachable_macs(
    targets: Vec<(String, String, String)>,
) -> (
    std::collections::HashSet<String>,
    std::collections::HashSet<String>,
) {
    use std::process::Stdio;

    let mut results: Vec<(String, String, tokio::process::Child)> = Vec::new();
    for (ip, mac, iface) in &targets {
        if let Ok(child) = tokio::process::Command::new("ping")
            .args(["-c", "1", "-W", "1", "-I", iface, ip.as_str()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
        {
            results.push((mac.clone(), ip.clone(), child));
        }
    }
    // Track which MACs were probed, which responded to at least one ping, and
    // the specific IPs that replied.
    let mut probed = std::collections::HashSet::new();
    let mut responded = std::collections::HashSet::new();
    let mut live_ipv4s = std::collections::HashSet::new();
    for (mac, ip, mut child) in results {
        probed.insert(mac.clone());
        let ok = child.wait().await.map(|s| s.success()).unwrap_or(false);
        if ok {
            responded.insert(mac);
            live_ipv4s.insert(ip);
        }
    }
    let unreachable = probed.difference(&responded).cloned().collect();
    (unreachable, live_ipv4s)
}

pub(crate) async fn verified_ipv4_neighbors(
    entries: &[ArpEntry],
) -> std::collections::HashSet<String> {
    let (targets, _) = non_wifi_probe_candidates(entries, &HashMap::new());
    ping_unreachable_macs(targets).await.1
}

/// Longest wait for solicited IPv6 neighbors to answer.
const IPV6_PROBE_WAIT: Duration = Duration::from_secs(1);

/// Most unknown addresses contacted per multicast ping. Bounds the processes a
/// client can cause by spoofing echo replies.
const MAX_ECHO_REPLIERS: usize = 64;

/// GUA (`2000::/3`) or ULA (`fc00::/7`) — the two address classes [`pick_ipv6`]
/// can return. Link-local and every other scope is filtered out downstream, so
/// probing one would only cost a second for an address that is never displayed.
fn is_displayable_ipv6(ip: &str) -> bool {
    let Ok(addr) = ip.parse::<std::net::Ipv6Addr>() else {
        return false;
    };
    crate::system::has_global_ipv6(std::slice::from_ref(&addr))
        || matches!(addr.octets()[0], 0xfc | 0xfd)
}

/// IPv6 neighbor entries worth verifying: `(address, interface)` pairs whose
/// liveness the kernel has not just confirmed.
///
/// The kernel keeps a `STALE` entry indefinitely while it sits below the GC
/// threshold, so "present in the neighbor table" is not evidence the device
/// still holds the address. Each address is judged on its own entry: a device
/// answering for one address says nothing about another it may have dropped.
///
/// Unlike [`non_wifi_probe_candidates`] this does *not* skip WiFi clients:
/// hostapd is authoritative for a station's presence, but says nothing about
/// which IPv6 addresses it still owns.
fn ipv6_probe_candidates(arp_entries: &[ArpEntry]) -> Vec<(String, String)> {
    arp_entries
        .iter()
        .filter(|e| is_displayable_ipv6(&e.ip))
        .filter(|e| matches!(e.state.as_str(), "STALE" | "DELAY" | "PROBE"))
        .map(|e| (e.ip.clone(), e.interface.clone()))
        .collect()
}

/// Solicit `targets`, then return every IPv6 address the kernel reports as
/// `REACHABLE` once they have all answered or the wait runs out.
///
/// Forces each entry into `PROBE`, which solicits at once: traffic alone holds
/// a `STALE` entry in `DELAY` for `delay_first_probe_time`, longer than this
/// waits. The verdict comes from the NUD state, not an echo reply, because a
/// device answers solicitations even when its firewall drops echo requests. This
/// is the same standard [`crate::ipv6_tracker`] applies.
///
/// Returns `None` when the neighbor table could not be read, which the caller
/// treats as "no verification available" and fails open.
async fn verify_ipv6_neighbors(
    targets: Vec<(String, String)>,
) -> Option<std::collections::HashSet<String>> {
    futures::future::join_all(targets.iter().map(|(ip, iface)| {
        tokio::process::Command::new("ip")
            .args([
                "-6",
                "neigh",
                "change",
                ip.as_str(),
                "dev",
                iface.as_str(),
                "nud",
                "probe",
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .status()
    }))
    .await;

    let deadline = Instant::now() + IPV6_PROBE_WAIT;
    loop {
        let output = tokio::process::Command::new("ip")
            .args(["-6", "neigh", "show"])
            .output()
            .await
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let reachable: std::collections::HashSet<String> =
            parse_arp_output(&String::from_utf8_lossy(&output.stdout))
                .into_iter()
                .filter(|e| e.state == "REACHABLE")
                .map(|e| e.ip)
                .collect();
        if Instant::now() >= deadline || targets.iter().all(|(ip, _)| reachable.contains(ip)) {
            return Some(reachable);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The IPv6 addresses of a MAC that survive verification, in neighbor-table
/// order so [`pick_ipv6`]'s GUA-over-ULA preference is unaffected.
///
/// An address is kept when the kernel confirmed it either in the initial
/// snapshot or in the post-probe re-read. `verified == None` means verification
/// was unavailable, in which case every candidate is kept — showing a possibly
/// stale address beats blanking the field on a transient failure.
fn live_ipv6_candidates<'a>(
    arp_list: &[&'a ArpEntry],
    verified: Option<&std::collections::HashSet<String>>,
) -> Vec<&'a str> {
    arp_list
        .iter()
        .filter(|e| e.ipv4().is_none())
        .filter(|e| match verified {
            None => true,
            Some(live) => e.state == "REACHABLE" || live.contains(&e.ip),
        })
        .map(|e| e.ip.as_str())
        .collect()
}

/// MACs in `ipv6_only` with an IPv6 entry the kernel confirmed this poll, in
/// the snapshot or after the probe. Without a verdict nothing is confirmed: a
/// lingering entry must not bring an absent device back online.
fn ipv6_confirmed_macs(
    arp_entries: &[ArpEntry],
    ipv6_only: &std::collections::HashSet<String>,
    verified: Option<&std::collections::HashSet<String>>,
) -> std::collections::HashSet<String> {
    arp_entries
        .iter()
        .filter(|e| e.ipv4().is_none() && ipv6_only.contains(&e.mac))
        .filter(|e| e.state == "REACHABLE" || verified.is_some_and(|live| live.contains(&e.ip)))
        .map(|e| e.mac.clone())
        .collect()
}

/// The best IPv4 neighbor entry. An old REACHABLE entry can win until it ages.
pub(crate) fn choose_ipv4_entry<'a>(
    arp_list: &[&'a ArpEntry],
    live_ipv4s: &std::collections::HashSet<String>,
    learned_on: Option<&str>,
) -> Option<&'a ArpEntry> {
    placement_entry(
        arp_list.iter().copied().filter(|e| e.ipv4().is_some()),
        live_ipv4s,
        learned_on,
    )
}

/// The best neighbor for placement: IPv4 first, then reachability.
/// Unanswered IPv6 probes rank with STALE entries.
/// Ties favor the learned bridge, then kernel order.
pub(crate) fn placement_entry<'a>(
    entries: impl IntoIterator<Item = &'a ArpEntry>,
    live_ipv4s: &std::collections::HashSet<String>,
    learned_on: Option<&str>,
) -> Option<&'a ArpEntry> {
    entries.into_iter().min_by_key(|e| {
        let ipv4 = e.ipv4();
        let reachability = match e.state.as_str() {
            "REACHABLE" => 0,
            _ if ipv4.is_some_and(|ip| live_ipv4s.contains(ip)) => 1,
            "DELAY" | "PROBE" if ipv4.is_some() => 2,
            "DELAY" | "PROBE" | "STALE" => 3,
            _ => 4,
        };
        (
            ipv4.is_none(),
            reachability,
            learned_on.is_some_and(|bridge| e.interface != bridge),
        )
    })
}

/// The bridge the device was last seen on: that of the VLAN the FDB learned
/// the MAC on, or while the FDB holds it on several, that of the subnet of its
/// newest lease.
pub(crate) fn learned_bridge<'a>(
    fdb: Option<&FdbEntry>,
    newest_lease: Option<&str>,
    networks: &'a [ProfileNetwork],
) -> Option<&'a str> {
    let by_vlan = fdb
        .and_then(|e| e.sole_vlan_on(networks))
        .and_then(|vlan| networks.iter().find(|p| p.vlan == vlan));
    by_vlan
        .or_else(|| reservations::profile_of(networks, newest_lease?.parse().ok()?))
        .map(|p| p.device.as_str())
}

/// The VLAN of the profile the device is on, from the neighbor table, the
/// bridge, and its lease, never its reservation.
pub(crate) async fn live_device_vlan(mac: &str, networks: &[ProfileNetwork]) -> Option<u16> {
    let (arp_output, fdb, leases) = tokio::join!(
        run_cmd("ip", &["neigh", "show"]),
        get_bridge_fdb(),
        current_lease_ips(),
    );
    let arp: Vec<ArpEntry> = parse_arp_output(&arp_output)
        .into_iter()
        .filter(|e| e.mac == mac)
        .collect();
    let live_ipv4s = verified_ipv4_neighbors(&arp).await;
    let lease = leases.and_then(|mut l| l.remove(mac));
    let learned_on = learned_bridge(fdb.get(mac), lease.as_deref(), networks);
    let placed = placement_entry(&arp, &live_ipv4s, learned_on);
    let live_ipv4 = placed.and_then(ArpEntry::ipv4).or(lease.as_deref());
    device_vlan(placed, fdb.get(mac), live_ipv4, networks)
}

fn device_vlan(
    placed: Option<&ArpEntry>,
    fdb: Option<&FdbEntry>,
    ipv4: Option<&str>,
    profile_networks: &[ProfileNetwork],
) -> Option<u16> {
    let bridge_vlan = |device: &str| {
        profile_networks
            .iter()
            .find(|p| p.device == device)
            .map(|p| p.vlan)
    };
    placed
        .and_then(|e| bridge_vlan(&e.interface))
        .or_else(|| fdb?.sole_vlan_on(profile_networks))
        .or_else(|| {
            let ip = ipv4?.parse::<Ipv4Addr>().ok()?;
            profile_networks
                .iter()
                .find(|p| p.address.is_some_and(|net| net.contains(&ip)))
                .map(|p| p.vlan)
        })
}

/// Longest wait for solicited addresses to reach the bridge.
const HEARD_WAIT: Duration = Duration::from_secs(1);

/// An address of a device to solicit on a profile the bridge does not hold its
/// MAC on.
#[derive(Debug, PartialEq, Eq)]
struct Solicitation {
    ip: Ipv4Addr,
    device: String,
    vlan: u16,
    /// Has a neighbor entry the kernel resolves dynamically.
    probe: bool,
}

/// Each of the MAC's neighbor, lease and reserved addresses in a profile's
/// subnet whose VLAN is not among those held.
fn solicitations(
    mac: &str,
    networks: &[ProfileNetwork],
    held: &BTreeSet<u16>,
    neighbors: &[ArpEntry],
    leases: &[DhcpLease],
    reserved: &[Ipv4Addr],
) -> Vec<Solicitation> {
    let mut out: Vec<Solicitation> = Vec::new();
    let addresses = neighbors
        .iter()
        .filter(|e| e.mac == mac)
        .map(|e| e.ip.as_str())
        .chain(
            leases
                .iter()
                .filter(|lease| lease.mac.eq_ignore_ascii_case(mac))
                .map(|lease| lease.ip.as_str()),
        )
        .filter_map(|ip| ip.parse::<Ipv4Addr>().ok())
        .chain(reserved.iter().copied());
    for ip in addresses {
        let Some(profile) = reservations::profile_of(networks, ip) else {
            continue;
        };
        if held.contains(&profile.vlan) || out.iter().any(|s| s.ip == ip) {
            continue;
        }
        let probe = neighbors.iter().any(|e| {
            e.mac == mac
                && e.interface == profile.device
                && e.ip.parse() == Ok(ip)
                && e.has_usable_nud_state()
        });
        out.push(Solicitation {
            ip,
            device: profile.device.clone(),
            vlan: profile.vlan,
            probe,
        });
    }
    out
}

/// The VLANs the bridge holds the MAC on, once the device's addresses on every
/// other profile have been solicited.
///
/// A dynamic neighbor entry is forced into `PROBE`, which solicits the cached
/// address at once; every address is pinged. The device answers the ARP
/// whatever its firewall does with the ping.
pub(crate) async fn heard_vlans(
    mac: &str,
    networks: &[ProfileNetwork],
    reserved: &[Ipv4Addr],
) -> BTreeSet<u16> {
    let held = |fdb: HashMap<String, FdbEntry>| {
        fdb.get(mac)
            .map(|entry| entry.vlans_on(networks))
            .unwrap_or_default()
    };
    let (fdb, neighbors, leases) = tokio::join!(
        get_bridge_fdb(),
        run_cmd("ip", &["-4", "neigh", "show"]),
        current_leases(),
    );
    let mut vlans = held(fdb);
    let targets = solicitations(
        mac,
        networks,
        &vlans,
        &parse_arp_output(&neighbors),
        &leases.unwrap_or_default(),
        reserved,
    );
    if targets.is_empty() {
        return vlans;
    }
    futures::future::join_all(targets.iter().filter(|t| t.probe).map(|t| {
        let ip = t.ip.to_string();
        let args = [
            "-4", "neigh", "change", &ip, "dev", &t.device, "nud", "probe",
        ];
        let mut command = tokio::process::Command::new("ip");
        command
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        async move { command.status().await }
    }))
    .await;
    let _pings: Vec<tokio::process::Child> = targets
        .iter()
        .filter_map(|t| {
            tokio::process::Command::new("ping")
                .args(["-c", "1", "-W", "1", "-I", &t.device, &t.ip.to_string()])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .ok()
        })
        .collect();
    let deadline = Instant::now() + HEARD_WAIT;
    loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        vlans = held(get_bridge_fdb().await);
        if Instant::now() >= deadline || targets.iter().all(|t| vlans.contains(&t.vlan)) {
            return vlans;
        }
    }
}

/// Recover a device's name via a reverse mDNS (Bonjour) query against its IPv4.
///
/// Some devices never advertise a hostname via DHCP option 12, so they never
/// land in the lease file — but they still answer mDNS. `avahi-resolve -a <ip>`
/// asks the local avahi daemon (on-link for every LAN VLAN) to issue the
/// reverse query and returns `<ip>\t<name>.local`. Returns the bare `<name>`
/// (sans `.local`), or `None` on timeout, error, or empty result. Bounded by a
/// short timeout with `kill_on_drop` so a non-responder can't stall the device
/// list.
async fn mdns_resolve(ip: &str) -> Option<String> {
    use std::process::Stdio;

    let fut = tokio::process::Command::new("avahi-resolve")
        .args(["-a", ip])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(std::time::Duration::from_millis(1500), fut)
        .await
        .ok()? // timed out
        .ok()?; // spawn/wait failed
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    // First line, second whitespace-delimited field: "<ip>\t<name>.local".
    let line = stdout.lines().next()?;
    let rest = line
        .split_once(char::is_whitespace)?
        .1
        .trim()
        .trim_end_matches('.');
    let name = rest.strip_suffix(".local").unwrap_or(rest).trim();
    if name.is_empty() {
        return None;
    }
    Some(name.to_string())
}

/// Reverse-resolve a batch of `(mac, ipv4)` targets via mDNS concurrently,
/// returning the `MAC -> name` map for those that answered. Bounded fan-out so
/// a large LAN doesn't spawn one `avahi-resolve` per device at once.
async fn resolve_mdns_names(targets: Vec<(String, String)>) -> HashMap<String, String> {
    use futures::stream::{self, StreamExt};
    const CONCURRENCY: usize = 8;
    stream::iter(targets)
        .map(|(mac, ip)| async move { mdns_resolve(&ip).await.map(|name| (mac, name)) })
        .buffer_unordered(CONCURRENCY)
        .filter_map(|r| async move { r })
        .collect()
        .await
}

/// Displayable source addresses in `ping6` output, each once, in reply order.
fn echo_reply_sources(output: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    output
        .lines()
        .filter_map(|line| line.split_once(" bytes from ")?.1.split_once(": "))
        .filter_map(|(addr, _)| addr.parse::<std::net::Ipv6Addr>().ok())
        .map(|addr| addr.to_string())
        .filter(|addr| is_displayable_ipv6(addr) && seen.insert(addr.clone()))
        .collect()
}

/// `(address, interface)` pairs that answered a multicast ping and have no
/// neighbor entry on that interface. `replies` pairs each ping's interface with
/// its output.
fn unknown_echo_repliers(
    replies: &[(String, String)],
    own_addrs: &std::collections::HashSet<String>,
    known: &[ArpEntry],
) -> Vec<(String, String)> {
    let known: std::collections::HashSet<(&str, &str)> = known
        .iter()
        .map(|e| (e.ip.as_str(), e.interface.as_str()))
        .collect();
    replies
        .iter()
        .flat_map(|(iface, output)| {
            echo_reply_sources(output)
                .into_iter()
                .filter(|addr| {
                    !own_addrs.contains(addr) && !known.contains(&(addr.as_str(), iface.as_str()))
                })
                .take(MAX_ECHO_REPLIERS)
                .map(|addr| (addr, iface.clone()))
                .collect::<Vec<_>>()
        })
        .collect()
}

fn spawn_ping6(args: &[&str], stdout: std::process::Stdio) -> Option<tokio::process::Child> {
    tokio::process::Command::new("ping6")
        .args(args)
        .stdout(stdout)
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()
}

/// Ping ff02::1 on every LAN interface to (re)populate the NDP neighbor table.
/// SLAAC is stateless — the router never learns which addresses clients
/// configured — so this multicast prod is how they become visible.
///
/// A client that already resolved the router's address answers without
/// soliciting from its own, leaving the router no entry for it. Contacting each
/// unknown address that replied creates one.
///
/// Shared by `list` (phase 1) and the `ipv6_tracker` periodic rescan.
pub(crate) async fn prod_ipv6_neighbors() {
    use std::process::Stdio;

    // When bridge VLAN filtering is active, br-lan.X interfaces exist for
    // each profile VLAN — use those exclusively. Multicast on the bridge
    // master (br-lan) leaks out ALL member ports including WAN, which
    // causes upstream devices to appear as LAN clients.
    // When no VLANs exist (single admin profile), fall back to br-lan.
    let mut ifaces = Vec::new();
    if let Ok(mut entries) = tokio::fs::read_dir("/sys/class/net").await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("br-lan.") {
                ifaces.push(name);
            }
        }
    }
    if ifaces.is_empty() {
        ifaces.push("br-lan".to_string());
    }

    let link_local: Vec<_> = ifaces
        .iter()
        .filter_map(|iface| {
            spawn_ping6(
                &["-c", "1", "-W", "1", "-I", iface.as_str(), "ff02::1"],
                Stdio::null(),
            )
        })
        .collect();

    // Clients answer from the address matching each source (RFC 6724).
    let mut own_addrs = std::collections::HashSet::new();
    let mut global = Vec::new();
    if let Ok(content) = tokio::fs::read_to_string("/proc/net/if_inet6").await {
        for line in content.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            // Format: addr_hex ifindex prefix_len scope flags ifname
            // scope "00" = global
            if parts.len() >= 6 && parts[3] == "00" && ifaces.iter().any(|i| i == parts[5]) {
                if let Some(addr) = parse_proc_ipv6_addr(parts[0]) {
                    let dest = format!("ff02::1%{}", parts[5]);
                    // A count would stop at the router's own looped-back reply.
                    if let Some(child) =
                        spawn_ping6(&["-w", "1", "-I", &addr, &dest], Stdio::piped())
                    {
                        global.push((parts[5].to_string(), child));
                    }
                    own_addrs.insert(addr);
                }
            }
        }
    }

    let replies: Vec<(String, String)> =
        futures::future::join_all(global.into_iter().map(|(iface, child)| async move {
            let output = child.wait_with_output().await.ok()?;
            Some((iface, String::from_utf8_lossy(&output.stdout).into_owned()))
        }))
        .await
        .into_iter()
        .flatten()
        .collect();
    for mut child in link_local {
        let _ = child.wait().await;
    }

    let known = parse_arp_output(&run_cmd("ip", &["-6", "neigh", "show"]).await);
    let contacts: Vec<_> = unknown_echo_repliers(&replies, &own_addrs, &known)
        .iter()
        .filter_map(|(addr, iface)| {
            spawn_ping6(
                &["-c", "1", "-W", "1", "-I", iface.as_str(), addr.as_str()],
                Stdio::null(),
            )
        })
        .collect();
    for mut child in contacts {
        let _ = child.wait().await;
    }
}

/// Where each device behind an access point connects, by MAC, as an access
/// point in contact reports it.
fn access_point_clients(
    registry: Vec<crate::access_points::AccessPoint>,
) -> HashMap<String, String> {
    registry
        .into_iter()
        .filter(|s| s.live)
        .flat_map(|s| {
            s.clients.into_iter().map(move |c| {
                let via = if c.via.starts_with("Wi-Fi") {
                    c.via
                } else {
                    "Ethernet".to_string()
                };
                (c.mac, format!("{via} ({})", s.name))
            })
        })
        .collect()
}

#[instrument(skip_all)]
pub async fn list(_ctx: ServerContext) -> Result<Vec<Device>, Error> {
    // --- Phase 1: IPv6 multicast discovery (~1s) ---
    prod_ipv6_neighbors().await;

    // --- Phase 2a: Initial data gather (parallel) ---
    //
    // We need ARP + WiFi clients first to identify which STALE entries need
    // probing. UCI parsing has no dependency on any of these, so it runs in
    // parallel too.
    let (arp_output, wifi_result, uci_result, fdb_result) = tokio::join!(
        run_cmd("ip", &["neigh", "show"]),
        get_wifi_clients(),
        async {
            let arena = Arena::new();
            let cfgs = parse_all("/etc/config", &arena, &["dhcp", "startwrt", "network"]).await?;

            // A device's settings live on its first section.
            let mut hosts_by_mac: HashMap<String, DhcpHost> = HashMap::new();
            cfgs["dhcp"].each::<DhcpHost, Error>(|_, host| {
                hosts_by_mac.entry(host.mac.to_uppercase()).or_insert(host);
            })?;
            let reservations_by_mac = reservations::reservations_by_mac(&cfgs["dhcp"]);

            let lookup = Lookup::parse(ServerContext::default(), &cfgs)?;
            let profiles: HashMap<u16, String> = lookup
                .list()
                .iter()
                .map(|p| (p.vlan_tag, p.fullname.clone()))
                .collect();
            let profile_networks = profile_networks(&cfgs, &lookup);
            let without_wan = crate::profiles::without_wan_access(&cfgs["startwrt"]);

            // VPN server info and peer configs from UCI
            let vpn_servers = get_vpn_server_info(&cfgs, &lookup);
            let vpn_peer_configs: Vec<(VpnServerInfo, Vec<VpnPeerConfig>)> = vpn_servers
                .into_iter()
                .map(|server| {
                    let peers = get_vpn_peer_configs(&cfgs, &server.wg_interface);
                    (server, peers)
                })
                .collect();

            Ok::<_, Error>((
                hosts_by_mac,
                reservations_by_mac,
                profiles,
                profile_networks,
                without_wan,
                vpn_peer_configs,
            ))
        },
        get_bridge_fdb(),
    );

    let (wifi_clients, access_points) = wifi_result;
    let access_point_clients = access_point_clients(crate::access_points::load_registry());
    let fdb_by_mac = fdb_result;
    let initial_arp = parse_arp_output(&arp_output);

    // --- Phase 2b: Probe non-WiFi entries + remaining data (parallel) ---
    //
    // For any non-WiFi device (STALE or REACHABLE), ping it to check if it's
    // actually present. This catches both aged-out entries AND recently
    // disconnected WiFi devices whose ARP is still REACHABLE but hostapd has
    // already dropped them. MACs with only IPv6 neighbor entries are offline
    // unless the IPv6 pass confirms one of their addresses. Runs concurrently
    // with nlbw, conntrack, and lease reads so it adds zero net latency.
    let (probe_targets, ipv6_only_macs) = non_wifi_probe_candidates(&initial_arp, &wifi_clients);
    // IPv6 addresses get their own verification pass: a STALE NDP entry can
    // outlive the address itself by hours, so the neighbor table alone is not
    // evidence the device still holds what we are about to display.
    let ipv6_probe_targets = ipv6_probe_candidates(&initial_arp);

    // Collect WireGuard interface names for querying active peers.
    // We need to extract this before the uci_result is consumed, but uci_result
    // hasn't been unwrapped yet. Peek at it to get the interface list for wg show.
    let wg_interfaces: Vec<String> = uci_result
        .as_ref()
        .ok()
        .map(|(_, _, _, _, _, vpn_peer_configs)| {
            vpn_peer_configs
                .iter()
                .map(|(server, _)| server.wg_interface.clone())
                .collect()
        })
        .unwrap_or_default();

    let (
        (unreachable_macs, live_ipv4s),
        live_ipv6s,
        leases_output,
        nlbw_output,
        conntrack_output,
        wg_active_peers,
        fp_by_mac,
    ) = tokio::join!(
        ping_unreachable_macs(probe_targets),
        verify_ipv6_neighbors(ipv6_probe_targets),
        read_all_dhcp_leases(),
        run_cmd("nlbw", &["-c", "json", "-g", "mac"]),
        run_cmd("conntrack", &["-L", "-o", "extended"]),
        query_wg_active_peers(&wg_interfaces),
        crate::device_ident::load_live_fingerprints(),
    );

    let mut unreachable_macs = unreachable_macs;
    let ipv6_confirmed = ipv6_confirmed_macs(&initial_arp, &ipv6_only_macs, live_ipv6s.as_ref());
    unreachable_macs.extend(ipv6_only_macs.difference(&ipv6_confirmed).cloned());
    let leases_output = leases_output;

    // Use the initial ARP snapshot — no need to re-read since we use ping
    // exit codes (not kernel NUD state) to determine reachability.
    let arp_entries = initial_arp;
    let dhcp_leases = parse_dhcp_leases(&leases_output);

    // Parse nlbw data for cumulative data usage totals
    let nlbw_data = parse_nlbw_json(&nlbw_output);
    let mut nlbw_by_mac: HashMap<String, (u64, u64)> = HashMap::new();
    for (mac, rx, tx) in &nlbw_data {
        let entry = nlbw_by_mac.entry(mac.clone()).or_insert((0, 0));
        entry.0 += rx;
        entry.1 += tx;
    }

    // Build IP → MAC map from ARP entries for conntrack lookup
    let ip_to_mac: HashMap<String, String> = arp_entries
        .iter()
        .map(|e| (e.ip.clone(), e.mac.clone()))
        .collect();

    // Parse conntrack for real-time byte counters
    let conntrack_by_mac = conntrack_bytes_by_mac(&conntrack_output, &ip_to_mac);

    // Compute speed from conntrack traffic cache
    let now = Instant::now();
    let mut speeds: HashMap<String, SpeedData> = HashMap::new();
    {
        let mut cache_guard = TRAFFIC_CACHE.lock().unwrap();
        let cache = cache_guard.get_or_insert_with(HashMap::new);

        for (mac, &(rx, tx)) in &conntrack_by_mac {
            if let Some(prev_snap) = cache.get(mac) {
                let elapsed = now.duration_since(prev_snap.timestamp).as_secs_f64();
                // Only compute speed if enough time has passed. Use saturating_sub
                // per-direction since conntrack totals can decrease when connections close.
                if elapsed > 1.0 {
                    let rx_delta = rx.saturating_sub(prev_snap.rx_bytes);
                    let tx_delta = tx.saturating_sub(prev_snap.tx_bytes);
                    // Convert to MB/s
                    let down = rx_delta as f64 / elapsed / 1_048_576.0;
                    let up = tx_delta as f64 / elapsed / 1_048_576.0;
                    speeds.insert(
                        mac.clone(),
                        SpeedData {
                            up: (up * 10.0).round() / 10.0,
                            down: (down * 10.0).round() / 10.0,
                        },
                    );
                }
            }
            cache.insert(
                mac.clone(),
                TrafficSnapshot {
                    timestamp: now,
                    rx_bytes: rx,
                    tx_bytes: tx,
                },
            );
        }
    }

    // Unpack UCI results
    let (
        hosts_by_mac,
        reservations_by_mac,
        profile_by_vlan,
        profile_networks,
        without_wan,
        vpn_peer_configs,
    ) = uci_result?;

    // Build ARP index
    let mut arp_by_mac: HashMap<String, Vec<&ArpEntry>> = HashMap::new();
    for entry in &arp_entries {
        arp_by_mac.entry(entry.mac.clone()).or_default().push(entry);
    }

    let mut lease_by_mac: HashMap<String, &DhcpLease> = HashMap::new();
    for lease in &dhcp_leases {
        if lease_by_mac
            .get(&lease.mac)
            .is_none_or(|held| lease_rank(lease) > lease_rank(held))
        {
            lease_by_mac.insert(lease.mac.clone(), lease);
        }
    }

    // Collect all unique MACs
    let mut all_macs: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for mac in arp_by_mac.keys() {
        all_macs.insert(mac.clone());
    }
    for mac in lease_by_mac.keys() {
        all_macs.insert(mac.clone());
    }
    for mac in hosts_by_mac.keys() {
        all_macs.insert(mac.clone());
    }
    // Bridge FDB: a MAC the LAN bridge has learned has an L2 link (link lights
    // on, frames seen) even if it never acquired a DHCP lease or appeared in the
    // IP-neighbor table — e.g. a static-IP device that only talks to other LAN
    // hosts through the external switch, never to the router. Without this it
    // would be silently absent from the list. get_bridge_fdb() already excludes
    // permanent and router-internal (non-`master`) entries.
    for mac in fdb_by_mac.keys() {
        all_macs.insert(mac.clone());
    }

    // --- Phase 4: Build device list ---
    //
    // Load the persistent identity cache once. It backfills a remembered
    // hostname for any MAC the live sources (UCI host, DHCP lease) can't name
    // this poll, so a recognized device never reverts to a `device-<mac>`
    // placeholder just because dnsmasq's volatile lease state dropped its
    // name — and a remembered DHCP fingerprint, so an OS label survives
    // reboots (the live capture file is tmpfs). Observations gathered in the
    // loop are committed back to the cache afterwards.
    let cache_now = chrono::Utc::now().timestamp();
    let name_cache = crate::device_names::load_all();
    let mut name_observations: Vec<crate::device_names::Observation> = Vec::new();

    // mDNS/Bonjour name recovery. For any present device that no live source
    // (UCI host, DHCP lease) or the cache can name, reverse-resolve its IPv4
    // over mDNS — recovers a name for any device that suppresses DHCP option 12
    // but still answers Bonjour. A device that answers is persisted to the name
    // cache below; one that stays silent is retried on the MDNS_BACKOFF
    // schedule (MDNS_ATTEMPTS), so on a steady-state network there are no
    // targets and this is a no-op. Retries ride these polls — nothing fires
    // while no client is polling the device list. The lock is held only
    // across this synchronous selection loop (no `.await` inside).
    let mut mdns_targets: Vec<(String, String)> = Vec::new();
    {
        let mut guard = MDNS_ATTEMPTS.lock().unwrap();
        let attempts = guard.get_or_insert_with(HashMap::new);
        let now = Instant::now();
        for mac in &all_macs {
            if unreachable_macs.contains(mac) {
                continue;
            }
            let prior = attempts
                .get(mac)
                .map(|a| (a.count, now.duration_since(a.last)));
            if !mdns_retry_eligible(prior) {
                continue;
            }
            let already_named = hosts_by_mac
                .get(mac)
                .and_then(|h| h.name.as_ref())
                .is_some()
                || lease_by_mac
                    .get(mac)
                    .is_some_and(|l| l.sent_hostname().is_some())
                // A fingerprint-only cache entry (e.g. a Chromebook) is not a
                // name — such a device still deserves its mDNS attempts.
                || name_cache
                    .get(mac)
                    .map_or(false, |e| e.hostname.is_some());
            if already_named {
                continue;
            }
            // Reverse-resolve the device's *current* address, not whatever ARP entry
            // happens to be first — a roamed device's stale old-bridge entry would
            // otherwise be queried and fail. Same chooser used for the displayed IP.
            let ipv4 = arp_by_mac
                .get(mac)
                .and_then(|l| {
                    let learned_on = learned_bridge(
                        fdb_by_mac.get(mac),
                        lease_by_mac.get(mac).map(|l| l.ip.as_str()),
                        &profile_networks,
                    );
                    choose_ipv4_entry(l, &live_ipv4s, learned_on).map(|e| e.ip.clone())
                })
                .or_else(|| lease_by_mac.get(mac).map(|l| l.ip.clone()));
            if let Some(ip) = ipv4 {
                let count = prior.map_or(0, |(c, _)| c) + 1;
                attempts.insert(mac.clone(), MdnsAttempts { count, last: now });
                mdns_targets.push((mac.clone(), ip));
            }
        }
    }
    let mdns_by_mac = resolve_mdns_names(mdns_targets).await;
    let asking_to_publish = crate::dns_inject::DNS_INJECT
        .get()
        .map(|di| di.asking_sources())
        .unwrap_or_default();
    let mut asking_to_forward = crate::port_control::PORT_CONTROL
        .get()
        .map(|pc| pc.requested_ports(Instant::now()))
        .unwrap_or_default();

    let mut devices = Vec::new();
    for mac in &all_macs {
        let arp_list = arp_by_mac.get(mac).cloned().unwrap_or_default();
        let lease = lease_by_mac.get(mac);
        let host = hosts_by_mac.get(mac);

        let (status, connection) = presence(
            wifi_clients.get(mac),
            access_point_clients.get(mac),
            fdb_by_mac.get(mac),
            &access_points,
            unreachable_macs.contains(mac),
            &arp_list,
        );

        let learned_on = learned_bridge(
            fdb_by_mac.get(mac),
            lease.map(|l| l.ip.as_str()),
            &profile_networks,
        );
        let placed = placement_entry(arp_list.iter().copied(), &live_ipv4s, learned_on);
        let live_ipv4 = placed
            .and_then(ArpEntry::ipv4)
            .map(str::to_string)
            .or_else(|| lease.map(|l| l.ip.clone()));
        let reserved = reservations_by_mac
            .get(mac)
            .map(Vec::as_slice)
            .unwrap_or_default();
        // Only addresses the device demonstrably still answers for — see
        // live_ipv6_candidates. Unlike the IPv4 field there is no reservation or
        // lease to fall back on, so an unverified address would be pure fiction.
        let ipv6 = pick_ipv6(live_ipv6_candidates(&arp_list, live_ipv6s.as_ref()).into_iter());

        let vlan = device_vlan(
            placed,
            fdb_by_mac.get(mac),
            live_ipv4.as_deref(),
            &profile_networks,
        );
        let profile_address = vlan
            .and_then(|vlan| profile_networks.iter().find(|p| p.vlan == vlan))
            .and_then(|p| p.address);
        let active_reservation = reservations::active_reservation(reserved, profile_address);
        let profile_vlan = vlan.or_else(|| {
            active_reservation
                .and_then(|ip| reservations::profile_of(&profile_networks, ip))
                .map(|p| p.vlan)
        });
        let security_profile = profile_vlan.and_then(|vlan| profile_by_vlan.get(&vlan).cloned());
        let profile_interface = profile_vlan
            .and_then(|vlan| profile_networks.iter().find(|p| p.vlan == vlan))
            .map(|p| p.interface.as_str());
        // A grant applies on the profile it names; unplaced, the device keeps it.
        let granted = |permission: Permission| {
            let grant = host.and_then(|h| permission.of(h));
            match profile_interface {
                Some(current) => grant == Some(current),
                None => grant.is_some(),
            }
        };
        let ipv4_reservations = reserved
            .iter()
            .map(|&ip| Ipv4Reservation {
                ipv4: ip.to_string(),
                profile: reservations::profile_of(&profile_networks, ip).map(|p| p.name.clone()),
                active: active_reservation == Some(ip),
            })
            .collect();
        let ipv4 = active_reservation.map(|ip| ip.to_string()).or(live_ipv4);

        // Fully-resolved display name. UCI static host (user-assigned) wins,
        // then the live DHCP-lease hostname, then a live mDNS `.local` name,
        // then the remembered hostname from the cache, then a derived label —
        // OS from the DHCP fingerprint ("Windows device (b2c3d4)"), else
        // vendor from the MAC's OUI ("Apple device (b2c3d4)") — then a
        // `device-<mac>` placeholder. A fresh DHCP name always overrides a
        // remembered one because the cache sits below it. An mDNS name is
        // learned once for an otherwise-unnamed device and thereafter served
        // from the cache. Labels are derived, not learned — computed each poll
        // from the fingerprint/OUI and never cached as names, so any real name
        // outranks them (the raw fingerprint IS cached, so the label survives
        // reboots). The reverse-resolve above queries each MAC at most once
        // per daemon run: a cached (named) device is gated out by the cache
        // check, and a device that stays silent is retried on the bounded
        // MDNS_BACKOFF schedule, then left alone (MDNS_ATTEMPTS).
        let dhcp_hostname = lease.and_then(|l| l.sent_hostname()).map(str::to_string);
        let mdns_hostname = mdns_by_mac.get(mac).cloned();
        let fingerprint = fp_by_mac
            .get(mac)
            .or_else(|| name_cache.get(mac).and_then(|e| e.fingerprint.as_ref()));
        let name = host
            .and_then(|h| h.name.clone())
            .or_else(|| dhcp_hostname.clone())
            .or_else(|| mdns_hostname.clone())
            .or_else(|| name_cache.get(mac).and_then(|e| e.hostname.clone()))
            .or_else(|| crate::device_ident::device_label(mac, fingerprint))
            .unwrap_or_else(|| fallback_name(mac));
        let hostname = lease.map(|l| l.hostname.clone());

        // Remember the live-learned name (DHCP, else mDNS) and fingerprint, or
        // keep an existing entry alive against prune.
        name_observations.push(crate::device_names::Observation {
            mac: mac.clone(),
            hostname: dhcp_hostname.or(mdns_hostname),
            lease_name: None,
            fingerprint: fp_by_mac.get(mac).cloned(),
        });

        // Speed (only for online)
        let speed = if matches!(status, DeviceStatus::Online) {
            speeds.get(mac).cloned()
        } else {
            None
        };

        // Data usage (GB)
        let data_usage = nlbw_by_mac
            .get(mac)
            .map(|(rx, tx)| ((rx + tx) as f64 / 1_073_741_824.0 * 10.0).round() / 10.0);

        let allow_dns_injection = granted(Permission::DnsInjection);
        let dns_injection_requested = !allow_dns_injection
            && arp_list
                .iter()
                .map(|e| e.ip.as_str())
                .chain(lease.map(|l| l.ip.as_str()))
                .chain(ipv4.as_deref())
                .filter_map(|ip| ip.parse::<IpAddr>().ok())
                .any(|ip| asking_to_publish.contains(&ip));
        let allow_auto_port_forward = granted(Permission::AutoForward)
            && !profile_interface.is_some_and(|profile| without_wan.contains(profile));
        let auto_port_forward_requests = if allow_auto_port_forward {
            Vec::new()
        } else {
            asking_to_forward.remove(mac).unwrap_or_default()
        };

        devices.push(Device {
            mac: Some(mac.clone()),
            name,
            custom_name: host
                .and_then(|h| h.name.clone())
                .filter(|name| !name.is_empty()),
            hostname,
            status,
            connection,
            ipv4,
            ipv6,
            ipv4_static: active_reservation.is_some(),
            ipv4_reservations,
            profile_network: profile_address.map(|net| net.to_string()),
            allow_auto_port_forward,
            auto_port_forward_requests,
            allow_dns_injection,
            dns_injection_requested,
            allow_router_advertisements: granted(Permission::RouterAdvertisements),
            security_profile,
            speed,
            data_usage,
        });
    }

    // Persist this poll's observations (learn/refresh names and fingerprints,
    // keep visible entries alive, opportunistic prune). Best-effort — never
    // fails the list. Then bound the append-only fingerprint capture file,
    // safe now that its contents are persisted.
    crate::device_names::writer()
        .await
        .commit(&name_observations, cache_now)
        .await;
    crate::device_ident::compact_fingerprint_file().await;

    // --- Phase 5: Add VPN-connected peers ---
    //
    // WireGuard peers operate at L3 (no MAC address). We discover them via
    // `wg show` and join with UCI peer configs for name/IP. A peer is
    // considered online if its last handshake was within 180 seconds.
    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    // Build active peer index: public_key → WgPeerStats, keyed per interface
    let mut wg_active_by_iface: HashMap<String, HashMap<String, &WgPeerStats>> = HashMap::new();
    for (iface, peers) in &wg_active_peers {
        let peer_map: HashMap<String, &WgPeerStats> =
            peers.iter().map(|p| (p.public_key.clone(), p)).collect();
        wg_active_by_iface.insert(iface.clone(), peer_map);
    }

    for (server, peer_configs) in &vpn_peer_configs {
        let active_map = wg_active_by_iface.get(&server.wg_interface);

        for peer_cfg in peer_configs {
            let active = active_map.and_then(|m| m.get(&peer_cfg.public_key));

            // Only show peers with a recent handshake
            let is_online = active
                .map(|a| {
                    a.latest_handshake > 0
                        && now_unix.saturating_sub(a.latest_handshake) < wg::REJECT_AFTER_SECS
                })
                .unwrap_or(false);

            if !is_online {
                continue;
            }

            let active = active.unwrap();

            // Speed from wg show byte deltas via TRAFFIC_CACHE (keyed by public key)
            let cache_key = format!("vpn:{}", peer_cfg.public_key);
            let speed = {
                let mut cache = TRAFFIC_CACHE.lock().unwrap();
                let prev = cache.get_or_insert_with(HashMap::new);
                let speed = if let Some(prev_snap) = prev.get(&cache_key) {
                    let elapsed = now.duration_since(prev_snap.timestamp).as_secs_f64();
                    if elapsed > 1.0 {
                        let rx_delta = active.rx_bytes.saturating_sub(prev_snap.rx_bytes);
                        let tx_delta = active.tx_bytes.saturating_sub(prev_snap.tx_bytes);
                        let down = rx_delta as f64 / elapsed / 1_048_576.0;
                        let up = tx_delta as f64 / elapsed / 1_048_576.0;
                        Some(SpeedData {
                            up: (up * 10.0).round() / 10.0,
                            down: (down * 10.0).round() / 10.0,
                        })
                    } else {
                        None
                    }
                } else {
                    None
                };
                prev.insert(
                    cache_key,
                    TrafficSnapshot {
                        timestamp: now,
                        rx_bytes: active.rx_bytes,
                        tx_bytes: active.tx_bytes,
                    },
                );
                speed
            };

            // Data usage from cumulative wg show bytes (resets on interface restart)
            let data_usage = {
                let total = (active.rx_bytes + active.tx_bytes) as f64 / 1_073_741_824.0;
                Some((total * 10.0).round() / 10.0)
            };

            devices.push(Device {
                mac: None,
                name: if peer_cfg.name.is_empty() {
                    "VPN Device".to_string()
                } else {
                    peer_cfg.name.clone()
                },
                custom_name: None,
                hostname: None,
                status: DeviceStatus::Online,
                connection: Some(format!("VPN {}", server.label)),
                ipv4: peer_cfg.ip.clone(),
                ipv6: None,
                ipv4_static: true,
                ipv4_reservations: Vec::new(),
                profile_network: None,
                // No MAC to authorize, so a VPN peer can never be auto-forward capable.
                allow_auto_port_forward: false,
                auto_port_forward_requests: Vec::new(),
                allow_dns_injection: peer_cfg.allow_dns_injection,
                dns_injection_requested: !peer_cfg.allow_dns_injection
                    && peer_cfg
                        .ip
                        .as_deref()
                        .and_then(|ip| ip.parse::<IpAddr>().ok())
                        .is_some_and(|ip| asking_to_publish.contains(&ip)),
                allow_router_advertisements: false,
                security_profile: Some(server.profile_fullname.clone()),
                speed,
                data_usage,
            });
        }
    }

    Ok(devices)
}

/// Find-or-create the device's settings section (its first DHCP host section)
/// and apply `mutate` to it, with the standard UCI conflict retries.
/// `mutate(host, existed)` may return `false` to abort without writing; a
/// created host is named `host_<mac>`. Returns whether a write happened. The
/// permission toggles go through it.
pub(crate) async fn upsert_dhcp_host<F>(
    uci_root: &std::path::Path,
    mac: &str,
    mutate: F,
) -> Result<bool, Error>
where
    F: Fn(&mut DhcpHost, bool) -> bool,
{
    let mac_upper = mac.to_uppercase();
    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(uci_root, &arena, &["dhcp"]).await?;

        let mut found = false;
        for section in &mut cfgs["dhcp"].sections {
            if let Ok(mut host) = section.get::<DhcpHost>() {
                if host.mac.to_uppercase() == mac_upper {
                    if !mutate(&mut host, true) {
                        return Ok(false);
                    }
                    section.set(&host)?;
                    found = true;
                    break;
                }
            }
        }

        if !found {
            let mut host = DhcpHost {
                mac: mac.to_string(),
                ..Default::default()
            };
            if !mutate(&mut host, false) {
                return Ok(false);
            }
            let section_name = format!("host_{}", mac.replace(':', "").to_lowercase());
            cfgs["dhcp"].append(&host, Some(&section_name))?;
        }

        match dump_all(uci_root, cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => return Err(err.into()),
            Ok(()) => return Ok(true),
        }
    }
}

/// A reservation name dnsmasq will serve: a hostname label of letters, digits,
/// and hyphens, no leading or trailing hyphen, at most 63 bytes. dnsmasq
/// refuses to start on anything else and takes the LAN's DHCP with it.
pub(crate) fn validate_device_name(name: &str) -> Result<(), Error> {
    let valid = !name.is_empty()
        && name.len() <= 63
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-');
    if valid {
        return Ok(());
    }
    Err(Error::new(
        eyre!(
            "device name {name:?} is not a valid hostname: use letters, digits, and hyphens \
             (not first or last), at most 63 characters"
        ),
        ErrorKind::InvalidValue,
    ))
}

fn parse_reservation(ipv4: &str) -> Result<Ipv4Addr, Error> {
    ipv4.parse().map_err(|_| {
        Error::new(
            eyre!("invalid static IPv4 address: {ipv4}"),
            ErrorKind::InvalidValue,
        )
    })
}

/// Points the device's published ports at the reservation that replaced
/// theirs in the same profile. Refuses deleting a reservation an enabled port
/// forwards to. Returns whether a port changed.
fn follow_replaced_reservations(
    firewall: &mut uciedit::Config<'_>,
    mac: &str,
    networks: &[ProfileNetwork],
    current: &[Ipv4Addr],
    want: &[Ipv4Addr],
) -> Result<bool, Error> {
    let mut changed = false;
    for &old in current.iter().filter(|r| !want.contains(r)) {
        let replacement = want
            .iter()
            .copied()
            .find(|w| !current.contains(w) && reservations::same_profile(networks, *w, old));
        for section in &mut firewall.sections {
            let Some(mut redirect) = section.get_typed::<FirewallRedirect>().ok().flatten() else {
                continue;
            };
            let targets_old = redirect._pp_id.is_some()
                && redirect
                    ._pp_mac
                    .as_deref()
                    .is_some_and(|m| m.eq_ignore_ascii_case(mac))
                && redirect
                    .dest_ip
                    .as_deref()
                    .and_then(|ip| ip.parse::<Ipv4Addr>().ok())
                    == Some(old);
            if !targets_old {
                continue;
            }
            match replacement {
                Some(new) => {
                    redirect.dest_ip = Some(new.to_string());
                    section.set(&redirect)?;
                    changed = true;
                }
                None if redirect.enabled.as_deref() != Some("0") => {
                    return Err(Error::new(
                        eyre!(
                            "published port '{}' forwards to {old}; disable or delete it first",
                            redirect.name
                        ),
                        ErrorKind::InvalidValue,
                    ));
                }
                None => {}
            }
        }
    }
    Ok(changed)
}

/// What a save did to the assigned name. An absent request leaves it alone.
fn name_change(prior: Option<&str>, requested: Option<&str>) -> Option<String> {
    match (prior, requested?) {
        (Some(old), "") => Some(format!("cleared name '{old}'")),
        (None, "") => None,
        (Some(old), new) if old == new => None,
        (Some(old), _) => Some(format!("renamed from '{old}'")),
        (None, _) => Some("name assigned".into()),
    }
}

/// Every field dnsmasq parses, checked before it reaches the config it reads:
/// a malformed reservation is one it refuses to start on, taking the LAN's DHCP
/// with it. An unchanged reservation is not checked again, so a rename never
/// fails on one a profile move left behind.
#[instrument(skip_all)]
pub async fn update<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(req): DeserializeStdin<DeviceUpdateReq>,
) -> Result<(), Error> {
    if !crate::published_ports::validate_mac(&req.mac) {
        return Err(Error::new(
            eyre!("invalid mac: {}", req.mac),
            ErrorKind::InvalidValue,
        ));
    }
    let name = req.name.as_deref().filter(|name| !name.is_empty());
    if let Some(name) = name {
        validate_device_name(name)?;
    }
    let mac_upper = req.mac.to_uppercase();
    let pinned = (req.ipv4_static && !req.ipv4.is_empty())
        .then(|| parse_reservation(&req.ipv4))
        .transpose()?;
    let mut removals = req
        .remove_ipv4_reservations
        .iter()
        .map(|ip| parse_reservation(ip))
        .collect::<Result<Vec<_>, _>>()?;
    if !req.ipv4_static && !req.ipv4.is_empty() {
        removals.push(parse_reservation(&req.ipv4)?);
    }

    let mut current_vlan = None;
    let mut placed = false;
    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["dhcp", "startwrt", "network", "firewall"],
        )
        .await?;
        let networks = profile_networks(&cfgs, &Lookup::parse(ServerContext::default(), &cfgs)?);
        if !placed {
            if ctx.effectful() {
                current_vlan = live_device_vlan(&mac_upper, &networks).await;
            }
            placed = true;
        }
        let current = reservations::reservations_of(&cfgs["dhcp"], &mac_upper);
        let mut want = current.clone();
        if !req.ipv4_static && req.ipv4.is_empty() {
            let subnet = current_vlan
                .and_then(|vlan| networks.iter().find(|p| p.vlan == vlan))
                .and_then(|p| p.address);
            let active = reservations::active_reservation(&current, subnet);
            want.retain(|r| Some(*r) != active);
        }
        want.retain(|r| !removals.contains(r));
        if let Some(ip) = pinned {
            if !current.contains(&ip) {
                reservations::validate_reservation(ip, &networks, current_vlan)?;
                reservations::validate_unclaimed(&cfgs["dhcp"], &mac_upper, ip)?;
            }
            want = reservations::with_reservation(&want, &networks, ip);
        }
        let retargeted = follow_replaced_reservations(
            &mut cfgs["firewall"],
            &mac_upper,
            &networks,
            &current,
            &want,
        )?;

        let prior_name = cfgs["dhcp"]
            .sections
            .iter()
            .filter_map(|s| s.get_typed::<DhcpHost>().ok().flatten())
            .find(|h| h.mac.eq_ignore_ascii_case(&mac_upper))
            .and_then(|h| h.name)
            .filter(|name| !name.is_empty());
        reservations::write_reservations(&mut cfgs["dhcp"], &mac_upper, &want)?;
        if let Some(name) = req.name.as_deref() {
            reservations::write_name(&mut cfgs["dhcp"], &mac_upper, Some(name))?;
        }

        let label = match req.name.as_deref() {
            Some(name) => Some(name.to_string()),
            None => prior_name.clone(),
        }
        .filter(|name| !name.is_empty());
        let subject = match label {
            Some(label) => format!("'{label}' ({mac_upper})"),
            None => mac_upper.clone(),
        };
        let deleted: Vec<String> = current
            .iter()
            .filter(|r| !want.contains(r))
            .filter(|r| pinned.is_none_or(|ip| !reservations::same_profile(&networks, ip, **r)))
            .map(|r| r.to_string())
            .collect();
        let mut suffix = String::new();
        if let Some(ip) = pinned {
            suffix.push_str(&format!(" — static IPv4: {ip}"));
        }
        if !deleted.is_empty() {
            suffix.push_str(&format!(" — removed reservations: {}", deleted.join(", ")));
        }

        match dump_all(ctx.uci_root(), cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                let summary = format!("Failed to update device {subject}{suffix}");
                crate::activity::log("device", "updated", false, &summary, Some(&err.to_string()));
                return Err(err.into());
            }
            Ok(()) => {
                let renamed = name_change(prior_name.as_deref(), req.name.as_deref())
                    .map(|change| format!(" — {change}"))
                    .unwrap_or_default();
                let summary = format!("Updated device {subject}{renamed}{suffix}");
                crate::activity::log("device", "updated", true, &summary, None);
                if ctx.effectful() {
                    reload_dnsmasq();
                    if retargeted {
                        crate::published_ports::reload_firewall();
                    }
                }
                // A refused UPDATE from the new address costs the client a
                // five-minute back-off.
                if let Some(di) = crate::dns_inject::DNS_INJECT.get() {
                    di.invalidate();
                }
                return Ok(());
            }
        }
    }
}

/// Clear any DHCP reservation name dnsmasq will not serve, so a router that
/// already holds one can start it again.
///
/// Releases before 1.2.0 let a device's generated label reach its reservation
/// (see [`validate_device_name`]); dnsmasq refuses the config outright, and the
/// LAN it stops serving is how the router is reached to repair it by hand. An
/// update carries this, so the repair rides in with the firmware that prevents
/// it. Nothing a user chose is lost that was ever in service: dnsmasq never
/// started on the name, so it resolved for nobody, and the cleared value goes
/// to the activity log. Idempotent: a no-op, with no reload, on a clean config.
pub async fn heal_dhcp_host_names(uci_root: impl AsRef<std::path::Path>) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root.as_ref(), &arena, &["dhcp"]).await?;
    let cleared = clear_unservable_host_names(&mut cfgs)?;

    if cleared.is_empty() {
        return Ok(());
    }

    dump_all(uci_root.as_ref(), cfgs).await?;
    drop(arena);

    crate::activity::log(
        "device",
        "name-repaired",
        true,
        &format!(
            "Cleared {} — the router's DHCP server refuses a name that is not a hostname, and would not start",
            cleared.join(", ")
        ),
        None,
    );
    reload_dnsmasq();

    Ok(())
}

/// The config half of [`heal_dhcp_host_names`]. Returns what it cleared, as
/// `'name' (MAC)` per reservation.
pub(crate) fn clear_unservable_host_names(cfgs: &mut Configs) -> Result<Vec<String>, Error> {
    let mut cleared = Vec::new();
    for section in &mut cfgs["dhcp"].sections {
        let Ok(mut host) = section.get::<DhcpHost>() else {
            continue;
        };
        let Some(name) = host.name.clone().filter(|name| !name.is_empty()) else {
            continue;
        };
        if validate_device_name(&name).is_ok() {
            continue;
        }
        cleared.push(format!("'{name}' ({})", host.mac.to_uppercase()));
        host.name = None;
        section.set(&host)?;
    }
    Ok(cleared)
}

fn static_ips_for_mac(dhcp: &uciedit::Config<'_>, mac: &str) -> Vec<String> {
    dhcp.sections
        .iter()
        .filter_map(|section| {
            let host = section.get::<DhcpHost>().ok()?;
            (host.mac.eq_ignore_ascii_case(mac))
                .then_some(host.ip)
                .flatten()
        })
        .collect()
}

#[instrument(skip_all)]
pub async fn forget<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(req): DeserializeStdin<DeviceMacReq>,
) -> Result<(), Error> {
    let mac_upper = req.mac.to_uppercase();
    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, &["dhcp"]).await?;
        let removed_static_ips = static_ips_for_mac(&cfgs["dhcp"], &mac_upper);

        cfgs["dhcp"].sections.retain(|section| {
            if let Ok(host) = section.get::<DhcpHost>() {
                if host.mac.to_uppercase() == mac_upper {
                    return false;
                }
            }
            true
        });

        match dump_all(ctx.uci_root(), cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                crate::activity::log(
                    "device",
                    "forgotten",
                    false,
                    &format!("Failed to forget device {}", mac_upper),
                    Some(&err.to_string()),
                );
                return Err(err.into());
            }
            Ok(()) => {
                crate::port_control::close_device_forwards(&mac_upper, &removed_static_ips).await;
                // The sweep drops the device's published DNS records now.
                if let Some(di) = crate::dns_inject::DNS_INJECT.get() {
                    di.invalidate();
                }
                // Drop the mDNS attempt history too: a forgotten device that
                // reconnects "appears as a new entry" (per the user docs), so
                // it starts a fresh retry schedule.
                if let Ok(mut guard) = MDNS_ATTEMPTS.lock() {
                    if let Some(attempts) = guard.as_mut() {
                        attempts.remove(&mac_upper);
                    }
                }
                // Revokes routing authority before the potentially slow dnsmasq reload.
                let ra_result = if ctx.effectful() {
                    crate::lan_guard::apply_ra_allow(ctx.uci_root()).await
                } else {
                    Ok(())
                };
                let writer = crate::device_names::writer().await;
                if ctx.effectful() {
                    flush_device_from_network(&mac_upper).await;
                }
                writer.forget(&mac_upper).await;
                if let Some(di) = crate::dns_inject::DNS_INJECT.get() {
                    di.invalidate();
                }
                if let Err(err) = ra_result {
                    crate::activity::log(
                        "device",
                        "forgotten",
                        false,
                        &format!(
                            "Forgot device {mac_upper}, but could not revoke its IPv6 router advertisements"
                        ),
                        Some(&err.to_string()),
                    );
                    return Err(err);
                }
                crate::activity::log(
                    "device",
                    "forgotten",
                    true,
                    &format!("Forgot device {}", mac_upper),
                    None,
                );
                return Ok(());
            }
        }
    }
}

#[instrument(skip_all)]
pub async fn data_usage(
    _ctx: ServerContext,
    DeserializeStdin(req): DeserializeStdin<DataUsageReq>,
) -> Result<Vec<DataUsagePoint>, Error> {
    use futures::stream::{self, StreamExt};

    let mac_upper = req.mac.to_uppercase();

    let days_back: u64 = match req.period {
        DataUsagePeriod::Week => 7,
        DataUsagePeriod::Month => 30,
        DataUsagePeriod::ThreeMonths => 90,
    };

    // Window: [today - (days_back - 1) .. today], inclusive on both ends.
    // Daily granularity, so days_back=7 gives 7 daily points ending today.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let today_days = now / 86400;
    let earliest_days = today_days.saturating_sub(days_back - 1);

    // List archives nlbwmon currently retains. Each line is YYYY-MM-DD, newest first.
    let list_output = run_cmd("nlbw", &["-c", "list"]).await;
    let retained = std::sync::Arc::new(
        list_output
            .lines()
            .filter_map(|l| parse_ymd_to_days(l.trim()))
            .collect::<std::collections::HashSet<u64>>(),
    );
    let mac_for_query = std::sync::Arc::new(mac_upper);

    // Concurrent fan-out, bounded so we don't spawn 90 subprocesses at once.
    // nlbwmon serializes at the unix-socket level anyway; 8 in flight is plenty.
    const CONCURRENCY: usize = 8;

    let day_range = earliest_days..=today_days;
    let mut points: Vec<DataUsagePoint> = stream::iter(day_range)
        .map(|day| {
            let mac = mac_for_query.clone();
            let retained = retained.clone();
            async move {
                let timestamp = day * 86400;

                // Zero-fill days that aren't in the archive set (no data captured that day).
                if !retained.contains(&day) {
                    return DataUsagePoint {
                        timestamp,
                        upload: 0,
                        download: 0,
                    };
                }

                let (y, m, d) = days_to_ymd(day);
                let date = format!("{:04}-{:02}-{:02}", y, m, d);
                let output = run_cmd("nlbw", &["-c", "json", "-g", "mac", "-t", &date]).await;
                let (download, upload) = lookup_mac_bytes(&output, &mac);
                DataUsagePoint {
                    timestamp,
                    upload,
                    download,
                }
            }
        })
        .buffer_unordered(CONCURRENCY)
        .collect()
        .await;

    points.sort_by_key(|p| p.timestamp);
    Ok(points)
}

/// Extract `(rx_bytes, tx_bytes)` for a single MAC from an `nlbw -c json -g mac` payload.
/// Returns `(0, 0)` if the MAC isn't present or the payload is malformed.
fn lookup_mac_bytes(output: &str, mac_upper: &str) -> (u64, u64) {
    if output.is_empty() {
        return (0, 0);
    }
    let parsed: serde_json::Value = match serde_json::from_str(output) {
        Ok(v) => v,
        Err(_) => return (0, 0),
    };
    let columns = match parsed.get("columns").and_then(|c| c.as_array()) {
        Some(c) => c,
        None => return (0, 0),
    };
    let data = match parsed.get("data").and_then(|d| d.as_array()) {
        Some(d) => d,
        None => return (0, 0),
    };
    let mac_idx = columns.iter().position(|c| c.as_str() == Some("mac"));
    let rx_idx = columns.iter().position(|c| c.as_str() == Some("rx_bytes"));
    let tx_idx = columns.iter().position(|c| c.as_str() == Some("tx_bytes"));
    let (mac_idx, rx_idx, tx_idx) = match (mac_idx, rx_idx, tx_idx) {
        (Some(m), Some(r), Some(t)) => (m, r, t),
        _ => return (0, 0),
    };
    for row in data {
        if let Some(row) = row.as_array() {
            let row_mac = row
                .get(mac_idx)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_uppercase();
            if row_mac == mac_upper {
                let rx = row.get(rx_idx).and_then(|v| v.as_u64()).unwrap_or(0);
                let tx = row.get(tx_idx).and_then(|v| v.as_u64()).unwrap_or(0);
                return (rx, tx);
            }
        }
    }
    (0, 0)
}

/// Parse a `YYYY-MM-DD` date string into days since the Unix epoch.
fn parse_ymd_to_days(s: &str) -> Option<u64> {
    let mut parts = s.split('-');
    let y: u64 = parts.next()?.parse().ok()?;
    let m: u64 = parts.next()?.parse().ok()?;
    let d: u64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(ymd_to_days(y, m, d))
}

/// Convert (year, month, day) to days since the Unix epoch.
/// Inverse of [`days_to_ymd`].
fn ymd_to_days(y: u64, m: u64, d: u64) -> u64 {
    // Howard Hinnant's algorithm.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Pick the best IPv6 address from candidates, preferring GUA over ULA.
///
/// "Global" is decided by parsing the address and reusing
/// `system::has_global_ipv6` (the `2000::/3` range check), so this shares the
/// single authoritative definition with `is_gua` rather than a string-prefix
/// heuristic that would wrongly accept deprecated/oddball scopes (e.g.
/// `fec0::/10` site-local) as global and return one ahead of a real GUA later
/// in the list. Link-local, any other non-GUA/non-ULA scope, and unparseable
/// strings are unreachable and filtered out, so the result is always a GUA or
/// a ULA. ULA is kept as a fallback for the device-list display and so the
/// published-ports validator can tell "has a local address" apart from
/// "link-local only".
pub fn pick_ipv6<'a>(candidates: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut ula_fallback: Option<&str> = None;
    for ip in candidates {
        let Ok(addr) = ip.parse::<std::net::Ipv6Addr>() else {
            continue;
        };
        if crate::system::has_global_ipv6(std::slice::from_ref(&addr)) {
            return Some(ip.to_string()); // GUA — best possible, return immediately
        }
        // ULA (fc00::/7): first byte 0xfc or 0xfd. Usable fallback if no GUA
        // turns up; keep the first one seen.
        let first_byte = addr.octets()[0];
        if (first_byte == 0xfc || first_byte == 0xfd) && ula_fallback.is_none() {
            ula_fallback = Some(ip);
        }
    }
    ula_fallback.map(|ip| ip.to_string())
}

/// Extract the interface identifier (low 64 bits, as 4 hextets) from an IPv6
/// address for use as hostid. Computed from the parsed segments, never the
/// `Display` string: zero-compression can span the prefix/IID boundary
/// (`2001:db8::11ff:fe22:3344` has IID `0:11ff:fe22:3344`), so slicing the
/// last 4 colon-separated parts of the text yields a malformed suffix that
/// `recombine_gua` cannot parse. Unparseable input passes through unchanged
/// (legacy hostids are used verbatim).
pub(crate) fn extract_ipv6_hostid(ipv6: &str) -> String {
    match ipv6.parse::<std::net::Ipv6Addr>() {
        Ok(addr) => {
            let s = addr.segments();
            format!("{:x}:{:x}:{:x}:{:x}", s[4], s[5], s[6], s[7])
        }
        Err(_) => ipv6.to_string(),
    }
}

/// Convert days since Unix epoch to (year, month, day).
fn days_to_ymd(days: u64) -> (u64, u64, u64) {
    // Adapted from Howard Hinnant's algorithm
    let z = days + 719468;
    let era = z / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_access_points_in_contact_locate_their_clients() {
        use crate::access_points::{AccessPoint, ClientInfo};
        let client = |mac: &str, via: &str| ClientInfo {
            mac: mac.into(),
            via: via.into(),
            vlan: None,
        };
        let live = AccessPoint {
            name: "Den".into(),
            live: true,
            clients: vec![client("AA:00:00:00:00:01", "Wi-Fi 5GHz")],
            ..Default::default()
        };
        let dark = AccessPoint {
            name: "Attic".into(),
            live: false,
            clients: vec![client("AA:00:00:00:00:02", "eth0")],
            ..Default::default()
        };
        assert_eq!(
            access_point_clients(vec![live, dark]),
            HashMap::from([(
                "AA:00:00:00:00:01".to_string(),
                "Wi-Fi 5GHz (Den)".to_string()
            )])
        );
    }

    #[tokio::test]
    async fn current_leases_keep_the_serving_instance() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("dhcp.leases");
        let lan = dir.path().join("dhcp.leases.dns_lan");
        let retired = dir.path().join("dhcp.leases.dns_retired");
        std::fs::write(&main, "0 aa:00:00:00:00:01 192.168.1.110 old *\n").unwrap();
        std::fs::write(
            &lan,
            "200 aa:00:00:00:00:02 192.168.1.111 current *\n100 aa:00:00:00:00:03 192.168.1.112 expired *\n",
        )
        .unwrap();
        std::fs::write(&retired, "200 aa:00:00:00:00:04 192.168.2.110 retired *\n").unwrap();
        let instances = HashMap::from([
            (main.clone(), "cfg_main".into()),
            (lan.clone(), "dns_lan".into()),
        ]);
        let leases = read_current_leases(&[main, lan, retired], &instances, 100).await;
        assert_eq!(
            leases
                .iter()
                .map(|lease| (lease.hostname.as_str(), lease.instance.as_deref()))
                .collect::<Vec<_>>(),
            vec![
                ("old", Some("cfg_main")),
                ("current", Some("dns_lan")),
                ("retired", None),
            ]
        );
    }

    #[test]
    fn instance_options_come_from_each_running_generated_config() {
        let dir = tempfile::tempdir().unwrap();
        let run = tempfile::tempdir().unwrap();
        let write = |name: &str, body: &str| std::fs::write(dir.path().join(name), body).unwrap();
        let running = |instance: &str| {
            std::fs::write(run.path().join(format!("dnsmasq.{instance}.pid")), "1\n").unwrap()
        };
        write(
            "dnsmasq.conf.cfg01411c",
            "conf-dir=/tmp/dnsmasq.cfg01411c.d\ndhcp-leasefile=/tmp/dhcp.leases\n",
        );
        write(
            "dnsmasq.conf.dns_guest",
            "dhcp-leasefile=/tmp/dhcp.leases.dns_guest\n",
        );
        write(
            "dnsmasq.conf.dns_deleted",
            "conf-dir=/tmp/dnsmasq.dns_deleted.d\ndhcp-leasefile=/tmp/dhcp.leases.dns_deleted\n",
        );
        write("dnsmasq.conf.dns_lan", "conf-dir=/tmp/dnsmasq.dns_lan.d\n");
        write("dnsmasq.conf.dns_guest.tmp", "dhcp-leasefile=/tmp/stale\n");
        write("resolv.conf", "dhcp-leasefile=/tmp/unrelated\n");
        running("cfg01411c");
        running("dns_guest");

        let mut generated = generated_dnsmasq_instance_option_in(dir.path(), "conf-dir");
        generated.sort();
        assert_eq!(
            generated,
            [
                ("cfg01411c".into(), "/tmp/dnsmasq.cfg01411c.d".into()),
                ("dns_deleted".into(), "/tmp/dnsmasq.dns_deleted.d".into()),
                ("dns_lan".into(), "/tmp/dnsmasq.dns_lan.d".into()),
            ]
        );

        let mut leases = dnsmasq_instance_option_in(dir.path(), run.path(), "dhcp-leasefile");
        leases.sort();
        assert_eq!(
            leases,
            [
                ("cfg01411c".into(), "/tmp/dhcp.leases".into()),
                ("dns_guest".into(), "/tmp/dhcp.leases.dns_guest".into()),
            ]
        );
        assert_eq!(
            dnsmasq_instance_option_in(dir.path(), run.path(), "conf-dir"),
            [(
                "cfg01411c".to_string(),
                "/tmp/dnsmasq.cfg01411c.d".to_string()
            )]
        );
        assert!(
            dnsmasq_instance_option_in(&dir.path().join("missing"), run.path(), "conf-dir")
                .is_empty()
        );
    }

    #[test]
    fn removed_profile_instances_leave_no_generated_files() {
        let dir = tempfile::tempdir().unwrap();
        let hosts = tempfile::tempdir().unwrap();
        let stamps = tempfile::tempdir().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let instance = |name: &str| {
            let lease = tmp.path().join(format!("dhcp.leases.{name}"));
            let conf_dir = tmp.path().join(format!("dnsmasq.{name}.d"));
            std::fs::write(&lease, "lease\n").unwrap();
            std::fs::create_dir(&conf_dir).unwrap();
            std::fs::write(conf_dir.join("drop-in.conf"), "").unwrap();
            std::fs::write(
                dir.path().join(format!("dnsmasq.conf.{name}")),
                format!(
                    "dhcp-leasefile={}\nconf-dir={}\n",
                    lease.display(),
                    conf_dir.display()
                ),
            )
            .unwrap();
            std::fs::write(
                hosts.path().join(format!("dhcp.{name}")),
                "192.168.9.1 router\n",
            )
            .unwrap();
            for ifname in ["br-lan.1", "br-lan.90"] {
                std::fs::write(
                    stamps.path().join(format!("dnsmasq.{name}.{ifname}.dhcp")),
                    "0\n",
                )
                .unwrap();
            }
        };
        instance("cfg01411c");
        instance("dns_lan");
        instance("dns_gone");
        std::fs::write(
            stamps.path().join("dnsmasq.dns_gone_other.br-lan.1.dhcp"),
            "0\n",
        )
        .unwrap();

        let configured = ["dns_lan".to_string()].into_iter().collect();
        purge_removed_dnsmasq_instances_in(dir.path(), hosts.path(), stamps.path(), &configured);

        let names = |d: &std::path::Path| {
            let mut v: Vec<String> = std::fs::read_dir(d)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            v.sort();
            v
        };
        assert_eq!(
            names(dir.path()),
            ["dnsmasq.conf.cfg01411c", "dnsmasq.conf.dns_lan"]
        );
        assert_eq!(names(hosts.path()), ["dhcp.cfg01411c", "dhcp.dns_lan"]);
        assert_eq!(
            names(tmp.path()),
            [
                "dhcp.leases.cfg01411c",
                "dhcp.leases.dns_lan",
                "dnsmasq.cfg01411c.d",
                "dnsmasq.dns_lan.d",
            ]
        );
        assert_eq!(
            names(stamps.path()),
            [
                "dnsmasq.cfg01411c.br-lan.1.dhcp",
                "dnsmasq.cfg01411c.br-lan.90.dhcp",
                "dnsmasq.dns_gone_other.br-lan.1.dhcp",
                "dnsmasq.dns_lan.br-lan.1.dhcp",
                "dnsmasq.dns_lan.br-lan.90.dhcp",
            ]
        );
    }

    #[test]
    fn lease_removal_matches_the_mac_in_any_case() {
        let leases = "1700000000 aa:bb:cc:dd:ee:ff 192.168.1.10 phone *\n\
                      1700000001 11:22:33:44:55:66 192.168.1.11 laptop *\n";
        assert_eq!(
            lease_file_without(leases, "AA:BB:CC:DD:EE:FF"),
            "1700000001 11:22:33:44:55:66 192.168.1.11 laptop *\n"
        );
        assert_eq!(lease_file_without(leases, "00:00:00:00:00:00"), leases);
        assert_eq!(
            lease_file_without(
                "1700000000 aa:bb:cc:dd:ee:ff 192.168.1.10 phone *\n",
                "aa:bb:cc:dd:ee:ff"
            ),
            ""
        );
    }

    #[test]
    fn wifi_band_label_follows_frequency() {
        assert_eq!(wifi_band_label(Some(2412)), "Wi-Fi 2.4GHz");
        assert_eq!(wifi_band_label(Some(2484)), "Wi-Fi 2.4GHz");
        assert_eq!(wifi_band_label(Some(5180)), "Wi-Fi 5GHz");
        assert_eq!(wifi_band_label(Some(5745)), "Wi-Fi 5GHz");
        assert_eq!(wifi_band_label(Some(5885)), "Wi-Fi 5GHz");
        assert_eq!(wifi_band_label(Some(5955)), "Wi-Fi 6GHz");
        assert_eq!(wifi_band_label(Some(60480)), "Wi-Fi");
        assert_eq!(wifi_band_label(None), "Wi-Fi");
    }

    #[test]
    fn device_names_must_be_hostname_labels() {
        let longest = "a".repeat(63);
        for ok in ["nas", "Adams-MacBook-Pro", "a", "x1-y2", longest.as_str()] {
            assert!(validate_device_name(ok).is_ok(), "{ok:?}");
        }
        let too_long = "a".repeat(64);
        for bad in [
            "",
            "Android device (4c8f63)",
            "-nas",
            "nas-",
            "a_b",
            "nas.lan",
            "nas ",
            too_long.as_str(),
        ] {
            let err = validate_device_name(bad).unwrap_err();
            assert_eq!(err.kind, ErrorKind::InvalidValue, "{bad:?}");
        }
    }

    #[tokio::test]
    async fn update_leaves_the_name_alone_unless_given() {
        let named = "config host 'host_aabbccddeeff'\n\toption mac 'AA:BB:CC:DD:EE:FF'\n\toption name 'nas'\n";
        let (result, dhcp, _) = run_update(named, "", update_req(true, "192.168.1.50", &[])).await;
        result.unwrap();
        assert!(
            dhcp.contains("option name 'nas'"),
            "absent name is untouched: {dhcp}"
        );
        assert!(dhcp.contains("option ip '192.168.1.50'"), "{dhcp}");

        let cleared = DeviceUpdateReq {
            name: Some(String::new()),
            ..update_req(true, "192.168.1.50", &[])
        };
        let (result, dhcp, _) = run_update(&dhcp, "", cleared).await;
        result.unwrap();
        assert!(!dhcp.contains("option name"), "empty name clears: {dhcp}");

        let renamed = DeviceUpdateReq {
            name: Some("media".into()),
            ..update_req(false, "192.168.1.50", &[])
        };
        let (result, dhcp, _) = run_update(&dhcp, "", renamed).await;
        result.unwrap();
        assert!(dhcp.contains("option name 'media'"), "{dhcp}");
        assert!(!dhcp.contains("option ip"), "{dhcp}");
    }

    #[test]
    fn update_request_name_defaults_to_absent() {
        let req: DeviceUpdateReq =
            serde_json::from_str(r#"{"mac":"AA:BB:CC:DD:EE:FF","ipv4_static":false,"ipv4":""}"#)
                .unwrap();
        assert_eq!(req.name, None);
    }

    #[tokio::test]
    async fn heal_clears_only_the_names_dnsmasq_refuses() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("dhcp"),
            "\
config host 'host_aaaaaaaaaaaa'
\toption mac 'AA:AA:AA:AA:AA:AA'
\toption name 'Android device (4c8f63)'
\toption ip '192.168.1.50'
\toption dns '1'

config host 'host_bbbbbbbbbbbb'
\toption mac 'BB:BB:BB:BB:BB:BB'
\toption name 'nas'
\toption dns '1'

config host 'host_cccccccccccc'
\toption mac 'CC:CC:CC:CC:CC:CC'
\toption ip '192.168.1.60'
\toption dns '1'
",
        )
        .unwrap();

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["dhcp"]).await.unwrap();
        let cleared = clear_unservable_host_names(&mut cfgs).unwrap();
        assert_eq!(
            cleared,
            vec!["'Android device (4c8f63)' (AA:AA:AA:AA:AA:AA)".to_string()]
        );
        dump_all(dir.path(), cfgs).await.unwrap();
        drop(arena);

        let dhcp = std::fs::read_to_string(dir.path().join("dhcp")).unwrap();
        assert!(!dhcp.contains("Android device"), "unservable name cleared");
        assert!(dhcp.contains("192.168.1.50"), "reservation itself kept");
        assert!(dhcp.contains("option name 'nas'"), "valid name kept");

        // Idempotent: a second pass over the repaired config changes nothing.
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["dhcp"]).await.unwrap();
        assert!(clear_unservable_host_names(&mut cfgs).unwrap().is_empty());
    }

    #[tokio::test]
    async fn forget_preserves_removed_static_ip_for_route_reaping() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("dhcp"),
            "config host\n\toption mac 'AA:BB:CC:DD:EE:FF'\n\toption ip '192.168.1.50'\n",
        )
        .unwrap();
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["dhcp"]).await.unwrap();

        assert_eq!(
            static_ips_for_mac(&cfgs["dhcp"], "aa:bb:cc:dd:ee:ff"),
            vec!["192.168.1.50"]
        );
    }

    #[test]
    fn mdns_retry_schedule() {
        // Never attempted: eligible immediately.
        assert!(mdns_retry_eligible(None));
        // Each rung: not eligible just below the backoff, eligible at it.
        for (i, backoff) in MDNS_BACKOFF.iter().enumerate() {
            let count = i as u8 + 1;
            assert!(
                !mdns_retry_eligible(Some((count, *backoff - Duration::from_secs(1)))),
                "attempt {count} eligible too early"
            );
            assert!(
                mdns_retry_eligible(Some((count, *backoff))),
                "attempt {count} not eligible at its backoff"
            );
        }
        // Capped after MDNS_MAX_ATTEMPTS, no matter how much time passes.
        assert!(!mdns_retry_eligible(Some((
            MDNS_MAX_ATTEMPTS,
            Duration::from_secs(365 * 24 * 60 * 60)
        ))));
    }

    #[test]
    fn extract_ipv6_hostid_survives_zero_compression() {
        // Straightforward IID.
        assert_eq!(
            extract_ipv6_hostid("2001:db8:abcd:0:dead:beef:0:50"),
            "dead:beef:0:50"
        );
        // Zero-compression spanning the prefix/IID boundary: the EUI-64 IID of
        // MAC 02:00:11:22:33:44 starts with a zero hextet, and Display renders
        // the address as 2001:db8::11ff:fe22:3344 — slicing its last 4 text
        // parts used to yield ":11ff:fe22:3344", which recombine_gua could not
        // parse (silently killing that device's offline fallback).
        let hostid = extract_ipv6_hostid("2001:db8::11ff:fe22:3344");
        assert_eq!(hostid, "0:11ff:fe22:3344");
        assert!(format!("::{hostid}").parse::<std::net::Ipv6Addr>().is_ok());
        // Legacy/unparseable values pass through untouched.
        assert_eq!(extract_ipv6_hostid("dead:beef:0:50"), "dead:beef:0:50");
    }

    #[test]
    fn test_pick_ipv6() {
        // GUA preferred over ULA regardless of order.
        assert_eq!(
            pick_ipv6(["fd00::1", "2001:db8::5"].into_iter()).as_deref(),
            Some("2001:db8::5"),
        );
        assert_eq!(
            pick_ipv6(["2001:db8::5", "fd00::1"].into_iter()).as_deref(),
            Some("2001:db8::5"),
        );

        // ULA returned when there's no GUA.
        assert_eq!(
            pick_ipv6(["fd00::1"].into_iter()).as_deref(),
            Some("fd00::1"),
        );

        // Link-local is excluded — a device with only fe80:: resolves to None,
        // which is what flags it as `ipv6_link_local_only` in published_ports.
        assert_eq!(pick_ipv6(["fe80::1"].into_iter()), None);
        assert_eq!(pick_ipv6(["fe80::1", "fe80::2"].into_iter()), None);

        // Regression: GUA is decided by the parsed 2000::/3 range, not a string
        // prefix. A deprecated site-local (fec0::/10) must NOT be mistaken for a
        // GUA and returned ahead of the real GUA that follows it.
        assert_eq!(
            pick_ipv6(["fec0::1", "2001:db8::5"].into_iter()).as_deref(),
            Some("2001:db8::5"),
        );
        // …and with no GUA present, a non-GUA/non-ULA scope is unreachable, so
        // it's filtered out rather than returned as a usable address.
        assert_eq!(pick_ipv6(["fec0::1"].into_iter()), None);

        // Unparseable candidates are skipped, not returned.
        assert_eq!(pick_ipv6(["not-an-ip"].into_iter()), None);
        assert_eq!(
            pick_ipv6(["not-an-ip", "fd00::1"].into_iter()).as_deref(),
            Some("fd00::1"),
        );

        // Empty → None.
        assert_eq!(pick_ipv6(std::iter::empty()), None);
    }

    fn arp_mac(ip: &str, mac: &str, state: &str) -> ArpEntry {
        ArpEntry {
            ip: ip.to_string(),
            mac: mac.to_string(),
            interface: "br-lan.101".to_string(),
            state: state.to_string(),
        }
    }

    #[test]
    fn ipv6_probe_candidates_targets_only_unconfirmed_displayable_addresses() {
        let entries = vec![
            arp_mac("2001:db8::5", "AA:AA:AA:00:00:01", "STALE"),
            arp_mac("fd00::5", "AA:AA:AA:00:00:02", "STALE"),
            arp_mac("2001:db8::9", "AA:AA:AA:00:00:08", "DELAY"),
            arp_mac("2001:db8::a", "AA:AA:AA:00:00:09", "PROBE"),
            // Confirmed within the last ~30 s.
            arp_mac("2001:db8::6", "AA:AA:AA:00:00:03", "REACHABLE"),
            // Never displayed.
            arp_mac("fe80::1", "AA:AA:AA:00:00:04", "STALE"),
            arp_mac("fec0::1", "AA:AA:AA:00:00:05", "STALE"),
            // IPv4 has its own probe path.
            arp_mac("192.168.10.5", "AA:AA:AA:00:00:06", "STALE"),
            arp_mac("2001:db8::8", "AA:AA:AA:00:00:07", "FAILED"),
        ];

        let targets: Vec<_> = ipv6_probe_candidates(&entries)
            .into_iter()
            .map(|(ip, _)| ip)
            .collect();
        assert_eq!(
            targets,
            ["2001:db8::5", "fd00::5", "2001:db8::9", "2001:db8::a"],
        );
    }

    #[test]
    fn ipv6_probe_candidates_probes_stale_address_beside_reachable_ones() {
        let entries = vec![
            arp_mac("fe80::5", "AA:AA:AA:00:00:01", "REACHABLE"),
            arp_mac("2001:db8::6", "AA:AA:AA:00:00:01", "REACHABLE"),
            arp_mac("fd00::5", "AA:AA:AA:00:00:01", "STALE"),
        ];
        assert_eq!(
            ipv6_probe_candidates(&entries),
            [("fd00::5".to_string(), "br-lan.101".to_string())],
        );
    }

    #[test]
    fn ipv6_probe_candidates_probes_each_bridge_holding_an_address() {
        let a = arp_mac("2001:db8::5", "AA:AA:AA:00:00:01", "STALE");
        let mut b = arp_mac("2001:db8::5", "AA:AA:AA:00:00:01", "STALE");
        b.interface = "br-lan.102".to_string();
        assert_eq!(
            ipv6_probe_candidates(&[a, b]),
            [
                ("2001:db8::5".to_string(), "br-lan.101".to_string()),
                ("2001:db8::5".to_string(), "br-lan.102".to_string()),
            ],
        );
    }

    #[test]
    fn parse_neigh_output_reads_state_past_flags() {
        let entries = parse_neigh_output(
            "fd00::5 dev br-lan.1 lladdr aa:aa:aa:00:00:01 router STALE\n\
             fd00::6 dev br-lan.1 lladdr aa:aa:aa:00:00:02 router proxy REACHABLE\n\
             fd00::7 dev br-lan.1 lladdr aa:aa:aa:00:00:03 DELAY\n\
             fd00::8 dev br-lan.1 lladdr aa:aa:aa:00:00:04\n",
        );
        let states: Vec<_> = entries.iter().map(|e| e.state.as_str()).collect();
        assert_eq!(states, ["STALE", "REACHABLE", "DELAY", "UNKNOWN"]);
    }

    #[test]
    fn echo_reply_sources_reads_every_displayable_replier_once() {
        let output = "\
PING ff02::1%br-lan.1 (ff02::1%6) from fd00::1: 56 data bytes
64 bytes from fd00::1: seq=0 ttl=64 time=0.494 ms
64 bytes from fd00::5: seq=0 ttl=64 time=1.075 ms (DUP!)
64 bytes from 2001:db8::5: seq=0 ttl=64 time=1.100 ms (DUP!)
64 bytes from fe80::5: seq=0 ttl=64 time=1.200 ms (DUP!)
64 bytes from fd00::5: seq=1 ttl=64 time=0.611 ms (DUP!)
64 bytes from nonsense: seq=1 ttl=64 time=0.700 ms (DUP!)

--- ff02::1%br-lan.1 ping statistics ---
1 packets transmitted, 1 packets received, 4 duplicates, 0% packet loss
";
        assert_eq!(
            echo_reply_sources(output),
            ["fd00::1", "fd00::5", "2001:db8::5"],
        );
    }

    #[test]
    fn unknown_echo_repliers_skips_own_and_known_addresses() {
        let output = "64 bytes from fd00::1: seq=0\n\
                      64 bytes from fd00::5: seq=0\n\
                      64 bytes from fd00::6: seq=0\n";
        let replies = vec![
            ("br-lan.101".to_string(), output.to_string()),
            ("br-lan.102".to_string(), output.to_string()),
        ];
        let own = ["fd00::1".to_string()].into_iter().collect();
        let known = vec![arp_mac("fd00::5", "AA:AA:AA:00:00:01", "STALE")];
        assert_eq!(
            unknown_echo_repliers(&replies, &own, &known),
            [
                ("fd00::6".to_string(), "br-lan.101".to_string()),
                ("fd00::5".to_string(), "br-lan.102".to_string()),
                ("fd00::6".to_string(), "br-lan.102".to_string()),
            ],
        );
    }

    #[test]
    fn unknown_echo_repliers_caps_each_ping_but_not_known_addresses() {
        let output: String = (0..MAX_ECHO_REPLIERS + 10)
            .map(|i| format!("64 bytes from fd00::{:x}: seq=0\n", i + 1))
            .collect();
        let replies = vec![("br-lan.101".to_string(), output)];
        let known = vec![arp_mac("fd00::1", "AA:AA:AA:00:00:01", "STALE")];
        let found = unknown_echo_repliers(&replies, &Default::default(), &known);
        assert_eq!(found.len(), MAX_ECHO_REPLIERS);
        assert_eq!(found[0].0, "fd00::2");
    }

    #[test]
    fn ipv6_confirmed_macs_needs_a_reachable_or_verified_entry() {
        let entries = [
            arp_mac("fd00::5", "AA:AA:AA:00:00:01", "STALE"),
            arp_mac("fe80::6", "AA:AA:AA:00:00:02", "REACHABLE"),
            arp_mac("fd00::7", "AA:AA:AA:00:00:03", "STALE"),
            arp_mac("192.168.10.9", "AA:AA:AA:00:00:03", "REACHABLE"),
        ];
        let ipv6_only: std::collections::HashSet<String> = [
            "AA:AA:AA:00:00:01",
            "AA:AA:AA:00:00:02",
            "AA:AA:AA:00:00:03",
        ]
        .map(String::from)
        .into();
        let verified = ["fd00::5".to_string()].into();

        let confirmed = ipv6_confirmed_macs(&entries, &ipv6_only, Some(&verified));
        assert_eq!(
            confirmed,
            ["AA:AA:AA:00:00:01", "AA:AA:AA:00:00:02"]
                .map(String::from)
                .into(),
        );

        // No verdict: only an entry the snapshot already confirmed counts.
        let confirmed = ipv6_confirmed_macs(&entries, &ipv6_only, None);
        assert_eq!(confirmed, ["AA:AA:AA:00:00:02".to_string()].into());
    }

    #[test]
    fn live_ipv6_candidates_drops_unverified_addresses() {
        let stale_gua = arp_mac("2001:db8::5", "AA:AA:AA:00:00:01", "STALE");
        let stale_ula = arp_mac("fd00::5", "AA:AA:AA:00:00:01", "STALE");
        let v4 = arp_mac("192.168.10.5", "AA:AA:AA:00:00:01", "REACHABLE");
        let list = vec![&stale_gua, &stale_ula, &v4];

        // The GUA answered the probe, the ULA did not: the device dropped the
        // ULA when its prefix went away, and the UI must stop claiming it.
        let verified = ["2001:db8::5".to_string()].into_iter().collect();
        assert_eq!(
            live_ipv6_candidates(&list, Some(&verified)),
            vec!["2001:db8::5"],
        );

        // Nothing verified → no IPv6 shown at all, rather than a fabricated one.
        let none_verified = std::collections::HashSet::new();
        assert!(live_ipv6_candidates(&list, Some(&none_verified)).is_empty());
    }

    #[test]
    fn live_ipv6_candidates_keeps_initially_reachable_and_fails_open() {
        let reachable = arp_mac("2001:db8::5", "AA:AA:AA:00:00:01", "REACHABLE");
        let stale = arp_mac("fd00::5", "AA:AA:AA:00:00:01", "STALE");
        let list = vec![&reachable, &stale];

        // An entry the initial snapshot already confirmed is never probed, so it
        // is absent from the verified set — it must survive on its own state.
        let verified = std::collections::HashSet::new();
        assert_eq!(
            live_ipv6_candidates(&list, Some(&verified)),
            vec!["2001:db8::5"],
        );

        // Verification unavailable (the re-read failed): keep everything, so a
        // transient error blanks nobody's address. Order is preserved, so
        // pick_ipv6 still prefers the GUA.
        assert_eq!(
            live_ipv6_candidates(&list, None),
            vec!["2001:db8::5", "fd00::5"],
        );
    }

    #[tokio::test]
    async fn vpn_peer_config_ip_is_v4_not_clobbered_by_v6() {
        // A peer whose allowed_ips lists the v4 /32 first and the WG-/64 v6 /128
        // second (as add_single_peer writes for a v6-serving server). The device
        // list must report the IPv4, not let the trailing v6 entry clobber it.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("network"),
            "\
config interface 'wg_lan'
\toption proto 'wireguard'
\toption private_key 'AAAA'
\tlist addresses '192.168.0.254/32'
\tlist addresses 'fdd3:686e:2179:f001::1/128'

config wireguard_wg_lan 'wg_lan_0'
\toption public_key 'PEERKEY'
\toption description 'Phone'
\tlist allowed_ips '192.168.0.200/32'
\tlist allowed_ips 'fdd3:686e:2179:f001::c8/128'
",
        )
        .unwrap();

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network"]).await.unwrap();
        let peers = get_vpn_peer_configs(&cfgs, "wg_lan");

        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].ip.as_deref(), Some("192.168.0.200"));
    }

    #[test]
    fn ymd_to_days_round_trip() {
        // Spot-check a few known dates and full round-trip a range.
        assert_eq!(ymd_to_days(1970, 1, 1), 0);
        assert_eq!(ymd_to_days(1970, 1, 2), 1);
        assert_eq!(ymd_to_days(2000, 1, 1), 10957);
        assert_eq!(ymd_to_days(2026, 4, 26), 20569);

        // Round-trip every day across a leap year and a century boundary.
        for days in 10000..12000 {
            let (y, m, d) = days_to_ymd(days);
            assert_eq!(ymd_to_days(y, m, d), days, "{:04}-{:02}-{:02}", y, m, d);
        }
    }

    #[test]
    fn parse_ymd_to_days_accepts_zero_padding() {
        assert_eq!(parse_ymd_to_days("2026-04-26"), Some(20569));
        assert_eq!(parse_ymd_to_days("1970-01-01"), Some(0));
    }

    #[test]
    fn parse_ymd_to_days_rejects_garbage() {
        assert_eq!(parse_ymd_to_days(""), None);
        assert_eq!(parse_ymd_to_days("not a date"), None);
        assert_eq!(parse_ymd_to_days("2026-04"), None);
        assert_eq!(parse_ymd_to_days("2026-04-26-extra"), None);
    }

    #[test]
    fn lookup_mac_bytes_matches_uppercase() {
        let output = r#"{"columns":["mac","conns","rx_bytes","rx_pkts","tx_bytes","tx_pkts"],"data":[["aa:bb:cc:dd:ee:ff",10,1234,5,5678,6],["00:11:22:33:44:55",1,1,1,1,1]]}"#;
        // Lowercase and uppercase queries both work — comparison is uppercase-normalized.
        assert_eq!(lookup_mac_bytes(output, "AA:BB:CC:DD:EE:FF"), (1234, 5678));
    }

    #[test]
    fn lookup_mac_bytes_missing_mac_is_zero() {
        let output = r#"{"columns":["mac","conns","rx_bytes","rx_pkts","tx_bytes","tx_pkts"],"data":[["00:11:22:33:44:55",1,1,1,1,1]]}"#;
        assert_eq!(lookup_mac_bytes(output, "AA:BB:CC:DD:EE:FF"), (0, 0));
    }

    #[test]
    fn lookup_mac_bytes_handles_empty_and_malformed() {
        assert_eq!(lookup_mac_bytes("", "AA:BB:CC:DD:EE:FF"), (0, 0));
        assert_eq!(lookup_mac_bytes("not json", "AA:BB:CC:DD:EE:FF"), (0, 0));
        // Missing rx_bytes column.
        let bad = r#"{"columns":["mac","tx_bytes"],"data":[["aa:bb:cc:dd:ee:ff",1]]}"#;
        assert_eq!(lookup_mac_bytes(bad, "AA:BB:CC:DD:EE:FF"), (0, 0));
    }

    fn arp(ip: &str, iface: &str, state: &str) -> ArpEntry {
        ArpEntry {
            ip: ip.to_string(),
            mac: "94:A9:90:28:9A:A4".to_string(),
            interface: iface.to_string(),
            state: state.to_string(),
        }
    }

    #[test]
    fn choose_ipv4_prefers_probe_confirmed_over_fresher_state() {
        // The real roaming case: the *stale* old-VLAN entry is DELAY (a fresher
        // neighbor state) while the *live* new-VLAN entry is only STALE. The
        // active ping confirmed the new one, so it must win despite ranking
        // lower on neighbor state alone.
        let old = arp("192.168.0.187", "br-lan.1", "DELAY");
        let new = arp("192.168.10.187", "br-lan.101", "STALE");
        let list = vec![&old, &new];
        let live: std::collections::HashSet<String> =
            ["192.168.10.187".to_string()].into_iter().collect();

        let chosen = choose_ipv4_entry(&list, &live, None).expect("an entry");
        assert_eq!(chosen.ip, "192.168.10.187");
        assert_eq!(chosen.interface, "br-lan.101");
    }

    #[test]
    fn choose_ipv4_prefers_reachable_without_probe() {
        // A REACHABLE entry is kernel-confirmed and never gets probed, so it
        // wins over a STALE entry even when nothing is in the live set.
        let stale = arp("192.168.0.187", "br-lan.1", "STALE");
        let reachable = arp("192.168.10.187", "br-lan.101", "REACHABLE");
        let list = vec![&stale, &reachable];
        let live = std::collections::HashSet::new();

        let chosen = choose_ipv4_entry(&list, &live, None).expect("an entry");
        assert_eq!(chosen.ip, "192.168.10.187");
    }

    #[test]
    fn choose_ipv4_ignores_ipv6_and_handles_empty() {
        // IPv6 entries are skipped; a MAC with only IPv6 yields None.
        let v6 = arp("fe80::96a9:90ff:fe28:9aa4", "br-lan.101", "STALE");
        let only_v6 = vec![&v6];
        let live = std::collections::HashSet::new();
        assert!(choose_ipv4_entry(&only_v6, &live, None).is_none());
        assert!(choose_ipv4_entry(&[], &live, None).is_none());
    }

    #[test]
    fn choose_ipv4_ties_keep_first_listed() {
        // Two equally-ranked (both STALE, neither probed) entries: kernel order
        // wins, deterministically.
        let first = arp("192.168.0.187", "br-lan.1", "STALE");
        let second = arp("192.168.10.187", "br-lan.101", "STALE");
        let list = vec![&first, &second];
        let live = std::collections::HashSet::new();

        let chosen = choose_ipv4_entry(&list, &live, None).expect("an entry");
        assert_eq!(chosen.ip, "192.168.0.187");
    }

    #[test]
    fn choose_ipv4_ties_go_to_the_bridge_the_fdb_learned() {
        // A Wi-Fi client is never probed, so a profile move leaves its old
        // entry STALE beside the new one.
        let old = arp("192.168.1.151", "br-lan.1", "STALE");
        let new = arp("192.168.20.150", "br-lan.20", "STALE");
        let list = vec![&old, &new];
        let live = std::collections::HashSet::new();
        let fdb = FdbEntry {
            port: "phy0-ap0-guest".into(),
            ports: BTreeSet::from(["phy0-ap0-guest".into()]),
            vlan: Some(20),
            vlans: BTreeSet::from([20]),
        };
        let networks = profile_networks();
        let learned_on = learned_bridge(Some(&fdb), None, &networks);
        assert_eq!(learned_on, Some("br-lan.20"));
        // The FDB holds the MAC on both VLANs until the old entry ages out.
        let ambiguous = FdbEntry {
            port: "phy0-ap0-guest".into(),
            ports: BTreeSet::from(["phy0-ap0-guest".into()]),
            vlan: None,
            vlans: BTreeSet::from([1, 20]),
        };
        assert_eq!(
            learned_bridge(Some(&ambiguous), Some("192.168.20.150"), &networks),
            Some("br-lan.20")
        );
        assert_eq!(
            learned_bridge(None, Some("192.168.20.150"), &networks),
            Some("br-lan.20")
        );
        assert_eq!(learned_bridge(Some(&ambiguous), None, &networks), None);

        let chosen = choose_ipv4_entry(&list, &live, learned_on).expect("an entry");
        assert_eq!(chosen.ip, "192.168.20.150");

        // A REACHABLE entry still outranks the hint.
        let reachable = arp("192.168.1.151", "br-lan.1", "REACHABLE");
        let list = vec![&reachable, &new];
        let chosen = choose_ipv4_entry(&list, &live, learned_on).expect("an entry");
        assert_eq!(chosen.ip, "192.168.1.151");
    }

    fn profile_networks() -> Vec<ProfileNetwork> {
        vec![
            ProfileNetwork {
                vlan: 1,
                interface: "lan".into(),
                device: "br-lan.1".into(),
                name: "Admin".into(),
                address: Some("192.168.1.1/24".parse().unwrap()),
            },
            ProfileNetwork {
                vlan: 20,
                interface: "guest".into(),
                device: "br-lan.20".into(),
                name: "Guest".into(),
                address: Some("192.168.20.1/24".parse().unwrap()),
            },
        ]
    }

    #[derive(Clone)]
    struct TestContext(std::path::PathBuf);

    impl rpc_toolkit::Context for TestContext {
        fn runtime(&self) -> Option<std::sync::Arc<tokio::runtime::Runtime>> {
            None
        }
    }

    impl CtrlContext for TestContext {
        fn uci_root(&self) -> std::path::PathBuf {
            self.0.clone()
        }
        fn effectful(&self) -> bool {
            false
        }
    }

    const UPDATE_STARTWRT: &str = "\
config profile lan
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '1'

config profile guest
\toption fullname 'Guest'
\toption interface 'guest'
\toption vlan_tag '101'
";

    const UPDATE_NETWORK: &str = "\
config interface 'lan'
\toption device 'br-lan.1'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption netmask '255.255.255.0'

config interface 'guest'
\toption device 'br-lan.101'
\toption proto 'static'
\toption ipaddr '192.168.101.1'
\toption netmask '255.255.255.0'
";

    fn update_req(ipv4_static: bool, ipv4: &str, remove: &[&str]) -> DeviceUpdateReq {
        DeviceUpdateReq {
            mac: "aa:bb:cc:dd:ee:ff".into(),
            name: None,
            ipv4_static,
            ipv4: ipv4.into(),
            remove_ipv4_reservations: remove.iter().map(|ip| ip.to_string()).collect(),
        }
    }

    /// Returns the written dhcp and firewall configs.
    async fn run_update(
        dhcp: &str,
        firewall: &str,
        req: DeviceUpdateReq,
    ) -> (Result<(), Error>, String, String) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("startwrt"), UPDATE_STARTWRT).unwrap();
        std::fs::write(dir.path().join("network"), UPDATE_NETWORK).unwrap();
        std::fs::write(dir.path().join("dhcp"), dhcp).unwrap();
        std::fs::write(dir.path().join("firewall"), firewall).unwrap();
        let result = update(TestContext(dir.path().to_path_buf()), DeserializeStdin(req)).await;
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
        (result, read("dhcp"), read("firewall"))
    }

    async fn update_reservation(dhcp: &str, ipv4: &str) -> (Result<(), Error>, String) {
        let (result, dhcp, _) = run_update(dhcp, "", update_req(true, ipv4, &[])).await;
        (result, dhcp)
    }

    const ADMIN_AND_GUEST: &str = "\
config host 'host_aabbccddeeff'
\toption mac 'AA:BB:CC:DD:EE:FF'
\toption name 'nas'
\toption ip '192.168.1.50'

config host 'host_aabbccddeeff_2'
\toption mac 'AA:BB:CC:DD:EE:FF'
\toption name 'nas'
\toption ip '192.168.101.60'
";

    fn port_to(dest_ip: &str, enabled: bool) -> String {
        format!(
            "config redirect 'pp_web'\n\toption name 'web'\n\toption src 'wan'\n\toption dest 'lan'\n\toption target 'DNAT'\n\toption dest_ip '{dest_ip}'\n\toption dest_port '80'\n\toption enabled '{}'\n\toption _pp_id 'web'\n\toption _pp_mac 'AA:BB:CC:DD:EE:FF'\n",
            if enabled { 1 } else { 0 }
        )
    }

    #[tokio::test]
    async fn update_adds_a_reservation_in_another_profile_beside_the_first() {
        let dhcp = "config host 'host_aabbccddeeff'\n\toption mac 'AA:BB:CC:DD:EE:FF'\n\toption name 'nas'\n\toption ip '192.168.1.50'\n";
        let (result, written) = update_reservation(dhcp, "192.168.101.60").await;
        result.unwrap();
        assert!(written.contains("option ip '192.168.1.50'"), "{written}");
        assert!(written.contains("option ip '192.168.101.60'"), "{written}");
        assert_eq!(written.matches("option name 'nas'").count(), 2, "{written}");
    }

    #[tokio::test]
    async fn update_replaces_only_the_reservation_in_the_same_profile() {
        let (result, written) = update_reservation(ADMIN_AND_GUEST, "192.168.101.70").await;
        result.unwrap();
        assert!(written.contains("option ip '192.168.1.50'"), "{written}");
        assert!(written.contains("option ip '192.168.101.70'"), "{written}");
        assert!(!written.contains("192.168.101.60"), "{written}");
    }

    #[tokio::test]
    async fn update_with_reserve_off_deletes_the_named_reservation_only() {
        let (result, written, _) = run_update(
            ADMIN_AND_GUEST,
            "",
            update_req(false, "192.168.101.60", &[]),
        )
        .await;
        result.unwrap();
        assert!(written.contains("option ip '192.168.1.50'"), "{written}");
        assert!(!written.contains("192.168.101.60"), "{written}");
    }

    #[tokio::test]
    async fn update_deletes_listed_reservations_and_keeps_an_address_on_every_section() {
        let (result, written, _) = run_update(
            ADMIN_AND_GUEST,
            "",
            update_req(true, "192.168.101.60", &["192.168.1.50"]),
        )
        .await;
        result.unwrap();
        assert!(!written.contains("192.168.1.50"), "{written}");
        assert_eq!(written.matches("config host").count(), 1, "{written}");
        assert!(written.contains("option ip '192.168.101.60'"), "{written}");
        assert!(written.contains("option name 'nas'"), "{written}");
    }

    #[tokio::test]
    async fn update_refuses_an_address_another_device_holds() {
        let dhcp = "config host\n\toption mac '11:22:33:44:55:66'\n\toption name 'tv'\n\toption ip '192.168.1.50'\n";
        let (result, written) = update_reservation(dhcp, "192.168.1.50").await;
        let err = result.expect_err("duplicate refused");
        assert!(err.to_string().contains("tv"), "{err}");
        assert_eq!(written.matches("192.168.1.50").count(), 1, "{written}");
    }

    #[tokio::test]
    async fn update_moves_published_ports_with_their_replaced_reservation() {
        let (result, _, firewall) = run_update(
            ADMIN_AND_GUEST,
            &port_to("192.168.1.50", true),
            update_req(true, "192.168.1.51", &[]),
        )
        .await;
        result.unwrap();
        assert!(
            firewall.contains("option dest_ip '192.168.1.51'"),
            "{firewall}"
        );
    }

    #[tokio::test]
    async fn update_refuses_deleting_a_reservation_an_enabled_port_uses() {
        let (result, dhcp, _) = run_update(
            ADMIN_AND_GUEST,
            &port_to("192.168.1.50", true),
            update_req(false, "192.168.1.50", &[]),
        )
        .await;
        let err = result.expect_err("in-use reservation kept");
        assert!(err.to_string().contains("web"), "{err}");
        assert!(dhcp.contains("192.168.1.50"), "{dhcp}");

        let (result, dhcp, firewall) = run_update(
            ADMIN_AND_GUEST,
            &port_to("192.168.1.50", false),
            update_req(false, "192.168.1.50", &[]),
        )
        .await;
        result.unwrap();
        assert!(!dhcp.contains("192.168.1.50"), "{dhcp}");
        assert!(
            firewall.contains("option dest_ip '192.168.1.50'"),
            "{firewall}"
        );
    }

    #[tokio::test]
    async fn update_refuses_reservation_outside_every_profile() {
        let (result, written) = update_reservation("", "10.0.0.5").await;
        assert!(result.is_err());
        assert!(!written.contains("10.0.0.5"), "{written}");
    }

    #[tokio::test]
    async fn update_writes_reservation_in_a_profile() {
        let (result, written) = update_reservation("", "192.168.101.50").await;
        result.unwrap();
        assert!(written.contains("option ip '192.168.101.50'"), "{written}");
    }

    #[tokio::test]
    async fn update_keeps_an_unchanged_out_of_profile_reservation() {
        let dhcp = "config host\n\toption mac 'AA:BB:CC:DD:EE:FF'\n\toption ip '10.0.0.5'\n";
        let (result, written) = update_reservation(dhcp, "10.0.0.5").await;
        result.unwrap();
        assert!(written.contains("option ip '10.0.0.5'"), "{written}");
    }

    #[test]
    fn newest_lease_wins_for_a_device_on_two_profiles() {
        let lease = |ip: &str, expires| DhcpLease {
            mac: "AA:BB:CC:DD:EE:FF".into(),
            ip: ip.into(),
            hostname: "*".into(),
            expires,
            instance: None,
        };
        let ips = newest_lease_ips(vec![lease("192.168.101.5", 200), lease("192.168.1.5", 100)]);
        assert_eq!(ips["AA:BB:CC:DD:EE:FF"], "192.168.101.5");
        let ips = newest_lease_ips(vec![lease("192.168.1.5", 0), lease("192.168.101.5", 200)]);
        assert_eq!(ips["AA:BB:CC:DD:EE:FF"], "192.168.1.5");
    }

    fn fdb_entry(vlan: Option<u16>) -> FdbEntry {
        FdbEntry {
            port: "eth0".into(),
            ports: BTreeSet::from(["eth0".into()]),
            vlan,
            vlans: vlan.into_iter().collect(),
        }
    }

    #[test]
    fn name_changes_describe_the_old_name() {
        for (prior, requested, expected) in [
            (Some("old"), Some("new"), Some("renamed from 'old'")),
            (Some("old"), Some(""), Some("cleared name 'old'")),
            (None, Some("new"), Some("name assigned")),
            (Some("same"), Some("same"), None),
            (Some("old"), None, None),
            (None, Some(""), None),
        ] {
            assert_eq!(
                name_change(prior, requested).as_deref(),
                expected,
                "{prior:?} → {requested:?}"
            );
        }
    }

    #[test]
    fn device_vlan_prefers_neighbour_bridge() {
        let e = arp("192.168.20.5", "br-lan.20", "STALE");
        assert_eq!(
            device_vlan(
                Some(&e),
                Some(&fdb_entry(Some(1))),
                Some("192.168.1.9"),
                &profile_networks(),
            ),
            Some(20)
        );
        let v6 = arp("fe80::1", "br-lan.20", "STALE");
        let placed = placement_entry([&v6], &std::collections::HashSet::new(), None);
        assert_eq!(
            device_vlan(placed, None, Some("192.168.1.9"), &profile_networks()),
            Some(20)
        );
    }

    #[test]
    fn placement_without_ipv4_skips_a_stale_old_profile_entry() {
        let networks = profile_networks();
        let none = std::collections::HashSet::new();
        let fdb = fdb_entry(Some(1));
        let old = arp("fe80::1", "br-lan.20", "STALE");
        let current = arp("fe80::1", "br-lan.1", "REACHABLE");
        let placed = placement_entry([&old, &current], &none, None);
        assert_eq!(device_vlan(placed, Some(&fdb), None, &networks), Some(1));
        let current = arp("fe80::1", "br-lan.1", "STALE");
        let learned_on = learned_bridge(Some(&fdb), None, &networks);
        let placed = placement_entry([&old, &current], &none, learned_on);
        assert_eq!(device_vlan(placed, Some(&fdb), None, &networks), Some(1));
    }

    #[test]
    fn placement_keeps_the_learned_bridge_during_an_old_ipv6_probe() {
        let current = arp("fe80::1", "br-lan.1", "STALE");
        let none = std::collections::HashSet::new();
        for state in ["DELAY", "PROBE"] {
            let old = arp("fd20::1", "br-lan.20", state);
            let placed = placement_entry([&current, &old], &none, Some("br-lan.1"));
            assert_eq!(placed.map(|e| e.interface.as_str()), Some("br-lan.1"));
        }
    }

    #[test]
    fn placement_preserves_ipv4_preference() {
        let ipv6 = arp("fe80::1", "br-lan.20", "REACHABLE");
        let ipv4 = arp("192.168.1.2", "br-lan.1", "STALE");
        let none = std::collections::HashSet::new();
        let placed = placement_entry([&ipv6, &ipv4], &none, Some("br-lan.20"));
        assert_eq!(placed.and_then(ArpEntry::ipv4), Some("192.168.1.2"));
    }

    #[test]
    fn device_vlan_without_neighbour_uses_fdb_then_subnet() {
        assert_eq!(
            device_vlan(
                None,
                Some(&fdb_entry(Some(20))),
                Some("192.168.1.9"),
                &profile_networks(),
            ),
            Some(20)
        );
        assert_eq!(
            device_vlan(None, None, Some("192.168.20.175"), &profile_networks()),
            Some(20)
        );
    }

    #[test]
    fn device_vlan_preserves_untagged_lan_neighbour() {
        let mut networks = profile_networks();
        networks.truncate(1);
        networks[0].device = "br-lan".into();
        let e = arp("fe80::1", "br-lan", "REACHABLE");
        assert_eq!(device_vlan(Some(&e), None, None, &networks), Some(1));
    }

    #[test]
    fn device_vlan_untagged_fdb_requires_configured_bridge_owner() {
        let mut networks = profile_networks();
        networks.truncate(1);
        networks[0].device = "br-lan".into();
        let entry = fdb_entry(None);
        assert_eq!(device_vlan(None, Some(&entry), None, &networks), Some(1));
        assert_eq!(device_vlan(None, None, None, &networks), None);
        assert_eq!(
            device_vlan(None, Some(&entry), None, &profile_networks()),
            None
        );
    }

    #[test]
    fn device_vlan_unplaced_is_none_not_admin() {
        assert_eq!(device_vlan(None, None, None, &profile_networks()), None);
        assert_eq!(
            device_vlan(None, None, Some("10.0.0.4"), &profile_networks()),
            None
        );
    }

    #[test]
    fn bridge_fdb_keeps_learned_vlan() {
        let out = "\
fe:fe:fe:64:5d:9a dev br-lan vlan 20 master br-lan permanent
aa:bb:cc:dd:ee:01 dev eth0 vlan 20 master br-lan
aa:bb:cc:dd:ee:01 dev eth0 self
aa:bb:cc:dd:ee:02 dev phy0-ap0 master br-lan
aa:bb:cc:dd:ee:03 dev eth0 vlan 20 master br-lan
aa:bb:cc:dd:ee:03 dev phy0-ap0-x vlan 30 master br-lan
";
        let fdb = parse_bridge_fdb(out);
        assert!(!fdb.contains_key("FE:FE:FE:64:5D:9A"));
        let one = &fdb["AA:BB:CC:DD:EE:01"];
        assert_eq!((one.port.as_str(), one.vlan), ("eth0", Some(20)));
        let two = &fdb["AA:BB:CC:DD:EE:02"];
        assert_eq!((two.port.as_str(), two.vlan), ("phy0-ap0", None));
        let three = &fdb["AA:BB:CC:DD:EE:03"];
        assert_eq!((three.port.as_str(), three.vlan), ("eth0", None));
        assert_eq!(three.vlans, BTreeSet::from([20, 30]));
        assert_eq!(
            three.ports,
            BTreeSet::from(["eth0".into(), "phy0-ap0-x".into()])
        );
    }

    fn get_clients(freq: u64, assoc: bool, authorized: bool) -> String {
        format!(
            r#"{{"freq": {freq}, "clients": {{"aa:bb:cc:dd:ee:01":
                {{"auth": true, "assoc": {assoc}, "authorized": {authorized}, "aid": 1}}}}}}"#
        )
    }

    fn assert_station_band(a: &str, b: &str, band: &str) {
        for replies in [[a, b], [b, a]] {
            let mut stations = HashMap::new();
            for reply in replies {
                merge_station_bands(&mut stations, reply);
            }
            assert_eq!(stations["AA:BB:CC:DD:EE:01"].1, band);
        }
    }

    #[test]
    fn roamed_station_takes_the_band_it_is_authorized_on() {
        assert_station_band(
            &get_clients(2412, true, true),
            &get_clients(5180, false, false),
            "Wi-Fi 2.4GHz",
        );
    }

    #[test]
    fn station_mid_roam_takes_the_band_it_is_joining() {
        assert_station_band(
            &get_clients(5180, true, false),
            &get_clients(2412, false, false),
            "Wi-Fi 5GHz",
        );
    }

    #[test]
    fn malformed_station_reply_adds_no_bands() {
        let mut stations = HashMap::new();
        merge_station_bands(&mut stations, "");
        assert!(stations.is_empty());
    }

    fn access_points() -> HashSet<String> {
        HashSet::from(["phy0-ap0".into(), "phy1-ap0".into()])
    }

    #[test]
    fn wifi_station_ports_are_access_points_and_their_profile_vlans() {
        let aps = access_points();
        for port in ["phy0-ap0", "phy1-ap0", "phy0-ap0-guest", "phy1-ap0-a-b"] {
            assert!(serves_wifi_stations(port, &aps), "{port}");
        }
        for port in [
            "eth0",
            "br-lan",
            "phy0-ap0.sta1",
            "phy0-ap01-guest",
            "phy2-ap0-x",
        ] {
            assert!(!serves_wifi_stations(port, &aps), "{port}");
        }
    }

    #[test]
    fn departed_profile_station_is_offline() {
        let fdb = parse_bridge_fdb("aa:bb:cc:dd:ee:01 dev phy0-ap0-guest vlan 20 master br-lan\n");
        let failed = arp("192.168.20.9", "br-lan.20", "FAILED");
        let (status, connection) = presence(
            None,
            None,
            fdb.get("AA:BB:CC:DD:EE:01"),
            &access_points(),
            false,
            &[&failed],
        );
        assert!(matches!(status, DeviceStatus::Offline));
        assert_eq!(connection, None);
    }

    #[test]
    fn station_that_moved_to_a_wire_is_ethernet() {
        let fdb = parse_bridge_fdb(
            "aa:bb:cc:dd:ee:01 dev phy0-ap0-guest vlan 20 master br-lan\n\
             aa:bb:cc:dd:ee:01 dev eth0 vlan 1 master br-lan\n",
        );
        let live = arp("192.168.1.9", "br-lan.1", "REACHABLE");
        let (status, connection) = presence(
            None,
            None,
            fdb.get("AA:BB:CC:DD:EE:01"),
            &access_points(),
            false,
            &[&live],
        );
        assert!(matches!(status, DeviceStatus::Online));
        assert_eq!(connection.as_deref(), Some("Ethernet"));
    }

    #[test]
    fn departed_station_with_a_stale_wired_entry_is_offline() {
        let fdb = parse_bridge_fdb(
            "aa:bb:cc:dd:ee:01 dev phy0-ap0-guest vlan 20 master br-lan\n\
             aa:bb:cc:dd:ee:01 dev eth0 vlan 1 master br-lan\n",
        );
        let (status, connection) = presence(
            None,
            None,
            fdb.get("AA:BB:CC:DD:EE:01"),
            &access_points(),
            false,
            &[],
        );
        assert!(matches!(status, DeviceStatus::Offline));
        assert_eq!(connection, None);
    }

    #[test]
    fn listed_station_is_online_on_its_band() {
        let fdb = parse_bridge_fdb("aa:bb:cc:dd:ee:01 dev phy0-ap0-guest vlan 20 master br-lan\n");
        let band = "Wi-Fi 2.4GHz".to_string();
        let (status, connection) = presence(
            Some(&band),
            None,
            fdb.get("AA:BB:CC:DD:EE:01"),
            &access_points(),
            false,
            &[],
        );
        assert!(matches!(status, DeviceStatus::Online));
        assert_eq!(connection.as_deref(), Some("Wi-Fi 2.4GHz"));
    }

    #[test]
    fn device_behind_an_access_point_keeps_its_label_while_it_answers() {
        let label = "Wi-Fi 2.4GHz (Garage)".to_string();
        let band = "Wi-Fi 5GHz".to_string();
        let trunk = parse_bridge_fdb("aa:bb:cc:dd:ee:01 dev eth0 vlan 20 master br-lan\n");
        let entry = trunk.get("AA:BB:CC:DD:EE:01");
        let live = arp("192.168.20.9", "br-lan.20", "REACHABLE");
        let connection = |band, entry, unreachable, neighbors: &[&ArpEntry]| {
            presence(
                band,
                Some(&label),
                entry,
                &access_points(),
                unreachable,
                neighbors,
            )
            .1
        };

        assert_eq!(
            connection(None, entry, false, &[&live]),
            Some(label.clone())
        );
        assert_eq!(connection(None, entry, false, &[]), Some(label.clone()));
        assert_eq!(connection(None, None, false, &[&live]), Some(label.clone()));
        assert_eq!(
            connection(Some(&band), entry, false, &[]),
            Some(band.clone())
        );
        assert_eq!(connection(None, entry, true, &[&live]), None);
        assert_eq!(connection(None, None, false, &[]), None);
    }

    #[test]
    fn wired_device_is_online_until_it_stops_answering() {
        let fdb = parse_bridge_fdb("aa:bb:cc:dd:ee:01 dev eth0 master br-lan\n");
        let entry = fdb.get("AA:BB:CC:DD:EE:01");
        let (status, connection) = presence(None, None, entry, &access_points(), false, &[]);
        assert!(matches!(status, DeviceStatus::Online));
        assert_eq!(connection.as_deref(), Some("Ethernet"));
        let stale = arp("192.168.1.9", "br-lan", "STALE");
        let (status, _) = presence(None, None, entry, &access_points(), true, &[&stale]);
        assert!(matches!(status, DeviceStatus::Offline));
    }

    #[test]
    fn every_address_off_the_held_profiles_is_solicited() {
        let networks = profile_networks();
        let mac = "AA:BB:CC:DD:EE:01";
        let neighbors = parse_arp_output(
            "192.168.1.50 dev br-lan.1 lladdr aa:bb:cc:dd:ee:01 STALE\n\
             192.168.20.7 dev br-lan.20 lladdr aa:bb:cc:dd:ee:01 REACHABLE\n\
             192.168.1.50 dev br-lan.20 lladdr aa:bb:cc:dd:ee:01 STALE\n\
             192.168.1.52 dev br-lan.1 lladdr aa:bb:cc:dd:ee:01 PERMANENT\n\
             10.9.9.9 dev br-lan.1 lladdr aa:bb:cc:dd:ee:01 STALE\n\
             fd00::5 dev br-lan.1 lladdr aa:bb:cc:dd:ee:01 STALE\n\
             192.168.1.60 dev br-lan.1 lladdr aa:bb:cc:dd:ee:09 STALE\n",
        );
        let admin = |ip: &str, probe: bool| Solicitation {
            ip: ip.parse().unwrap(),
            device: "br-lan.1".into(),
            vlan: 1,
            probe,
        };
        let leases = parse_dhcp_leases("200 aa:bb:cc:dd:ee:01 192.168.1.51 * *");
        assert_eq!(
            solicitations(
                mac,
                &networks,
                &BTreeSet::from([20]),
                &neighbors,
                &leases,
                &[],
            ),
            vec![
                admin("192.168.1.50", true),
                admin("192.168.1.52", false),
                admin("192.168.1.51", false),
            ]
        );
        assert_eq!(
            solicitations(mac, &networks, &BTreeSet::new(), &neighbors, &[], &[]),
            vec![
                admin("192.168.1.50", true),
                Solicitation {
                    ip: "192.168.20.7".parse().unwrap(),
                    device: "br-lan.20".into(),
                    vlan: 20,
                    probe: true,
                },
                admin("192.168.1.52", false),
            ]
        );
        assert!(solicitations(
            mac,
            &networks,
            &BTreeSet::from([1, 20]),
            &neighbors,
            &[],
            &[],
        )
        .is_empty());
    }

    #[test]
    fn quiet_profiles_are_solicited_from_older_leases_and_reservations() {
        let networks = profile_networks();
        let mac = "AA:BB:CC:DD:EE:01";
        let leases = parse_dhcp_leases(
            "100 aa:bb:cc:dd:ee:01 192.168.1.50 * *\n\
             200 aa:bb:cc:dd:ee:01 192.168.20.7 * *\n\
             300 aa:bb:cc:dd:ee:09 192.168.1.60 * *\n",
        );
        let reserved = [
            "192.168.1.51".parse().unwrap(),
            "192.168.1.50".parse().unwrap(),
        ];
        let admin = |ip: &str| Solicitation {
            ip: ip.parse().unwrap(),
            device: "br-lan.1".into(),
            vlan: 1,
            probe: false,
        };
        assert_eq!(
            solicitations(
                mac,
                &networks,
                &BTreeSet::from([20]),
                &[],
                &leases,
                &reserved,
            ),
            vec![admin("192.168.1.50"), admin("192.168.1.51")]
        );
        assert_eq!(
            solicitations(mac, &networks, &BTreeSet::from([20]), &[], &[], &reserved),
            vec![admin("192.168.1.51"), admin("192.168.1.50")]
        );
    }

    #[test]
    fn an_untagged_entry_is_on_the_bare_bridge_profile() {
        let mut networks = profile_networks();
        let fdb = parse_bridge_fdb(
            "aa:bb:cc:dd:ee:02 dev phy0-ap0 master br-lan\n\
             aa:bb:cc:dd:ee:03 dev eth0 vlan 20 master br-lan\n",
        );
        let untagged = &fdb["AA:BB:CC:DD:EE:02"];
        assert!(untagged.vlans_on(&networks).is_empty());
        assert_eq!(
            fdb["AA:BB:CC:DD:EE:03"].vlans_on(&networks),
            BTreeSet::from([20])
        );
        networks[0].device = "br-lan".into();
        assert_eq!(untagged.vlans_on(&networks), BTreeSet::from([1]));
        assert_eq!(device_vlan(None, Some(untagged), None, &networks), Some(1));
    }
}
