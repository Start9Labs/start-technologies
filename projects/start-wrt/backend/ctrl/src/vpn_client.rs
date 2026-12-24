use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::Path;
use std::time::{Duration, Instant};

use clap::Parser;
use rpc_toolkit::{from_fn_async_local, HandlerExt, ParentHandler};
use serde::{Deserialize, Serialize};
use uciedit::openwrt::{
    FirewallRule, FirewallTarget, NetworkRoute, NetworkRoute6, NetworkRule, NetworkRule6,
};
use uciedit::{
    dump_all, parse_all, Arena, Config, Configs, Line, LineComment, Section, Token, TypedSection,
};

use crate::prelude::*;
use crate::profiles::{reload_system, upsert_named};
use crate::utils::{owns_named_section, DeserializeStdin, HandlerExtSerde};
use crate::vpn_server::{UciVpnServer, WgInterface};
use crate::wg::WgKey;
use crate::{CliContext, Error, ErrorKind, ServerContext};

/// VPN client metadata stored in /etc/config/startwrt
#[derive(Debug, TypedSection)]
#[uci(ty = "vpn_client")]
struct UciVpnClient {
    /// WireGuard interface name (e.g., "wg_proton")
    pub interface: String,
    /// Human-readable label
    pub label: String,
    /// "Internet" or another VPN's label (for chaining)
    pub target: String,
    #[uci(default)]
    pub admin_web: Option<bool>,
    #[uci(default)]
    pub admin_ssh: Option<bool>,
    /// The user's MTU. Unset follows `fitting_mtu`.
    #[uci(default)]
    pub mtu: Option<u16>,
    /// A chained VPN's server hostname, looked up through the VPN it connects via.
    #[uci(default)]
    pub server: Option<String>,
    /// Selects this VPN's chain mark and routing table. Kept once assigned.
    #[uci(default)]
    pub chain_id: Option<u8>,
}

impl UciVpnClient {
    // A saved MTU caps the path budget without raising it.
    fn mtu_within(&self, budget: u16) -> u16 {
        self.mtu.map_or(budget, |mtu| mtu.min(budget))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct OutboundVpn {
    pub id: String,
    pub label: String,
    pub target: String,
    pub enabled: bool,
    pub used_by: Vec<String>,
    /// True when the VPN's WireGuard interface has at least one IPv6 address;
    /// false means profiles routed through this VPN will have IPv6 disabled
    /// (per `outbound_supports_ipv6` in profiles.rs).
    pub supports_ipv6: bool,
    /// The MTU the user set. `None` uses `default_mtu`.
    pub mtu: Option<u16>,
    /// The largest MTU whose packets fit through what this VPN connects via.
    pub default_mtu: u16,
    /// Resolvers reached through the tunnel. Empty leaves profiles routed through
    /// this VPN on the system DNS servers, or on 1.1.1.1.
    pub dns: Vec<IpAddr>,
    pub status: OutboundVpnStatus,
    /// Seconds since the tunnel's latest handshake, measured on the router.
    /// `None` when it has never completed one.
    pub last_handshake_secs: Option<u64>,
    /// Private addresses behind the tunnel may reach the router's web interface.
    pub admin_web: bool,
    /// Private addresses behind the tunnel may reach the router's SSH server.
    pub admin_ssh: bool,
}
rpc_toolkit::reflect_ts!(OutboundVpn);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, visit_rs::VisitVariants)]
#[serde(rename_all = "kebab-case")]
pub enum OutboundVpnStatus {
    Disabled,
    /// A handshake completed within the session lifetime.
    Connected,
    /// Nothing has sent through the tunnel since its session lapsed.
    Idle,
    /// The router is sending through the tunnel and the server is not answering.
    NotResponding,
}
rpc_toolkit::reflect_ts!(OutboundVpnStatus);

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct OutboundVpnCreateRequest {
    pub label: String,
    pub target: String,
    /// Raw WireGuard .conf file contents
    pub config: String,
    /// Replaces the config's `DNS =` servers. Absent keeps them.
    #[serde(default)]
    pub dns: Option<Vec<IpAddr>>,
    #[serde(default)]
    pub admin_web: bool,
    #[serde(default)]
    pub admin_ssh: bool,
}
rpc_toolkit::reflect_ts!(OutboundVpnCreateRequest);

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct OutboundVpnCreateResponse {
    pub id: String,
}
rpc_toolkit::reflect_ts!(OutboundVpnCreateResponse);

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct OutboundVpnUpdateRequest {
    pub id: String,
    pub label: String,
    pub target: String,
    /// The user's MTU. `None` (or absent) uses `OutboundVpn::default_mtu`.
    #[serde(default)]
    pub mtu: Option<u16>,
    /// Replaces the resolvers reached through the tunnel. Absent keeps them.
    #[serde(default)]
    pub dns: Option<Vec<IpAddr>>,
    /// Absent keeps it.
    #[serde(default)]
    pub admin_web: Option<bool>,
    /// Absent keeps it.
    #[serde(default)]
    pub admin_ssh: Option<bool>,
}
rpc_toolkit::reflect_ts!(OutboundVpnUpdateRequest);

#[derive(Debug, Clone, Serialize, Deserialize, Parser, visit_rs::VisitFields)]
pub struct OutboundVpnDeleteRequest {
    #[clap(short, long)]
    pub id: String,
}
rpc_toolkit::reflect_ts!(OutboundVpnDeleteRequest);

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct OutboundVpnSetEnabledRequest {
    pub id: String,
    pub enabled: bool,
}
rpc_toolkit::reflect_ts!(OutboundVpnSetEnabledRequest);

// === Parsed WireGuard Config ===

#[derive(Debug)]
struct ParsedWgConfig {
    private_key: String,
    addresses: Vec<String>,
    dns: Vec<IpAddr>,
    mtu: Option<u16>,
    public_key: String,
    preshared_key: Option<String>,
    endpoint_host: Option<String>,
    endpoint_port: Option<String>,
    allowed_ips: Vec<String>,
    persistent_keepalive: Option<String>,
}

// === API Handler ===

pub fn vpn_client<C: rpc_toolkit::Context>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "list",
            from_fn_async_local(list)
                .with_display_serializable()
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "create",
            from_fn_async_local(create)
                .with_display_serializable()
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "update",
            from_fn_async_local(update)
                .with_display_serializable()
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "delete",
            from_fn_async_local(delete)
                .with_display_serializable()
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "set-enabled",
            from_fn_async_local(set_enabled)
                .with_display_serializable()
                .with_call_remote::<CliContext>(),
        )
}

// === Implementation ===

/// Restart a WireGuard interface (ifdown + ifup)
async fn restart_wireguard_interface(interface_name: &str) -> Result<(), Error> {
    let _ =
        crate::run_quiet_async(tokio::process::Command::new("ifdown").arg(interface_name)).await;

    let status = crate::run_quiet_async(tokio::process::Command::new("ifup").arg(interface_name))
        .await
        .map_err(|e| Error::new(eyre!("ifup {interface_name}: {e}"), ErrorKind::Network))?;
    if !status.success() {
        return Err(Error::new(
            eyre!(
                "ifup {interface_name} failed with exit code {:?}",
                status.code()
            ),
            ErrorKind::Network,
        ));
    }

    Ok(())
}

/// Find all VPN clients whose `target` matches a given label (for chain dependency checks).
fn get_vpn_dependents(cfgs: &Configs, label: &str) -> Vec<String> {
    cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|s| s.get::<UciVpnClient>().ok())
        .filter(|meta| meta.target == label)
        .map(|meta| meta.label.clone())
        .collect()
}

/// Get the set of VPN server interface names from startwrt config
fn get_vpn_server_interfaces(cfgs: &Configs) -> std::collections::BTreeSet<String> {
    cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|s| s.get::<UciVpnServer>().ok())
        .map(|meta| meta.interface.clone())
        .collect()
}

/// The WireGuard interface section named `name`, if it exists and is one.
fn wg_interface(cfgs: &Configs, name: &str) -> Option<WgInterface> {
    cfgs["network"]
        .sections
        .iter()
        .find(|s| s.name().as_deref() == Some(name))
        .and_then(|s| s.get::<WgInterface>().ok())
        .filter(|wg| wg.is_wireguard())
}

/// Reject a profile outbound that isn't a usable outbound VPN client.
///
/// `"wan"` (direct) always passes. Anything else must be an interface `list`
/// reports as `enabled`, so the RPC/CLI can't select an outbound the UI never
/// offers. Both failures blackhole the profile silently otherwise: an unknown
/// interface still gets a `vpn_<X>` zone and a policy route pointing at
/// nothing, and a disabled VPN's WireGuard interface never comes up.
///
/// A VPN server's interface fails the metadata lookup — servers carry
/// `vpn_server`, not `vpn_client` — and `create` keeps the two namespaces
/// disjoint via `InterfaceNameConflict`, so no separate check is needed.
///
/// Only the immediate hop is checked. `guard_target_enabled` and `set_enabled`
/// between them keep every link of a chain enabled, so an enabled interface
/// implies an enabled chain behind it — no walk needed here.
pub(crate) fn guard_outbound_available(cfgs: &Configs, outbound: &str) -> Result<(), Error> {
    if outbound == crate::profiles::DEFAULT_WAN_ZONE {
        return Ok(());
    }

    let meta = cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|s| s.get::<UciVpnClient>().ok())
        .find(|meta| meta.interface == outbound);
    let Some(meta) = meta else {
        return Err(Error::new(
            eyre!("no outbound VPN client named {outbound}"),
            ErrorKind::NotFound,
        ));
    };

    let Some(wg) = wg_interface(cfgs, outbound) else {
        return Err(Error::new(
            eyre!("outbound VPN '{}' has no WireGuard interface", meta.label),
            ErrorKind::NotFound,
        ));
    };
    if wg.disabled() {
        return Err(Error::new(
            eyre!(
                "outbound VPN '{}' is disabled — enable it before routing a profile through it",
                meta.label
            ),
            ErrorKind::VpnDisabled,
        ));
    }

    Ok(())
}

/// Compute which profiles use a given WireGuard interface as their outbound route.
/// Reads UciProfile sections directly from startwrt config.
fn get_used_by_profiles(cfgs: &Configs, wg_interface_name: &str) -> Vec<String> {
    #[derive(Debug, TypedSection)]
    #[uci(ty = "profile")]
    struct UciProfileOutbound {
        pub fullname: String,
        #[uci(default)]
        pub outbound: Option<String>,
    }

    cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|s| s.get::<UciProfileOutbound>().ok())
        .filter(|p| p.outbound.as_deref() == Some(wg_interface_name))
        .map(|p| p.fullname.clone())
        .collect()
}

/// Linux enforces IFNAMSIZ = 16 (15 chars + NUL). The "wg_" prefix takes 3,
/// leaving 12 for the sanitized label.
const MAX_INTERFACE_NAME_LEN: usize = 15;
const INTERFACE_PREFIX: &str = "wg_";
const MAX_LABEL_SANITIZED_LEN: usize = MAX_INTERFACE_NAME_LEN - INTERFACE_PREFIX.len(); // 12

/// Sanitize a label into a valid UCI / Linux interface name.
/// Returns an error if the sanitized label exceeds 12 characters.
fn sanitize_interface_name(label: &str) -> Result<String, Error> {
    let sanitized: String = label
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if sanitized.len() > MAX_LABEL_SANITIZED_LEN {
        return Err(Error::new(
            eyre!(
                "invalid label: '{}' produces a {}-char interface name, max is {}",
                label,
                INTERFACE_PREFIX.len() + sanitized.len(),
                MAX_INTERFACE_NAME_LEN
            ),
            ErrorKind::InvalidValue,
        ));
    }
    Ok(format!("{}{}", INTERFACE_PREFIX, sanitized))
}

/// Heuristic: does this text look like an OpenVPN config? Used purely to give a
/// precise "OpenVPN isn't supported" error instead of the generic "not a
/// WireGuard config" message. WireGuard .conf keys (PrivateKey, Address, DNS,
/// MTU, PublicKey, Endpoint, AllowedIPs, PresharedKey, PersistentKeepalive)
/// don't collide with any of these OpenVPN directives, so a hit is conclusive.
fn looks_like_openvpn(config: &str) -> bool {
    const MARKERS: &[&str] = &[
        "client",
        "remote ",
        "dev tun",
        "dev tap",
        "proto ",
        "ca ",
        "cert ",
        "tls-auth",
        "tls-crypt",
        "auth-user-pass",
        "cipher ",
        "persist-tun",
        "persist-key",
        "remote-cert-tls",
        "resolv-retry",
        "nobind",
        "<ca>",
        "<cert>",
        "<key>",
        "<tls-auth>",
        "<tls-crypt>",
    ];
    config.lines().any(|line| {
        let line = line.trim().to_lowercase();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            return false;
        }
        MARKERS
            .iter()
            .any(|m| line == m.trim_end() || line.starts_with(m))
    })
}

/// Parse a WireGuard .conf file into its components
fn parse_wireguard_config(config: &str) -> Result<ParsedWgConfig, Error> {
    let mut current_section = String::new();
    let mut saw_interface_header = false;
    let mut saw_peer_header = false;
    let mut private_key = String::new();
    let mut addresses = Vec::new();
    let mut dns = Vec::new();
    let mut mtu = None;
    let mut public_key = String::new();
    let mut preshared_key = None;
    let mut endpoint_host = None;
    let mut endpoint_port = None;
    let mut allowed_ips = Vec::new();
    let mut persistent_keepalive = None;

    for line in config.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let lower = line.to_lowercase();
        if lower == "[interface]" {
            current_section = "interface".into();
            saw_interface_header = true;
            continue;
        }
        if lower == "[peer]" {
            current_section = "peer".into();
            saw_peer_header = true;
            continue;
        }

        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().to_lowercase();
        let value = value.trim();

        match current_section.as_str() {
            "interface" => match key.as_str() {
                "privatekey" => private_key = value.to_string(),
                "address" => addresses = value.split(',').map(|s| s.trim().to_string()).collect(),
                // Non-address entries are wg-quick search domains.
                "dns" => {
                    dns = value
                        .split(',')
                        .filter_map(|s| s.trim().parse().ok())
                        .collect()
                }
                "mtu" => {
                    let parsed = value.parse::<u32>().map_err(|_| {
                        Error::new(
                            eyre!("Invalid MTU '{}': must be a number", value),
                            ErrorKind::InvalidValue,
                        )
                    })?;
                    validate_mtu(parsed)?;
                    mtu = Some(parsed as u16);
                }
                _ => {}
            },
            "peer" => match key.as_str() {
                "publickey" => public_key = value.to_string(),
                "presharedkey" => preshared_key = Some(value.to_string()),
                "endpoint" => {
                    let endpoint = value.trim();
                    if let Some(colon_idx) = endpoint.rfind(':') {
                        let host = &endpoint[..colon_idx];
                        let host = host
                            .strip_prefix('[')
                            .and_then(|h| h.strip_suffix(']'))
                            .unwrap_or(host);
                        endpoint_host = Some(host.to_string());
                        endpoint_port = Some(endpoint[colon_idx + 1..].to_string());
                    }
                }
                "allowedips" => {
                    allowed_ips = value.split(',').map(|s| s.trim().to_string()).collect()
                }
                "persistentkeepalive" => persistent_keepalive = Some(value.to_string()),
                _ => {}
            },
            _ => {}
        }
    }

    // Structural gate: a WireGuard .conf is an INI file with at least an
    // [Interface] section. Reject anything else here so OpenVPN (and other
    // non-WG formats) fail with a clear message instead of the misleading
    // "missing PrivateKey" error they would otherwise hit below — every line of
    // an OpenVPN file is silently skipped, leaving the keys empty.
    if !saw_interface_header {
        if looks_like_openvpn(config) {
            return Err(Error::new(eyre!("This looks like an OpenVPN configuration. Only WireGuard configs are supported."), ErrorKind::InvalidValue));
        }
        return Err(Error::new(
            eyre!("Not a WireGuard configuration: missing [Interface] section"),
            ErrorKind::InvalidValue,
        ));
    }
    if !saw_peer_header {
        return Err(Error::new(
            eyre!("WireGuard config missing [Peer] section"),
            ErrorKind::InvalidValue,
        ));
    }

    if private_key.is_empty() {
        return Err(Error::new(
            eyre!("WireGuard config missing PrivateKey in [Interface] section"),
            ErrorKind::InvalidValue,
        ));
    }
    if public_key.is_empty() {
        return Err(Error::new(
            eyre!("WireGuard config missing PublicKey in [Peer] section"),
            ErrorKind::InvalidValue,
        ));
    }

    // Validate WireGuard keys are valid base64-encoded 32-byte keys
    WgKey::try_from(private_key.as_str()).map_err(|_| {
        Error::new(
            eyre!("Invalid PrivateKey: must be a valid base64-encoded 32-byte key"),
            ErrorKind::InvalidValue,
        )
    })?;
    WgKey::try_from(public_key.as_str()).map_err(|_| {
        Error::new(
            eyre!("Invalid PublicKey: must be a valid base64-encoded 32-byte key"),
            ErrorKind::InvalidValue,
        )
    })?;
    if let Some(ref psk) = preshared_key {
        WgKey::try_from(psk.as_str()).map_err(|_| {
            Error::new(
                eyre!("Invalid PresharedKey: must be a valid base64-encoded 32-byte key"),
                ErrorKind::InvalidValue,
            )
        })?;
    }

    // Require an interface Address and a peer Endpoint. A WG config can parse
    // cleanly without these, but the resulting outbound tunnel would have no
    // local IP / nothing to connect to — a silent dead interface. Reject early.
    if addresses.is_empty() {
        return Err(Error::new(
            eyre!("WireGuard config missing Address in [Interface] section"),
            ErrorKind::InvalidValue,
        ));
    }
    if endpoint_host.is_none() {
        return Err(Error::new(
            eyre!("WireGuard config missing or invalid Endpoint in [Peer] section"),
            ErrorKind::InvalidValue,
        ));
    }

    // Validate endpoint_host: non-empty, no whitespace
    if let Some(ref host) = endpoint_host {
        if host.is_empty() || host.chars().any(|c| c.is_whitespace()) {
            return Err(Error::new(
                eyre!("Invalid Endpoint host: must be non-empty with no whitespace"),
                ErrorKind::InvalidValue,
            ));
        }
    }

    // Validate endpoint_port: must be a valid u16 in range 1-65535
    if let Some(ref port) = endpoint_port {
        let p = port.parse::<u16>().map_err(|_| {
            Error::new(
                eyre!(
                    "Invalid Endpoint port '{}': must be a valid port number (1-65535)",
                    port
                ),
                ErrorKind::InvalidValue,
            )
        })?;
        if p == 0 {
            return Err(Error::new(
                eyre!("Invalid Endpoint port '0': must be 1-65535"),
                ErrorKind::InvalidValue,
            ));
        }
    }

    // Validate persistent_keepalive: must be a valid u16
    if let Some(ref ka) = persistent_keepalive {
        ka.parse::<u16>().map_err(|_| {
            Error::new(
                eyre!(
                    "Invalid PersistentKeepalive '{}': must be a number (0-65535)",
                    ka
                ),
                ErrorKind::InvalidValue,
            )
        })?;
    }

    // Validate allowed_ips: each entry must be a valid CIDR
    for ip_str in &allowed_ips {
        validate_cidr(ip_str)?;
    }

    Ok(ParsedWgConfig {
        private_key,
        addresses,
        dns,
        mtu,
        public_key,
        preshared_key,
        endpoint_host,
        endpoint_port,
        allowed_ips,
        persistent_keepalive,
    })
}

/// Validate a CIDR notation string (e.g., "10.0.0.0/24" or "0.0.0.0/0")
fn validate_cidr(cidr: &str) -> Result<(), Error> {
    let Some((ip_part, prefix_part)) = cidr.split_once('/') else {
        return Err(Error::new(
            eyre!(
                "Invalid AllowedIPs entry '{}': expected CIDR notation (e.g., 0.0.0.0/0)",
                cidr
            ),
            ErrorKind::InvalidValue,
        ));
    };
    ip_part.parse::<IpAddr>().map_err(|_| {
        Error::new(
            eyre!("Invalid AllowedIPs entry '{}': invalid IP address", cidr),
            ErrorKind::InvalidValue,
        )
    })?;
    let prefix: u8 = prefix_part.parse().map_err(|_| {
        Error::new(
            eyre!("Invalid AllowedIPs entry '{}': invalid prefix length", cidr),
            ErrorKind::InvalidValue,
        )
    })?;
    let max_prefix = if ip_part.contains(':') { 128 } else { 32 };
    if prefix > max_prefix {
        return Err(Error::new(
            eyre!(
                "Invalid AllowedIPs entry '{}': prefix length exceeds maximum ({})",
                cidr,
                max_prefix
            ),
            ErrorKind::InvalidValue,
        ));
    }
    Ok(())
}

/// WireGuard interface MTU bounds. The lower bound is the IPv6 minimum link
/// MTU (the tunnel may carry IPv6, so the interface must be ≥ 1280); the upper
/// bound is standard Ethernet. 1280 is the universal safe value for flaky or
/// obfuscated (e.g. :443) endpoints whose path can't carry the 1420 default.
const MIN_WG_MTU: u32 = 1280;
const MAX_WG_MTU: u32 = 1500;

/// Validate an MTU is within the supported range for a WireGuard tunnel.
/// Takes a `u32` so out-of-range numbers (e.g. 70000) report the range error
/// rather than overflowing a `u16` parse into a misleading "not a number".
fn validate_mtu(mtu: u32) -> Result<(), Error> {
    if !(MIN_WG_MTU..=MAX_WG_MTU).contains(&mtu) {
        return Err(Error::new(
            eyre!("Invalid MTU {mtu}: must be between {MIN_WG_MTU} and {MAX_WG_MTU}"),
            ErrorKind::InvalidValue,
        ));
    }
    Ok(())
}

/// Validate a label is non-empty and safe for UCI
fn validate_label(label: &str) -> Result<(), Error> {
    let trimmed = label.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c < '\x20') {
        return Err(Error::new(
            eyre!("invalid label: {label}"),
            ErrorKind::InvalidValue,
        ));
    }
    Ok(())
}

/// Validate that `target` exists and wouldn't create a routing cycle.
/// `self_label` is the label of the VPN being created/updated.
fn validate_target(cfgs: &Configs, target: &str, self_label: &str) -> Result<(), Error> {
    if target == "Internet" {
        return Ok(());
    }

    // Build label → target map from all VPN client entries
    let clients: Vec<UciVpnClient> = cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|s| s.get::<UciVpnClient>().ok())
        .collect();

    let label_to_target: std::collections::HashMap<&str, &str> = clients
        .iter()
        .map(|c| (c.label.as_str(), c.target.as_str()))
        .collect();

    // Check that target exists as a label
    if !label_to_target.contains_key(target) {
        return Err(Error::new(
            eyre!("invalid target: {target}"),
            ErrorKind::InvalidValue,
        ));
    }

    // Walk the chain from target, checking for cycles back to self_label
    let mut visited = vec![self_label.to_string()];
    let mut current = target;
    loop {
        if current == self_label {
            return Err(Error::new(
                eyre!(
                    "VPN chain cycle detected for '{}': {:?}",
                    self_label,
                    visited
                ),
                ErrorKind::VpnChainCycle,
            ));
        }
        if current == "Internet" {
            return Ok(());
        }
        // Bound the walk. Reaching `self_label` is the cycle this call is
        // guarding against, but a cycle among *other* labels would spin here
        // forever. Every edge is written through this function, so that can
        // only come from a hand-edited /etc/config/startwrt — which must not
        // hang the RPC thread.
        if visited.iter().any(|v| v == current) {
            return Err(Error::new(
                eyre!("VPN chain cycle detected at '{}': {:?}", current, visited),
                ErrorKind::VpnChainCycle,
            ));
        }
        visited.push(current.to_string());
        match label_to_target.get(current) {
            Some(next) => current = next,
            None => return Ok(()), // target chain ends at unknown label
        }
    }
}

/// Reject chaining onto a VPN that is disabled.
///
/// `"Internet"` always passes; an unknown label falls through to
/// `validate_target`'s `InvalidValue`. A disabled interface never comes up, so
/// its chain table holds only the `unreachable` defaults and a VPN chained
/// through it could never connect.
///
/// `set_enabled` holds the other half of this invariant, refusing to disable a
/// VPN that something already chains through. Together they let
/// `guard_outbound_available` check only the profile's immediate hop.
fn guard_target_enabled(cfgs: &Configs, target: &str) -> Result<(), Error> {
    if target == "Internet" {
        return Ok(());
    }

    let target_iface = cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|s| s.get::<UciVpnClient>().ok())
        .find(|meta| meta.label == target)
        .map(|meta| meta.interface);

    let Some(target_iface) = target_iface else {
        return Ok(());
    };

    if wg_interface(cfgs, &target_iface).is_some_and(|wg| wg.disabled()) {
        return Err(Error::new(
            eyre!("target VPN '{target}' is disabled — enable it before chaining through it"),
            ErrorKind::VpnDisabled,
        ));
    }

    Ok(())
}

/// List all outbound VPN clients
#[instrument(skip_all)]
pub async fn list(_ctx: ServerContext) -> Result<Vec<OutboundVpn>, Error> {
    let arena = Arena::new();
    let cfgs = parse_all("/etc/config", &arena, &["network", "startwrt"]).await?;

    let server_interfaces = get_vpn_server_interfaces(&cfgs);

    let mut clients: Vec<OutboundVpn> = cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|section| section.get::<UciVpnClient>().ok())
        .filter_map(|meta| {
            // Find the WireGuard interface in network config
            let wg_iface = cfgs["network"]
                .sections
                .iter()
                .find(|s| s.name().as_deref() == Some(meta.interface.as_str()))
                .and_then(|s| s.get::<WgInterface>().ok())
                .filter(|wg| wg.is_wireguard())?;

            // Skip interfaces that are VPN servers
            if server_interfaces.contains(&meta.interface) {
                return None;
            }

            let enabled = !wg_iface.disabled();
            let supports_ipv6 = wg_iface.addresses.iter().any(|a| a.contains(':'));
            let used_by = get_used_by_profiles(&cfgs, &meta.interface);
            let dns = crate::dns::vpn_dns_servers(&cfgs, &meta.interface)
                .iter()
                .filter_map(|s| s.parse().ok())
                .collect();

            Some(OutboundVpn {
                id: meta.interface.clone(),
                label: meta.label.clone(),
                target: meta.target.clone(),
                enabled,
                used_by,
                supports_ipv6,
                mtu: meta.mtu,
                default_mtu: default_mtu(&cfgs, &meta.interface),
                dns,
                status: OutboundVpnStatus::Disabled,
                last_handshake_secs: None,
                admin_web: meta.admin_web == Some(true),
                admin_ssh: meta.admin_ssh == Some(true),
            })
        })
        .collect();

    fill_tunnel_status(&mut clients).await;

    Ok(clients)
}

/// How long a send seen after the session lapsed counts as an unanswered handshake.
const ATTEMPT_WINDOW_SECS: u64 = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TxSample {
    tx_bytes: u64,
    at: u64,
    attempt_at: Option<u64>,
}

static TX_SAMPLES: std::sync::Mutex<std::collections::BTreeMap<String, TxSample>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TunnelStats {
    latest_handshake: u64,
    rx_bytes: u64,
    tx_bytes: u64,
}

impl TunnelStats {
    /// `None` when no peer has an endpoint to send to.
    fn from_peers(peers: &[crate::wg::WgPeerStats]) -> Option<Self> {
        let mut peers = peers.iter().filter(|p| p.endpoint.is_some()).peekable();
        peers.peek()?;
        Some(peers.fold(
            TunnelStats {
                latest_handshake: 0,
                rx_bytes: 0,
                tx_bytes: 0,
            },
            |acc, p| TunnelStats {
                latest_handshake: acc.latest_handshake.max(p.latest_handshake),
                rx_bytes: acc.rx_bytes + p.rx_bytes,
                tx_bytes: acc.tx_bytes + p.tx_bytes,
            },
        ))
    }
}

fn tunnel_status(
    stats: Option<&TunnelStats>,
    prev: Option<TxSample>,
    now: u64,
) -> (OutboundVpnStatus, Option<TxSample>) {
    let Some(stats) = stats else {
        return (OutboundVpnStatus::NotResponding, None);
    };
    let lapsed_at = stats.latest_handshake + crate::wg::REJECT_AFTER_SECS;
    let attempt_at = match prev {
        Some(p) if stats.tx_bytes > p.tx_bytes && p.at >= lapsed_at => Some(now),
        Some(p) if stats.tx_bytes >= p.tx_bytes => p.attempt_at.filter(|t| *t >= lapsed_at),
        _ => None,
    };
    let status = if now < lapsed_at {
        OutboundVpnStatus::Connected
    } else if stats.rx_bytes == 0 && stats.tx_bytes > crate::wg::HANDSHAKE_INITIATION_BYTES {
        OutboundVpnStatus::NotResponding
    } else if attempt_at.is_some_and(|t| now.saturating_sub(t) < ATTEMPT_WINDOW_SECS) {
        OutboundVpnStatus::NotResponding
    } else {
        OutboundVpnStatus::Idle
    };
    let sample = TxSample {
        tx_bytes: stats.tx_bytes,
        at: now,
        attempt_at,
    };
    (status, Some(sample))
}

async fn fill_tunnel_status(clients: &mut [OutboundVpn]) {
    let dumps = futures::future::join_all(clients.iter().map(|c| async move {
        if c.enabled {
            crate::wg::show_dump(&c.id).await
        } else {
            None
        }
    }))
    .await;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());

    let mut samples = TX_SAMPLES.lock().unwrap();
    for (client, peers) in clients.iter_mut().zip(dumps) {
        if !client.enabled {
            samples.remove(&client.id);
            continue;
        }
        let stats = peers.as_deref().and_then(TunnelStats::from_peers);
        let (status, sample) = tunnel_status(stats.as_ref(), samples.get(&client.id).copied(), now);
        client.status = status;
        client.last_handshake_secs = stats
            .filter(|s| s.latest_handshake > 0)
            .map(|s| now.saturating_sub(s.latest_handshake));
        match sample {
            Some(sample) => samples.insert(client.id.clone(), sample),
            None => samples.remove(&client.id),
        };
    }
    samples.retain(|id, _| clients.iter().any(|c| c.id == *id));
}

/// Create a new outbound VPN client from a WireGuard .conf file
#[instrument(skip_all)]
pub async fn create(
    _ctx: ServerContext,
    DeserializeStdin(req): DeserializeStdin<OutboundVpnCreateRequest>,
) -> Result<OutboundVpnCreateResponse, Error> {
    validate_label(&req.label)?;

    let mut parsed = parse_wireguard_config(&req.config)?;
    if let Some(dns) = req.dns {
        parsed.dns = dns;
    }
    let interface_name = sanitize_interface_name(&req.label)?;
    let boot_id = crate::boot::id().await?;

    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs =
            parse_all("/etc/config", &arena, &["network", "startwrt", "firewall"]).await?;

        // Check for interface name conflict
        let name_conflict = cfgs["network"]
            .sections
            .iter()
            .any(|s| s.name().as_deref() == Some(interface_name.as_str()));
        if name_conflict {
            return Err(Error::new(
                eyre!("interface name conflict: {interface_name}"),
                ErrorKind::InterfaceNameConflict,
            ));
        }

        // Check for duplicate label
        let label_conflict = cfgs["startwrt"]
            .sections
            .iter()
            .filter_map(|s| s.get::<UciVpnClient>().ok())
            .any(|meta| meta.label == req.label);
        if label_conflict {
            return Err(Error::new(
                eyre!("invalid label: {} (duplicate)", req.label),
                ErrorKind::InvalidValue,
            ));
        }

        validate_target(&cfgs, &req.target, &req.label)?;
        guard_target_enabled(&cfgs, &req.target)?;
        let below_min = vpns_below_min_mtu(&cfgs);

        // Create the WireGuard interface section
        create_wg_client_interface(&mut cfgs, &interface_name, &parsed, &arena)?;

        // Create the peer section
        create_wg_client_peer(&mut cfgs, &interface_name, &parsed, &arena)?;

        // Create vpn_client metadata in startwrt
        let meta = UciVpnClient {
            interface: interface_name.clone(),
            label: req.label.clone(),
            target: req.target.clone(),
            admin_web: req.admin_web.then_some(true),
            admin_ssh: req.admin_ssh.then_some(true),
            mtu: None,
            server: None,
            chain_id: None,
        };
        cfgs["startwrt"].append(&meta, Some(&interface_name))?;

        place_server_name(&mut cfgs, &interface_name, &arena)?;
        if let Some(addr) = resolve_server(&cfgs, &interface_name).await? {
            set_peer_endpoint_host(&mut cfgs, &interface_name, Some(&addr.to_string()), &arena);
        }
        guard_chain_hop(&cfgs, &interface_name)?;
        // A config's MTU is kept only below what fits.
        if let Some(mtu) = parsed
            .mtu
            .filter(|mtu| *mtu < fitting_mtu(&cfgs, &interface_name))
        {
            set_client_mtu(&mut cfgs, &interface_name, Some(mtu))?;
        }
        guard_mtus_fit(&cfgs, &below_min)?;
        apply_vpn_mtus(&mut cfgs, &arena);

        rewrite_vpn_chain_routes(&mut cfgs, &boot_id)?;
        rewrite_vpn_admin_access(&mut cfgs)?;

        match dump_all("/etc/config", cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                crate::activity::log(
                    "vpn-client",
                    "created",
                    false,
                    &format!("Failed to create outbound VPN '{}'", req.label),
                    Some(&err.to_string()),
                );
                return Err(err.into());
            }
            Ok(()) => {
                restart_wireguard_interface(&interface_name).await?;
                reload_system().await?;
                crate::activity::log(
                    "vpn-client",
                    "created",
                    true,
                    &format!("Created outbound VPN '{}'", req.label),
                    None,
                );
                return Ok(OutboundVpnCreateResponse { id: interface_name });
            }
        }
    }
}

/// Update label and target for an existing VPN client
#[instrument(skip_all)]
pub async fn update(
    _ctx: ServerContext,
    DeserializeStdin(req): DeserializeStdin<OutboundVpnUpdateRequest>,
) -> Result<(), Error> {
    validate_label(&req.label)?;
    if let Some(mtu) = req.mtu {
        validate_mtu(mtu.into())?;
    }
    let boot_id = crate::boot::id().await?;

    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(
            "/etc/config",
            &arena,
            &["network", "startwrt", "firewall", "dhcp"],
        )
        .await?;

        let below_min = vpns_below_min_mtu(&cfgs);
        let old_target = update_client_metadata(&mut cfgs, &req)?;
        // Only on an actual retarget, mirroring the subnet check: a
        // no-op edit (label, MTU) must not be blocked by a broken chain that
        // already exists in the stored config — otherwise a router that
        // already chains onto a disabled VPN becomes uneditable.
        let retargeted = req.target != old_target;
        if retargeted {
            guard_target_enabled(&cfgs, &req.target)?;
            place_server_name(&mut cfgs, &req.id, &arena)?;
            if let Some(addr) = resolve_server(&cfgs, &req.id).await? {
                set_peer_endpoint_host(&mut cfgs, &req.id, Some(&addr.to_string()), &arena);
            }
            guard_chain_hop(&cfgs, &req.id)?;
        }

        set_client_mtu(&mut cfgs, &req.id, req.mtu)?;
        guard_mtus_fit(&cfgs, &below_min)?;
        let mut restart = apply_vpn_mtus(&mut cfgs, &arena);
        if retargeted && !restart.contains(&req.id) {
            restart.push(req.id.clone());
        }
        for iface in rewrite_vpn_chain_routes(&mut cfgs, &boot_id)? {
            if !restart.contains(&iface) {
                restart.push(iface);
            }
        }
        restart.retain(|iface| wg_interface(&cfgs, iface).is_some_and(|wg| !wg.disabled()));
        let dns_changed = match &req.dns {
            Some(dns) => set_interface_dns(&mut cfgs, &req.id, dns, &arena),
            None => false,
        };
        if dns_changed {
            crate::profiles::rewrite_all_dns_forwarding(&mut cfgs)?;
        }

        rewrite_vpn_admin_access(&mut cfgs)?;

        match dump_all("/etc/config", cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                crate::activity::log(
                    "vpn-client",
                    "updated",
                    false,
                    &format!("Failed to update outbound VPN '{}'", req.label),
                    Some(&err.to_string()),
                );
                return Err(err.into());
            }
            Ok(()) => {
                // MTUs and endpoints take effect on interface bring-up.
                for interface in &restart {
                    restart_wireguard_interface(interface).await?;
                }
                if dns_changed {
                    crate::dns::heal_smartdns_conf("/etc/config").await?;
                }
                reload_system().await?;
                crate::activity::log(
                    "vpn-client",
                    "updated",
                    true,
                    &format!("Updated outbound VPN '{}'", req.label),
                    None,
                );
                return Ok(());
            }
        }
    }
}

/// Returns the previous target. A rename also updates dependent VPNs' targets.
fn update_client_metadata(
    cfgs: &mut Configs,
    req: &OutboundVpnUpdateRequest,
) -> Result<String, Error> {
    let (id, label, target) = (req.id.as_str(), req.label.as_str(), req.target.as_str());
    let label_conflict = cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|s| s.get::<UciVpnClient>().ok())
        .any(|m| m.label == label && m.interface != id);
    if label_conflict {
        return Err(Error::new(
            eyre!("invalid label: {label} (duplicate)"),
            ErrorKind::InvalidValue,
        ));
    }

    let mut previous = None;
    for section in &mut cfgs["startwrt"].sections {
        let Ok(mut meta) = section.get::<UciVpnClient>() else {
            continue;
        };
        if meta.interface != id {
            continue;
        }
        previous = Some((meta.label.clone(), meta.target.clone()));
        meta.label = label.to_string();
        meta.target = target.to_string();
        meta.admin_web = req.admin_web.or(meta.admin_web).filter(|on| *on);
        meta.admin_ssh = req.admin_ssh.or(meta.admin_ssh).filter(|on| *on);
        section.set(&meta)?;
        break;
    }
    let Some((old_label, old_target)) = previous else {
        return Err(Error::new(
            eyre!("VPN client {id} not found"),
            ErrorKind::NotFound,
        ));
    };

    if old_label != label {
        for section in &mut cfgs["startwrt"].sections {
            let Ok(mut meta) = section.get::<UciVpnClient>() else {
                continue;
            };
            if meta.target == old_label {
                meta.target = label.to_string();
                section.set(&meta)?;
            }
        }
    }

    // After the rename: a chain walked through the old label would end there.
    validate_target(cfgs, target, label)?;

    Ok(old_target)
}

/// Delete an outbound VPN client
#[instrument(skip_all)]
pub async fn delete(ctx: ServerContext, args: OutboundVpnDeleteRequest) -> Result<(), Error> {
    let interface_name = &args.id;
    let boot_id = crate::boot::id().await?;

    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(
            "/etc/config",
            &arena,
            &["network", "startwrt", "firewall", "dhcp"],
        )
        .await?;

        let client = client_by_interface(&cfgs, interface_name).ok_or_else(|| {
            Error::new(
                eyre!("VPN client {} not found", interface_name),
                ErrorKind::NotFound,
            )
        })?;
        let this_label = &client.label;
        let dependents = get_vpn_dependents(&cfgs, this_label);
        if !dependents.is_empty() {
            return Err(Error::new(
                eyre!("VPN '{}' has dependents: {:?}", this_label, dependents),
                ErrorKind::VpnHasDependents,
            ));
        }

        // Find profiles that reference this VPN and reset them to WAN
        let affected_profiles = reset_profiles_using_vpn(&mut cfgs, interface_name);

        // Reset profiles need their WAN firewall forwarding rebuilt too.
        for (profile_interface, _vlan_tag, _gateway_ip) in &affected_profiles {
            crate::profiles::reapply_profile_config(
                &ctx,
                &mut cfgs,
                crate::profiles::ProfileIdOpt {
                    fullname: None,
                    interface: Some(profile_interface.clone()),
                    vlan_tag: None,
                },
            )?;
        }

        // Remove the WireGuard interface
        cfgs["network"].sections.retain(|section| {
            if section.name().as_deref() == Some(interface_name.as_str()) {
                if let Ok(iface) = section.get::<WgInterface>() {
                    if iface.is_wireguard() {
                        return false;
                    }
                }
            }
            true
        });

        // Remove peers (sections of type wireguard_<interface_name>)
        let peer_type = format!("wireguard_{}", interface_name);
        cfgs["network"]
            .sections
            .retain(|section| section.ty() != peer_type);

        retire_vpn_client(&mut cfgs, &client, &boot_id)?;

        // Rebuild cross-subnet routes (affected profiles switched to WAN)
        crate::profiles::sync_cross_subnet_routes(&mut cfgs)?;
        // Recompute the /32 peer overrides alongside the /24 cross routes so
        // tables left by removed/reset profiles don't retain stale vxr_ entries.
        crate::vpn_server::sync_vpn_peer_cross_routes(&mut cfgs)?;

        rewrite_vpn_chain_routes(&mut cfgs, &boot_id)?;
        rewrite_vpn_admin_access(&mut cfgs)?;

        match dump_all("/etc/config", cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                crate::activity::log(
                    "vpn-client",
                    "deleted",
                    false,
                    &format!("Failed to delete outbound VPN '{}'", this_label),
                    Some(&err.to_string()),
                );
                return Err(err.into());
            }
            Ok(()) => {
                crate::dns::heal_smartdns_conf("/etc/config").await?;
                // network reload will see the WG interface is gone from config
                // and tear it down atomically — no separate ifdown needed.
                reload_system().await?;
                crate::activity::log(
                    "vpn-client",
                    "deleted",
                    true,
                    &format!("Deleted outbound VPN '{}'", this_label),
                    None,
                );
                return Ok(());
            }
        }
    }
}

/// Reset profiles that use the given VPN interface back to "wan".
/// Returns `(interface, vlan_tag, gateway_ip)` tuples for each modified profile.
fn reset_profiles_using_vpn(
    cfgs: &mut Configs,
    vpn_interface: &str,
) -> Vec<(String, u16, std::net::Ipv4Addr)> {
    #[derive(Debug, TypedSection)]
    #[uci(ty = "profile")]
    struct UciProfileReset {
        pub fullname: String,
        pub interface: String,
        pub vlan_tag: u16,
        #[uci(default)]
        pub outbound: Option<String>,
    }

    // Pre-read gateway IPs from network config
    let gateway_ips: std::collections::HashMap<String, std::net::Ipv4Addr> = cfgs["network"]
        .sections
        .iter()
        .filter_map(|s| {
            let name = s.name()?.to_string();
            let ni = s.get::<uciedit::openwrt::NetworkInterface>().ok()?;
            let ip = ni.ipv4()?;
            Some((name, ip))
        })
        .collect();

    let mut affected = Vec::new();
    for section in &mut cfgs["startwrt"].sections {
        let Ok(mut profile) = section.get::<UciProfileReset>() else {
            continue;
        };
        if profile.outbound.as_deref() == Some(vpn_interface) {
            let gateway_ip = gateway_ips
                .get(&profile.interface)
                .copied()
                .unwrap_or(std::net::Ipv4Addr::UNSPECIFIED);
            affected.push((profile.interface.clone(), profile.vlan_tag, gateway_ip));
            profile.outbound = Some("wan".to_string());
            let _ = section.set(&profile);
        }
    }
    affected
}

/// Enable or disable an outbound VPN client
#[instrument(skip_all)]
pub async fn set_enabled(
    ctx: ServerContext,
    DeserializeStdin(req): DeserializeStdin<OutboundVpnSetEnabledRequest>,
) -> Result<(), Error> {
    let interface_name = &req.id;
    let boot_id = crate::boot::id().await?;

    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(
            "/etc/config",
            &arena,
            &["network", "startwrt", "firewall", "dhcp"],
        )
        .await?;

        // Verify the VPN client exists in metadata and get its label
        let this_meta = cfgs["startwrt"]
            .sections
            .iter()
            .filter_map(|s| s.get::<UciVpnClient>().ok())
            .find(|meta| meta.interface == *interface_name);
        let Some(this_meta) = this_meta else {
            return Err(Error::new(
                eyre!("VPN client {} not found", interface_name),
                ErrorKind::NotFound,
            ));
        };
        let vpn_label = this_meta.label.clone();

        // Block disabling if other VPNs chain through this one
        if !req.enabled {
            let dependents = get_vpn_dependents(&cfgs, &this_meta.label);
            if !dependents.is_empty() {
                return Err(Error::new(
                    eyre!("VPN '{}' has dependents: {:?}", this_meta.label, dependents),
                    ErrorKind::VpnHasDependents,
                ));
            }
        }

        if !req.enabled {
            let affected_profiles = reset_profiles_using_vpn(&mut cfgs, interface_name);
            for (profile_interface, _vlan_tag, _gateway_ip) in &affected_profiles {
                crate::profiles::reapply_profile_config(
                    &ctx,
                    &mut cfgs,
                    crate::profiles::ProfileIdOpt {
                        fullname: None,
                        interface: Some(profile_interface.clone()),
                        vlan_tag: None,
                    },
                )?;
            }
            crate::profiles::cleanup_orphaned_vpn_zones(&mut cfgs);
        }

        // Find and update the WireGuard interface disabled state
        let mut found = false;
        for section in &mut cfgs["network"].sections {
            if section.name().as_deref() != Some(interface_name.as_str()) {
                continue;
            }
            let Ok(iface) = section.get::<WgInterface>() else {
                continue;
            };
            if !iface.is_wireguard() {
                continue;
            }

            // Toggle the disabled option
            set_disabled_option(section, !req.enabled, &arena);
            found = true;
            break;
        }

        if !found {
            return Err(Error::new(
                eyre!("WireGuard interface {} not found", interface_name),
                ErrorKind::NotFound,
            ));
        }

        // Rebuild cross-subnet routes (profile routing may have changed)
        crate::profiles::sync_cross_subnet_routes(&mut cfgs)?;
        // Recompute the /32 peer overrides alongside the /24 cross routes so
        // tables left by removed/reset profiles don't retain stale vxr_ entries.
        crate::vpn_server::sync_vpn_peer_cross_routes(&mut cfgs)?;

        rewrite_vpn_chain_routes(&mut cfgs, &boot_id)?;

        match dump_all("/etc/config", cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                let action = if req.enabled { "enabled" } else { "disabled" };
                crate::activity::log(
                    "vpn-client",
                    action,
                    false,
                    &format!(
                        "Failed to {} outbound VPN '{}'",
                        if req.enabled { "enable" } else { "disable" },
                        vpn_label
                    ),
                    Some(&err.to_string()),
                );
                return Err(err.into());
            }
            Ok(()) => {
                if req.enabled {
                    restart_wireguard_interface(interface_name).await?;
                } else {
                    let _ = crate::run_quiet_async(
                        tokio::process::Command::new("ifdown").arg(interface_name),
                    )
                    .await;
                    crate::dns::heal_smartdns_conf("/etc/config").await?;
                }
                reload_system().await?;
                let action = if req.enabled { "enabled" } else { "disabled" };
                crate::activity::log(
                    "vpn-client",
                    action,
                    true,
                    &format!(
                        "{} outbound VPN '{}'",
                        if req.enabled { "Enabled" } else { "Disabled" },
                        vpn_label
                    ),
                    None,
                );
                return Ok(());
            }
        }
    }
}

const ADMIN_RULE_PREFIX: &str = "startwrt_vpn_admin_";
const ADMIN_ROUTE_PREFIX: &str = "vpn_admin_";
const ADMIN_NETWORK_SECTIONS: [(&str, &str); 4] = [
    (NetworkRule::TY, ADMIN_ROUTE_PREFIX),
    (NetworkRule6::TY, ADMIN_ROUTE_PREFIX),
    (NetworkRoute::TY, ADMIN_ROUTE_PREFIX),
    (NetworkRoute6::TY, ADMIN_ROUTE_PREFIX),
];
const MAIN_TABLE: u32 = 254;
const PRIVATE_V4: &str = "10.0.0.0/8 172.16.0.0/12 192.168.0.0/16";
const PRIVATE_V6: &str = "fc00::/7";
const WEB_PORTS: &str = "443 80";
const SSH_PORTS: &str = "22";

fn vpn_admin_clients<'a, 'config>(
    cfgs: &'a Configs<'config>,
) -> impl Iterator<Item = (UciVpnClient, String)> + use<'a, 'config> {
    cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|s| s.get::<UciVpnClient>().ok())
        .filter_map(|meta| {
            let ports = [(meta.admin_web, WEB_PORTS), (meta.admin_ssh, SSH_PORTS)]
                .into_iter()
                .filter_map(|(on, ports)| (on == Some(true)).then_some(ports))
                .collect::<Vec<_>>()
                .join(" ");
            (!ports.is_empty()).then_some((meta, ports))
        })
}

pub(crate) fn vpn_admin_interfaces(cfgs: &Configs) -> Vec<String> {
    vpn_admin_clients(cfgs)
        .map(|(meta, _)| meta.interface)
        .collect()
}

/// Withdraws effective access without discarding the saved opt-in.
fn clear_vpn_admin_access(cfgs: &mut Configs) -> bool {
    let firewall = &mut cfgs["firewall"].sections;
    let n_rules = firewall.len();
    firewall.retain(|s| !owns_named_section(s, &[(FirewallRule::TY, ADMIN_RULE_PREFIX)]));
    let rules_changed = firewall.len() != n_rules;
    let network = &mut cfgs["network"].sections;
    let n_routes = network.len();
    network.retain(|s| !owns_named_section(s, &ADMIN_NETWORK_SECTIONS));
    rules_changed || network.len() != n_routes
}

pub(crate) async fn withdraw_vpn_admin_access(uci_root: &Path) -> Result<bool, Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root, &arena, &["network", "firewall"]).await?;
    if !clear_vpn_admin_access(&mut cfgs) {
        return Ok(false);
    }
    dump_all(uci_root, cfgs).await?;
    Ok(true)
}

pub(crate) async fn restore_vpn_admin_access(uci_root: &Path) -> Result<bool, Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root, &arena, &["network", "startwrt", "firewall"]).await?;
    if vpn_admin_clients(&cfgs).next().is_none() {
        return Ok(false);
    }
    let before = [cfgs["network"].dump_str(), cfgs["firewall"].dump_str()];
    rewrite_vpn_admin_access(&mut cfgs)?;
    if [cfgs["network"].dump_str(), cfgs["firewall"].dump_str()] == before {
        return Ok(false);
    }
    dump_all(uci_root, cfgs).await?;
    Ok(true)
}

/// A reply source address must identify one opted-in tunnel, even when disabled.
fn rewrite_vpn_admin_access(cfgs: &mut Configs) -> Result<(), Error> {
    clear_vpn_admin_access(cfgs);

    let clients: Vec<_> = vpn_admin_clients(cfgs).collect();
    let mut reply_sources = BTreeMap::new();
    for (meta, ports) in clients {
        let wg = meta.interface;
        let Some(iface) = wg_interface(cfgs, &wg) else {
            continue;
        };
        let table = meta
            .chain_id
            .map(chain_table)
            .ok_or_else(|| Error::other(format!("{wg} has no VPN routing table")))?;
        let addrs: BTreeSet<IpAddr> = iface
            .addresses
            .iter()
            .filter_map(|address| address.split('/').next()?.parse().ok())
            .collect();
        for &addr in &addrs {
            if let Some(other) = reply_sources.insert(addr, wg.clone()) {
                return Err(Error::new(
                    eyre!(
                        "{wg} and {other} both use {addr}; router access needs unique tunnel addresses"
                    ),
                    ErrorKind::InvalidValue,
                ));
            }
        }

        let zone = crate::profiles::ensure_vpn_outbound_zone(cfgs, &wg)?;
        append_admin_input_rules(&mut cfgs["firewall"], &wg, &zone, &ports, &addrs)?;
        append_admin_reply_routes(&mut cfgs["network"], &wg, table, &addrs)?;
    }
    crate::profiles::cleanup_orphaned_vpn_zones(cfgs);
    Ok(())
}

fn append_admin_input_rules(
    firewall: &mut Config<'_>,
    wg: &str,
    zone: &str,
    ports: &str,
    addrs: &BTreeSet<IpAddr>,
) -> Result<(), Error> {
    for (ipv4, family, sources) in [(true, "ipv4", PRIVATE_V4), (false, "ipv6", PRIVATE_V6)] {
        let destinations = addrs
            .iter()
            .filter(|addr| addr.is_ipv4() == ipv4)
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" ");
        if destinations.is_empty() {
            continue;
        }
        let name = format!("{ADMIN_RULE_PREFIX}{wg}_{family}");
        upsert_named(
            firewall,
            &name,
            &FirewallRule {
                name: name.clone(),
                src: zone.to_string(),
                device: Some(wg.to_string()),
                src_ip: Some(sources.to_string()),
                dest_ip: Some(destinations),
                dest_port: Some(ports.to_string()),
                proto: vec!["tcp".to_string()],
                target: FirewallTarget::ACCEPT,
                family: Some(family.to_string()),
                ..Default::default()
            },
        )?;
    }
    Ok(())
}

fn append_admin_reply_routes(
    network: &mut Config<'_>,
    wg: &str,
    table: u32,
    addrs: &BTreeSet<IpAddr>,
) -> Result<(), Error> {
    let rules = [
        (
            "local",
            MAIN_TABLE,
            Some(0),
            crate::profiles::VPN_ADMIN_LOCAL_PRIORITY,
        ),
        (
            "rule",
            table,
            None,
            crate::profiles::VPN_ADMIN_REPLY_PRIORITY,
        ),
    ];
    for (index, addr) in addrs.iter().enumerate() {
        for (kind, lookup, suppress_prefixlength, priority) in rules {
            let name = format!("{ADMIN_ROUTE_PREFIX}{wg}_{kind}_{index}");
            match addr {
                IpAddr::V4(addr) => upsert_named(
                    network,
                    &name,
                    &NetworkRule {
                        src: Some(format!("{addr}/32")),
                        lookup: Some(lookup),
                        priority: Some(priority),
                        suppress_prefixlength,
                        ..Default::default()
                    },
                )?,
                IpAddr::V6(addr) => upsert_named(
                    network,
                    &name,
                    &NetworkRule6 {
                        src: Some(format!("{addr}/128")),
                        lookup: Some(lookup),
                        priority: Some(priority),
                        suppress_prefixlength,
                        ..Default::default()
                    },
                )?,
            }
        }
    }
    Ok(())
}

const CHAIN_RULE_PREFIX: &str = "vcm_";
const CHAIN_RULE6_PREFIX: &str = "vcm6_";
const CHAIN_ROUTE_PREFIX: &str = "vct_";
const CHAIN_BLOCK_PREFIX: &str = "vctb_";
const CHAIN_ROUTE6_PREFIX: &str = "vct6_";
const CHAIN_BLOCK6_PREFIX: &str = "vctb6_";
/// Includes the per-address routes earlier releases wrote.
const CHAIN_SECTIONS: [(&str, &str); 10] = [
    (NetworkRule::TY, CHAIN_RULE_PREFIX),
    (NetworkRule6::TY, CHAIN_RULE6_PREFIX),
    (NetworkRoute::TY, CHAIN_ROUTE_PREFIX),
    (NetworkRoute::TY, CHAIN_BLOCK_PREFIX),
    (NetworkRoute6::TY, CHAIN_ROUTE6_PREFIX),
    (NetworkRoute6::TY, CHAIN_BLOCK6_PREFIX),
    (NetworkRoute::TY, "vcr_"),
    (NetworkRoute::TY, "vcrb_"),
    (NetworkRoute6::TY, "vcr_"),
    (NetworkRoute6::TY, "vcrb_"),
];
/// The firewall mark bits holding a chain id. Disjoint from the DNAT-return
/// mark (0x80) and the SNI divert mark (0x540001).
const CHAIN_MARK_MASK: u32 = 0xff00_0000;
const CHAIN_MARK_SHIFT: u32 = 24;
/// Chain id N routes through table CHAIN_TABLE_BASE + N, clear of profile
/// VLAN tables (≤ 4094) and the SNI divert table (5344).
const CHAIN_TABLE_BASE: u32 = 6000;
/// Ahead of DNAT-return and profile rules; the mark selects only chain traffic.
const CHAIN_RULE_PRIORITY: u32 = 90;
const CHAIN_REJECT_PRIORITY: u32 = CHAIN_RULE_PRIORITY + 1;

/// WireGuard's interface MTU when none is set.
const DEFAULT_WG_MTU: u16 = 1420;
const ETHERNET_MTU: u16 = 1500;
/// pppd's MTU for PPPoE when none is set.
const PPPOE_MTU: u16 = 1492;
/// Outer IPv4 + UDP + WireGuard header and tag.
const WG_OVERHEAD_V4: u16 = 60;
/// Outer IPv6 + UDP + WireGuard header and tag.
const WG_OVERHEAD_V6: u16 = 80;

/// Read the `endpoint_host` from a peer section (`wireguard_<interface>`),
/// without the brackets of an IPv6 literal.
fn get_peer_endpoint_host(cfgs: &Configs, interface: &str) -> Option<String> {
    let peer_type = format!("wireguard_{}", interface);
    cfgs["network"]
        .sections
        .iter()
        .find(|s| s.ty() == peer_type)
        .and_then(|s| {
            s.lines.iter().find_map(|line| {
                if let Line::Option { option, value, .. } = line {
                    if option.as_str() == "endpoint_host" {
                        let raw = value.as_str();
                        let stripped = raw
                            .strip_prefix('[')
                            .and_then(|s| s.strip_suffix(']'))
                            .unwrap_or(&raw);
                        return Some(stripped.to_string());
                    }
                }
                None
            })
        })
}

/// Set a VPN's peer `endpoint_host`, or remove it.
fn set_peer_endpoint_host<'a>(
    cfgs: &mut Configs<'a>,
    interface: &str,
    host: Option<&str>,
    arena: &'a Arena,
) {
    let peer_type = format!("wireguard_{interface}");
    let Some(section) = cfgs["network"]
        .sections
        .iter_mut()
        .find(|s| s.ty() == peer_type)
    else {
        return;
    };
    section.lines.retain(
        |line| !matches!(line, Line::Option { option, .. } if option.as_str() == "endpoint_host"),
    );
    if let Some(host) = host {
        let host: &str = arena.alloc(host.to_string());
        section.lines.push(Line::Option {
            option: Token::from_str("endpoint_host", arena),
            value: Token::from_str(host, arena),
            comment: LineComment::None,
        });
    }
}

/// Keep a chained VPN's server hostname in its `server`, and a VPN connecting
/// over the Internet's in its endpoint. Returns whether anything moved.
fn place_server_name<'a>(
    cfgs: &mut Configs<'a>,
    interface: &str,
    arena: &'a Arena,
) -> Result<bool, Error> {
    let Some(mut client) = client_by_interface(cfgs, interface) else {
        return Ok(false);
    };
    let endpoint = get_peer_endpoint_host(cfgs, interface);
    let chained = client.target != "Internet";
    if chained {
        let Some(host) = endpoint.filter(|host| host.parse::<IpAddr>().is_err()) else {
            return Ok(false);
        };
        client.server = Some(host);
        set_peer_endpoint_host(cfgs, interface, None, arena);
    } else {
        let Some(server) = client.server.take() else {
            return Ok(false);
        };
        set_peer_endpoint_host(cfgs, interface, Some(&server), arena);
    }
    for section in &mut cfgs["startwrt"].sections {
        if section
            .get::<UciVpnClient>()
            .is_ok_and(|meta| meta.interface == interface)
        {
            section.set(&client)?;
        }
    }
    Ok(true)
}

/// Whether a VPN's tunnel has an address of the family of `addr` and routes it.
fn tunnel_carries(cfgs: &Configs, interface: &str, addr: IpAddr) -> bool {
    wg_interface(cfgs, interface).is_some_and(|wg| {
        wg.addresses
            .iter()
            .any(|a| a.contains(':') == addr.is_ipv6())
    }) && get_peer_allowed_ips(cfgs, interface)
        .iter()
        .any(|entry| allowed_ip_covers(entry, addr))
}

/// The address a chained VPN uses out of its server's: IPv4 when its target
/// carries one.
fn chosen_server_address(
    cfgs: &Configs,
    target_interface: &str,
    found: &[IpAddr],
) -> Option<IpAddr> {
    let carried = |addr: &IpAddr| tunnel_carries(cfgs, target_interface, *addr);
    found
        .iter()
        .copied()
        .filter(IpAddr::is_ipv4)
        .find(carried)
        .or_else(|| found.iter().copied().find(carried))
}

/// The resolvers a chained VPN's server name is asked of, through the tunnel
/// of the VPN it connects via. Omits resolvers that tunnel cannot carry.
fn server_lookup(cfgs: &Configs, interface: &str) -> Option<(String, UciVpnClient, Vec<IpAddr>)> {
    let client = client_by_interface(cfgs, interface)?;
    let host = client.server.clone()?;
    let target = client_by_label(cfgs, &client.target)?;
    let servers = crate::dns::tunnel_dns_servers(cfgs, &target.interface)
        .into_iter()
        .filter(|ip| tunnel_carries(cfgs, &target.interface, *ip))
        .collect();
    Some((host, target, servers))
}

/// Look up a chained VPN's server name through the VPN it connects via.
/// `None` when it has no server name to look up.
async fn resolve_server(cfgs: &Configs<'_>, interface: &str) -> Result<Option<IpAddr>, Error> {
    let Some((host, target, servers)) = server_lookup(cfgs, interface) else {
        return Ok(None);
    };
    if servers.is_empty() {
        return Err(Error::new(
            eyre!(
                "Could not look up '{host}': '{}' carries none of its DNS servers' addresses",
                target.label
            ),
            ErrorKind::InvalidValue,
        ));
    }
    let mark = target.chain_id.map(chain_mark).unwrap_or_default();
    let found = crate::tunnel_dns::lookup(&host, &target.interface, mark, &servers)
        .await
        .map_err(|e| {
            Error::new(
                eyre!(
                    "Could not look up '{host}' through '{}' — check that it is connected: {e}",
                    target.label
                ),
                ErrorKind::Network,
            )
        })?;
    chosen_server_address(cfgs, &target.interface, &found)
        .map(Some)
        .ok_or_else(|| {
            Error::new(
                eyre!(
                    "'{host}' has no address that '{}' can carry (found {})",
                    target.label,
                    if found.is_empty() {
                        "none".to_string()
                    } else {
                        found
                            .iter()
                            .map(|a| a.to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    }
                ),
                ErrorKind::InvalidValue,
            )
        })
}

fn get_peer_allowed_ips(cfgs: &Configs, interface: &str) -> Vec<String> {
    let peer_type = format!("wireguard_{}", interface);
    cfgs["network"]
        .sections
        .iter()
        .filter(|s| s.ty() == peer_type)
        .flat_map(|s| s.lines.iter())
        .filter_map(|line| match line {
            Line::List { list, item, .. } if list.as_str() == "allowed_ips" => {
                Some(item.as_str().to_string())
            }
            _ => None,
        })
        .collect()
}

/// Whether an `allowed_ips` entry covers an address. A bare address is a host entry.
fn allowed_ip_covers(entry: &str, addr: IpAddr) -> bool {
    let entry = entry.trim();
    if let Ok(net) = entry.parse::<ipnet::IpNet>() {
        return net.contains(&addr);
    }
    entry.parse::<IpAddr>().is_ok_and(|host| host == addr)
}

fn client_by_interface(cfgs: &Configs, interface: &str) -> Option<UciVpnClient> {
    cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|s| s.get::<UciVpnClient>().ok())
        .find(|meta| meta.interface == interface)
}

fn client_by_label(cfgs: &Configs, label: &str) -> Option<UciVpnClient> {
    cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|s| s.get::<UciVpnClient>().ok())
        .find(|meta| meta.label == label)
}

/// Reject a chained VPN whose endpoint address its target cannot carry.
///
/// The target's tunnel must have an address of that family and route that
/// address. Passes a VPN that connects over the Internet or has no address yet,
/// and defers an unknown target to `validate_target`.
fn guard_chain_hop(cfgs: &Configs, interface: &str) -> Result<(), Error> {
    let Some(client) = client_by_interface(cfgs, interface) else {
        return Ok(());
    };
    if client.target == "Internet" {
        return Ok(());
    }
    let Some(target) = client_by_label(cfgs, &client.target) else {
        return Ok(());
    };
    let label = &client.label;
    let target_label = &target.label;

    let Some(addr) =
        get_peer_endpoint_host(cfgs, interface).and_then(|host| host.parse::<IpAddr>().ok())
    else {
        return Ok(());
    };

    let target_addresses = wg_interface(cfgs, &target.interface)
        .map(|wg| wg.addresses)
        .unwrap_or_default();
    let family_ok = target_addresses.iter().any(|a| match addr {
        IpAddr::V4(_) => !a.contains(':'),
        IpAddr::V6(_) => a.contains(':'),
    });
    if !family_ok {
        let family = if addr.is_ipv4() { "IPv4" } else { "IPv6" };
        return Err(Error::new(
            eyre!(
                "'{target_label}' has no {family} address, so it cannot carry '{label}', \
                 whose server is at {addr}"
            ),
            ErrorKind::InvalidValue,
        ));
    }

    let allowed = get_peer_allowed_ips(cfgs, &target.interface);
    if !allowed.iter().any(|entry| allowed_ip_covers(entry, addr)) {
        return Err(Error::new(
            eyre!(
                "'{target_label}' does not route {addr} (its AllowedIPs are {}), so it \
                 cannot carry '{label}'",
                if allowed.is_empty() {
                    "empty".to_string()
                } else {
                    allowed.join(", ")
                }
            ),
            ErrorKind::InvalidValue,
        ));
    }

    Ok(())
}

/// The largest packet the WAN carries.
fn wan_link_mtu(cfgs: &Configs) -> u16 {
    use uciedit::openwrt::{InterfaceProto, NetworkInterface};
    let wan = cfgs["network"]
        .sections
        .iter()
        .find(|s| s.name().as_deref() == Some(crate::wan::WAN_INTERFACE));
    if let Some(mtu) = wan
        .and_then(|s| option_value(s, "mtu"))
        .and_then(|v| v.parse::<u16>().ok())
    {
        return mtu;
    }
    match wan.and_then(|s| s.get_typed::<NetworkInterface>().ok().flatten()) {
        Some(iface) if iface.proto == InterfaceProto::PPPOE => PPPOE_MTU,
        _ => ETHERNET_MTU,
    }
}

/// Whether the WAN is configured to carry IPv6.
fn wan_carries_ipv6(cfgs: &Configs) -> bool {
    use uciedit::openwrt::{InterfaceProto, NetworkInterface};
    cfgs["network"].sections.iter().any(|s| {
        let name = s.name();
        let Some(iface) = s.get_typed::<NetworkInterface>().ok().flatten() else {
            return false;
        };
        match name.as_deref() {
            Some(crate::wan::WAN6_INTERFACE) => {
                iface.proto != InterfaceProto::NONE
                    && option_value(s, "auto").as_deref() != Some("0")
            }
            Some(crate::wan::WAN_INTERFACE) => {
                iface.proto == InterfaceProto::PPPOE && iface.ipv6.as_deref() != Some("0")
            }
            _ => false,
        }
    })
}

fn option_value(section: &Section<'_>, name: &str) -> Option<String> {
    section.lines.iter().find_map(|line| match line {
        Line::Option { option, value, .. } if option.as_str() == name => {
            Some(value.as_str().to_string())
        }
        _ => None,
    })
}

/// Bytes WireGuard adds to each packet of this VPN's tunnel.
fn tunnel_overhead(cfgs: &Configs, interface: &str) -> u16 {
    let ipv6 = match get_peer_endpoint_host(cfgs, interface).map(|host| host.parse::<IpAddr>()) {
        Some(Ok(addr)) => addr.is_ipv6(),
        // A server not yet looked up takes IPv4 when its target has an IPv4 address.
        _ => match client_by_interface(cfgs, interface)
            .and_then(|client| client_by_label(cfgs, &client.target))
        {
            Some(target) => !wg_interface(cfgs, &target.interface)
                .is_some_and(|wg| wg.addresses.iter().any(|a| !a.contains(':'))),
            None => wan_carries_ipv6(cfgs),
        },
    };
    if ipv6 {
        WG_OVERHEAD_V6
    } else {
        WG_OVERHEAD_V4
    }
}

/// The largest MTU whose packets fit through what this VPN connects via.
pub(crate) fn fitting_mtu(cfgs: &Configs, interface: &str) -> u16 {
    fitting_mtu_within(cfgs, interface, &mut Vec::new())
}

fn fitting_mtu_within(cfgs: &Configs, interface: &str, seen: &mut Vec<String>) -> u16 {
    seen.push(interface.to_string());
    let outer = match client_by_interface(cfgs, interface) {
        Some(client) if client.target != "Internet" => {
            match client_by_label(cfgs, &client.target) {
                Some(target) if !seen.contains(&target.interface) => target.mtu_within(
                    fitting_mtu_within(cfgs, &target.interface, seen).max(MIN_WG_MTU as u16),
                ),
                _ => DEFAULT_WG_MTU,
            }
        }
        _ => wan_link_mtu(cfgs),
    };
    outer
        .saturating_sub(tunnel_overhead(cfgs, interface))
        .min(MAX_WG_MTU as u16)
}

/// The MTU a VPN uses without its own. Never below the IPv6 minimum: a chain
/// an earlier release saved past its path budget keeps that release's 1280.
pub(crate) fn default_mtu(cfgs: &Configs, interface: &str) -> u16 {
    fitting_mtu(cfgs, interface).max(MIN_WG_MTU as u16)
}

/// The interfaces whose path budget cannot fit the minimum MTU.
pub(crate) fn vpns_below_min_mtu(cfgs: &Configs) -> Vec<String> {
    cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|s| s.get::<UciVpnClient>().ok())
        .filter(|c| fitting_mtu(cfgs, &c.interface) < MIN_WG_MTU as u16)
        .map(|c| c.interface)
        .collect()
}

/// Rejects newly infeasible MTUs; existing infeasible paths remain editable.
pub(crate) fn guard_mtus_fit(cfgs: &Configs, before: &[String]) -> Result<(), Error> {
    let Some(client) = vpns_below_min_mtu(cfgs)
        .into_iter()
        .find(|iface| !before.contains(iface))
        .and_then(|iface| client_by_interface(cfgs, &iface))
    else {
        return Ok(());
    };
    let (label, mtu) = (client.label, fitting_mtu(cfgs, &client.interface));
    Err(Error::new(
        eyre!(
            "'{label}' would need an MTU of {mtu}, below the minimum of {MIN_WG_MTU} — connect \
             it via fewer VPNs, or give a VPN in its chain a server with an IPv4 address"
        ),
        ErrorKind::InvalidValue,
    ))
}

/// Write each VPN's MTU to its interface. Returns the interfaces whose MTU changed.
pub(crate) fn apply_vpn_mtus<'a>(cfgs: &mut Configs<'a>, arena: &'a Arena) -> Vec<String> {
    let mtus: Vec<(String, u16)> = cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|s| s.get::<UciVpnClient>().ok())
        .map(|c| {
            let mtu = c.mtu_within(default_mtu(cfgs, &c.interface));
            (c.interface, mtu)
        })
        .collect();
    mtus.into_iter()
        .filter(|(interface, mtu)| set_interface_mtu(cfgs, interface, Some(*mtu), arena))
        .map(|(interface, _)| interface)
        .collect()
}

/// Record each interface MTU below what fits as the user's, skipping the
/// values earlier releases derived for a chained VPN.
pub(crate) fn adopt_interface_mtus(cfgs: &mut Configs) -> Result<bool, Error> {
    let mut clients: Vec<UciVpnClient> = cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|s| s.get::<UciVpnClient>().ok())
        .filter(|c| c.mtu.is_none())
        .collect();
    clients.sort_by_key(|c| chain_depth(cfgs, c));

    let mut changed = false;
    for client in clients {
        let Some(mtu) = wg_interface(cfgs, &client.interface).and_then(|wg| wg.mtu) else {
            continue;
        };
        let derived = client_by_label(cfgs, &client.target).map(|target| {
            let outer = wg_interface(cfgs, &target.interface)
                .and_then(|wg| wg.mtu)
                .unwrap_or(DEFAULT_WG_MTU);
            let overhead = match get_peer_endpoint_host(cfgs, &client.interface)
                .and_then(|host| host.parse::<IpAddr>().ok())
            {
                Some(IpAddr::V4(_)) => WG_OVERHEAD_V4,
                _ => WG_OVERHEAD_V6,
            };
            outer.saturating_sub(overhead).max(MIN_WG_MTU as u16)
        });
        if derived != Some(mtu) && mtu < fitting_mtu(cfgs, &client.interface) {
            set_client_mtu(cfgs, &client.interface, Some(mtu))?;
            changed = true;
        }
    }
    Ok(changed)
}

/// Hops between a VPN and the Internet.
fn chain_depth(cfgs: &Configs, client: &UciVpnClient) -> usize {
    let mut seen = vec![client.interface.clone()];
    let mut target = client.target.clone();
    while let Some(next) = client_by_label(cfgs, &target) {
        if seen.contains(&next.interface) {
            break;
        }
        seen.push(next.interface);
        target = next.target;
    }
    seen.len()
}

/// Set the user's MTU on a VPN client.
fn set_client_mtu(cfgs: &mut Configs, interface: &str, mtu: Option<u16>) -> Result<(), Error> {
    for section in &mut cfgs["startwrt"].sections {
        let Ok(mut meta) = section.get::<UciVpnClient>() else {
            continue;
        };
        if meta.interface == interface {
            meta.mtu = mtu;
            section.set(&meta)?;
        }
    }
    Ok(())
}

/// Set the `mtu` option of a WireGuard interface. Returns whether it changed.
fn set_interface_mtu<'a>(
    cfgs: &mut Configs<'a>,
    interface: &str,
    mtu: Option<u16>,
    arena: &'a Arena,
) -> bool {
    for section in &mut cfgs["network"].sections {
        if section.name().as_deref() != Some(interface) {
            continue;
        }
        if !section
            .get::<WgInterface>()
            .is_ok_and(|iface| iface.is_wireguard())
        {
            continue;
        }
        return set_mtu_option(section, mtu, arena);
    }
    false
}

fn chain_mark(id: u8) -> u32 {
    u32::from(id) << CHAIN_MARK_SHIFT
}

fn chain_table(id: u8) -> u32 {
    CHAIN_TABLE_BASE + u32::from(id)
}

#[derive(TypedSection)]
#[uci(ty = "vpn_chain_retired")]
struct RetiredChainId {
    id: u8,
    boot_id: String,
}

// Retire in the same UCI file that releases the active ID.
fn retire_vpn_client(
    cfgs: &mut Configs,
    client: &UciVpnClient,
    boot_id: &str,
) -> Result<(), Error> {
    let config = &mut cfgs["startwrt"];
    if let Some(id) = client.chain_id {
        config.append(
            &RetiredChainId {
                id,
                boot_id: boot_id.to_owned(),
            },
            None,
        )?;
    }
    config.sections.retain(|s| {
        !s.get::<UciVpnClient>()
            .is_ok_and(|meta| meta.interface == client.interface)
    });
    Ok(())
}

// Saved WireGuard interfaces can outlive their VPN metadata.
fn saved_chain_id(section: &Section<'_>) -> Option<u8> {
    let mark = option_value(section, "fwmark")?;
    let mark = u32::from_str_radix(mark.strip_prefix("0x")?, 16).ok()?;
    Some(((mark & CHAIN_MARK_MASK) >> CHAIN_MARK_SHIFT) as u8)
}

// Pending WireGuard setup can outlive the UCI entries it read.
fn assign_chain_ids(cfgs: &mut Configs, boot_id: &str) -> Result<(), Error> {
    cfgs["startwrt"].sections.retain(|s| {
        !s.get::<RetiredChainId>()
            .is_ok_and(|retired| retired.boot_id != boot_id)
    });
    let mut held: std::collections::BTreeSet<u8> = cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|s| {
            s.get::<UciVpnClient>()
                .ok()
                .and_then(|client| client.chain_id)
                .or_else(|| s.get::<RetiredChainId>().ok().map(|retired| retired.id))
        })
        .chain(cfgs["network"].sections.iter().filter_map(saved_chain_id))
        .collect();
    for section in &mut cfgs["startwrt"].sections {
        let Ok(mut client) = section.get::<UciVpnClient>() else {
            continue;
        };
        if client.chain_id.is_some() {
            continue;
        }
        let id = (1..=u8::MAX).find(|id| !held.contains(id)).ok_or_else(|| {
            Error::new(
                eyre!(
                    "No routing table is left for outbound VPN '{}'; deleted VPNs release \
                     their IDs after a reboot",
                    client.label
                ),
                ErrorKind::InvalidValue,
            )
        })?;
        held.insert(id);
        client.chain_id = Some(id);
        section.set(&client)?;
    }
    Ok(())
}

/// Idempotently rebuild VPN chain routing. Returns the interfaces whose
/// `fwmark` changed; WireGuard applies it on bring-up.
///
/// Endpoint changes preserve the parent policy. Chain marks cannot fall through
/// to WAN during netifd reload, even after the parent is retired.
/// Bound IPv6 DNS sockets use the parent table without a mark.
pub(crate) fn rewrite_vpn_chain_routes(
    cfgs: &mut Configs,
    boot_id: &str,
) -> Result<Vec<String>, Error> {
    cfgs["network"]
        .sections
        .retain(|s| !owns_named_section(s, &CHAIN_SECTIONS));
    assign_chain_ids(cfgs, boot_id)?;

    let clients: Vec<UciVpnClient> = cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|s| s.get::<UciVpnClient>().ok())
        .collect();

    for client in &clients {
        let Some(id) = client.chain_id else {
            continue;
        };
        let iface = &client.interface;
        let table = chain_table(id);
        let mark = format!("{:#010x}/{CHAIN_MARK_MASK:#010x}", chain_mark(id));
        upsert_named(
            &mut cfgs["network"],
            &format!("{CHAIN_RULE_PREFIX}{iface}"),
            &NetworkRule {
                mark: Some(mark.clone()),
                lookup: Some(table),
                priority: Some(CHAIN_RULE_PRIORITY),
                ..Default::default()
            },
        )?;
        upsert_named(
            &mut cfgs["network"],
            &format!("{CHAIN_RULE6_PREFIX}{iface}"),
            &NetworkRule6 {
                mark: Some(mark),
                lookup: Some(table),
                priority: Some(CHAIN_RULE_PRIORITY),
                ..Default::default()
            },
        )?;
        upsert_named(
            &mut cfgs["network"],
            &format!("{CHAIN_RULE6_PREFIX}out_{iface}"),
            &NetworkRule6 {
                out_iface: Some(iface.clone()),
                lookup: Some(table),
                priority: Some(CHAIN_RULE_PRIORITY),
                ..Default::default()
            },
        )?;
        let carries_ipv6 = crate::profiles::outbound_supports_ipv6(cfgs, iface);
        crate::profiles::append_fail_closed_defaults(
            cfgs,
            iface,
            table,
            carries_ipv6,
            crate::profiles::FailClosedDefaults {
                route: &format!("{CHAIN_ROUTE_PREFIX}{iface}"),
                block: &format!("{CHAIN_BLOCK_PREFIX}{iface}"),
                route6: &format!("{CHAIN_ROUTE6_PREFIX}{iface}"),
                block6: &format!("{CHAIN_BLOCK6_PREFIX}{iface}"),
            },
        )?;
    }

    // Distinct priorities keep one reject installed during netifd reload.
    let mark = Some(format!("0x0/{CHAIN_MARK_MASK:#010x}"));
    let action = Some("unreachable".to_string());
    let invert = Some(true);
    for (suffix, priority) in [
        ("block", Some(CHAIN_REJECT_PRIORITY)),
        ("block_backup", Some(CHAIN_REJECT_PRIORITY + 1)),
    ] {
        upsert_named(
            &mut cfgs["network"],
            &format!("{CHAIN_RULE_PREFIX}{suffix}"),
            &NetworkRule {
                mark: mark.clone(),
                invert,
                action: action.clone(),
                priority,
                ..Default::default()
            },
        )?;
        upsert_named(
            &mut cfgs["network"],
            &format!("{CHAIN_RULE6_PREFIX}{suffix}"),
            &NetworkRule6 {
                mark: mark.clone(),
                invert,
                action: action.clone(),
                priority,
                ..Default::default()
            },
        )?;
    }

    let mut remarked = Vec::new();
    for client in &clients {
        let via = (client.target != "Internet")
            .then(|| client_by_label(cfgs, &client.target))
            .flatten();
        let fwmark = via
            .and_then(|target| target.chain_id)
            .map(|id| format!("{:#x}", chain_mark(id)));
        for section in &mut cfgs["network"].sections {
            if section.name().as_deref() != Some(client.interface.as_str()) {
                continue;
            }
            if set_interface_option(section, "fwmark", fwmark.as_deref()) {
                remarked.push(client.interface.clone());
            }
            set_interface_option(section, "nohostroute", fwmark.is_some().then_some("1"));
        }
    }

    Ok(remarked)
}

/// Set an interface option, or remove it. Returns whether it changed.
fn set_interface_option(section: &mut Section<'_>, name: &str, value: Option<&str>) -> bool {
    if option_value(section, name).as_deref() == value {
        return false;
    }
    section
        .lines
        .retain(|line| !matches!(line, Line::Option { option, .. } if option.as_str() == name));
    if let Some(value) = value {
        let arena = section.arena;
        let name: &str = arena.alloc(name.to_string());
        let value: &str = arena.alloc(value.to_string());
        section.lines.push(Line::Option {
            option: Token::from_str(name, arena),
            value: Token::from_str(value, arena),
            comment: LineComment::None,
        });
    }
    true
}

/// The chain route sections and each VPN client's `nohostroute`, order-independent.
fn chain_route_snapshot(cfgs: &Configs) -> Vec<String> {
    let mut sections: Vec<String> = cfgs["network"]
        .sections
        .iter()
        .filter(|s| owns_named_section(s, &CHAIN_SECTIONS))
        .map(|s| {
            s.lines
                .iter()
                .filter(|line| !matches!(line, Line::Empty))
                .map(|line| line.to_string())
                .collect()
        })
        .collect();
    for client in cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|s| s.get::<UciVpnClient>().ok())
    {
        let nohostroute = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some(client.interface.as_str()))
            .and_then(|s| option_value(s, "nohostroute"));
        sections.push(format!("{} nohostroute={nohostroute:?}", client.interface));
    }
    sections.sort();
    sections
}

/// Strip brackets from IPv6 `endpoint_host`s of outbound VPN peers. Returns
/// the interfaces changed.
fn unbracket_endpoint_hosts<'a>(cfgs: &mut Configs<'a>, arena: &'a Arena) -> Vec<String> {
    let interfaces: Vec<String> = cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|s| s.get::<UciVpnClient>().ok())
        .map(|meta| meta.interface)
        .collect();

    let mut changed = Vec::new();
    for interface in interfaces {
        let peer_type = format!("wireguard_{interface}");
        for section in &mut cfgs["network"].sections {
            if section.ty() != peer_type {
                continue;
            }
            for line in &mut section.lines {
                let Line::Option { option, value, .. } = line else {
                    continue;
                };
                if option.as_str() != "endpoint_host" {
                    continue;
                }
                let raw = value.as_str().to_string();
                let Some(bare) = raw.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
                    continue;
                };
                let bare: &str = arena.alloc(bare.to_string());
                *value = Token::from_str(bare, arena);
                if !changed.contains(&interface) {
                    changed.push(interface.clone());
                }
            }
        }
    }
    changed
}

/// Move each server hostname to where `place_server_name` keeps it. Returns
/// the interfaces changed.
fn place_server_names<'a>(cfgs: &mut Configs<'a>, arena: &'a Arena) -> Result<Vec<String>, Error> {
    let interfaces: Vec<String> = cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|s| s.get::<UciVpnClient>().ok())
        .map(|meta| meta.interface)
        .collect();
    let mut changed = Vec::new();
    for interface in interfaces {
        if place_server_name(cfgs, &interface, arena)? {
            changed.push(interface);
        }
    }
    Ok(changed)
}

/// Repairs outbound VPN config an earlier release wrote: bracketed IPv6
/// endpoints, chained server hostnames, chains without their fail-closed
/// fallback, and MTUs.
pub async fn heal_vpn_clients(uci_root: impl AsRef<std::path::Path>) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root.as_ref(), &arena, &["network", "startwrt"]).await?;

    let unbracketed = unbracket_endpoint_hosts(&mut cfgs, &arena);
    let placed = place_server_names(&mut cfgs, &arena)?;
    let before = chain_route_snapshot(&cfgs);
    let remarked = rewrite_vpn_chain_routes(&mut cfgs, &crate::boot::id().await?)?;
    let routes_changed = chain_route_snapshot(&cfgs) != before;
    let resized = apply_vpn_mtus(&mut cfgs, &arena);
    for interface in vpns_below_min_mtu(&cfgs) {
        tracing::warn!(
            "{interface} connects via VPNs whose overhead leaves less than {MIN_WG_MTU}; it keeps \
             MTU {MIN_WG_MTU}, which packets through its chain may exceed"
        );
    }

    if unbracketed.is_empty()
        && placed.is_empty()
        && !routes_changed
        && resized.is_empty()
        && remarked.is_empty()
    {
        return Ok(());
    }

    let enabled: std::collections::BTreeSet<String> = unbracketed
        .iter()
        .chain(&placed)
        .chain(&resized)
        .chain(&remarked)
        .filter(|iface| wg_interface(&cfgs, iface).is_some_and(|wg| !wg.disabled()))
        .cloned()
        .collect();

    dump_all(uci_root.as_ref(), cfgs).await?;
    drop(arena);

    let _ =
        crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/network").arg("reload"))
            .await;
    for interface in &enabled {
        if let Err(e) = restart_wireguard_interface(interface).await {
            tracing::error!("Failed to restart {interface} after repairing its endpoint: {e}");
        }
    }

    Ok(())
}

const SERVER_LOOKUP_INTERVAL: Duration = Duration::from_secs(30);
const SERVER_LOOKUP_COOLDOWN: Duration = Duration::from_secs(120);

#[derive(Debug, Default)]
struct ServerLookupState {
    tx_bytes: Option<u64>,
    next_lookup_at: Option<Instant>,
}

impl ServerLookupState {
    // Clock corrections do not reset or extend the retry cooldown.
    fn admit_lookup(&mut self, now: Instant) -> bool {
        if self.next_lookup_at.is_some_and(|deadline| now < deadline) {
            return false;
        }
        self.next_lookup_at = Some(now + SERVER_LOOKUP_COOLDOWN);
        true
    }
}

/// Keep each chained VPN's server address current, looking its name up again
/// while the tunnel sends without completing a handshake.
pub async fn run_server_lookups() {
    let mut states = std::collections::BTreeMap::new();
    loop {
        if let Err(e) = refresh_server_addresses(&mut states).await {
            tracing::warn!("Outbound VPN server lookup failed: {e}");
        }
        tokio::time::sleep(SERVER_LOOKUP_INTERVAL).await;
    }
}

async fn refresh_server_addresses(
    states: &mut std::collections::BTreeMap<String, ServerLookupState>,
) -> Result<(), Error> {
    let candidates: Vec<(String, bool)> = {
        let arena = Arena::new();
        let cfgs = parse_all("/etc/config", &arena, &["network", "startwrt"]).await?;
        cfgs["startwrt"]
            .sections
            .iter()
            .filter_map(|s| s.get::<UciVpnClient>().ok())
            .filter(|c| c.server.is_some() && c.target != "Internet")
            .filter(|c| wg_interface(&cfgs, &c.interface).is_some_and(|wg| !wg.disabled()))
            .map(|c| {
                let has_endpoint = get_peer_endpoint_host(&cfgs, &c.interface).is_some();
                (c.interface, has_endpoint)
            })
            .collect()
    };
    states.retain(|iface, _| candidates.iter().any(|(c, _)| c == iface));

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    for (interface, has_endpoint) in candidates {
        let stats = crate::wg::show_dump(&interface)
            .await
            .as_deref()
            .and_then(TunnelStats::from_peers);
        let state = states.entry(interface.clone()).or_default();
        let unanswered = stats.is_some_and(|s| {
            s.latest_handshake + crate::wg::REJECT_AFTER_SECS < now
                && state.tx_bytes.is_some_and(|tx| s.tx_bytes > tx)
        });
        state.tx_bytes = stats.map(|s| s.tx_bytes);
        if (has_endpoint && !unanswered) || !state.admit_lookup(Instant::now()) {
            continue;
        }
        if let Err(e) = update_server_address(&interface).await {
            tracing::warn!("Could not update the server address of {interface}: {e}");
        }
    }
    Ok(())
}

/// Look a chained VPN's server name up again, and reconnect it when its address changed.
async fn update_server_address(interface: &str) -> Result<(), Error> {
    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all("/etc/config", &arena, &["network", "startwrt"]).await?;
        let Some(addr) = resolve_server(&cfgs, interface).await? else {
            return Ok(());
        };
        let addr = addr.to_string();
        if get_peer_endpoint_host(&cfgs, interface).as_deref() == Some(addr.as_str()) {
            return Ok(());
        }
        let below_min = vpns_below_min_mtu(&cfgs);
        set_peer_endpoint_host(&mut cfgs, interface, Some(&addr), &arena);
        guard_chain_hop(&cfgs, interface)?;
        guard_mtus_fit(&cfgs, &below_min)?;
        let mut restart = apply_vpn_mtus(&mut cfgs, &arena);
        if !restart.iter().any(|iface| iface == interface) {
            restart.insert(0, interface.to_string());
        }
        restart.retain(|iface| wg_interface(&cfgs, iface).is_some_and(|wg| !wg.disabled()));
        let label = client_by_interface(&cfgs, interface).map(|c| c.label);

        match dump_all("/etc/config", cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => return Err(err.into()),
            Ok(()) => {}
        }
        drop(arena);

        for iface in &restart {
            restart_wireguard_interface(iface).await?;
        }
        if let Some(label) = label {
            crate::activity::log(
                "vpn-client",
                "updated",
                true,
                &format!("Outbound VPN '{label}' now connects to its server at {addr}"),
                None,
            );
        }
        return Ok(());
    }
}

// === Helper Functions ===

/// Set the 'disabled' option on a UCI section
fn set_disabled_option<'a>(section: &mut Section<'a>, disabled: bool, arena: &'a Arena) {
    let value = if disabled { "1" } else { "0" };

    // Try to update existing disabled option
    for line in &mut section.lines {
        if let Line::Option {
            option, value: val, ..
        } = line
        {
            if option.as_str() == "disabled" {
                *val = Token::from_str(value, arena);
                return;
            }
        }
    }

    // Add disabled option if not present
    section.lines.push(Line::Option {
        option: Token::from_str("disabled", arena),
        value: Token::from_str(value, arena),
        comment: LineComment::None,
    });
}

/// Set, replace, or remove the `mtu` option on a WG interface section.
/// `None` removes the option (inherit kernel default). Returns `true` when the
/// resulting config differs from what was already there.
fn set_mtu_option<'a>(section: &mut Section<'a>, mtu: Option<u16>, arena: &'a Arena) -> bool {
    let current = section.lines.iter().find_map(|line| match line {
        Line::Option { option, value, .. } if option.as_str() == "mtu" => {
            Some(value.as_str().to_string())
        }
        _ => None,
    });
    let desired = mtu.map(|m| m.to_string());
    if current == desired {
        return false;
    }

    section
        .lines
        .retain(|line| !matches!(line, Line::Option { option, .. } if option.as_str() == "mtu"));

    if let Some(m) = desired {
        let mtu_str: &str = arena.alloc(m);
        section.lines.push(Line::Option {
            option: Token::from_str("mtu", arena),
            value: Token::from_str(mtu_str, arena),
            comment: LineComment::None,
        });
    }
    true
}

/// Replace the `dns` list on a WG interface section. Returns `true` when it changed.
fn set_dns_list<'a>(section: &mut Section<'a>, dns: &[IpAddr], arena: &'a Arena) -> bool {
    let current: Vec<String> = section
        .lines
        .iter()
        .filter_map(|line| match line {
            Line::List { list, item, .. } if list.as_str() == "dns" => {
                Some(item.as_str().to_string())
            }
            _ => None,
        })
        .collect();
    let desired: Vec<String> = dns.iter().map(|ip| ip.to_string()).collect();
    if current == desired {
        return false;
    }

    section
        .lines
        .retain(|line| !matches!(line, Line::List { list, .. } if list.as_str() == "dns"));
    for ip in desired {
        let ip_str: &str = arena.alloc(ip);
        section.lines.push(Line::List {
            list: Token::from_str("dns", arena),
            item: Token::from_str(ip_str, arena),
            comment: LineComment::None,
        });
    }
    true
}

/// Set the `dns` list on a WG client interface. Returns `true` when it changed.
fn set_interface_dns<'a>(
    cfgs: &mut Configs<'a>,
    interface: &str,
    dns: &[IpAddr],
    arena: &'a Arena,
) -> bool {
    cfgs["network"]
        .sections
        .iter_mut()
        .find(|s| {
            s.name().as_deref() == Some(interface)
                && s.get::<WgInterface>()
                    .is_ok_and(|iface| iface.is_wireguard())
        })
        .is_some_and(|section| set_dns_list(section, dns, arena))
}

/// Create a WireGuard client interface section in network config
fn create_wg_client_interface<'a>(
    cfgs: &mut Configs<'a>,
    interface_name: &str,
    parsed: &ParsedWgConfig,
    arena: &'a Arena,
) -> Result<(), Error> {
    let interface_name_str: &str = arena.alloc(interface_name.to_string());

    let mut lines = vec![Line::Section {
        ty: Token::from_str("interface", arena),
        name: Some(Token::from_str(interface_name_str, arena)),
        comment: LineComment::None,
    }];

    // proto = wireguard
    lines.push(Line::Option {
        option: Token::from_str("proto", arena),
        value: Token::from_str("wireguard", arena),
        comment: LineComment::None,
    });

    // private_key
    let pk_str: &str = arena.alloc(parsed.private_key.clone());
    lines.push(Line::Option {
        option: Token::from_str("private_key", arena),
        value: Token::from_str(pk_str, arena),
        comment: LineComment::None,
    });

    // disabled = 0
    lines.push(Line::Option {
        option: Token::from_str("disabled", arena),
        value: Token::from_str("0", arena),
        comment: LineComment::None,
    });

    // defaultroute = 0 — prevent netifd from adding a default route to the
    // main routing table. Profile-based policy routing handles directing
    // specific profile traffic through this tunnel via per-VLAN tables.
    lines.push(Line::Option {
        option: Token::from_str("defaultroute", arena),
        value: Token::from_str("0", arena),
        comment: LineComment::None,
    });

    // peerdns = 0 — prevent netifd from registering this interface's DNS
    // servers with the system resolver (dnsmasq). Without this, VPN DNS
    // servers pollute the global resolver and all profiles' DNS queries
    // leak through the tunnel. Per-profile DNS is handled separately.
    lines.push(Line::Option {
        option: Token::from_str("peerdns", arena),
        value: Token::from_str("0", arena),
        comment: LineComment::None,
    });

    // addresses (list)
    for addr in &parsed.addresses {
        let addr_str: &str = arena.alloc(addr.clone());
        lines.push(Line::List {
            list: Token::from_str("addresses", arena),
            item: Token::from_str(addr_str, arena),
            comment: LineComment::None,
        });
    }

    let mut section = Section { arena, lines };
    set_dns_list(&mut section, &parsed.dns, arena);
    cfgs["network"].sections.push(section);

    Ok(())
}

/// Create a WireGuard peer section for the client
fn create_wg_client_peer<'a>(
    cfgs: &mut Configs<'a>,
    interface_name: &str,
    parsed: &ParsedWgConfig,
    arena: &'a Arena,
) -> Result<(), Error> {
    let peer_type = format!("wireguard_{}", interface_name);
    let peer_type_str: &str = arena.alloc(peer_type);
    let peer_name = format!(
        "{}_peer0",
        interface_name.strip_prefix("wg_").unwrap_or(interface_name)
    );
    let peer_name_str: &str = arena.alloc(peer_name);

    let mut lines = vec![Line::Section {
        ty: Token::from_str(peer_type_str, arena),
        name: Some(Token::from_str(peer_name_str, arena)),
        comment: LineComment::None,
    }];

    // public_key
    let pk_str: &str = arena.alloc(parsed.public_key.clone());
    lines.push(Line::Option {
        option: Token::from_str("public_key", arena),
        value: Token::from_str(pk_str, arena),
        comment: LineComment::None,
    });

    // endpoint_host
    if let Some(ref host) = parsed.endpoint_host {
        let host_str: &str = arena.alloc(host.clone());
        lines.push(Line::Option {
            option: Token::from_str("endpoint_host", arena),
            value: Token::from_str(host_str, arena),
            comment: LineComment::None,
        });
    }

    // endpoint_port
    if let Some(ref port) = parsed.endpoint_port {
        let port_str: &str = arena.alloc(port.clone());
        lines.push(Line::Option {
            option: Token::from_str("endpoint_port", arena),
            value: Token::from_str(port_str, arena),
            comment: LineComment::None,
        });
    }

    // preshared_key
    if let Some(ref psk) = parsed.preshared_key {
        let psk_str: &str = arena.alloc(psk.clone());
        lines.push(Line::Option {
            option: Token::from_str("preshared_key", arena),
            value: Token::from_str(psk_str, arena),
            comment: LineComment::None,
        });
    }

    // persistent_keepalive
    if let Some(ref keepalive) = parsed.persistent_keepalive {
        let ka_str: &str = arena.alloc(keepalive.clone());
        lines.push(Line::Option {
            option: Token::from_str("persistent_keepalive", arena),
            value: Token::from_str(ka_str, arena),
            comment: LineComment::None,
        });
    }

    // route_allowed_ips = 0 — profile-based policy routing (ip rule + per-VLAN
    // routing tables in profiles.rs) handles directing traffic through this tunnel.
    // Setting this to 1 with AllowedIPs = 0.0.0.0/0 would add a default route to
    // the main table, hijacking all traffic including the tunnel's own endpoint
    // reachability, creating a routing loop that kills all connectivity.
    lines.push(Line::Option {
        option: Token::from_str("route_allowed_ips", arena),
        value: Token::from_str("0", arena),
        comment: LineComment::None,
    });

    // allowed_ips (list)
    for ip in &parsed.allowed_ips {
        let ip_str: &str = arena.alloc(ip.clone());
        lines.push(Line::List {
            list: Token::from_str("allowed_ips", arena),
            item: Token::from_str(ip_str, arena),
            comment: LineComment::None,
        });
    }

    let section = Section { arena, lines };
    cfgs["network"].sections.push(section);

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use rpc_toolkit::Context;
    use tokio::runtime::Runtime;
    use uciedit::openwrt::FirewallZone;

    use super::*;
    use crate::wg::{Base64, WgKey, WgPeerStats};
    use crate::CtrlContext;

    const NOW: u64 = 1_800_000_000;
    const BOOT_ID: &str = "boot-a";

    fn stats(latest_handshake: u64, rx_bytes: u64, tx_bytes: u64) -> TunnelStats {
        TunnelStats {
            latest_handshake,
            rx_bytes,
            tx_bytes,
        }
    }

    fn sample(tx_bytes: u64, at: u64) -> TxSample {
        TxSample {
            tx_bytes,
            at,
            attempt_at: None,
        }
    }

    #[test]
    fn server_lookup_allows_an_initial_attempt_and_retries_on_elapsed_time() {
        let mut state = ServerLookupState::default();
        let now = Instant::now();
        assert!(state.admit_lookup(now));
        assert!(!state.admit_lookup(now + Duration::from_secs(119)));
        assert!(state.admit_lookup(now + Duration::from_secs(120)));
        assert!(!state.admit_lookup(now + Duration::from_secs(120)));
    }

    #[test]
    fn recent_handshake_is_connected() {
        let (status, _) = tunnel_status(Some(&stats(NOW - 10, 92, 1480)), None, NOW);
        assert_eq!(status, OutboundVpnStatus::Connected);
    }

    #[test]
    fn unanswered_tunnel_is_not_responding() {
        let (status, _) = tunnel_status(Some(&stats(0, 0, 1480)), None, NOW);
        assert_eq!(status, OutboundVpnStatus::NotResponding);
    }

    #[test]
    fn a_single_unanswered_initiation_is_still_idle() {
        let one = crate::wg::HANDSHAKE_INITIATION_BYTES;
        let (status, _) = tunnel_status(Some(&stats(0, 0, one)), None, NOW);
        assert_eq!(status, OutboundVpnStatus::Idle);
        let (status, _) = tunnel_status(Some(&stats(0, 0, 2 * one)), None, NOW);
        assert_eq!(status, OutboundVpnStatus::NotResponding);
    }

    #[test]
    fn unused_tunnel_is_idle() {
        let (status, _) = tunnel_status(Some(&stats(0, 0, 0)), None, NOW);
        assert_eq!(status, OutboundVpnStatus::Idle);
    }

    #[test]
    fn missing_peer_is_not_responding() {
        assert_eq!(
            tunnel_status(None, None, NOW),
            (OutboundVpnStatus::NotResponding, None)
        );
    }

    #[test]
    fn quiet_tunnel_with_a_long_keepalive_interval_is_idle() {
        let handshake = NOW - 300;
        let dump = format!(
            "priv\tpub\t60616\toff\n\
             peer\t(none)\t192.0.2.1:51820\t0.0.0.0/0\t{handshake}\t92\t180\t600\n"
        );
        let peers = crate::wg::parse_dump(&dump);
        let s = TunnelStats::from_peers(&peers).unwrap();
        let (status, _) = tunnel_status(Some(&s), Some(sample(180, NOW - 5)), NOW);
        assert_eq!(status, OutboundVpnStatus::Idle);
    }

    #[test]
    fn keepalive_retries_after_the_session_lapsed_are_not_responding() {
        let handshake = NOW - 600;
        let dump = format!(
            "priv\tpub\t60616\toff\n\
             peer\t(none)\t192.0.2.1:51820\t0.0.0.0/0\t{handshake}\t5000\t9000\t25\n"
        );
        let peers = crate::wg::parse_dump(&dump);
        let s = TunnelStats::from_peers(&peers).unwrap();
        let (status, _) = tunnel_status(Some(&s), Some(sample(8000, NOW - 5)), NOW);
        assert_eq!(status, OutboundVpnStatus::NotResponding);
    }

    #[test]
    fn traffic_before_the_session_lapsed_stays_idle() {
        let handshake = NOW - 600;
        let prev = sample(4000, handshake + 100);
        let (status, _) = tunnel_status(Some(&stats(handshake, 5000, 9000)), Some(prev), NOW);
        assert_eq!(status, OutboundVpnStatus::Idle);
    }

    #[test]
    fn sends_after_the_session_lapsed_are_not_responding_for_the_attempt_window() {
        let handshake = NOW - 600;
        let s = stats(handshake, 5000, 9000);
        let prev = sample(8000, NOW - 5);

        let (status, next) = tunnel_status(Some(&s), Some(prev), NOW);
        assert_eq!(status, OutboundVpnStatus::NotResponding);

        let later = NOW + ATTEMPT_WINDOW_SECS - 1;
        let (status, next) = tunnel_status(Some(&s), next, later);
        assert_eq!(status, OutboundVpnStatus::NotResponding);

        let (status, _) = tunnel_status(Some(&s), next, NOW + ATTEMPT_WINDOW_SECS);
        assert_eq!(status, OutboundVpnStatus::Idle);
    }

    #[test]
    fn counter_reset_forgets_the_attempt() {
        let handshake = NOW - 600;
        let prev = TxSample {
            tx_bytes: 9000,
            at: NOW - 5,
            attempt_at: Some(NOW - 5),
        };
        let (status, next) = tunnel_status(Some(&stats(handshake, 0, 0)), Some(prev), NOW);
        assert_eq!(status, OutboundVpnStatus::Idle);
        assert_eq!(next.unwrap().attempt_at, None);
    }

    #[test]
    fn a_new_handshake_clears_an_earlier_attempt() {
        let prev = TxSample {
            tx_bytes: 9000,
            at: NOW - 5,
            attempt_at: Some(NOW - 300),
        };
        let (status, next) = tunnel_status(Some(&stats(NOW - 200, 5000, 9000)), Some(prev), NOW);
        assert_eq!(status, OutboundVpnStatus::Idle);
        assert_eq!(next.unwrap().attempt_at, None);
    }

    #[test]
    fn peers_without_an_endpoint_give_no_stats() {
        let peer = WgPeerStats {
            public_key: "k".into(),
            endpoint: None,
            latest_handshake: 0,
            rx_bytes: 0,
            tx_bytes: 0,
        };
        assert_eq!(TunnelStats::from_peers(&[peer]), None);
        assert_eq!(TunnelStats::from_peers(&[]), None);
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

    /// Generate a valid WireGuard private key as base64 string
    fn gen_key() -> String {
        Base64::new(WgKey::generate()).to_base64()
    }

    /// Generate a minimal valid WireGuard .conf file
    fn wg_conf(private_key: &str, public_key: &str) -> String {
        format!(
            "[Interface]\n\
             PrivateKey = {private_key}\n\
             Address = 10.2.0.2/32\n\
             DNS = 10.2.0.1\n\
             \n\
             [Peer]\n\
             PublicKey = {public_key}\n\
             Endpoint = vpn.example.com:51820\n\
             AllowedIPs = 0.0.0.0/0, ::/0\n\
             PersistentKeepalive = 25\n"
        )
    }

    /// `wg_conf` without its `DNS =` line.
    fn wg_conf_no_dns(private_key: &str, public_key: &str) -> String {
        wg_conf(private_key, public_key).replace("DNS = 10.2.0.1\n", "")
    }

    #[tokio::test]
    async fn admin_access_admits_private_sources_and_routes_replies_back() {
        let dir = tempfile::tempdir().unwrap();
        setup_base_configs(dir.path());
        let mut startwrt = std::fs::read_to_string(dir.path().join("startwrt")).unwrap();
        startwrt.push_str(
            "\nconfig vpn_client 'wg_st'\n\toption interface 'wg_st'\n\toption label 'Tunnel'\n\toption target 'Internet'\n\toption admin_web '1'\n",
        );
        std::fs::write(dir.path().join("startwrt"), startwrt).unwrap();
        let mut network = std::fs::read_to_string(dir.path().join("network")).unwrap();
        network.push_str(&format!(
            "\nconfig interface 'wg_st'\n\toption proto 'wireguard'\n\toption private_key '{}'\n\tlist addresses '10.59.246.2/24'\n\tlist addresses 'fd59::2/64'\n",
            gen_key()
        ));
        std::fs::write(dir.path().join("network"), network).unwrap();
        std::fs::write(dir.path().join("firewall"), "").unwrap();

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt", "firewall"])
            .await
            .unwrap();
        rewrite_vpn_chain_routes(&mut cfgs, BOOT_ID).unwrap();
        rewrite_vpn_admin_access(&mut cfgs).unwrap();

        let zone = cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| s.get::<FirewallZone>().ok())
            .find(|z| z.name == "vpn_wg_st")
            .expect("zone kept while the VPN manages the router");
        assert_eq!(zone.input, FirewallTarget::REJECT);
        let input_rules = |cfgs: &Configs<'_>| {
            cfgs["firewall"]
                .sections
                .iter()
                .filter_map(|s| s.get::<FirewallRule>().ok())
                .collect::<Vec<_>>()
        };
        let rules = input_rules(&cfgs);
        assert_eq!(rules.len(), 2);
        for (family, sources, destination) in [
            (
                "ipv4",
                "10.0.0.0/8 172.16.0.0/12 192.168.0.0/16",
                "10.59.246.2",
            ),
            ("ipv6", "fc00::/7", "fd59::2"),
        ] {
            let rule = rules
                .iter()
                .find(|rule| rule.family.as_deref() == Some(family))
                .unwrap();
            assert_eq!(rule.src, "vpn_wg_st");
            assert_eq!(rule.device.as_deref(), Some("wg_st"));
            assert_eq!(rule.dest, None);
            assert_eq!(rule.src_ip.as_deref(), Some(sources));
            assert_eq!(rule.dest_ip.as_deref(), Some(destination));
            assert_eq!(rule.dest_port.as_deref(), Some("443 80"));
            assert_eq!(rule.proto, ["tcp"]);
            assert_eq!(rule.target, FirewallTarget::ACCEPT);
        }

        let table = cfgs["network"]
            .sections
            .iter()
            .filter_map(|s| s.get::<NetworkRule>().ok())
            .find(|r| r.priority == Some(CHAIN_RULE_PRIORITY))
            .and_then(|r| r.lookup)
            .expect("the VPN already has an egress table");
        let rule = cfgs["network"]
            .sections
            .iter()
            .filter_map(|s| s.get::<NetworkRule>().ok())
            .find(|r| r.src.as_deref() == Some("10.59.246.2/32") && r.lookup == Some(table))
            .unwrap();
        assert_eq!(
            rule.priority,
            Some(crate::profiles::VPN_ADMIN_REPLY_PRIORITY)
        );
        let rule6 = cfgs["network"]
            .sections
            .iter()
            .filter_map(|s| s.get::<NetworkRule6>().ok())
            .find(|r| r.src.as_deref() == Some("fd59::2/128") && r.lookup == Some(table))
            .unwrap();
        assert_eq!(
            rule6.priority,
            Some(crate::profiles::VPN_ADMIN_REPLY_PRIORITY)
        );
        let local = cfgs["network"]
            .sections
            .iter()
            .find_map(|s| {
                s.get::<NetworkRule>()
                    .ok()
                    .filter(|r| r.lookup == Some(MAIN_TABLE))
            })
            .expect("a LAN destination escapes the tunnel");
        assert_eq!(
            (local.src.as_deref(), local.suppress_prefixlength),
            (Some("10.59.246.2/32"), Some(0))
        );
        assert!(local.priority < rule.priority);
        let local6 = cfgs["network"]
            .sections
            .iter()
            .find_map(|s| {
                s.get::<NetworkRule6>()
                    .ok()
                    .filter(|r| r.lookup == Some(MAIN_TABLE))
            })
            .expect("a LAN destination escapes the tunnel over IPv6");
        assert_eq!(
            (local6.src.as_deref(), local6.suppress_prefixlength),
            (Some("fd59::2/128"), Some(0))
        );
        assert!(local6.priority < rule6.priority);
        let route = cfgs["network"]
            .sections
            .iter()
            .find_map(|s| {
                s.get::<NetworkRoute>()
                    .ok()
                    .filter(|r| r.interface == "wg_st" && r.table == Some(table))
            })
            .unwrap();
        assert_eq!(
            (route.interface.as_str(), route.target.as_str()),
            ("wg_st", "0.0.0.0/0")
        );
        assert!(cfgs["network"]
            .sections
            .iter()
            .filter_map(|s| s.get::<NetworkRoute6>().ok())
            .any(|r| r.table == Some(table) && r.target == "::/0" && r.interface == "wg_st"));

        let mut request = vpn_update("wg_st", "Tunnel", "Internet");
        request.admin_ssh = Some(true);
        update_client_metadata(&mut cfgs, &request).unwrap();
        rewrite_vpn_admin_access(&mut cfgs).unwrap();
        let rules = input_rules(&cfgs);
        assert_eq!(rules.len(), 2);
        assert!(rules
            .iter()
            .all(|rule| rule.dest_port.as_deref() == Some("443 80 22")));

        request.admin_web = Some(false);
        request.admin_ssh = None;
        update_client_metadata(&mut cfgs, &request).unwrap();
        rewrite_vpn_admin_access(&mut cfgs).unwrap();
        let rules = input_rules(&cfgs);
        assert_eq!(rules.len(), 2);
        assert!(rules
            .iter()
            .all(|rule| rule.dest_port.as_deref() == Some("22")));

        request.admin_web = None;
        request.admin_ssh = Some(false);
        update_client_metadata(&mut cfgs, &request).unwrap();
        rewrite_vpn_admin_access(&mut cfgs).unwrap();
        assert!(cfgs["firewall"].sections.is_empty());
        assert!(!cfgs["network"]
            .sections
            .iter()
            .any(|s| s.name().is_some_and(|n| n.starts_with(ADMIN_ROUTE_PREFIX))));
    }

    #[tokio::test]
    async fn admin_access_rejects_shared_reply_sources() {
        let dir = tempfile::tempdir().unwrap();
        setup_two_hop(
            dir.path(),
            "192.0.2.1",
            "192.0.2.2",
            &["10.9.0.2/24"],
            &["0.0.0.0/0"],
            None,
        );
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt", "firewall"])
            .await
            .unwrap();

        rewrite_vpn_chain_routes(&mut cfgs, BOOT_ID).unwrap();
        let mut outer = vpn_update("wg_outer", "Outer", "Internet");
        outer.admin_web = Some(true);
        update_client_metadata(&mut cfgs, &outer).unwrap();
        rewrite_vpn_admin_access(&mut cfgs).unwrap();

        let mut inner = vpn_update("wg_inner", "Inner", "Outer");
        inner.admin_ssh = Some(true);
        update_client_metadata(&mut cfgs, &inner).unwrap();
        let error = rewrite_vpn_admin_access(&mut cfgs).unwrap_err();
        assert!(matches!(error.kind, ErrorKind::InvalidValue), "{error}");
        assert!(error.to_string().contains("10.9.0.2"));
    }

    #[tokio::test]
    async fn uninstall_withdraws_admin_access_without_forgetting_the_opt_in() {
        let dir = tempfile::tempdir().unwrap();
        setup_two_hop(
            dir.path(),
            "192.0.2.1",
            "192.0.2.2",
            &["10.8.0.2/24"],
            &["0.0.0.0/0"],
            None,
        );
        let arena = Arena::new();
        let files = ["network", "startwrt", "firewall"];
        let mut cfgs = parse_all(dir.path(), &arena, &files).await.unwrap();
        let mut request = vpn_update("wg_inner", "Inner", "Outer");
        request.admin_web = Some(true);
        update_client_metadata(&mut cfgs, &request).unwrap();
        rewrite_vpn_chain_routes(&mut cfgs, BOOT_ID).unwrap();
        rewrite_vpn_admin_access(&mut cfgs).unwrap();
        let chain = chain_route_snapshot(&cfgs);
        dump_all(dir.path(), cfgs).await.unwrap();

        assert!(withdraw_vpn_admin_access(dir.path()).await.unwrap());
        assert!(!withdraw_vpn_admin_access(dir.path()).await.unwrap());
        let uninstalled = parse_all(dir.path(), &arena, &files).await.unwrap();
        assert_eq!(vpn_admin_interfaces(&uninstalled), ["wg_inner"]);
        assert_eq!(chain_route_snapshot(&uninstalled), chain);
        assert!(!uninstalled["firewall"]
            .sections
            .iter()
            .any(|s| s.get::<FirewallRule>().is_ok()));
        assert!(!uninstalled["network"]
            .sections
            .iter()
            .any(|s| owns_named_section(s, &ADMIN_NETWORK_SECTIONS)));

        assert!(restore_vpn_admin_access(dir.path()).await.unwrap());
        let restored = parse_all(dir.path(), &arena, &files).await.unwrap();
        assert!(restored["firewall"].sections.iter().any(|s| {
            s.get::<FirewallRule>().is_ok_and(|rule| {
                rule.device.as_deref() == Some("wg_inner")
                    && rule.dest_port.as_deref() == Some("443 80")
            })
        }));
        assert!(restored["network"].sections.iter().any(|s| {
            s.get::<NetworkRule>().is_ok_and(|rule| {
                rule.src.as_deref() == Some("10.9.0.2/32")
                    && rule.priority == Some(crate::profiles::VPN_ADMIN_REPLY_PRIORITY)
            })
        }));
        assert_eq!(chain_route_snapshot(&restored), chain);
    }

    #[tokio::test]
    async fn vpn_route_rewriters_preserve_peers_with_routing_prefixes() {
        let dir = tempfile::tempdir().unwrap();
        setup_base_configs(dir.path());
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt", "firewall"])
            .await
            .unwrap();
        let parsed = parse_wireguard_config(&wg_conf(&gen_key(), &gen_key())).unwrap();
        let mut interfaces = Vec::new();
        for label in ["VPN Admin", "Vcm Lab", "Pxr Lab", "Vxr Lab"] {
            let interface = sanitize_interface_name(label).unwrap();
            create_wg_client_interface(&mut cfgs, &interface, &parsed, &arena).unwrap();
            create_wg_client_peer(&mut cfgs, &interface, &parsed, &arena).unwrap();
            cfgs["startwrt"]
                .append(
                    &UciVpnClient {
                        interface: interface.clone(),
                        label: label.to_string(),
                        target: "Internet".to_string(),
                        admin_web: None,
                        admin_ssh: None,
                        mtu: None,
                        server: None,
                        chain_id: None,
                    },
                    Some(&interface),
                )
                .unwrap();
            interfaces.push(interface);
        }

        rewrite_vpn_chain_routes(&mut cfgs, BOOT_ID).unwrap();
        rewrite_vpn_admin_access(&mut cfgs).unwrap();
        crate::profiles::sync_cross_subnet_routes(&mut cfgs).unwrap();
        crate::vpn_server::sync_vpn_peer_cross_routes(&mut cfgs).unwrap();
        for interface in interfaces {
            assert_eq!(
                get_peer_endpoint_host(&cfgs, &interface).as_deref(),
                Some("vpn.example.com"),
                "{interface}",
            );
        }
    }

    fn vpn_update(id: &str, label: &str, target: &str) -> OutboundVpnUpdateRequest {
        OutboundVpnUpdateRequest {
            id: id.into(),
            label: label.into(),
            target: target.into(),
            mtu: None,
            dns: None,
            admin_web: None,
            admin_ssh: None,
        }
    }

    /// Write base configs: two profiles (Admin/lan/vlan99, Guest/guest/vlan101)
    /// with network interfaces. No VPN client or server.
    fn setup_base_configs(dir: &Path) {
        std::fs::write(
            dir.join("startwrt"),
            "\
config profile lan
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '99'
\toption access_to_new_profiles '1'

config profile guest
\toption fullname 'Guest'
\toption interface 'guest'
\toption vlan_tag '101'
",
        )
        .unwrap();

        std::fs::write(
            dir.join("network"),
            "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'

config interface 'lan'
\toption device 'br-lan.99'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption netmask '255.255.255.0'

config interface 'guest'
\toption device 'br-lan.101'
\toption proto 'static'
\toption ipaddr '192.168.101.1'
\toption netmask '255.255.255.0'
",
        )
        .unwrap();
    }

    /// Write configs that include a VPN client (wg_proton) and a VPN server (wg_guest).
    fn setup_with_vpn_client(dir: &Path) -> (String, String) {
        let client_key = gen_key();
        let peer_pubkey = gen_key();

        std::fs::write(
            dir.join("startwrt"),
            format!(
                "\
config profile lan
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '99'
\toption access_to_new_profiles '1'
\toption outbound 'wg_proton'

config profile guest
\toption fullname 'Guest'
\toption interface 'guest'
\toption vlan_tag '101'

config vpn_client wg_proton
\toption interface 'wg_proton'
\toption label 'Proton VPN'
\toption target 'Internet'

config vpn_server 'wg_guest'
\toption interface 'wg_guest'
\toption profile_interface 'guest'
\toption label 'Guest VPN'
\toption listen_port '51820'
\toption endpoint 'vpn.example.com'
"
            ),
        )
        .unwrap();

        std::fs::write(
            dir.join("network"),
            format!(
                "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'

config interface 'lan'
\toption device 'br-lan.99'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption netmask '255.255.255.0'

config interface 'guest'
\toption device 'br-lan.101'
\toption proto 'static'
\toption ipaddr '192.168.101.1'
\toption netmask '255.255.255.0'

config interface 'wg_proton'
\toption proto 'wireguard'
\toption private_key '{client_key}'
\toption disabled '0'
\toption defaultroute '0'
\toption peerdns '0'
\tlist addresses '10.2.0.2/32'
\tlist dns '10.2.0.1'

config wireguard_wg_proton 'proton_peer0'
\toption public_key '{peer_pubkey}'
\toption endpoint_host 'vpn.example.com'
\toption endpoint_port '51820'
\toption route_allowed_ips '0'
\tlist allowed_ips '0.0.0.0/0'
\tlist allowed_ips '::/0'

config interface 'wg_guest'
\toption proto 'wireguard'
\toption private_key '{}'
\toption listen_port '51820'
\tlist addresses '192.168.101.254/32'
",
                gen_key()
            ),
        )
        .unwrap();

        (client_key, peer_pubkey)
    }

    // === Pure function tests: sanitize_interface_name ===

    #[test]
    fn test_sanitize_simple_label() {
        let name = sanitize_interface_name("proton").unwrap();
        assert_eq!(name, "wg_proton");
    }

    #[test]
    fn test_sanitize_uppercased_label() {
        let name = sanitize_interface_name("ProtonVPN").unwrap();
        assert_eq!(name, "wg_protonvpn");
    }

    #[test]
    fn test_sanitize_label_with_spaces() {
        let name = sanitize_interface_name("My VPN").unwrap();
        assert_eq!(name, "wg_my_vpn");
    }

    #[test]
    fn test_sanitize_label_special_chars() {
        let name = sanitize_interface_name("vpn-us.1").unwrap();
        assert_eq!(name, "wg_vpn_us_1");
    }

    #[test]
    fn test_sanitize_label_max_length() {
        // 12 chars exactly should work (wg_ prefix = 3 + 12 = 15 = IFNAMSIZ-1)
        let name = sanitize_interface_name("abcdefghijkl").unwrap();
        assert_eq!(name, "wg_abcdefghijkl");
    }

    #[test]
    fn test_sanitize_label_too_long() {
        // 13 chars → wg_ + 13 = 16, exceeds IFNAMSIZ-1
        let result = sanitize_interface_name("abcdefghijklm");
        assert!(result.is_err());
    }

    // === Pure function tests: validate_label ===

    #[test]
    fn test_validate_label_valid() {
        assert!(validate_label("Proton VPN").is_ok());
        assert!(validate_label("a").is_ok());
    }

    #[test]
    fn test_validate_label_empty() {
        assert!(validate_label("").is_err());
        assert!(validate_label("   ").is_err());
    }

    #[test]
    fn test_validate_label_control_chars() {
        assert!(validate_label("has\nnewline").is_err());
        assert!(validate_label("has\ttab").is_err());
    }

    // === Pure function tests: validate_cidr ===

    #[test]
    fn test_validate_cidr_valid() {
        assert!(validate_cidr("0.0.0.0/0").is_ok());
        assert!(validate_cidr("10.0.0.0/24").is_ok());
        assert!(validate_cidr("192.168.1.1/32").is_ok());
        assert!(validate_cidr("::/0").is_ok());
        assert!(validate_cidr("fd00::1/128").is_ok());
    }

    #[test]
    fn test_validate_cidr_invalid() {
        assert!(validate_cidr("not-cidr").is_err());
        assert!(validate_cidr("10.0.0.0").is_err()); // no prefix
        assert!(validate_cidr("10.0.0.0/33").is_err()); // prefix too large
        assert!(validate_cidr("::/129").is_err()); // IPv6 prefix too large
        assert!(validate_cidr("999.0.0.0/0").is_err()); // invalid IP
    }

    // === Pure function tests: parse_wireguard_config ===

    #[test]
    fn test_parse_wg_config_minimal() {
        let privkey = gen_key();
        let pubkey = gen_key();
        let conf = wg_conf(&privkey, &pubkey);

        let parsed = parse_wireguard_config(&conf).unwrap();
        assert_eq!(parsed.private_key, privkey);
        assert_eq!(parsed.public_key, pubkey);
        assert_eq!(parsed.addresses, vec!["10.2.0.2/32"]);
        assert_eq!(parsed.dns, vec![IpAddr::from([10, 2, 0, 1])]);
        assert_eq!(parsed.endpoint_host.as_deref(), Some("vpn.example.com"));
        assert_eq!(parsed.endpoint_port.as_deref(), Some("51820"));
        assert_eq!(parsed.allowed_ips, vec!["0.0.0.0/0", "::/0"]);
        assert_eq!(parsed.persistent_keepalive.as_deref(), Some("25"));
        assert!(parsed.preshared_key.is_none());
        // wg_conf() omits MTU → inherit default
        assert_eq!(parsed.mtu, None);
    }

    #[test]
    fn test_parse_wg_config_without_dns() {
        let conf = wg_conf_no_dns(&gen_key(), &gen_key());
        assert!(!conf.contains("DNS"));
        assert!(parse_wireguard_config(&conf).unwrap().dns.is_empty());
    }

    #[test]
    fn test_parse_wg_config_dns_drops_search_domains() {
        let conf = wg_conf(&gen_key(), &gen_key())
            .replace("DNS = 10.2.0.1", "DNS = 10.2.0.1, fd00::1, corp.example");
        assert_eq!(
            parse_wireguard_config(&conf).unwrap().dns,
            vec![
                IpAddr::from([10, 2, 0, 1]),
                "fd00::1".parse::<IpAddr>().unwrap()
            ]
        );
    }

    #[tokio::test]
    async fn test_create_wg_client_interface_without_dns_writes_no_dns_list() {
        let dir = tempfile::tempdir().unwrap();
        setup_base_configs(dir.path());
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        let parsed = parse_wireguard_config(&wg_conf_no_dns(&gen_key(), &gen_key())).unwrap();
        create_wg_client_interface(&mut cfgs, "wg_test", &parsed, &arena).unwrap();
        assert!(crate::dns::vpn_dns_servers(&cfgs, "wg_test").is_empty());

        let dns = [IpAddr::from([1, 1, 1, 1])];
        assert!(set_interface_dns(&mut cfgs, "wg_test", &dns, &arena));
        assert!(!set_interface_dns(&mut cfgs, "wg_test", &dns, &arena));
        assert_eq!(
            crate::dns::vpn_dns_servers(&cfgs, "wg_test"),
            vec!["1.1.1.1"]
        );
        assert!(set_interface_dns(&mut cfgs, "wg_test", &[], &arena));
        assert!(crate::dns::vpn_dns_servers(&cfgs, "wg_test").is_empty());
    }

    #[test]
    fn test_parse_wg_config_mtu() {
        let privkey = gen_key();
        let pubkey = gen_key();
        let conf = format!(
            "[Interface]\n\
             PrivateKey = {privkey}\n\
             Address = 10.2.0.2/32\n\
             MTU = 1280\n\
             \n\
             [Peer]\n\
             PublicKey = {pubkey}\n\
             Endpoint = vpn.example.com:51820\n\
             AllowedIPs = 0.0.0.0/0\n"
        );
        let parsed = parse_wireguard_config(&conf).unwrap();
        assert_eq!(parsed.mtu, Some(1280));
    }

    #[test]
    fn test_parse_wg_config_commented_mtu_ignored() {
        let privkey = gen_key();
        let pubkey = gen_key();
        // A commented MTU line must NOT be applied (mirrors the cstorm config).
        let conf = format!(
            "[Interface]\n\
             PrivateKey = {privkey}\n\
             Address = 10.2.0.2/32\n\
             #MTU = 1280\n\
             \n\
             [Peer]\n\
             PublicKey = {pubkey}\n\
             Endpoint = vpn.example.com:51820\n\
             AllowedIPs = 0.0.0.0/0\n"
        );
        let parsed = parse_wireguard_config(&conf).unwrap();
        assert_eq!(parsed.mtu, None);
    }

    #[test]
    fn test_parse_wg_config_mtu_out_of_range_rejected() {
        let privkey = gen_key();
        let pubkey = gen_key();
        // "70000" exceeds u16 — must still be rejected as out-of-range, not
        // misreported as "not a number".
        for bad in ["1279", "1501", "0", "70000"] {
            let conf = format!(
                "[Interface]\n\
                 PrivateKey = {privkey}\n\
                 Address = 10.2.0.2/32\n\
                 MTU = {bad}\n\
                 \n\
                 [Peer]\n\
                 PublicKey = {pubkey}\n\
                 AllowedIPs = 0.0.0.0/0\n"
            );
            assert!(
                parse_wireguard_config(&conf).is_err(),
                "MTU {bad} should be rejected"
            );
        }
    }

    #[test]
    fn test_parse_wg_config_with_preshared_key() {
        let privkey = gen_key();
        let pubkey = gen_key();
        let psk = gen_key(); // valid 32-byte base64
        let conf = format!(
            "[Interface]\n\
             PrivateKey = {privkey}\n\
             Address = 10.2.0.2/32\n\
             \n\
             [Peer]\n\
             PublicKey = {pubkey}\n\
             PresharedKey = {psk}\n\
             Endpoint = vpn.example.com:51820\n\
             AllowedIPs = 0.0.0.0/0\n"
        );

        let parsed = parse_wireguard_config(&conf).unwrap();
        assert_eq!(parsed.preshared_key.as_deref(), Some(psk.as_str()));
    }

    #[test]
    fn test_parse_wg_config_missing_private_key() {
        let pubkey = gen_key();
        let conf = format!(
            "[Interface]\n\
             Address = 10.2.0.2/32\n\
             \n\
             [Peer]\n\
             PublicKey = {pubkey}\n\
             AllowedIPs = 0.0.0.0/0\n"
        );
        assert!(parse_wireguard_config(&conf).is_err());
    }

    #[test]
    fn test_parse_wg_config_missing_public_key() {
        let privkey = gen_key();
        let conf = format!(
            "[Interface]\n\
             PrivateKey = {privkey}\n\
             Address = 10.2.0.2/32\n\
             \n\
             [Peer]\n\
             AllowedIPs = 0.0.0.0/0\n"
        );
        assert!(parse_wireguard_config(&conf).is_err());
    }

    #[test]
    fn test_parse_wg_config_invalid_private_key() {
        let pubkey = gen_key();
        let conf = format!(
            "[Interface]\n\
             PrivateKey = not-valid-base64-key\n\
             Address = 10.2.0.2/32\n\
             \n\
             [Peer]\n\
             PublicKey = {pubkey}\n\
             AllowedIPs = 0.0.0.0/0\n"
        );
        assert!(parse_wireguard_config(&conf).is_err());
    }

    #[test]
    fn test_parse_wg_config_ipv6_endpoint() {
        let privkey = gen_key();
        let pubkey = gen_key();
        let conf = format!(
            "[Interface]\n\
             PrivateKey = {privkey}\n\
             Address = 10.2.0.2/32\n\
             \n\
             [Peer]\n\
             PublicKey = {pubkey}\n\
             Endpoint = [2001:db8::1]:51820\n\
             AllowedIPs = 0.0.0.0/0\n"
        );

        let parsed = parse_wireguard_config(&conf).unwrap();
        assert_eq!(parsed.endpoint_host.as_deref(), Some("2001:db8::1"));
        assert_eq!(parsed.endpoint_port.as_deref(), Some("51820"));
    }

    #[test]
    fn test_parse_wg_config_comments_and_blanks() {
        let privkey = gen_key();
        let pubkey = gen_key();
        let conf = format!(
            "# This is a comment\n\
             \n\
             [Interface]\n\
             PrivateKey = {privkey}\n\
             # Another comment\n\
             Address = 10.2.0.2/32\n\
             \n\
             [Peer]\n\
             PublicKey = {pubkey}\n\
             Endpoint = vpn.example.com:51820\n\
             AllowedIPs = 0.0.0.0/0\n"
        );

        let parsed = parse_wireguard_config(&conf).unwrap();
        assert_eq!(parsed.private_key, privkey);
        assert_eq!(parsed.public_key, pubkey);
    }

    #[test]
    fn test_parse_wg_config_invalid_allowed_ips() {
        let privkey = gen_key();
        let pubkey = gen_key();
        let conf = format!(
            "[Interface]\n\
             PrivateKey = {privkey}\n\
             Address = 10.2.0.2/32\n\
             \n\
             [Peer]\n\
             PublicKey = {pubkey}\n\
             Endpoint = vpn.example.com:51820\n\
             AllowedIPs = not-a-cidr\n"
        );
        assert!(parse_wireguard_config(&conf).is_err());
    }

    #[test]
    fn test_parse_wg_config_invalid_endpoint_port() {
        let privkey = gen_key();
        let pubkey = gen_key();
        let conf = format!(
            "[Interface]\n\
             PrivateKey = {privkey}\n\
             Address = 10.2.0.2/32\n\
             \n\
             [Peer]\n\
             PublicKey = {pubkey}\n\
             Endpoint = vpn.example.com:99999\n\
             AllowedIPs = 0.0.0.0/0\n"
        );
        assert!(parse_wireguard_config(&conf).is_err());
    }

    // === Non-WireGuard rejection (hardening) ===

    #[test]
    fn test_parse_rejects_openvpn_config() {
        // A representative OpenVPN .ovpn (no [Interface]/[Peer] headers). Must be
        // rejected with the OpenVPN-specific message, not "missing PrivateKey".
        let conf = "\
client
dev tun
proto udp
remote vpn.example.com 1194
resolv-retry infinite
nobind
persist-key
persist-tun
remote-cert-tls server
cipher AES-256-GCM
auth-user-pass
<ca>
-----BEGIN CERTIFICATE-----
MIID...snip...
-----END CERTIFICATE-----
</ca>
";
        let err = parse_wireguard_config(conf).unwrap_err();
        assert!(
            err.to_string().to_lowercase().contains("openvpn"),
            "OpenVPN config should report an OpenVPN-specific error, got: {err}"
        );
    }

    #[test]
    fn test_looks_like_openvpn_ignores_wireguard() {
        // A valid WG config must NOT trip the OpenVPN heuristic.
        let conf = wg_conf(&gen_key(), &gen_key());
        assert!(!looks_like_openvpn(&conf));
        // ...and the OpenVPN markers must be detected on a real .ovpn snippet.
        assert!(looks_like_openvpn("client\ndev tun\nremote host 1194\n"));
    }

    #[test]
    fn test_parse_rejects_missing_interface_header() {
        // Bare key=value lines with no [Interface] header: not WG INI, and not
        // OpenVPN either → the generic "not a WireGuard configuration" error.
        let privkey = gen_key();
        let pubkey = gen_key();
        let conf = format!("PrivateKey = {privkey}\nPublicKey = {pubkey}\n");
        let err = parse_wireguard_config(&conf).unwrap_err();
        assert!(
            err.to_string().contains("[Interface]"),
            "expected a missing-[Interface] error, got: {err}"
        );
    }

    #[test]
    fn test_parse_rejects_missing_peer_header() {
        let privkey = gen_key();
        let conf = format!(
            "[Interface]\n\
             PrivateKey = {privkey}\n\
             Address = 10.2.0.2/32\n"
        );
        assert!(parse_wireguard_config(&conf).is_err());
    }

    #[test]
    fn test_parse_rejects_missing_address() {
        // Parses cleanly but the interface would have no local IP → reject.
        let privkey = gen_key();
        let pubkey = gen_key();
        let conf = format!(
            "[Interface]\n\
             PrivateKey = {privkey}\n\
             \n\
             [Peer]\n\
             PublicKey = {pubkey}\n\
             Endpoint = vpn.example.com:51820\n\
             AllowedIPs = 0.0.0.0/0\n"
        );
        let err = parse_wireguard_config(&conf).unwrap_err();
        assert!(
            err.to_string().contains("Address"),
            "expected a missing-Address error, got: {err}"
        );
    }

    #[test]
    fn test_parse_rejects_missing_endpoint() {
        // No Endpoint → nothing to connect to → reject.
        let privkey = gen_key();
        let pubkey = gen_key();
        let conf = format!(
            "[Interface]\n\
             PrivateKey = {privkey}\n\
             Address = 10.2.0.2/32\n\
             \n\
             [Peer]\n\
             PublicKey = {pubkey}\n\
             AllowedIPs = 0.0.0.0/0\n"
        );
        let err = parse_wireguard_config(&conf).unwrap_err();
        assert!(
            err.to_string().contains("Endpoint"),
            "expected a missing-Endpoint error, got: {err}"
        );
    }

    // === Config helper tests: get_vpn_server_interfaces ===

    #[tokio::test]
    async fn test_get_vpn_server_interfaces_filters_servers() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_vpn_client(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        let servers = get_vpn_server_interfaces(&cfgs);
        assert!(
            servers.contains("wg_guest"),
            "should contain VPN server interface"
        );
        assert!(
            !servers.contains("wg_proton"),
            "should not contain VPN client interface"
        );
    }

    // === Config helper tests: get_used_by_profiles ===

    #[tokio::test]
    async fn test_get_used_by_profiles_finds_matching() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_vpn_client(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        let used_by = get_used_by_profiles(&cfgs, "wg_proton");
        assert_eq!(used_by, vec!["Admin"]);
    }

    #[tokio::test]
    async fn test_get_used_by_profiles_empty_when_unused() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_vpn_client(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        let used_by = get_used_by_profiles(&cfgs, "wg_nonexistent");
        assert!(used_by.is_empty());
    }

    // === Config helper tests: reset_profiles_using_vpn ===

    #[tokio::test]
    async fn test_reset_profiles_using_vpn() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_vpn_client(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        let affected = reset_profiles_using_vpn(&mut cfgs, "wg_proton");
        assert_eq!(affected.len(), 1);
        assert_eq!(affected[0].0, "lan"); // interface
        assert_eq!(affected[0].1, 99); // vlan_tag
        assert_eq!(affected[0].2, std::net::Ipv4Addr::new(192, 168, 1, 1)); // gateway_ip

        // Verify outbound was reset to "wan"
        let used_by = get_used_by_profiles(&cfgs, "wg_proton");
        assert!(
            used_by.is_empty(),
            "no profiles should reference wg_proton after reset"
        );
    }

    // === guard_outbound_available ===

    #[tokio::test]
    async fn test_guard_outbound_accepts_wan_and_enabled_vpn() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_vpn_client(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        guard_outbound_available(&cfgs, "wan").expect("direct WAN is always available");
        guard_outbound_available(&cfgs, "wg_proton").expect("an enabled VPN client is available");
    }

    #[tokio::test]
    async fn test_guard_outbound_rejects_disabled_vpn() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_vpn_client(dir.path());
        let network = std::fs::read_to_string(dir.path().join("network"))
            .unwrap()
            .replace("\toption disabled '0'", "\toption disabled '1'");
        std::fs::write(dir.path().join("network"), network).unwrap();

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        let err = guard_outbound_available(&cfgs, "wg_proton").unwrap_err();
        assert_eq!(err.kind, ErrorKind::VpnDisabled);
    }

    #[tokio::test]
    async fn test_guard_outbound_rejects_unknown_and_server_interfaces() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_vpn_client(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        let err = guard_outbound_available(&cfgs, "wg_nonexistent").unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);

        // wg_guest is a real WireGuard interface, but an inbound VPN server —
        // it carries no vpn_client metadata, so it is not an egress path.
        let err = guard_outbound_available(&cfgs, "wg_guest").unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn test_reset_profiles_noop_when_unused() {
        let dir = tempfile::tempdir().unwrap();
        setup_base_configs(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        let affected = reset_profiles_using_vpn(&mut cfgs, "wg_nonexistent");
        assert!(affected.is_empty());
    }

    // === Config manipulation tests: set_disabled_option ===

    #[tokio::test]
    async fn test_set_disabled_option_updates_existing() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_vpn_client(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        let section = cfgs["network"]
            .sections
            .iter_mut()
            .find(|s| s.name().as_deref() == Some("wg_proton"))
            .unwrap();

        set_disabled_option(section, true, &arena);

        let wg = section.get::<WgInterface>().unwrap();
        assert!(
            wg.disabled(),
            "should be disabled after set_disabled_option(true)"
        );
    }

    #[tokio::test]
    async fn test_set_disabled_option_adds_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        setup_base_configs(dir.path());

        // Create a WG interface without a disabled option
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        let privkey = gen_key();
        let parsed = parse_wireguard_config(&wg_conf(&privkey, &gen_key())).unwrap();
        create_wg_client_interface(&mut cfgs, "wg_test", &parsed, &arena).unwrap();

        let section = cfgs["network"]
            .sections
            .iter_mut()
            .find(|s| s.name().as_deref() == Some("wg_test"))
            .unwrap();

        // It already has disabled=0 from create, but let's toggle to 1
        set_disabled_option(section, true, &arena);
        let wg = section.get::<WgInterface>().unwrap();
        assert!(wg.disabled());

        // Toggle back
        set_disabled_option(section, false, &arena);
        let wg = section.get::<WgInterface>().unwrap();
        assert!(!wg.disabled());
    }

    // === Config manipulation tests: create_wg_client_interface ===

    #[tokio::test]
    async fn test_create_wg_client_interface() {
        let dir = tempfile::tempdir().unwrap();
        setup_base_configs(dir.path());

        let privkey = gen_key();
        let pubkey = gen_key();
        let conf = wg_conf(&privkey, &pubkey);
        let parsed = parse_wireguard_config(&conf).unwrap();

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        create_wg_client_interface(&mut cfgs, "wg_proton", &parsed, &arena).unwrap();

        let wg = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("wg_proton"))
            .and_then(|s| s.get::<WgInterface>().ok())
            .expect("wg_proton interface should exist");

        assert_eq!(wg.proto, "wireguard");
        assert_eq!(wg.private_key, privkey);
        assert!(!wg.disabled(), "should be enabled by default");
        assert_eq!(wg.addresses, vec!["10.2.0.2/32"]);
    }

    #[tokio::test]
    async fn test_create_wg_client_interface_has_defaultroute_and_peerdns() {
        let dir = tempfile::tempdir().unwrap();
        setup_base_configs(dir.path());

        let parsed = parse_wireguard_config(&wg_conf(&gen_key(), &gen_key())).unwrap();

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        create_wg_client_interface(&mut cfgs, "wg_test", &parsed, &arena).unwrap();

        let section = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("wg_test"))
            .expect("wg_test should exist");

        let has_defaultroute_0 = section.lines.iter().any(|l| {
            matches!(l,
            Line::Option { option, value, .. }
            if option.as_str() == "defaultroute" && value.as_str() == "0")
        });
        assert!(has_defaultroute_0, "should have defaultroute=0");

        let has_peerdns_0 = section.lines.iter().any(|l| {
            matches!(l,
            Line::Option { option, value, .. }
            if option.as_str() == "peerdns" && value.as_str() == "0")
        });
        assert!(has_peerdns_0, "should have peerdns=0");
    }

    // === Config manipulation tests: create_wg_client_peer ===

    #[tokio::test]
    async fn test_create_wg_client_peer() {
        let dir = tempfile::tempdir().unwrap();
        setup_base_configs(dir.path());

        let privkey = gen_key();
        let pubkey = gen_key();
        let conf = wg_conf(&privkey, &pubkey);
        let parsed = parse_wireguard_config(&conf).unwrap();

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        create_wg_client_peer(&mut cfgs, "wg_proton", &parsed, &arena).unwrap();

        let peer_sections: Vec<_> = cfgs["network"]
            .sections
            .iter()
            .filter(|s| s.ty() == "wireguard_wg_proton")
            .collect();

        assert_eq!(peer_sections.len(), 1);

        let peer = &peer_sections[0];

        // Check section name
        assert_eq!(peer.name().as_deref(), Some("proton_peer0"));

        // Check public_key
        let has_pubkey = peer.lines.iter().any(|l| {
            matches!(l,
            Line::Option { option, value, .. }
            if option.as_str() == "public_key" && value.as_str() == pubkey)
        });
        assert!(has_pubkey, "should have correct public_key");

        // Check endpoint_host
        let has_endpoint = peer.lines.iter().any(|l| {
            matches!(l,
            Line::Option { option, value, .. }
            if option.as_str() == "endpoint_host" && value.as_str() == "vpn.example.com")
        });
        assert!(has_endpoint, "should have endpoint_host");

        // Check endpoint_port
        let has_port = peer.lines.iter().any(|l| {
            matches!(l,
            Line::Option { option, value, .. }
            if option.as_str() == "endpoint_port" && value.as_str() == "51820")
        });
        assert!(has_port, "should have endpoint_port");

        // Check route_allowed_ips = 0
        let has_no_route = peer.lines.iter().any(|l| {
            matches!(l,
            Line::Option { option, value, .. }
            if option.as_str() == "route_allowed_ips" && value.as_str() == "0")
        });
        assert!(has_no_route, "should have route_allowed_ips=0");

        // Check allowed_ips list
        let allowed_ips: Vec<String> = peer
            .lines
            .iter()
            .filter_map(|l| match l {
                Line::List { list, item, .. } if list.as_str() == "allowed_ips" => {
                    Some(item.as_str().to_string())
                }
                _ => None,
            })
            .collect();
        assert_eq!(allowed_ips, vec!["0.0.0.0/0", "::/0"]);

        // Check persistent_keepalive
        let has_keepalive = peer.lines.iter().any(|l| {
            matches!(l,
            Line::Option { option, value, .. }
            if option.as_str() == "persistent_keepalive" && value.as_str() == "25")
        });
        assert!(has_keepalive, "should have persistent_keepalive");
    }

    #[tokio::test]
    async fn test_create_wg_client_peer_without_optional_fields() {
        let dir = tempfile::tempdir().unwrap();
        setup_base_configs(dir.path());

        let privkey = gen_key();
        let pubkey = gen_key();
        let conf = format!(
            "[Interface]\n\
             PrivateKey = {privkey}\n\
             Address = 10.2.0.2/32\n\
             \n\
             [Peer]\n\
             PublicKey = {pubkey}\n\
             Endpoint = vpn.example.com:51820\n\
             AllowedIPs = 0.0.0.0/0\n"
        );
        let parsed = parse_wireguard_config(&conf).unwrap();

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        create_wg_client_peer(&mut cfgs, "wg_test", &parsed, &arena).unwrap();

        let peer = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.ty() == "wireguard_wg_test")
            .expect("peer should exist");

        // Endpoint is required (so it's present), but preshared_key and
        // persistent_keepalive are genuinely optional and must be omitted here.
        let has_psk = peer.lines.iter().any(|l| {
            matches!(l,
            Line::Option { option, .. } if option.as_str() == "preshared_key")
        });
        assert!(!has_psk, "should not have preshared_key");

        let has_keepalive = peer.lines.iter().any(|l| {
            matches!(l,
            Line::Option { option, .. } if option.as_str() == "persistent_keepalive")
        });
        assert!(!has_keepalive, "should not have persistent_keepalive");
    }

    // === Integration-style tests ===

    #[tokio::test]
    async fn test_full_create_flow() {
        let dir = tempfile::tempdir().unwrap();
        setup_base_configs(dir.path());

        let privkey = gen_key();
        let pubkey = gen_key();
        let conf = wg_conf(&privkey, &pubkey);
        let parsed = parse_wireguard_config(&conf).unwrap();
        let interface_name = sanitize_interface_name("Proton").unwrap();
        assert_eq!(interface_name, "wg_proton");

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        // No name conflict
        let name_conflict = cfgs["network"]
            .sections
            .iter()
            .any(|s| s.name().as_deref() == Some(interface_name.as_str()));
        assert!(!name_conflict);

        // Create interface, peer, and metadata
        create_wg_client_interface(&mut cfgs, &interface_name, &parsed, &arena).unwrap();
        create_wg_client_peer(&mut cfgs, &interface_name, &parsed, &arena).unwrap();

        let meta = UciVpnClient {
            interface: interface_name.clone(),
            label: "Proton".into(),
            target: "Internet".into(),
            admin_web: None,
            admin_ssh: None,
            mtu: None,
            server: None,
            chain_id: None,
        };
        cfgs["startwrt"]
            .append(&meta, Some(&interface_name))
            .unwrap();

        // Persist and re-read to verify round-trip
        dump_all(dir.path(), cfgs).await.unwrap();

        let arena2 = Arena::new();
        let cfgs2 = parse_all(dir.path(), &arena2, &["network", "startwrt"])
            .await
            .unwrap();

        // Verify WG interface
        let wg = cfgs2["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("wg_proton"))
            .and_then(|s| s.get::<WgInterface>().ok())
            .expect("wg_proton should exist after round-trip");
        assert_eq!(wg.proto, "wireguard");
        assert_eq!(wg.private_key, privkey);

        // Verify peer section
        let peers: Vec<_> = cfgs2["network"]
            .sections
            .iter()
            .filter(|s| s.ty() == "wireguard_wg_proton")
            .collect();
        assert_eq!(peers.len(), 1);

        // Verify metadata
        let meta_read = cfgs2["startwrt"]
            .sections
            .iter()
            .filter_map(|s| s.get::<UciVpnClient>().ok())
            .find(|m| m.interface == "wg_proton")
            .expect("vpn_client metadata should exist");
        assert_eq!(meta_read.label, "Proton");
        assert_eq!(meta_read.target, "Internet");
    }

    #[tokio::test]
    async fn test_full_delete_flow() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_vpn_client(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        let interface_name = "wg_proton";

        // Reset profiles that reference this VPN
        let affected = reset_profiles_using_vpn(&mut cfgs, interface_name);
        assert_eq!(affected.len(), 1, "Admin profile should be affected");

        // Remove WireGuard interface
        cfgs["network"].sections.retain(|section| {
            if section.name().as_deref() == Some(interface_name) {
                if let Ok(iface) = section.get::<WgInterface>() {
                    if iface.is_wireguard() {
                        return false;
                    }
                }
            }
            true
        });

        // Remove peers
        let peer_type = format!("wireguard_{}", interface_name);
        cfgs["network"]
            .sections
            .retain(|section| section.ty() != peer_type);

        // Remove vpn_client metadata
        cfgs["startwrt"].sections.retain(|section| {
            if let Ok(meta) = section.get::<UciVpnClient>() {
                return meta.interface != interface_name;
            }
            true
        });

        // Verify cleanup
        assert!(!cfgs["network"]
            .sections
            .iter()
            .any(|s| s.name().as_deref() == Some(interface_name)));
        assert_eq!(
            cfgs["network"]
                .sections
                .iter()
                .filter(|s| s.ty() == "wireguard_wg_proton")
                .count(),
            0
        );
        assert!(!cfgs["startwrt"]
            .sections
            .iter()
            .filter_map(|s| s.get::<UciVpnClient>().ok())
            .any(|m| m.interface == interface_name));

        // Profiles should survive
        let profile_count = cfgs["startwrt"]
            .sections
            .iter()
            .filter(|s| s.ty() == "profile")
            .count();
        assert_eq!(
            profile_count, 2,
            "both profiles should survive VPN deletion"
        );

        // VPN server should survive
        let server_count = cfgs["startwrt"]
            .sections
            .iter()
            .filter_map(|s| s.get::<UciVpnServer>().ok())
            .count();
        assert_eq!(server_count, 1, "VPN server should survive client deletion");

        // wg_guest interface should survive
        assert!(cfgs["network"]
            .sections
            .iter()
            .any(|s| s.name().as_deref() == Some("wg_guest")));
    }

    #[tokio::test]
    async fn test_interface_name_conflict_detection() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_vpn_client(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        // "lan" already exists as a network interface
        let conflict = cfgs["network"]
            .sections
            .iter()
            .any(|s| s.name().as_deref() == Some("lan"));
        assert!(conflict, "lan interface should conflict");

        // "wg_proton" already exists as a VPN client interface
        let conflict = cfgs["network"]
            .sections
            .iter()
            .any(|s| s.name().as_deref() == Some("wg_proton"));
        assert!(conflict, "wg_proton should conflict");

        // "wg_newvpn" doesn't exist
        let no_conflict = cfgs["network"]
            .sections
            .iter()
            .any(|s| s.name().as_deref() == Some("wg_newvpn"));
        assert!(!no_conflict, "wg_newvpn should not conflict");
    }

    #[tokio::test]
    async fn test_label_conflict_detection() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_vpn_client(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        // "Proton VPN" already exists
        let conflict = cfgs["startwrt"]
            .sections
            .iter()
            .filter_map(|s| s.get::<UciVpnClient>().ok())
            .any(|meta| meta.label == "Proton VPN");
        assert!(conflict, "Proton VPN label should conflict");

        // "New VPN" doesn't exist
        let no_conflict = cfgs["startwrt"]
            .sections
            .iter()
            .filter_map(|s| s.get::<UciVpnClient>().ok())
            .any(|meta| meta.label == "New VPN");
        assert!(!no_conflict, "New VPN label should not conflict");
    }

    #[tokio::test]
    async fn test_update_metadata() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_vpn_client(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        // Update label and target
        let mut found = false;
        for section in &mut cfgs["startwrt"].sections {
            let Ok(mut meta) = section.get::<UciVpnClient>() else {
                continue;
            };
            if meta.interface != "wg_proton" {
                continue;
            }
            meta.label = "Proton US".into();
            meta.target = "wg_mullvad".into();
            section.set(&meta).unwrap();
            found = true;
            break;
        }
        assert!(found, "should find wg_proton metadata to update");

        // Verify update
        let meta = cfgs["startwrt"]
            .sections
            .iter()
            .filter_map(|s| s.get::<UciVpnClient>().ok())
            .find(|m| m.interface == "wg_proton")
            .unwrap();
        assert_eq!(meta.label, "Proton US");
        assert_eq!(meta.target, "wg_mullvad");

        // Exactly one vpn_client entry
        let client_count = cfgs["startwrt"]
            .sections
            .iter()
            .filter_map(|s| s.get::<UciVpnClient>().ok())
            .count();
        assert_eq!(
            client_count, 1,
            "should have exactly one vpn_client after update"
        );
    }

    // === VPN chain dependency tests ===

    /// Write configs with two chained VPN clients: Mullvad targets Proton's label.
    fn setup_with_chained_vpns(dir: &Path) {
        let client_key1 = gen_key();
        let peer_pubkey1 = gen_key();
        let client_key2 = gen_key();
        let peer_pubkey2 = gen_key();

        std::fs::write(
            dir.join("startwrt"),
            "\
config profile lan
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '99'
\toption access_to_new_profiles '1'

config vpn_client wg_proton
\toption interface 'wg_proton'
\toption label 'Proton VPN'
\toption target 'Internet'

config vpn_client wg_mullvad
\toption interface 'wg_mullvad'
\toption label 'Mullvad'
\toption target 'Proton VPN'
",
        )
        .unwrap();

        std::fs::write(
            dir.join("network"),
            format!(
                "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'

config interface 'lan'
\toption device 'br-lan.99'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption netmask '255.255.255.0'

config interface 'wg_proton'
\toption proto 'wireguard'
\toption private_key '{client_key1}'
\toption disabled '0'
\toption defaultroute '0'
\toption peerdns '0'
\tlist addresses '10.2.0.2/32'

config wireguard_wg_proton 'proton_peer0'
\toption public_key '{peer_pubkey1}'
\toption endpoint_host 'vpn.example.com'
\toption endpoint_port '51820'
\toption route_allowed_ips '0'
\tlist allowed_ips '0.0.0.0/0'

config interface 'wg_mullvad'
\toption proto 'wireguard'
\toption private_key '{client_key2}'
\toption disabled '0'
\toption defaultroute '0'
\toption peerdns '0'
\tlist addresses '10.3.0.2/32'

config wireguard_wg_mullvad 'mullvad_peer0'
\toption public_key '{peer_pubkey2}'
\toption endpoint_host 'mullvad.example.com'
\toption endpoint_port '51820'
\toption route_allowed_ips '0'
\tlist allowed_ips '0.0.0.0/0'
"
            ),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn test_get_vpn_dependents_finds_matching() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_chained_vpns(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        let deps = get_vpn_dependents(&cfgs, "Proton VPN");
        assert_eq!(deps, vec!["Mullvad"]);
    }

    #[tokio::test]
    async fn test_get_vpn_dependents_empty_when_no_chain() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_chained_vpns(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        // Mullvad is not targeted by anyone
        let deps = get_vpn_dependents(&cfgs, "Mullvad");
        assert!(deps.is_empty());
    }

    #[tokio::test]
    async fn test_delete_blocked_when_vpn_has_dependents() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_chained_vpns(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        // Proton VPN has Mullvad as a dependent — should be blocked
        let this_label = cfgs["startwrt"]
            .sections
            .iter()
            .filter_map(|s| s.get::<UciVpnClient>().ok())
            .find(|meta| meta.interface == "wg_proton")
            .map(|meta| meta.label.clone())
            .unwrap();

        let dependents = get_vpn_dependents(&cfgs, &this_label);
        assert!(!dependents.is_empty(), "Proton VPN should have dependents");
        assert_eq!(dependents, vec!["Mullvad"]);
    }

    #[tokio::test]
    async fn test_delete_allowed_when_no_dependents() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_chained_vpns(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        // Mullvad has no dependents — should be allowed
        let this_label = cfgs["startwrt"]
            .sections
            .iter()
            .filter_map(|s| s.get::<UciVpnClient>().ok())
            .find(|meta| meta.interface == "wg_mullvad")
            .map(|meta| meta.label.clone())
            .unwrap();

        let dependents = get_vpn_dependents(&cfgs, &this_label);
        assert!(dependents.is_empty(), "Mullvad should have no dependents");
    }

    #[tokio::test]
    async fn test_disable_blocked_when_vpn_has_dependents() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_chained_vpns(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        // Proton VPN has Mullvad as a dependent — disabling should be blocked
        let this_label = cfgs["startwrt"]
            .sections
            .iter()
            .filter_map(|s| s.get::<UciVpnClient>().ok())
            .find(|meta| meta.interface == "wg_proton")
            .map(|meta| meta.label.clone())
            .unwrap();

        let dependents = get_vpn_dependents(&cfgs, &this_label);
        assert!(
            !dependents.is_empty(),
            "should block disable for VPN with dependents"
        );
    }

    #[tokio::test]
    async fn test_disable_allowed_when_no_dependents() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_chained_vpns(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        // Mullvad has no dependents — disabling should be allowed
        let this_label = cfgs["startwrt"]
            .sections
            .iter()
            .filter_map(|s| s.get::<UciVpnClient>().ok())
            .find(|meta| meta.interface == "wg_mullvad")
            .map(|meta| meta.label.clone())
            .unwrap();

        let dependents = get_vpn_dependents(&cfgs, &this_label);
        assert!(
            dependents.is_empty(),
            "should allow disable for VPN without dependents"
        );
    }

    #[tokio::test]
    async fn test_rename_cascades_to_dependents() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_chained_vpns(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        let old_label = "Proton VPN";
        let new_label = "Proton US";

        // Update the primary VPN's label
        for section in &mut cfgs["startwrt"].sections {
            let Ok(mut meta) = section.get::<UciVpnClient>() else {
                continue;
            };
            if meta.interface != "wg_proton" {
                continue;
            }
            meta.label = new_label.to_string();
            section.set(&meta).unwrap();
            break;
        }

        // Cascade: update dependents' target fields
        for section in &mut cfgs["startwrt"].sections {
            let Ok(mut meta) = section.get::<UciVpnClient>() else {
                continue;
            };
            if meta.target == old_label {
                meta.target = new_label.to_string();
                let _ = section.set(&meta);
            }
        }

        // Verify Mullvad now targets "Proton US"
        let mullvad = cfgs["startwrt"]
            .sections
            .iter()
            .filter_map(|s| s.get::<UciVpnClient>().ok())
            .find(|m| m.interface == "wg_mullvad")
            .unwrap();
        assert_eq!(
            mullvad.target, "Proton US",
            "dependent's target should be updated"
        );

        // Verify Proton's label was updated
        let proton = cfgs["startwrt"]
            .sections
            .iter()
            .filter_map(|s| s.get::<UciVpnClient>().ok())
            .find(|m| m.interface == "wg_proton")
            .unwrap();
        assert_eq!(proton.label, "Proton US");
    }

    // === DNS cleanup on VPN delete ===

    #[tokio::test]
    async fn test_delete_cleans_up_dns_forwarding() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_vpn_client(dir.path());

        // Add firewall config (needed for parse_all) and dhcp config with
        // a per-profile dnsmasq section simulating DNS forwarding through the VPN
        std::fs::write(
            dir.path().join("firewall"),
            "\
config zone 'wan'
\toption name 'wan'
\tlist network 'wan'
\tlist network 'wg_proton'
",
        )
        .unwrap();

        std::fs::write(
            dir.path().join("dhcp"),
            "\
config dnsmasq
\tlist notinterface 'loopback'
\tlist notinterface 'lan'

config dnsmasq 'dns_lan'
\tlist server '10.2.0.1@wg_proton'
\toption noresolv '1'
\tlist listen_address '192.168.1.1'
\tlist notinterface 'loopback'
",
        )
        .unwrap();

        let arena = Arena::new();
        let mut cfgs = parse_all(
            dir.path(),
            &arena,
            &["network", "startwrt", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        // Verify precondition: dns_lan section exists
        assert!(
            cfgs["dhcp"]
                .sections
                .iter()
                .any(|s| s.name().as_deref() == Some("dns_lan")),
            "dns_lan should exist before delete"
        );

        // Verify precondition: main dnsmasq has notinterface 'lan'
        let has_notinterface_lan = cfgs["dhcp"].sections.iter().any(|s| {
            s.ty() == "dnsmasq"
                && !s.name().map(|n| n.starts_with("dns_")).unwrap_or(false)
                && s.lines.iter().any(|l| {
                    matches!(l, Line::List { list, item, .. }
                        if list.as_str() == "notinterface" && item.as_str() == "lan")
                })
        });
        assert!(
            has_notinterface_lan,
            "main dnsmasq should have notinterface 'lan'"
        );

        // Reset profiles and run DNS cleanup (same as delete() does)
        let affected = reset_profiles_using_vpn(&mut cfgs, "wg_proton");
        assert_eq!(affected.len(), 1);
        assert_eq!(affected[0].0, "lan");
        assert_eq!(affected[0].2, std::net::Ipv4Addr::new(192, 168, 1, 1));

        for (profile_interface, vlan_tag, gateway_ip) in &affected {
            let profile = crate::profiles::Profile {
                id: crate::profiles::ProfileId {
                    fullname: String::new(),
                    interface: profile_interface.clone(),
                    vlan_tag: *vlan_tag,
                },
                gateway_ip: *gateway_ip,
                outbound: "wan".to_string(),
                lan_access: crate::profiles::LanAccess::SameProfile,
                wan_access: crate::profiles::WanAccess::None,
                dns_override: Vec::new(),
                dns_source: String::new(),
                access_to_new_profiles: false,
                owns_lan: false,
            };
            crate::profiles::rewrite_dns_forwarding(&mut cfgs, &profile).unwrap();
        }

        let dns_lan = cfgs["dhcp"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("dns_lan"))
            .expect("the profile keeps its own instance")
            .get::<uciedit::openwrt::ProfileDnsmasq>()
            .unwrap();
        assert_eq!(
            dns_lan.server,
            vec!["/use-application-dns.net/".to_string()],
            "the deleted VPN's resolvers should be dropped"
        );
        assert_eq!(dns_lan.noresolv, None);
    }

    // === VPN chain route tests ===

    /// Helper: set up two chained VPNs with IP endpoints (sto → dal → Internet)
    fn setup_chain_with_ip_endpoints(dir: &Path) {
        let key_dal = gen_key();
        let pub_dal = gen_key();
        let key_sto = gen_key();
        let pub_sto = gen_key();

        std::fs::write(
            dir.join("startwrt"),
            "\
config profile lan
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '99'
\toption access_to_new_profiles '1'

config vpn_client wg_mullvad_dal
\toption interface 'wg_mullvad_dal'
\toption label 'Mullvad Dallas'
\toption target 'Internet'

config vpn_client wg_mullvad_sto
\toption interface 'wg_mullvad_sto'
\toption label 'Mullvad Stockholm'
\toption target 'Mullvad Dallas'
",
        )
        .unwrap();

        std::fs::write(
            dir.join("network"),
            format!(
                "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'

config interface 'lan'
\toption device 'br-lan.99'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption netmask '255.255.255.0'

config interface 'wg_mullvad_dal'
\toption proto 'wireguard'
\toption private_key '{key_dal}'
\toption disabled '0'
\toption defaultroute '0'
\toption peerdns '0'
\tlist addresses '10.64.0.1/32'

config wireguard_wg_mullvad_dal 'dal_peer0'
\toption public_key '{pub_dal}'
\toption endpoint_host '185.213.154.68'
\toption endpoint_port '51820'
\toption route_allowed_ips '0'
\tlist allowed_ips '0.0.0.0/0'

config interface 'wg_mullvad_sto'
\toption proto 'wireguard'
\toption private_key '{key_sto}'
\toption disabled '0'
\toption defaultroute '0'
\toption peerdns '0'
\tlist addresses '10.65.0.1/32'

config wireguard_wg_mullvad_sto 'sto_peer0'
\toption public_key '{pub_sto}'
\toption endpoint_host '185.65.135.70'
\toption endpoint_port '51820'
\toption route_allowed_ips '0'
\tlist allowed_ips '0.0.0.0/0'
"
            ),
        )
        .unwrap();
    }

    // === validate_target tests ===

    fn setup_vpn_chain_configs(dir: &Path, clients: &[(&str, &str, &str)]) {
        let mut startwrt = String::new();
        for (iface, label, target) in clients {
            startwrt.push_str(&format!(
                "config vpn_client '{iface}'\n\
                 \toption interface '{iface}'\n\
                 \toption label '{label}'\n\
                 \toption target '{target}'\n\n"
            ));
        }
        std::fs::write(dir.join("startwrt"), startwrt).unwrap();
    }

    #[tokio::test]
    async fn test_validate_target_accepts_internet() {
        let dir = tempfile::tempdir().unwrap();
        setup_vpn_chain_configs(dir.path(), &[]);
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["startwrt"]).await.unwrap();
        assert!(validate_target(&cfgs, "Internet", "MyVPN").is_ok());
    }

    #[tokio::test]
    async fn test_validate_target_rejects_nonexistent() {
        let dir = tempfile::tempdir().unwrap();
        setup_vpn_chain_configs(dir.path(), &[("wg_a", "A", "Internet")]);
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["startwrt"]).await.unwrap();
        let err = validate_target(&cfgs, "DoesNotExist", "A").unwrap_err();
        assert!(
            matches!(err.kind, ErrorKind::InvalidValue),
            "expected InvalidValue, got: {:?}",
            err.kind
        );
    }

    #[tokio::test]
    async fn test_validate_target_rejects_cycle() {
        let dir = tempfile::tempdir().unwrap();
        // A→B, B→Internet. Now validate B targeting A → cycle
        setup_vpn_chain_configs(dir.path(), &[("wg_a", "A", "B"), ("wg_b", "B", "Internet")]);
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["startwrt"]).await.unwrap();
        let err = validate_target(&cfgs, "A", "B").unwrap_err();
        assert!(
            matches!(err.kind, ErrorKind::VpnChainCycle),
            "expected VpnChainCycle, got: {:?}",
            err.kind
        );
    }

    #[tokio::test]
    async fn test_validate_target_rejects_longer_cycle() {
        let dir = tempfile::tempdir().unwrap();
        // A→B→C→Internet. Validate C targeting A → cycle
        setup_vpn_chain_configs(
            dir.path(),
            &[
                ("wg_a", "A", "B"),
                ("wg_b", "B", "C"),
                ("wg_c", "C", "Internet"),
            ],
        );
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["startwrt"]).await.unwrap();
        let err = validate_target(&cfgs, "A", "C").unwrap_err();
        assert!(
            matches!(err.kind, ErrorKind::VpnChainCycle),
            "expected VpnChainCycle, got: {:?}",
            err.kind
        );
    }

    #[tokio::test]
    async fn test_validate_target_accepts_valid_chain() {
        let dir = tempfile::tempdir().unwrap();
        // A→B→Internet. New VPN "C" targeting A is valid (C→A→B→Internet)
        setup_vpn_chain_configs(dir.path(), &[("wg_a", "A", "B"), ("wg_b", "B", "Internet")]);
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["startwrt"]).await.unwrap();
        assert!(validate_target(&cfgs, "A", "C").is_ok());
    }

    #[tokio::test]
    async fn test_validate_target_terminates_on_foreign_cycle() {
        // A→B→A is a cycle that never reaches "C", the label being validated.
        // The walk used to terminate only on self_label or "Internet", so this
        // config spun forever. Only a hand-edited /etc/config/startwrt can
        // produce it — every edge written through validate_target is acyclic.
        //
        // NOTE: if the walk's bound regresses, this test HANGS rather than
        // failing an assertion.
        let dir = tempfile::tempdir().unwrap();
        setup_vpn_chain_configs(dir.path(), &[("wg_a", "A", "B"), ("wg_b", "B", "A")]);
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["startwrt"]).await.unwrap();

        let err = validate_target(&cfgs, "A", "C").unwrap_err();
        assert_eq!(err.kind, ErrorKind::VpnChainCycle);
    }

    // === guard_target_enabled tests ===

    #[tokio::test]
    async fn test_guard_target_enabled_accepts_internet_and_enabled_target() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_vpn_client(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        guard_target_enabled(&cfgs, "Internet").expect("Internet is always chainable");
        guard_target_enabled(&cfgs, "Proton VPN").expect("an enabled VPN is chainable");
    }

    #[tokio::test]
    async fn test_guard_target_enabled_rejects_disabled_target() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_vpn_client(dir.path());
        // wg_proton is the only interface carrying `disabled`, so this hits it.
        let network = std::fs::read_to_string(dir.path().join("network"))
            .unwrap()
            .replace("\toption disabled '0'", "\toption disabled '1'");
        std::fs::write(dir.path().join("network"), network).unwrap();

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        let err = guard_target_enabled(&cfgs, "Proton VPN").unwrap_err();
        assert_eq!(err.kind, ErrorKind::VpnDisabled);
    }

    #[tokio::test]
    async fn test_guard_target_enabled_defers_unknown_label() {
        // Division of labor: existence is validate_target's error to report,
        // so this guard passes an unknown label through rather than shadowing
        // InvalidValue with a less accurate VpnDisabled.
        let dir = tempfile::tempdir().unwrap();
        setup_with_vpn_client(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        guard_target_enabled(&cfgs, "DoesNotExist").expect("unknown labels defer");
        let err = validate_target(&cfgs, "DoesNotExist", "Self").unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidValue);
    }

    // === IPv6 chain endpoint tests ===

    /// Chain of two VPNs where the upstream peer's endpoint is an IPv6 literal.
    fn setup_chain_with_ipv6_endpoint(dir: &Path) {
        let key_a = gen_key();
        let pub_a = gen_key();
        let key_b = gen_key();
        let pub_b = gen_key();

        std::fs::write(
            dir.join("startwrt"),
            "\
config vpn_client wg_upstream
\toption interface 'wg_upstream'
\toption label 'Upstream'
\toption target 'Internet'

config vpn_client wg_inner
\toption interface 'wg_inner'
\toption label 'Inner'
\toption target 'Upstream'
",
        )
        .unwrap();

        std::fs::write(
            dir.join("network"),
            format!(
                "\
config interface 'wg_upstream'
\toption proto 'wireguard'
\toption private_key '{key_a}'

config wireguard_wg_upstream 'up_peer0'
\toption public_key '{pub_a}'
\toption endpoint_host '1.2.3.4'
\toption endpoint_port '51820'

config interface 'wg_inner'
\toption proto 'wireguard'
\toption private_key '{key_b}'

config wireguard_wg_inner 'in_peer0'
\toption public_key '{pub_b}'
\toption endpoint_host '[2001:db8::1]'
\toption endpoint_port '51820'
"
            ),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn test_get_peer_endpoint_host_strips_brackets() {
        let dir = tempfile::tempdir().unwrap();
        setup_chain_with_ipv6_endpoint(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        assert_eq!(
            get_peer_endpoint_host(&cfgs, "wg_inner").as_deref(),
            Some("2001:db8::1"),
            "brackets should be stripped from IPv6 literal"
        );
        assert_eq!(
            get_peer_endpoint_host(&cfgs, "wg_upstream").as_deref(),
            Some("1.2.3.4"),
            "IPv4 endpoint pass-through unchanged"
        );
    }

    #[tokio::test]
    async fn test_list_reports_supports_ipv6() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_vpn_client(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();

        // Replicate the list() filter inline so we don't need to spin up the
        // full ServerContext just to read addresses+metadata.
        let server_interfaces = get_vpn_server_interfaces(&cfgs);
        let entries: Vec<OutboundVpn> = cfgs["startwrt"]
            .sections
            .iter()
            .filter_map(|section| section.get::<UciVpnClient>().ok())
            .filter_map(|meta| {
                let wg = cfgs["network"]
                    .sections
                    .iter()
                    .find(|s| s.name().as_deref() == Some(meta.interface.as_str()))
                    .and_then(|s| s.get::<WgInterface>().ok())
                    .filter(|w| w.is_wireguard())?;
                if server_interfaces.contains(&meta.interface) {
                    return None;
                }
                Some(OutboundVpn {
                    id: meta.interface.clone(),
                    label: meta.label.clone(),
                    target: meta.target.clone(),
                    enabled: !wg.disabled(),
                    used_by: vec![],
                    supports_ipv6: wg.addresses.iter().any(|a| a.contains(':')),
                    mtu: meta.mtu,
                    default_mtu: default_mtu(&cfgs, &meta.interface),
                    dns: vec![],
                    status: OutboundVpnStatus::Disabled,
                    last_handshake_secs: None,
                    admin_web: meta.admin_web == Some(true),
                    admin_ssh: meta.admin_ssh == Some(true),
                })
            })
            .collect();

        // setup_with_vpn_client gives wg_proton only an IPv4 /32 address.
        let proton = entries
            .iter()
            .find(|e| e.id == "wg_proton")
            .expect("wg_proton listed");
        assert!(
            !proton.supports_ipv6,
            "v4-only VPN must report supports_ipv6=false"
        );
    }

    // === Chain hardening ===

    /// Two VPN clients: `wg_inner` (label "Inner") chains through `wg_outer`
    /// (label "Outer"), with the given peer/interface fields.
    fn setup_two_hop(
        dir: &Path,
        inner_endpoint: &str,
        outer_endpoint: &str,
        outer_addresses: &[&str],
        outer_allowed: &[&str],
        outer_mtu: Option<u16>,
    ) {
        let mtu = outer_mtu
            .map(|m| format!("\toption mtu '{m}'\n"))
            .unwrap_or_default();
        std::fs::write(
            dir.join("startwrt"),
            format!(
                "\
config vpn_client wg_outer
\toption interface 'wg_outer'
\toption label 'Outer'
\toption target 'Internet'
{mtu}
config vpn_client wg_inner
\toption interface 'wg_inner'
\toption label 'Inner'
\toption target 'Outer'
"
            ),
        )
        .unwrap();

        let addresses: String = outer_addresses
            .iter()
            .map(|a| format!("\tlist addresses '{a}'\n"))
            .collect();
        let allowed: String = outer_allowed
            .iter()
            .map(|a| format!("\tlist allowed_ips '{a}'\n"))
            .collect();
        std::fs::write(
            dir.join("network"),
            format!(
                "\
config interface 'wg_outer'
\toption proto 'wireguard'
\toption private_key '{k1}'
{addresses}
config wireguard_wg_outer 'outer_peer0'
\toption public_key '{p1}'
\toption endpoint_host '{outer_endpoint}'
\toption endpoint_port '51820'
{allowed}
config interface 'wg_inner'
\toption proto 'wireguard'
\toption private_key '{k2}'
\tlist addresses '10.9.0.2/32'

config wireguard_wg_inner 'inner_peer0'
\toption public_key '{p2}'
\toption endpoint_host '{inner_endpoint}'
\toption endpoint_port '51820'
\tlist allowed_ips '0.0.0.0/0'
",
                k1 = gen_key(),
                p1 = gen_key(),
                k2 = gen_key(),
                p2 = gen_key(),
            ),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn test_guard_chain_hop_accepts_routable_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        setup_chain_with_ip_endpoints(dir.path());

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        guard_chain_hop(&cfgs, "wg_mullvad_sto").unwrap();
        guard_chain_hop(&cfgs, "wg_mullvad_dal").unwrap();
    }

    #[tokio::test]
    async fn test_place_server_name_follows_the_target() {
        let dir = tempfile::tempdir().unwrap();
        setup_two_hop(
            dir.path(),
            "vpn.example.com",
            "1.2.3.4",
            &["10.8.0.2/32"],
            &["0.0.0.0/0"],
            None,
        );

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        assert!(place_server_name(&mut cfgs, "wg_inner", &arena).unwrap());
        assert_eq!(
            client_by_interface(&cfgs, "wg_inner")
                .unwrap()
                .server
                .as_deref(),
            Some("vpn.example.com")
        );
        assert_eq!(get_peer_endpoint_host(&cfgs, "wg_inner"), None);
        guard_chain_hop(&cfgs, "wg_inner").unwrap();
        assert!(!place_server_name(&mut cfgs, "wg_inner", &arena).unwrap());
        assert!(!place_server_name(&mut cfgs, "wg_outer", &arena).unwrap());

        update_client_metadata(&mut cfgs, &vpn_update("wg_inner", "Inner", "Internet")).unwrap();
        assert!(place_server_name(&mut cfgs, "wg_inner", &arena).unwrap());
        assert_eq!(client_by_interface(&cfgs, "wg_inner").unwrap().server, None);
        assert_eq!(
            get_peer_endpoint_host(&cfgs, "wg_inner").as_deref(),
            Some("vpn.example.com")
        );
    }

    #[tokio::test]
    async fn test_server_lookup_asks_the_tunnel_resolvers() {
        let dir = tempfile::tempdir().unwrap();
        setup_two_hop(
            dir.path(),
            "vpn.example.com",
            "1.2.3.4",
            &["10.8.0.2/32"],
            &["0.0.0.0/0"],
            None,
        );

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        assert!(server_lookup(&cfgs, "wg_inner").is_none());
        place_server_name(&mut cfgs, "wg_inner", &arena).unwrap();
        let (_, _, servers) = server_lookup(&cfgs, "wg_inner").unwrap();
        assert_eq!(servers, ["1.1.1.1".parse::<IpAddr>().unwrap()]);

        cfgs["startwrt"]
            .append(
                &uciedit::openwrt::UciSystemDns {
                    servers: vec![r#"{"address":"9.9.9.9","ssl":false}"#.to_owned()],
                },
                Some("system_dns"),
            )
            .unwrap();
        let (_, _, servers) = server_lookup(&cfgs, "wg_inner").unwrap();
        assert_eq!(servers, ["9.9.9.9".parse::<IpAddr>().unwrap()]);

        set_interface_dns(
            &mut cfgs,
            "wg_outer",
            &["10.8.0.1".parse().unwrap()],
            &arena,
        );
        let (host, target, servers) = server_lookup(&cfgs, "wg_inner").unwrap();
        assert_eq!(host, "vpn.example.com");
        assert_eq!(target.interface, "wg_outer");
        assert_eq!(servers, ["10.8.0.1".parse::<IpAddr>().unwrap()]);

        set_interface_dns(
            &mut cfgs,
            "wg_outer",
            &["2001:db8::53".parse().unwrap(), "10.8.0.1".parse().unwrap()],
            &arena,
        );
        let (_, _, servers) = server_lookup(&cfgs, "wg_inner").unwrap();
        assert_eq!(servers, ["10.8.0.1".parse::<IpAddr>().unwrap()]);
    }

    #[tokio::test]
    async fn test_chosen_server_address_prefers_ipv4() {
        let v4: IpAddr = "5.6.7.8".parse().unwrap();
        let v6: IpAddr = "2001:db8::1".parse().unwrap();
        let cases: &[(&[&str], &[&str], Option<IpAddr>)] = &[
            (
                &["10.8.0.2/32", "fd00::2/128"],
                &["0.0.0.0/0", "::/0"],
                Some(v4),
            ),
            (&["fd00::2/128"], &["0.0.0.0/0", "::/0"], Some(v6)),
            (&["10.8.0.2/32", "fd00::2/128"], &["::/0"], Some(v6)),
            (&["10.8.0.2/32"], &["::/0"], None),
        ];
        for (addresses, allowed, expected) in cases {
            let dir = tempfile::tempdir().unwrap();
            setup_two_hop(
                dir.path(),
                "vpn.example.com",
                "1.2.3.4",
                addresses,
                allowed,
                None,
            );
            let arena = Arena::new();
            let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
                .await
                .unwrap();
            assert_eq!(
                chosen_server_address(&cfgs, "wg_outer", &[v6, v4]),
                *expected,
                "{addresses:?} {allowed:?}"
            );
        }
    }

    #[tokio::test]
    async fn test_guard_chain_hop_rejects_target_without_family() {
        let dir = tempfile::tempdir().unwrap();
        setup_two_hop(
            dir.path(),
            "2001:db8::1",
            "1.2.3.4",
            &["10.8.0.2/32"],
            &["0.0.0.0/0", "::/0"],
            None,
        );

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        let err = guard_chain_hop(&cfgs, "wg_inner").unwrap_err();
        assert!(err.to_string().contains("no IPv6 address"), "{err}");
    }

    #[tokio::test]
    async fn test_guard_chain_hop_rejects_uncovered_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        setup_two_hop(
            dir.path(),
            "5.6.7.8",
            "1.2.3.4",
            &["10.8.0.2/32"],
            &["10.0.0.0/8", "192.168.0.1"],
            None,
        );

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        let err = guard_chain_hop(&cfgs, "wg_inner").unwrap_err();
        assert!(err.to_string().contains("does not route 5.6.7.8"), "{err}");
    }

    #[test]
    fn test_allowed_ip_covers() {
        let v4: IpAddr = "5.6.7.8".parse().unwrap();
        let v6: IpAddr = "2001:db8::1".parse().unwrap();
        assert!(allowed_ip_covers("0.0.0.0/0", v4));
        assert!(allowed_ip_covers(" 5.6.0.0/16", v4));
        assert!(allowed_ip_covers("5.6.7.8", v4));
        assert!(!allowed_ip_covers("5.6.7.9", v4));
        assert!(!allowed_ip_covers("::/0", v4));
        assert!(allowed_ip_covers("::/0", v6));
        assert!(!allowed_ip_covers("0.0.0.0/0", v6));
    }

    #[tokio::test]
    async fn test_fitting_mtu_through_chain() {
        let cases: &[(&str, Option<u16>, u16)] = &[
            ("5.6.7.8", None, 1380),
            ("2001:db8::1", None, 1360),
            ("5.6.7.8", Some(1380), 1320),
            ("2001:db8::1", Some(1300), 1220),
        ];
        for (endpoint, outer_mtu, expected) in cases {
            let dir = tempfile::tempdir().unwrap();
            setup_two_hop(
                dir.path(),
                endpoint,
                "1.2.3.4",
                &["10.8.0.2/32"],
                &["0.0.0.0/0"],
                *outer_mtu,
            );
            let arena = Arena::new();
            let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
                .await
                .unwrap();
            assert_eq!(
                fitting_mtu(&cfgs, "wg_inner"),
                *expected,
                "endpoint {endpoint}, outer MTU {outer_mtu:?}"
            );
            assert_eq!(fitting_mtu(&cfgs, "wg_outer"), 1440);
        }
    }

    #[tokio::test]
    async fn test_fitting_mtu_over_the_wan() {
        let wan_dhcp = "config interface 'wan'\n\toption proto 'dhcp'\n\n";
        let wan_pppoe = "config interface 'wan'\n\toption proto 'pppoe'\n\toption ipv6 '0'\n\n";
        let wan_mtu = "config interface 'wan'\n\toption proto 'dhcp'\n\toption mtu '1400'\n\n";
        let wan6 = "config interface 'wan6'\n\toption proto 'dhcpv6'\n\n";
        let wan6_off = "config interface 'wan6'\n\toption proto 'dhcpv6'\n\toption auto '0'\n\n";
        let cases = [
            (wan_dhcp.to_string(), "1.2.3.4", 1440),
            (wan_dhcp.to_string(), "2001:db8::1", 1420),
            (wan_dhcp.to_string(), "vpn.example.com", 1440),
            (format!("{wan_dhcp}{wan6}"), "vpn.example.com", 1420),
            (format!("{wan_dhcp}{wan6_off}"), "vpn.example.com", 1440),
            (wan_pppoe.to_string(), "1.2.3.4", 1432),
            (wan_pppoe.to_string(), "vpn.example.com", 1432),
            (wan_mtu.to_string(), "1.2.3.4", 1340),
        ];
        for (wan, endpoint, expected) in &cases {
            let dir = tempfile::tempdir().unwrap();
            setup_vpn_chain_configs(dir.path(), &[("wg_a", "A", "Internet")]);
            std::fs::write(
                dir.path().join("network"),
                format!(
                    "{wan}config interface 'wg_a'\n\toption proto 'wireguard'\n\n\
                     config wireguard_wg_a 'a_peer0'\n\toption endpoint_host '{endpoint}'\n"
                ),
            )
            .unwrap();
            let arena = Arena::new();
            let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
                .await
                .unwrap();
            assert_eq!(
                fitting_mtu(&cfgs, "wg_a"),
                *expected,
                "{endpoint} over {wan:?}"
            );
        }
    }

    #[tokio::test]
    async fn test_adopt_interface_mtus_keeps_only_chosen_values() {
        let cases: &[(Option<u16>, Option<u16>, Option<u16>, Option<u16>)] = &[
            // An imported MTU below what fits; the chain value derived from it.
            (Some(1420), Some(1360), Some(1420), None),
            // A chained MTU set below the derived one.
            (Some(1420), Some(1300), Some(1420), Some(1300)),
            // Nothing set, or values at what fits.
            (None, None, None, None),
            (Some(1440), Some(1380), None, None),
        ];
        for (outer, inner, outer_kept, inner_kept) in cases {
            let dir = tempfile::tempdir().unwrap();
            setup_two_hop(
                dir.path(),
                "5.6.7.8",
                "1.2.3.4",
                &["10.8.0.2/32"],
                &["0.0.0.0/0"],
                None,
            );
            let arena = Arena::new();
            let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
                .await
                .unwrap();
            set_interface_mtu(&mut cfgs, "wg_outer", *outer, &arena);
            set_interface_mtu(&mut cfgs, "wg_inner", *inner, &arena);

            let changed = adopt_interface_mtus(&mut cfgs).unwrap();
            let kept = |iface: &str| client_by_interface(&cfgs, iface).unwrap().mtu;
            assert_eq!(kept("wg_outer"), *outer_kept, "{outer:?}/{inner:?}");
            assert_eq!(kept("wg_inner"), *inner_kept, "{outer:?}/{inner:?}");
            assert_eq!(changed, outer_kept.is_some() || inner_kept.is_some());

            apply_vpn_mtus(&mut cfgs, &arena);
            assert!(!adopt_interface_mtus(&mut cfgs).unwrap());
        }
    }

    #[tokio::test]
    async fn test_apply_vpn_mtus_follows_the_vpn_connected_via() {
        let dir = tempfile::tempdir().unwrap();
        setup_two_hop(
            dir.path(),
            "5.6.7.8",
            "1.2.3.4",
            &["10.8.0.2/32"],
            &["0.0.0.0/0"],
            None,
        );
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        assert_eq!(apply_vpn_mtus(&mut cfgs, &arena), ["wg_outer", "wg_inner"]);
        assert_eq!(wg_interface(&cfgs, "wg_outer").unwrap().mtu, Some(1440));
        assert_eq!(wg_interface(&cfgs, "wg_inner").unwrap().mtu, Some(1380));
        assert!(apply_vpn_mtus(&mut cfgs, &arena).is_empty());

        set_client_mtu(&mut cfgs, "wg_outer", Some(1400)).unwrap();
        assert_eq!(apply_vpn_mtus(&mut cfgs, &arena), ["wg_outer", "wg_inner"]);
        assert_eq!(wg_interface(&cfgs, "wg_outer").unwrap().mtu, Some(1400));
        assert_eq!(wg_interface(&cfgs, "wg_inner").unwrap().mtu, Some(1340));

        set_client_mtu(&mut cfgs, "wg_inner", Some(1300)).unwrap();
        assert_eq!(apply_vpn_mtus(&mut cfgs, &arena), ["wg_inner"]);
        set_client_mtu(&mut cfgs, "wg_outer", None).unwrap();
        assert_eq!(apply_vpn_mtus(&mut cfgs, &arena), ["wg_outer"]);
        assert_eq!(wg_interface(&cfgs, "wg_inner").unwrap().mtu, Some(1300));
    }

    #[tokio::test]
    async fn test_saved_mtu_cannot_raise_the_usable_tunnel_mtu() {
        let dir = tempfile::tempdir().unwrap();
        setup_two_hop(
            dir.path(),
            "5.6.7.8",
            "1.2.3.4",
            &["10.8.0.2/32"],
            &["0.0.0.0/0"],
            Some(1500),
        );
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        set_client_mtu(&mut cfgs, "wg_inner", Some(1500)).unwrap();
        apply_vpn_mtus(&mut cfgs, &arena);
        assert_eq!(wg_interface(&cfgs, "wg_outer").unwrap().mtu, Some(1440));
        assert_eq!(wg_interface(&cfgs, "wg_inner").unwrap().mtu, Some(1380));
        assert_eq!(
            client_by_interface(&cfgs, "wg_inner").unwrap().mtu,
            Some(1500)
        );
    }

    #[tokio::test]
    async fn test_update_rejects_cycle_through_renamed_label() {
        // C chains through B; renaming B while pointing it at C closes B2 → C → B2.
        let dir = tempfile::tempdir().unwrap();
        setup_vpn_chain_configs(dir.path(), &[("wg_b", "B", "Internet"), ("wg_c", "C", "B")]);

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["startwrt"]).await.unwrap();
        let err = update_client_metadata(&mut cfgs, &vpn_update("wg_b", "B2", "C")).unwrap_err();
        assert!(matches!(err.kind, ErrorKind::VpnChainCycle), "{err}");
    }

    #[tokio::test]
    async fn test_update_client_metadata_cascades_rename() {
        let dir = tempfile::tempdir().unwrap();
        setup_vpn_chain_configs(dir.path(), &[("wg_b", "B", "Internet"), ("wg_c", "C", "B")]);

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["startwrt"]).await.unwrap();
        let old_target =
            update_client_metadata(&mut cfgs, &vpn_update("wg_b", "B2", "Internet")).unwrap();
        assert_eq!(old_target, "Internet");
        let c = client_by_interface(&cfgs, "wg_c").unwrap();
        assert_eq!(c.target, "B2");
    }

    #[tokio::test]
    async fn test_place_server_names_keeps_hostname_targets() {
        let dir = tempfile::tempdir().unwrap();
        setup_two_hop(
            dir.path(),
            "5.6.7.8",
            "outer.example.com",
            &["10.8.0.2/32"],
            &["0.0.0.0/0"],
            None,
        );

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        assert!(place_server_names(&mut cfgs, &arena).unwrap().is_empty());
        assert_eq!(
            get_peer_endpoint_host(&cfgs, "wg_outer").as_deref(),
            Some("outer.example.com")
        );
    }

    /// Three VPNs, each connecting via the one before it, over a 1500-byte WAN.
    async fn three_hops(dir: &Path, endpoints: [&str; 3]) {
        setup_vpn_chain_configs(
            dir,
            &[
                ("wg_a", "A", "Internet"),
                ("wg_b", "B", "A"),
                ("wg_c", "C", "B"),
            ],
        );
        let mut network = String::from("config interface 'wan'\n\toption proto 'dhcp'\n\n");
        for (iface, endpoint) in ["wg_a", "wg_b", "wg_c"].iter().zip(endpoints) {
            network.push_str(&format!(
                "config interface '{iface}'\n\toption proto 'wireguard'\n\
                 \toption private_key '{key}'\n\
                 \tlist addresses '10.0.0.2/32'\n\tlist addresses 'fd00::2/128'\n\n\
                 config wireguard_{iface} '{iface}_peer0'\n\
                 \toption endpoint_host '{endpoint}'\n\
                 \tlist allowed_ips '0.0.0.0/0'\n\tlist allowed_ips '::/0'\n\n",
                key = gen_key(),
            ));
        }
        std::fs::write(dir.join("network"), network).unwrap();
    }

    #[tokio::test]
    async fn test_three_hops_fit_with_one_ipv4_server() {
        let cases: &[([&str; 3], [u16; 3])] = &[
            (
                ["2001:db8::1", "2001:db8::2", "2001:db8::3"],
                [1420, 1340, 1260],
            ),
            (
                ["2001:db8::1", "2001:db8::2", "5.6.7.8"],
                [1420, 1340, 1280],
            ),
            (["2001:db8::1", "5.6.7.8", "5.6.7.9"], [1420, 1360, 1300]),
        ];
        for (endpoints, expected) in cases {
            let dir = tempfile::tempdir().unwrap();
            three_hops(dir.path(), *endpoints).await;
            let arena = Arena::new();
            let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
                .await
                .unwrap();
            let mtus = ["wg_a", "wg_b", "wg_c"].map(|iface| fitting_mtu(&cfgs, iface));
            assert_eq!(mtus, *expected, "{endpoints:?}");
            assert_eq!(
                guard_mtus_fit(&cfgs, &[]).is_err(),
                expected[2] < MIN_WG_MTU as u16,
                "{endpoints:?}"
            );
            if expected[2] < MIN_WG_MTU as u16 {
                guard_mtus_fit(&cfgs, &vpns_below_min_mtu(&cfgs)).unwrap();
            }
        }
    }

    #[tokio::test]
    async fn test_wan_pppoe_preserves_a_chain_at_the_ipv6_minimum() {
        use crate::wan::{ipv4_set, WanIpv4Mode, WanIpv4SetRequest};

        let dir = tempfile::tempdir().unwrap();
        three_hops(dir.path(), ["2001:db8::1", "2001:db8::2", "5.6.7.8"]).await;
        let network = dir.path().join("network");
        let before = std::fs::read_to_string(&network).unwrap();
        let err = ipv4_set(
            TestContext(dir.path().to_path_buf()),
            DeserializeStdin(WanIpv4SetRequest {
                mode: WanIpv4Mode::Pppoe,
                address: None,
                netmask: None,
                gateway: None,
                username: Some("user".into()),
                password: Some("password".into()),
                device: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err.kind, ErrorKind::InvalidValue), "{err}");
        assert_eq!(std::fs::read_to_string(&network).unwrap(), before);
    }

    #[tokio::test]
    async fn test_saved_mtu_cannot_bypass_the_ipv6_minimum_after_an_endpoint_change() {
        let dir = tempfile::tempdir().unwrap();
        three_hops(dir.path(), ["2001:db8::1", "2001:db8::2", "5.6.7.8"]).await;
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        set_client_mtu(&mut cfgs, "wg_c", Some(1280)).unwrap();
        let before = vpns_below_min_mtu(&cfgs);
        set_peer_endpoint_host(&mut cfgs, "wg_c", Some("2001:db8::3"), &arena);
        assert!(guard_mtus_fit(&cfgs, &before).is_err());
    }

    fn section<'c>(cfgs: &'c Configs, name: &str) -> Option<&'c Section<'c>> {
        cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some(name))
    }

    fn interface_option(cfgs: &Configs, interface: &str, option: &str) -> Option<String> {
        section(cfgs, interface).and_then(|s| option_value(s, option))
    }

    fn chain_id(cfgs: &Configs, interface: &str) -> u8 {
        client_by_interface(cfgs, interface)
            .unwrap()
            .chain_id
            .unwrap()
    }

    #[tokio::test]
    async fn test_chain_routing_sends_each_chained_vpn_through_its_target_table() {
        use uciedit::openwrt::{NetworkRoute, NetworkRoute6, NetworkRule, NetworkRule6};

        let dir = tempfile::tempdir().unwrap();
        three_hops(dir.path(), ["5.6.7.8", "2001:db8::2", "vpn.example.com"]).await;
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        let remarked = rewrite_vpn_chain_routes(&mut cfgs, BOOT_ID).unwrap();
        assert_eq!(remarked, ["wg_b", "wg_c"]);

        let ids = ["wg_a", "wg_b", "wg_c"].map(|iface| chain_id(&cfgs, iface));
        assert_eq!(ids, [1, 2, 3]);
        for (iface, id) in ["wg_a", "wg_b", "wg_c"].into_iter().zip(ids) {
            let table = CHAIN_TABLE_BASE + u32::from(id);
            let mark = format!("{:#010x}/0xff000000", u32::from(id) << 24);
            let rule = section(&cfgs, &format!("vcm_{iface}"))
                .unwrap()
                .get::<NetworkRule>()
                .unwrap();
            assert_eq!(rule.mark.as_deref(), Some(mark.as_str()));
            assert_eq!(rule.lookup, Some(table));
            assert_eq!(rule.priority, Some(CHAIN_RULE_PRIORITY));
            assert!(rule.src.is_none());
            let rule6 = section(&cfgs, &format!("vcm6_{iface}"))
                .unwrap()
                .get::<NetworkRule6>()
                .unwrap();
            assert_eq!(rule6.mark.as_deref(), Some(mark.as_str()));
            assert_eq!(rule6.lookup, Some(table));
            let bound = section(&cfgs, &format!("vcm6_out_{iface}"))
                .unwrap()
                .get::<NetworkRule6>()
                .unwrap();
            assert_eq!(bound.out_iface.as_deref(), Some(iface));
            assert_eq!(bound.lookup, rule6.lookup);
            assert!(bound.mark.is_none());

            let route = section(&cfgs, &format!("vct_{iface}"))
                .unwrap()
                .get::<NetworkRoute>()
                .unwrap();
            assert_eq!(
                (route.interface.as_str(), route.target.as_str(), route.table),
                (iface, "0.0.0.0/0", Some(table))
            );
            let route6 = section(&cfgs, &format!("vct6_{iface}"))
                .unwrap()
                .get::<NetworkRoute6>()
                .unwrap();
            assert_eq!(
                (
                    route6.interface.as_str(),
                    route6.target.as_str(),
                    route6.table
                ),
                (iface, "::/0", Some(table))
            );
            let block = section(&cfgs, &format!("vctb_{iface}"))
                .unwrap()
                .get::<NetworkRoute>()
                .unwrap();
            assert_eq!(block.kind.as_deref(), Some("unreachable"));
            assert_eq!(block.table, Some(table));
            assert!(block.metric > route.metric);
            let block6 = section(&cfgs, &format!("vctb6_{iface}"))
                .unwrap()
                .get::<NetworkRoute6>()
                .unwrap();
            assert_eq!(block6.kind.as_deref(), Some("unreachable"));
            assert_eq!(block6.table, Some(table));
        }

        for (suffix, expected_priority) in [("block", 91), ("block_backup", 92)] {
            let reject = section(&cfgs, &format!("vcm_{suffix}"))
                .unwrap()
                .get::<NetworkRule>()
                .unwrap();
            let reject6 = section(&cfgs, &format!("vcm6_{suffix}"))
                .unwrap()
                .get::<NetworkRule6>()
                .unwrap();
            assert!(reject6.in_iface.is_none() && reject6.out_iface.is_none());
            for (mark, invert, action, priority, table) in [
                (
                    reject.mark,
                    reject.invert,
                    reject.action,
                    reject.priority,
                    reject.lookup,
                ),
                (
                    reject6.mark,
                    reject6.invert,
                    reject6.action,
                    reject6.priority,
                    reject6.lookup,
                ),
            ] {
                assert_eq!(mark.as_deref(), Some("0x0/0xff000000"));
                assert_eq!(invert, Some(true));
                assert_eq!(action.as_deref(), Some("unreachable"));
                assert_eq!(priority, Some(expected_priority));
                assert!(table.is_none());
            }
        }
        let last_rules: Vec<_> = cfgs["network"]
            .sections
            .iter()
            .rev()
            .filter(|s| matches!(s.ty().as_ref(), "rule" | "rule6"))
            .filter_map(|s| s.name().map(|name| name.into_owned()))
            .take(4)
            .collect();
        assert_eq!(
            last_rules,
            [
                "vcm6_block_backup",
                "vcm_block_backup",
                "vcm6_block",
                "vcm_block"
            ]
        );

        assert_eq!(interface_option(&cfgs, "wg_a", "fwmark"), None);
        assert_eq!(interface_option(&cfgs, "wg_a", "nohostroute"), None);
        assert_eq!(
            interface_option(&cfgs, "wg_b", "fwmark").as_deref(),
            Some("0x1000000")
        );
        assert_eq!(
            interface_option(&cfgs, "wg_c", "fwmark").as_deref(),
            Some("0x2000000")
        );
        for iface in ["wg_b", "wg_c"] {
            assert_eq!(
                interface_option(&cfgs, iface, "nohostroute").as_deref(),
                Some("1")
            );
        }
    }

    #[tokio::test]
    async fn test_chain_table_routes_ipv6_only_through_a_vpn_with_an_ipv6_address() {
        let dir = tempfile::tempdir().unwrap();
        setup_chain_with_ip_endpoints(dir.path());
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        rewrite_vpn_chain_routes(&mut cfgs, BOOT_ID).unwrap();
        assert!(section(&cfgs, "vct_wg_mullvad_dal").is_some());
        assert!(section(&cfgs, "vct6_wg_mullvad_dal").is_none());
        assert!(section(&cfgs, "vctb6_wg_mullvad_dal").is_some());
    }

    #[tokio::test]
    async fn test_endpoint_replacement_leaves_chain_routing_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        three_hops(dir.path(), ["5.6.7.8", "5.6.7.9", "5.6.7.10"]).await;
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        rewrite_vpn_chain_routes(&mut cfgs, BOOT_ID).unwrap();
        let before = chain_route_snapshot(&cfgs);
        let fwmark = interface_option(&cfgs, "wg_c", "fwmark");

        for addr in ["5.6.7.11", "2001:db8::3"] {
            set_peer_endpoint_host(&mut cfgs, "wg_c", Some(addr), &arena);
            assert!(rewrite_vpn_chain_routes(&mut cfgs, BOOT_ID)
                .unwrap()
                .is_empty());
            assert_eq!(chain_route_snapshot(&cfgs), before);
            assert_eq!(interface_option(&cfgs, "wg_c", "fwmark"), fwmark);
        }
    }

    #[tokio::test]
    async fn test_chain_id_is_not_reused_until_the_router_reboots() {
        let dir = tempfile::tempdir().unwrap();
        three_hops(dir.path(), ["5.6.7.8", "5.6.7.9", "5.6.7.10"]).await;
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        rewrite_vpn_chain_routes(&mut cfgs, BOOT_ID).unwrap();
        let before = chain_route_snapshot(&cfgs);
        assert!(rewrite_vpn_chain_routes(&mut cfgs, BOOT_ID)
            .unwrap()
            .is_empty());
        assert_eq!(chain_route_snapshot(&cfgs), before);

        update_client_metadata(&mut cfgs, &vpn_update("wg_c", "C", "Internet")).unwrap();
        let parent = client_by_interface(&cfgs, "wg_b").unwrap();
        retire_vpn_client(&mut cfgs, &parent, BOOT_ID).unwrap();
        assert_eq!(
            rewrite_vpn_chain_routes(&mut cfgs, BOOT_ID).unwrap(),
            ["wg_c"]
        );
        assert_eq!(chain_id(&cfgs, "wg_a"), 1);
        assert_eq!(chain_id(&cfgs, "wg_c"), 3);
        assert!(section(&cfgs, "vcm_wg_b").is_none());
        assert!(section(&cfgs, "vcm_block_backup").is_some());
        assert!(section(&cfgs, "vcm6_block_backup").is_some());
        assert_eq!(interface_option(&cfgs, "wg_c", "fwmark"), None);
        assert_eq!(interface_option(&cfgs, "wg_c", "nohostroute"), None);

        dump_all(dir.path(), cfgs).await.unwrap();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        cfgs["startwrt"]
            .append(
                &UciVpnClient {
                    interface: "wg_d".into(),
                    label: "D".into(),
                    target: "Internet".into(),
                    mtu: None,
                    server: None,
                    chain_id: None,
                    admin_web: None,
                    admin_ssh: None,
                },
                Some("wg_d"),
            )
            .unwrap();
        let mut next_boot = cfgs.clone();
        rewrite_vpn_chain_routes(&mut cfgs, BOOT_ID).unwrap();
        assert_eq!(chain_id(&cfgs, "wg_d"), 4);
        rewrite_vpn_chain_routes(&mut next_boot, "boot-b").unwrap();
        assert_eq!(chain_id(&next_boot, "wg_d"), 2);
    }

    #[tokio::test]
    async fn test_a_saved_fwmark_reserves_the_id_even_without_its_parent() {
        let dir = tempfile::tempdir().unwrap();
        three_hops(dir.path(), ["5.6.7.8", "5.6.7.9", "5.6.7.10"]).await;
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        rewrite_vpn_chain_routes(&mut cfgs, BOOT_ID).unwrap();
        cfgs["startwrt"].sections.retain(|s| {
            !s.get::<UciVpnClient>()
                .is_ok_and(|c| ["wg_b", "wg_c"].contains(&c.interface.as_str()))
        });
        cfgs["startwrt"]
            .append(
                &UciVpnClient {
                    interface: "wg_d".into(),
                    label: "D".into(),
                    target: "Internet".into(),
                    mtu: None,
                    server: None,
                    chain_id: None,
                    admin_web: None,
                    admin_ssh: None,
                },
                Some("wg_d"),
            )
            .unwrap();
        rewrite_vpn_chain_routes(&mut cfgs, "boot-b").unwrap();
        assert_eq!(chain_id(&cfgs, "wg_d"), 3);
    }

    #[tokio::test]
    async fn test_chain_routing_replaces_per_address_routes() {
        let dir = tempfile::tempdir().unwrap();
        three_hops(dir.path(), ["5.6.7.8", "5.6.7.9", "5.6.7.10"]).await;
        let network = std::fs::read_to_string(dir.path().join("network")).unwrap();
        std::fs::write(
            dir.path().join("network"),
            network
                + "config route 'vcr_wg_b'\n\toption interface 'wg_a'\n\toption target '5.6.7.9/32'\n\n\
                   config route 'vcrb_wg_b'\n\toption interface 'loopback'\n\toption target '5.6.7.9/32'\n\toption type 'unreachable'\n\toption metric '2048'\n",
        )
        .unwrap();
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        rewrite_vpn_chain_routes(&mut cfgs, BOOT_ID).unwrap();
        assert!(section(&cfgs, "vcr_wg_b").is_none());
        assert!(section(&cfgs, "vcrb_wg_b").is_none());
    }

    #[tokio::test]
    async fn test_a_legacy_chain_past_its_budget_keeps_the_ipv6_minimum() {
        let dir = tempfile::tempdir().unwrap();
        three_hops(dir.path(), ["2001:db8::1", "2001:db8::2", "2001:db8::3"]).await;
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        assert_eq!(fitting_mtu(&cfgs, "wg_c"), 1260);
        apply_vpn_mtus(&mut cfgs, &arena);
        assert_eq!(wg_interface(&cfgs, "wg_c").unwrap().mtu, Some(1280));
        assert_eq!(default_mtu(&cfgs, "wg_c"), 1280);
        assert_eq!(vpns_below_min_mtu(&cfgs), ["wg_c"]);
    }

    #[tokio::test]
    async fn test_unresolved_server_counts_as_ipv4_through_an_ipv4_target() {
        let dir = tempfile::tempdir().unwrap();
        three_hops(
            dir.path(),
            ["2001:db8::1", "2001:db8::2", "vpn.example.com"],
        )
        .await;
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        assert_eq!(place_server_names(&mut cfgs, &arena).unwrap(), ["wg_c"]);
        assert_eq!(fitting_mtu(&cfgs, "wg_c"), 1280);
    }

    #[tokio::test]
    async fn test_unbracket_endpoint_hosts_and_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        setup_chain_with_ipv6_endpoint(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        assert_eq!(
            unbracket_endpoint_hosts(&mut cfgs, &arena),
            vec!["wg_inner"]
        );
        let stored = cfgs["network"].dump_str();
        assert!(
            stored.contains("2001:db8::1") && !stored.contains("[2001:db8::1]"),
            "{stored}"
        );
        assert!(unbracket_endpoint_hosts(&mut cfgs, &arena).is_empty());

        let before = chain_route_snapshot(&cfgs);
        rewrite_vpn_chain_routes(&mut cfgs, BOOT_ID).unwrap();
        let after = chain_route_snapshot(&cfgs);
        assert_ne!(before, after, "missing chain routes must count as a change");
        rewrite_vpn_chain_routes(&mut cfgs, BOOT_ID).unwrap();
        assert_eq!(
            after,
            chain_route_snapshot(&cfgs),
            "a rebuild must be stable"
        );
    }
}
