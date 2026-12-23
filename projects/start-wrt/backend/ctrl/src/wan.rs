use rpc_toolkit::{from_fn_async_local, ParentHandler};
use serde::{Deserialize, Serialize};
use uciedit::openwrt::{
    DdnsService, InterfaceProto, NetworkDevice, NetworkInterface, UciSystemDns,
};
use uciedit::{dump_all, parse_all, read_all, Arena, TypedSection};

use crate::dns::{self, DnsServer};
use crate::invoke::Invoke;
use crate::prelude::*;
use crate::system::{get_wan_ipv6s, has_global_ipv6};
use crate::utils::{DeserializeStdin, HandlerExtSerde};
use crate::{profiles, vpn_client, CtrlContext};

/// Returns the serde-serialized string representation of an enum variant (e.g. "dhcp", "6rd").
fn serde_name(v: &impl Serialize) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

pub const WAN_INTERFACE: &str = "wan";
/// Ranks equal-prefix WAN routes behind profile routes.
/// More-specific WAN routes retain precedence. Explicit WAN metrics are preserved.
pub const WAN_ROUTE_METRIC: u32 = 10;
pub const WAN6_INTERFACE: &str = "wan6";
/// netifd alias for the `wan` interface's layer-3 device.
pub const WAN6_DEVICE: &str = "@wan";
const DDNS_SECTION: &str = "wan";

/// The `auto` option of a network interface, written without touching its other options.
#[derive(Debug, TypedSection, Default)]
#[uci(ty = "interface")]
struct InterfaceAutostart {
    #[uci(default)]
    auto: Option<bool>,
}

// ── IPv4 types ──────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, visit_rs::VisitVariants)]
#[serde(rename_all = "lowercase")]
pub enum WanIpv4Mode {
    Dhcp,
    Static,
    Pppoe,
}
rpc_toolkit::reflect_ts!(WanIpv4Mode);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct WanIpv4Response {
    pub mode: WanIpv4Mode,
    pub assigned_ip: Option<String>,
    /// Whether the WAN port has link. A failed read reports link.
    pub carrier: bool,
    pub address: Option<String>,
    pub netmask: Option<String>,
    pub gateway: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub device: Option<String>,
}
rpc_toolkit::reflect_ts!(WanIpv4Response);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct WanIpv4SetRequest {
    pub mode: WanIpv4Mode,
    pub address: Option<String>,
    pub netmask: Option<String>,
    pub gateway: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub device: Option<String>,
}
rpc_toolkit::reflect_ts!(WanIpv4SetRequest);

// ── IPv6 types ──────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, visit_rs::VisitVariants)]
#[serde(rename_all = "lowercase")]
pub enum WanIpv6Mode {
    Disabled,
    Slaac,
    #[serde(rename = "dhcpv6")]
    Dhcpv6,
    Static,
    #[serde(rename = "6rd")]
    SixRd,
}
rpc_toolkit::reflect_ts!(WanIpv6Mode);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct WanIpv6Response {
    pub mode: WanIpv6Mode,
    pub address: Option<String>,
    pub prefix: Option<String>,
    pub gateway: Option<String>,
    pub ip6prefix: Option<String>,
    pub ip6prefixlen: Option<String>,
    pub ip4prefixlen: Option<String>,
    pub border_relay: Option<String>,
    pub assigned_ipv6: Option<String>,
    /// Static mode: LAN prefix pool for sub-delegation, e.g. "2001:db8:abcd::/48"
    pub lan_prefix: Option<String>,
}
rpc_toolkit::reflect_ts!(WanIpv6Response);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct WanIpv6SetRequest {
    pub mode: WanIpv6Mode,
    pub address: Option<String>,
    pub prefix: Option<String>,
    pub gateway: Option<String>,
    pub ip6prefix: Option<String>,
    pub ip6prefixlen: Option<String>,
    pub ip4prefixlen: Option<String>,
    pub border_relay: Option<String>,
    /// Static mode: LAN prefix pool for sub-delegation, e.g. "2001:db8:abcd::/48"
    pub lan_prefix: Option<String>,
}
rpc_toolkit::reflect_ts!(WanIpv6SetRequest);

// ── MAC types ───────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, visit_rs::VisitVariants)]
#[serde(rename_all = "lowercase")]
pub enum MacStrategy {
    Router,
    Custom,
}
rpc_toolkit::reflect_ts!(MacStrategy);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct WanMacResponse {
    pub strategy: MacStrategy,
    pub mac: String,
    pub default_mac: String,
}
rpc_toolkit::reflect_ts!(WanMacResponse);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct WanMacSetRequest {
    pub strategy: MacStrategy,
    pub mac: Option<String>,
}
rpc_toolkit::reflect_ts!(WanMacSetRequest);

// ── DNS types ───────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, visit_rs::VisitVariants)]
#[serde(rename_all = "lowercase")]
pub enum DnsMode {
    Isp,
    Custom,
}
rpc_toolkit::reflect_ts!(DnsMode);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct WanDnsResponse {
    pub mode: DnsMode,
    pub servers: Vec<DnsServer>,
}
rpc_toolkit::reflect_ts!(WanDnsResponse);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct WanDnsSetRequest {
    pub mode: DnsMode,
    pub servers: Option<Vec<DnsServer>>,
}
rpc_toolkit::reflect_ts!(WanDnsSetRequest);

// ── DDNS types ──────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, visit_rs::VisitVariants)]
#[serde(rename_all = "lowercase")]
pub enum DdnsProvider {
    Dyndns,
    Noip,
    Cloudflare,
    Duckdns,
    Freedns,
}
rpc_toolkit::reflect_ts!(DdnsProvider);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct WanDdnsResponse {
    pub enabled: bool,
    pub provider: DdnsProvider,
    pub hostname: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub token: Option<String>,
    pub zone: Option<String>,
}
rpc_toolkit::reflect_ts!(WanDdnsResponse);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct WanDdnsSetRequest {
    pub enabled: bool,
    pub provider: DdnsProvider,
    pub hostname: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub token: Option<String>,
    pub zone: Option<String>,
}
rpc_toolkit::reflect_ts!(WanDdnsSetRequest);

// ── Provider mapping ────────────────────────────────────────

fn provider_to_service(p: &DdnsProvider) -> &'static str {
    match p {
        DdnsProvider::Dyndns => "dyndns.org",
        DdnsProvider::Noip => "no-ip.com",
        DdnsProvider::Cloudflare => "cloudflare.com-v4",
        DdnsProvider::Duckdns => "duckdns.org",
        // afraid.org's update-key flow; ddns-scripts dropped the old
        // "freedns.afraid.org" service name when it moved to JSON definitions
        DdnsProvider::Freedns => "afraid.org-keyauth",
    }
}

/// None for unknown service names (e.g. the never-launched "start9"),
/// which read back as the disabled default.
fn service_to_provider(s: &str) -> Option<DdnsProvider> {
    match s {
        "dyndns.org" => Some(DdnsProvider::Dyndns),
        "no-ip.com" => Some(DdnsProvider::Noip),
        "cloudflare.com-v4" => Some(DdnsProvider::Cloudflare),
        "duckdns.org" => Some(DdnsProvider::Duckdns),
        // "freedns.afraid.org" is the legacy name written by earlier builds
        "afraid.org-keyauth" | "freedns.afraid.org" => Some(DdnsProvider::Freedns),
        _ => None,
    }
}

// ── Route registration ──────────────────────────────────────

pub fn wan<C: CtrlContext + Clone>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "ipv4-get",
            from_fn_async_local(ipv4_get::<C>).with_display_serializable(),
        )
        .subcommand(
            "ipv4-set",
            from_fn_async_local(ipv4_set::<C>).with_display_serializable(),
        )
        .subcommand(
            "ipv6-get",
            from_fn_async_local(ipv6_get::<C>).with_display_serializable(),
        )
        .subcommand(
            "ipv6-set",
            from_fn_async_local(ipv6_set::<C>).with_display_serializable(),
        )
        .subcommand(
            "mac-get",
            from_fn_async_local(mac_get::<C>).with_display_serializable(),
        )
        .subcommand(
            "mac-set",
            from_fn_async_local(mac_set::<C>).with_display_serializable(),
        )
        .subcommand(
            "dns-get",
            from_fn_async_local(dns_get::<C>).with_display_serializable(),
        )
        .subcommand(
            "dns-set",
            from_fn_async_local(dns_set::<C>).with_display_serializable(),
        )
        .subcommand(
            "ddns-get",
            from_fn_async_local(ddns_get::<C>).with_display_serializable(),
        )
        .subcommand(
            "ddns-set",
            from_fn_async_local(ddns_set::<C>).with_display_serializable(),
        )
}

// ── Helpers ─────────────────────────────────────────────────

async fn get_assigned_wan_ip() -> Option<String> {
    let output = tokio::process::Command::new("ubus")
        .args(["call", "network.interface.wan", "status"])
        .invoke(ErrorKind::Network.into())
        .await
        .ok()?;
    let json: serde_json::Value = serde_json::from_slice(&output).ok()?;
    json.pointer("/ipv4-address/0/address")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

async fn get_wan_carrier(device: &str) -> bool {
    let Ok(output) = tokio::process::Command::new("ubus")
        .args([
            "call",
            "network.device",
            "status",
            &serde_json::json!({ "name": device }).to_string(),
        ])
        .invoke(ErrorKind::Network.into())
        .await
    else {
        return true;
    };
    serde_json::from_slice::<serde_json::Value>(&output)
        .ok()
        .and_then(|json| json.get("carrier")?.as_bool())
        .unwrap_or(true)
}

async fn get_default_mac(dev_name: &str) -> String {
    // Read the hardware MAC from the WAN device via ip link
    let output = tokio::process::Command::new("ip")
        .args(["link", "show", dev_name])
        .invoke(ErrorKind::Network.into())
        .await
        .ok();
    if let Some(out) = output {
        let stdout = String::from_utf8_lossy(&out);
        for line in stdout.lines() {
            if let Some(mac_line) = line.strip_prefix("    link/ether ") {
                if let Some(mac) = mac_line.split_whitespace().next() {
                    return mac.to_uppercase();
                }
            }
        }
    }
    "00:00:00:00:00:00".to_string()
}

// ── IPv4 handlers ───────────────────────────────────────────

#[instrument(skip_all)]
pub async fn ipv4_get<C: CtrlContext>(ctx: C) -> Result<WanIpv4Response, Error> {
    let effectful = ctx.effectful();
    let result = {
        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["network"]).await?;

        let mut found = None;
        for section in &cfgs["network"].sections {
            if section.name().as_deref() == Some(WAN_INTERFACE) {
                if let Some(iface) = section.get_typed::<NetworkInterface>()? {
                    let mode = match iface.proto {
                        InterfaceProto::STATIC => WanIpv4Mode::Static,
                        InterfaceProto::PPPOE => WanIpv4Mode::Pppoe,
                        _ => WanIpv4Mode::Dhcp,
                    };
                    found = Some((mode, iface));
                    break;
                }
            }
        }
        found
    };

    match result {
        Some((mode, iface)) => {
            let (assigned_ip, carrier) = if effectful {
                (
                    get_assigned_wan_ip().await,
                    get_wan_carrier(&iface.device).await,
                )
            } else {
                (None, true)
            };
            Ok(WanIpv4Response {
                mode,
                assigned_ip,
                carrier,
                address: iface.ipv4().map(|ip| ip.to_string()),
                netmask: iface.ipv4_netmask().map(|m| m.to_string()),
                gateway: iface.gateway,
                username: iface.username,
                password: iface.password,
                device: Some(iface.device),
            })
        }
        None => Err(Error::new(
            eyre!("WAN interface not found"),
            ErrorKind::MissingWanInterface,
        )),
    }
}

/// The resolvers a WAN interface takes under the stored system DNS mode.
///
/// Custom system DNS clears them; a static WAN otherwise resolves through its gateway.
pub(crate) struct WanDns {
    pub(crate) custom: bool,
}

impl WanDns {
    pub(crate) fn read(cfgs: &uciedit::Configs) -> Self {
        WanDns {
            custom: !dns::get_system_dns_servers(cfgs).is_empty(),
        }
    }

    /// Sets the interface's `peerdns` and `dns` and reports whether they changed.
    pub(crate) fn apply(&self, iface: &mut NetworkInterface) -> bool {
        let peerdns = if self.custom { "0" } else { "1" };
        let dns: Vec<String> = iface
            .gateway
            .clone()
            .filter(|_| !self.custom && iface.proto == InterfaceProto::STATIC)
            .into_iter()
            .collect();
        // netifd reads an absent peerdns as 1.
        if iface.peerdns.as_deref().unwrap_or("1") == peerdns && iface.dns == dns {
            return false;
        }
        iface.peerdns = Some(peerdns.to_string());
        iface.dns = dns;
        true
    }
}

/// Sets wan's and wan6's resolvers for the stored system DNS mode and reports whether any changed.
pub(crate) fn sync_wan_dns(cfgs: &mut uciedit::Configs) -> Result<bool, Error> {
    let wan_dns = WanDns::read(cfgs);
    let mut changed = false;
    for section in &mut cfgs["network"].sections {
        let name = section.name();
        if !matches!(name.as_deref(), Some(WAN_INTERFACE | WAN6_INTERFACE)) {
            continue;
        }
        let Some(mut iface) = section.get_typed::<NetworkInterface>()? else {
            continue;
        };
        if wan_dns.apply(&mut iface) {
            section.set(&iface)?;
            changed = true;
        }
    }
    Ok(changed)
}

/// One of a static WAN's addresses, which must be an IPv4 address.
fn static_wan_address(name: &str, value: Option<&str>) -> Result<std::net::Ipv4Addr, Error> {
    let value = value.ok_or_else(|| {
        Error::new(
            eyre!("A static WAN needs a {name}"),
            ErrorKind::InvalidRequest,
        )
    })?;
    value.parse().map_err(|_| {
        Error::new(
            eyre!("Static WAN {name} {value:?} is not an IPv4 address"),
            ErrorKind::InvalidRequest,
        )
    })
}

/// Rejects a static WAN without an address, a contiguous netmask and a gateway.
fn check_static_wan(req: &WanIpv4SetRequest) -> Result<(), Error> {
    static_wan_address("address", req.address.as_deref())?;
    let netmask = static_wan_address("netmask", req.netmask.as_deref())?;
    let mask = u32::from(netmask);
    if mask.leading_ones() + mask.trailing_zeros() != 32 {
        return Err(Error::new(
            eyre!("Static WAN netmask \"{netmask}\" is not contiguous"),
            ErrorKind::InvalidRequest,
        ));
    }
    static_wan_address("gateway", req.gateway.as_deref())?;
    Ok(())
}

#[instrument(skip_all)]
pub async fn ipv4_set<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(req): DeserializeStdin<WanIpv4SetRequest>,
) -> Result<(), Error> {
    if req.mode == WanIpv4Mode::Static {
        check_static_wan(&req)?;
    }
    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, &["network", "startwrt"]).await?;
        let below_min = vpn_client::vpns_below_min_mtu(&cfgs);
        let wan_dns = WanDns::read(&cfgs);

        let mut found = false;
        for section in &mut cfgs["network"].sections {
            if section.name().as_deref() == Some(WAN_INTERFACE) {
                if let Some(mut iface) = section.get_typed::<NetworkInterface>()? {
                    match req.mode {
                        WanIpv4Mode::Dhcp => {
                            iface.proto = InterfaceProto::DHCP;
                            iface.ipaddr = None;
                            iface.netmask = None;
                            iface.gateway = None;
                            iface.username = None;
                            iface.password = None;
                            iface.ipv6 = None;
                        }
                        WanIpv4Mode::Static => {
                            iface.proto = InterfaceProto::STATIC;
                            iface.ipaddr = req.address.as_ref().and_then(|a| a.parse().ok());
                            iface.netmask = req.netmask.as_ref().and_then(|n| n.parse().ok());
                            iface.gateway = req.gateway.clone();
                            iface.username = None;
                            iface.password = None;
                            iface.ipv6 = None;
                        }
                        WanIpv4Mode::Pppoe => {
                            iface.proto = InterfaceProto::PPPOE;
                            iface.username = req.username.clone();
                            iface.password = req.password.clone();
                            if let Some(dev) = &req.device {
                                iface.device = dev.clone();
                            }
                            iface.ipaddr = None;
                            iface.netmask = None;
                            iface.gateway = None;
                            iface.ipv6 = Some("1".to_string());
                        }
                    }
                    wan_dns.apply(&mut iface);
                    section.set(&iface)?;
                    found = true;
                    break;
                }
            }
        }
        if !found {
            return Err(Error::new(
                eyre!("WAN interface not found"),
                ErrorKind::MissingWanInterface,
            ));
        }

        vpn_client::guard_mtus_fit(&cfgs, &below_min)?;
        vpn_client::apply_vpn_mtus(&mut cfgs, &arena);
        let dump_result = dump_all(ctx.uci_root(), cfgs).await;
        drop(arena);
        match dump_result {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                crate::activity::log(
                    "wan",
                    "ipv4-updated",
                    false,
                    "Failed to update WAN IPv4",
                    Some(&err.to_string()),
                );
                return Err(err.into());
            }
            Ok(()) => {
                crate::activity::log(
                    "wan",
                    "ipv4-updated",
                    true,
                    &format!("Updated WAN IPv4 (mode: {})", serde_name(&req.mode)),
                    None,
                );
                if ctx.effectful() {
                    crate::wifi::restart_network().await;
                }
                return Ok(());
            }
        }
    }
}

// ── IPv6 handlers ───────────────────────────────────────────

fn default_wan6() -> NetworkInterface {
    NetworkInterface {
        device: WAN6_DEVICE.to_string(),
        proto: InterfaceProto::DHCPV6,
        reqaddress: Some("try".to_string()),
        reqprefix: Some("auto".to_string()),
        ..Default::default()
    }
}

#[instrument(skip_all)]
pub async fn ipv6_get<C: CtrlContext>(ctx: C) -> Result<WanIpv6Response, Error> {
    let arena = Arena::new();
    let cfgs = parse_all(ctx.uci_root(), &arena, &["network"]).await?;

    let mut wan6: Option<(NetworkInterface, bool)> = None;
    for section in &cfgs["network"].sections {
        if section.name().as_deref() == Some(WAN6_INTERFACE) {
            if let Some(iface) = section.get_typed::<NetworkInterface>()? {
                let autostart = section
                    .get_typed::<InterfaceAutostart>()?
                    .and_then(|a| a.auto)
                    .unwrap_or(true);
                wan6 = Some((iface, autostart));
                break;
            }
        }
    }

    let Some((iface, autostart)) = wan6 else {
        return Ok(WanIpv6Response {
            mode: WanIpv6Mode::Disabled,
            address: None,
            prefix: None,
            gateway: None,
            ip6prefix: None,
            ip6prefixlen: None,
            ip4prefixlen: None,
            border_relay: None,
            assigned_ipv6: None,
            lan_prefix: None,
        });
    };

    // Settings of a disabled wan6 are still reported.
    let configured = match iface.proto {
        InterfaceProto::NONE => WanIpv6Mode::Disabled,
        InterfaceProto::DHCPV6 => {
            if iface.reqaddress.as_deref() == Some("force") {
                WanIpv6Mode::Dhcpv6
            } else {
                WanIpv6Mode::Slaac
            }
        }
        InterfaceProto::STATIC => WanIpv6Mode::Static,
        InterfaceProto::SIXRD => WanIpv6Mode::SixRd,
        _ => WanIpv6Mode::Disabled,
    };

    let (address, prefix) = match configured {
        WanIpv6Mode::Slaac | WanIpv6Mode::Dhcpv6 => {
            let prefix = iface
                .reqprefix
                .filter(|p| p != "auto" && !p.is_empty())
                .map(|p| format!("/{}", p));
            (None, prefix)
        }
        _ => match &iface.ip6addr {
            Some(ip6addr) if !ip6addr.is_empty() => {
                let parts: Vec<&str> = ip6addr.splitn(2, '/').collect();
                (
                    Some(parts[0].to_string()),
                    parts.get(1).map(|p| format!("/{}", p)),
                )
            }
            _ => (None, None),
        },
    };

    // Drop arena before any .await — Arena is !Send
    drop(cfgs);
    drop(arena);

    let assigned_ipv6 = if ctx.effectful() {
        let addrs = get_wan_ipv6s().await.unwrap_or_default();
        // Prefer a Global Unicast Address: it's the only WAN scope that can back
        // inbound/published-port forwarding, and every consumer (the
        // published-ports IPv6 gate, the inbound endpoint list, the WAN IPv6
        // page) wants the reachable address. Fall back to the first address so a
        // ULA-only WAN still reports something truthful.
        addrs
            .iter()
            .copied()
            .find(|a| has_global_ipv6(std::slice::from_ref(a)))
            .or_else(|| addrs.first().copied())
            .map(|a| a.to_string())
    } else {
        None
    };

    // For Static mode, ip6prefix is the LAN delegation prefix.
    // For 6RD, ip6prefix is the tunnel parameter.
    let lan_prefix = if configured == WanIpv6Mode::Static {
        iface.ip6prefix.clone()
    } else {
        None
    };
    let sixrd_ip6prefix = if configured == WanIpv6Mode::SixRd {
        iface.ip6prefix
    } else {
        None
    };

    Ok(WanIpv6Response {
        mode: if autostart {
            configured
        } else {
            WanIpv6Mode::Disabled
        },
        address,
        prefix,
        gateway: iface.ip6gw,
        ip6prefix: sixrd_ip6prefix,
        ip6prefixlen: iface.ip6prefixlen.map(|p| format!("/{}", p)),
        ip4prefixlen: iface.ip4prefixlen.map(|p| format!("/{}", p)),
        border_relay: iface.peeraddr,
        assigned_ipv6,
        lan_prefix,
    })
}

#[instrument(skip_all)]
pub async fn ipv6_set<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(req): DeserializeStdin<WanIpv6SetRequest>,
) -> Result<(), Error> {
    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, &["network", "startwrt"]).await?;
        let below_min = vpn_client::vpns_below_min_mtu(&cfgs);
        let wan_dns = WanDns::read(&cfgs);

        let wan6_idx = cfgs["network"]
            .sections
            .iter()
            .position(|s| s.name().as_deref() == Some(WAN6_INTERFACE));

        if req.mode == WanIpv6Mode::Disabled {
            let idx = match wan6_idx {
                Some(idx) => idx,
                None => {
                    let mut wan6 = default_wan6();
                    wan_dns.apply(&mut wan6);
                    cfgs["network"].append(&wan6, Some(WAN6_INTERFACE))?;
                    cfgs["network"].sections.len() - 1
                }
            };
            cfgs["network"].sections[idx].set(&InterfaceAutostart { auto: Some(false) })?;
        } else {
            let reqprefix = req
                .prefix
                .as_ref()
                .map(|p| p.trim_start_matches('/').to_string())
                .filter(|p| !p.is_empty());

            let new_iface = match &req.mode {
                WanIpv6Mode::Slaac => NetworkInterface {
                    reqprefix: Some(reqprefix.unwrap_or_else(|| "auto".to_string())),
                    ..default_wan6()
                },
                WanIpv6Mode::Dhcpv6 => NetworkInterface {
                    device: WAN6_DEVICE.to_string(),
                    proto: InterfaceProto::DHCPV6,
                    reqaddress: Some("force".to_string()),
                    reqprefix: Some(reqprefix.unwrap_or_else(|| "auto".to_string())),
                    ..Default::default()
                },
                WanIpv6Mode::Static => {
                    let ip6addr = match (&req.address, &req.prefix) {
                        (Some(addr), Some(pfx)) => Some(format!("{}{}", addr, pfx)),
                        (Some(addr), None) => Some(addr.clone()),
                        _ => None,
                    };
                    // Parse lan_prefix "addr/len" into ip6prefix for odhcpd distribution
                    let ip6prefix = req.lan_prefix.clone();
                    NetworkInterface {
                        device: WAN6_DEVICE.to_string(),
                        proto: InterfaceProto::STATIC,
                        ip6addr,
                        ip6gw: req.gateway.clone(),
                        ip6prefix,
                        ..Default::default()
                    }
                }
                WanIpv6Mode::SixRd => NetworkInterface {
                    device: WAN6_DEVICE.to_string(),
                    proto: InterfaceProto::SIXRD,
                    peeraddr: req.border_relay.clone(),
                    ip6prefix: req.ip6prefix.clone(),
                    ip6prefixlen: req
                        .ip6prefixlen
                        .as_ref()
                        .map(|p| p.trim_start_matches('/').to_string()),
                    ip4prefixlen: req
                        .ip4prefixlen
                        .as_ref()
                        .map(|p| p.trim_start_matches('/').to_string()),
                    ..Default::default()
                },
                WanIpv6Mode::Disabled => unreachable!(),
            };

            if let Some(idx) = wan6_idx {
                let section = &mut cfgs["network"].sections[idx];
                let mut updated = new_iface;
                if let Some(existing) = section.get_typed::<NetworkInterface>()? {
                    updated.device = existing.device;
                    updated.dns = existing.dns;
                    updated.peerdns = existing.peerdns;
                    updated.macaddr = existing.macaddr;
                    updated.ip6assign = existing.ip6assign;
                }
                section.set(&updated)?;
                section.set(&InterfaceAutostart { auto: None })?;
            } else {
                let mut new_iface = new_iface;
                wan_dns.apply(&mut new_iface);
                cfgs["network"].append(&new_iface, Some(WAN6_INTERFACE))?;
            }
        }

        vpn_client::guard_mtus_fit(&cfgs, &below_min)?;
        vpn_client::apply_vpn_mtus(&mut cfgs, &arena);
        let dump_result = dump_all(ctx.uci_root(), cfgs).await;
        drop(arena);
        match dump_result {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                crate::activity::log(
                    "wan",
                    "ipv6-updated",
                    false,
                    "Failed to update WAN IPv6",
                    Some(&err.to_string()),
                );
                return Err(err.into());
            }
            Ok(()) => {
                crate::activity::log(
                    "wan",
                    "ipv6-updated",
                    true,
                    &format!("Updated WAN IPv6 (mode: {})", serde_name(&req.mode)),
                    None,
                );
                if ctx.effectful() {
                    // Disabling WAN IPv6 (or switching mode) drops the delegated
                    // prefix the LAN was subnetting; withdraw it from clients
                    // while it still exists. See deprecate_odhcpd_prefixes.
                    crate::deprecate_odhcpd_prefixes().await;
                    crate::wifi::restart_network().await;
                    let _ = crate::run_quiet_async(
                        tokio::process::Command::new("/etc/init.d/odhcpd").arg("restart"),
                    )
                    .await;
                }
                return Ok(());
            }
        }
    }
}

// ── MAC handlers ────────────────────────────────────────────

#[instrument(skip_all)]
pub async fn mac_get<C: CtrlContext>(ctx: C) -> Result<WanMacResponse, Error> {
    let arena = Arena::new();
    let cfgs = parse_all(ctx.uci_root(), &arena, &["network"]).await?;

    let mut wan_device_name: Option<String> = None;
    let mut device_macaddr: Option<String> = None;

    for section in &cfgs["network"].sections {
        if section.name().as_deref() == Some(WAN_INTERFACE) {
            if let Some(iface) = section.get_typed::<NetworkInterface>()? {
                wan_device_name = Some(iface.device.clone());
            }
        }
    }

    // Look up the device section for its MAC override
    if let Some(ref dev_name) = wan_device_name {
        for section in &cfgs["network"].sections {
            if let Some(device) = section.get_typed::<NetworkDevice>().ok().flatten() {
                if device.name == *dev_name {
                    device_macaddr = device.macaddr;
                    break;
                }
            }
        }
    }

    // Drop arena before any .await — Arena is !Send
    drop(cfgs);
    drop(arena);

    let default_mac = if ctx.effectful() {
        get_default_mac(wan_device_name.as_deref().unwrap_or("eth1")).await
    } else {
        "00:00:00:00:00:00".to_string()
    };

    let has_custom = device_macaddr.is_some();
    let effective_mac = device_macaddr.unwrap_or_else(|| default_mac.clone());

    Ok(WanMacResponse {
        strategy: if has_custom {
            MacStrategy::Custom
        } else {
            MacStrategy::Router
        },
        mac: effective_mac,
        default_mac,
    })
}

#[instrument(skip_all)]
pub async fn mac_set<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(req): DeserializeStdin<WanMacSetRequest>,
) -> Result<(), Error> {
    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, &["network"]).await?;

        // Find the WAN interface's device name
        let mut wan_device_name: Option<String> = None;
        for section in &cfgs["network"].sections {
            if section.name().as_deref() == Some(WAN_INTERFACE) {
                if let Some(iface) = section.get_typed::<NetworkInterface>()? {
                    wan_device_name = Some(iface.device.clone());
                }
            }
        }
        let dev_name = wan_device_name.ok_or_else(|| {
            Error::new(
                eyre!("WAN interface not found"),
                ErrorKind::MissingWanInterface,
            )
        })?;

        // Set macaddr on the device section, creating it if needed
        let mut found = false;
        for section in &mut cfgs["network"].sections {
            if let Some(mut device) = section.get_typed::<NetworkDevice>().ok().flatten() {
                if device.name == dev_name {
                    match req.strategy {
                        MacStrategy::Custom => {
                            device.macaddr = req.mac.clone();
                        }
                        MacStrategy::Router => {
                            device.macaddr = None;
                        }
                    }
                    section.set(&device)?;
                    found = true;
                    break;
                }
            }
        }
        if !found {
            if req.strategy == MacStrategy::Custom {
                let device = NetworkDevice {
                    name: dev_name,
                    ty: None,
                    ports: vec![],
                    macaddr: req.mac.clone(),
                };
                cfgs["network"].append(&device, None)?;
            }
            // Router strategy with no device section = already using hardware default
        }

        let dump_result = dump_all(ctx.uci_root(), cfgs).await;
        drop(arena);
        match dump_result {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                crate::activity::log(
                    "wan",
                    "mac-updated",
                    false,
                    "Failed to update WAN MAC address",
                    Some(&err.to_string()),
                );
                return Err(err.into());
            }
            Ok(()) => {
                crate::activity::log("wan", "mac-updated", true, "Updated WAN MAC address", None);
                if ctx.effectful() {
                    crate::wifi::restart_network().await;
                }
                return Ok(());
            }
        }
    }
}

// ── DNS handlers ────────────────────────────────────────────

#[instrument(skip_all)]
pub async fn dns_get<C: CtrlContext>(ctx: C) -> Result<WanDnsResponse, Error> {
    let arena = Arena::new();
    let cfgs = parse_all(ctx.uci_root(), &arena, &["startwrt"]).await?;

    let servers = dns::get_system_dns_servers(&cfgs);
    if !servers.is_empty() {
        Ok(WanDnsResponse {
            mode: DnsMode::Custom,
            servers,
        })
    } else {
        Ok(WanDnsResponse {
            mode: DnsMode::Isp,
            servers: vec![],
        })
    }
}

#[instrument(skip_all)]
pub async fn dns_set<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(req): DeserializeStdin<WanDnsSetRequest>,
) -> Result<(), Error> {
    if req.mode == DnsMode::Custom {
        let servers = req.servers.as_deref().unwrap_or_default();
        if servers.is_empty() {
            return Err(Error::new(
                eyre!("Custom DNS requires at least one server"),
                ErrorKind::InvalidRequest,
            ));
        }
        dns::check_dns_servers(servers)?;
    }

    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "dhcp", "firewall"],
        )
        .await?;

        // Remove existing system_dns section
        cfgs["startwrt"]
            .sections
            .retain(|s| s.name().as_deref() != Some("system_dns"));

        if req.mode == DnsMode::Custom {
            let servers = req.servers.clone().unwrap_or_default();
            cfgs["startwrt"].append(
                &UciSystemDns {
                    servers: dns::serialize_dns_server_list(&servers),
                },
                Some("system_dns"),
            )?;
        }

        sync_wan_dns(&mut cfgs)?;

        // Rewrite DNS forwarding (dnsmasq + firewall DNAT) for all profiles
        // so they pick up the new system DNS setting.
        profiles::rewrite_all_dns_forwarding(&mut cfgs)?;

        let dump_result = dump_all(ctx.uci_root(), cfgs).await;
        drop(arena);
        match dump_result {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                crate::activity::log(
                    "wan",
                    "dns-updated",
                    false,
                    "Failed to update WAN DNS",
                    Some(&err.to_string()),
                );
                return Err(err.into());
            }
            Ok(()) => {
                crate::activity::log(
                    "wan",
                    "dns-updated",
                    true,
                    &format!("Updated WAN DNS (mode: {})", serde_name(&req.mode)),
                    None,
                );
                if ctx.effectful() {
                    // Re-read configs to regenerate SmartDNS with the updated state
                    let smartdns_groups = dns::load_smartdns_groups(ctx.uci_root()).await?;
                    dns::apply_smartdns_groups(smartdns_groups).await?;
                    // Use reload_system() which restarts network + smartdns + firewall + dnsmasq
                    profiles::reload_system().await?;
                }
                return Ok(());
            }
        }
    }
}

// ── DDNS handlers ───────────────────────────────────────────

#[instrument(skip_all)]
pub async fn ddns_get<C: CtrlContext>(ctx: C) -> Result<WanDdnsResponse, Error> {
    let bytes = read_all(ctx.uci_root(), &["ddns"]).await?;
    let arena = Arena::new();
    let cfgs = bytes.parse(&arena)?;

    for section in &cfgs["ddns"].sections {
        if section.name().as_deref() == Some(DDNS_SECTION) {
            if let Some(svc) = section.get_typed::<DdnsService>()? {
                // Unknown service names fall through to the disabled default
                let Some(provider) = svc.service_name.as_deref().and_then(service_to_provider)
                else {
                    break;
                };
                let enabled = svc.enabled.as_deref() == Some("1");

                // For Cloudflare, domain holds the update script's `host@zone`
                // composite, so the FQDN lives in lookup_host; configs saved
                // before the composite existed stored the bare FQDN in domain
                // (no '@'), which reads back with zone: None
                let (hostname, zone) = match provider {
                    DdnsProvider::Cloudflare => {
                        let zone = svc
                            .domain
                            .as_deref()
                            .and_then(|d| d.split_once('@'))
                            .map(|(_, z)| z.to_string());
                        (svc.lookup_host.or(svc.domain), zone)
                    }
                    _ => (svc.domain.or(svc.lookup_host), None),
                };

                // For token-based providers (Cloudflare, DuckDNS, FreeDNS),
                // the password field stores the token
                let (username, password, token) = match provider {
                    DdnsProvider::Cloudflare | DdnsProvider::Duckdns | DdnsProvider::Freedns => {
                        (None, None, svc.password)
                    }
                    _ => (svc.username, svc.password, None),
                };

                return Ok(WanDdnsResponse {
                    enabled,
                    provider,
                    hostname,
                    username,
                    password,
                    token,
                    zone,
                });
            }
        }
    }

    Ok(WanDdnsResponse {
        enabled: false,
        provider: DdnsProvider::Dyndns,
        hostname: None,
        username: None,
        password: None,
        token: None,
        zone: None,
    })
}

#[instrument(skip_all)]
pub async fn ddns_set<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(req): DeserializeStdin<WanDdnsSetRequest>,
) -> Result<(), Error> {
    // Token-based providers use ddns-scripts' password option for the token
    let password = req.token.clone().or(req.password.clone());
    let (username, domain) = match &req.provider {
        // ddns-scripts' cloudflare script requires username to be the literal
        // "Bearer" for API-token auth, and domain in `host@zone` form — the
        // part after '@' feeds its `GET /zones?name=` lookup, so it must be
        // the zone's root domain ("@zone" alone targets the apex record)
        DdnsProvider::Cloudflare if req.enabled => {
            let hostname = req.hostname.as_deref().unwrap_or_default();
            let zone = req.zone.as_deref().unwrap_or_default();
            if zone.is_empty() {
                return Err(Error::new(
                    eyre!("Cloudflare requires the zone (the domain registered with Cloudflare, e.g. example.com)"),
                    ErrorKind::InvalidRequest,
                ));
            }
            let host = if hostname == zone {
                ""
            } else {
                hostname
                    .strip_suffix(zone)
                    .and_then(|h| h.strip_suffix('.'))
                    .filter(|h| !h.is_empty())
                    .ok_or_else(|| {
                        Error::new(
                            eyre!("hostname must be the zone itself or end with .{zone}"),
                            ErrorKind::InvalidRequest,
                        )
                    })?
            };
            (Some("Bearer".to_string()), Some(format!("{host}@{zone}")))
        }
        _ => (req.username.clone(), req.hostname.clone()),
    };

    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, &["ddns"]).await?;

        let ddns_idx = cfgs["ddns"]
            .sections
            .iter()
            .position(|s| s.name().as_deref() == Some(DDNS_SECTION));

        let new_svc = DdnsService {
            enabled: Some(if req.enabled { "1" } else { "0" }.to_string()),
            service_name: Some(provider_to_service(&req.provider).to_string()),
            ip_source: Some("network".to_string()),
            ip_network: Some("wan".to_string()),
            // Hotplug binding: re-run the update as soon as the WAN bounces
            // instead of waiting for the daemon's next check interval
            interface: Some("wan".to_string()),
            use_api_check: if req.provider == DdnsProvider::Cloudflare {
                Some("1".to_string())
            } else {
                None
            },
            username: if req.enabled { username.clone() } else { None },
            password: if req.enabled { password.clone() } else { None },
            domain: if req.enabled { domain.clone() } else { None },
            lookup_host: if req.enabled {
                req.hostname.clone()
            } else {
                None
            },
        };

        if let Some(idx) = ddns_idx {
            cfgs["ddns"].sections[idx].set(&new_svc)?;
        } else {
            cfgs["ddns"].append(&new_svc, Some(DDNS_SECTION))?;
        }

        let dump_result = dump_all(ctx.uci_root(), cfgs).await;
        drop(arena);
        match dump_result {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                crate::activity::log(
                    "wan",
                    "ddns-updated",
                    false,
                    "Failed to update DDNS",
                    Some(&err.to_string()),
                );
                return Err(err.into());
            }
            Ok(()) => {
                crate::activity::log(
                    "wan",
                    "ddns-updated",
                    true,
                    &format!("Updated DDNS (provider: {})", serde_name(&req.provider)),
                    None,
                );
                if ctx.effectful() {
                    let _ = crate::run_quiet_async(
                        tokio::process::Command::new("/etc/init.d/ddns").arg(if req.enabled {
                            "restart"
                        } else {
                            "stop"
                        }),
                    )
                    .await;
                }
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use rpc_toolkit::Context;
    use tokio::runtime::Runtime;

    use super::*;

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

    #[tokio::test]
    async fn every_wan_mode_keeps_the_factory_route_metric() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::copy(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../firstboot_config/network"),
            dir.path().join("network"),
        )
        .unwrap();
        let ctx = TestContext(dir.path().into());
        for mode in [WanIpv4Mode::Static, WanIpv4Mode::Pppoe, WanIpv4Mode::Dhcp] {
            ipv4_set(
                ctx.clone(),
                DeserializeStdin(WanIpv4SetRequest {
                    mode,
                    address: Some("203.0.113.9".into()),
                    netmask: Some("255.255.255.0".into()),
                    gateway: Some("203.0.113.1".into()),
                    username: Some("user".into()),
                    password: Some("pass".into()),
                    device: None,
                }),
            )
            .await
            .unwrap();
            let arena = Arena::new();
            let cfgs = parse_all(dir.path(), &arena, &["network"]).await.unwrap();
            let wan = cfgs["network"]
                .sections
                .iter()
                .find(|s| s.name().as_deref() == Some(WAN_INTERFACE))
                .unwrap()
                .get::<NetworkInterface>()
                .unwrap();
            assert_eq!(wan.metric, Some(WAN_ROUTE_METRIC));
        }
    }

    /// The wan6 proto and `auto` option as written to disk.
    async fn wan6_on_disk(dir: &std::path::Path) -> Option<(InterfaceProto, Option<bool>)> {
        let arena = Arena::new();
        let cfgs = parse_all(dir.to_path_buf(), &arena, &["network"])
            .await
            .unwrap();
        let section = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some(WAN6_INTERFACE))?;
        let iface = section.get_typed::<NetworkInterface>().unwrap()?;
        let auto = section.get_typed::<InterfaceAutostart>().unwrap()?.auto;
        Some((iface.proto, auto))
    }

    fn setup_network(dir: &std::path::Path) {
        std::fs::write(
            dir.join("network"),
            "\
config interface 'wan'
\toption device 'eth1'
\toption proto 'dhcp'

config interface 'wan6'
\toption device '@wan'
\toption proto 'dhcpv6'
",
        )
        .unwrap();
    }

    fn setup_ddns(dir: &std::path::Path) {
        std::fs::write(
            dir.join("ddns"),
            "\
config service 'wan'
\toption enabled '1'
\toption service_name 'dyndns.org'
\toption username 'myuser'
\toption password 'mypass'
\toption domain 'myhost.dyndns.org'
\toption lookup_host 'myhost.dyndns.org'
\toption ip_source 'network'
\toption ip_network 'wan'
",
        )
        .unwrap();
    }

    // ── IPv4 ──

    #[tokio::test]
    async fn ipv4_get_dhcp() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        let res = ipv4_get(ctx).await.unwrap();
        assert_eq!(res.mode, WanIpv4Mode::Dhcp);
        assert!(res.assigned_ip.is_none()); // effectful=false
        assert!(res.carrier);
    }

    #[tokio::test]
    async fn ipv4_set_static() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        ipv4_set(
            ctx.clone(),
            DeserializeStdin(WanIpv4SetRequest {
                mode: WanIpv4Mode::Static,
                address: Some("10.0.0.2".to_string()),
                netmask: Some("255.255.255.0".to_string()),
                gateway: Some("10.0.0.1".to_string()),
                username: None,
                password: None,
                device: None,
            }),
        )
        .await
        .unwrap();

        let res = ipv4_get(ctx).await.unwrap();
        assert_eq!(res.mode, WanIpv4Mode::Static);
        assert_eq!(res.address.as_deref(), Some("10.0.0.2"));
        assert_eq!(res.gateway.as_deref(), Some("10.0.0.1"));
    }

    #[tokio::test]
    async fn ipv4_set_pppoe() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        ipv4_set(
            ctx.clone(),
            DeserializeStdin(WanIpv4SetRequest {
                mode: WanIpv4Mode::Pppoe,
                address: None,
                netmask: None,
                gateway: None,
                username: Some("user@isp".to_string()),
                password: Some("secret".to_string()),
                device: None,
            }),
        )
        .await
        .unwrap();

        let res = ipv4_get(ctx).await.unwrap();
        assert_eq!(res.mode, WanIpv4Mode::Pppoe);
        assert_eq!(res.username.as_deref(), Some("user@isp"));
        let raw = std::fs::read_to_string(dir.path().join("network")).unwrap();
        assert!(raw.contains("option ipv6 '1'"));
    }

    #[tokio::test]
    async fn ipv4_set_dhcp_clears_pppoe_ipv6() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        ipv4_set(
            ctx.clone(),
            DeserializeStdin(WanIpv4SetRequest {
                mode: WanIpv4Mode::Pppoe,
                address: None,
                netmask: None,
                gateway: None,
                username: Some("user@isp".to_string()),
                password: Some("secret".to_string()),
                device: None,
            }),
        )
        .await
        .unwrap();
        ipv4_set(
            ctx.clone(),
            DeserializeStdin(WanIpv4SetRequest {
                mode: WanIpv4Mode::Dhcp,
                address: None,
                netmask: None,
                gateway: None,
                username: None,
                password: None,
                device: None,
            }),
        )
        .await
        .unwrap();

        let res = ipv4_get(ctx).await.unwrap();
        assert_eq!(res.mode, WanIpv4Mode::Dhcp);
        let raw = std::fs::read_to_string(dir.path().join("network")).unwrap();
        assert!(!raw.contains("option ipv6"));
        assert!(!raw.contains("option username"));
    }

    // ── IPv6 ──

    #[tokio::test]
    async fn ipv6_get_slaac() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        let res = ipv6_get(ctx).await.unwrap();
        // Default wan6 proto=dhcpv6 with no reqaddress → SLAAC
        assert_eq!(res.mode, WanIpv6Mode::Slaac);
    }

    #[tokio::test]
    async fn ipv6_get_unmanaged_proto() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("network"),
            "\
config interface 'wan'
\toption device 'eth1'
\toption proto 'dhcp'

config interface 'wan6'
\toption device '@wan'
\toption proto '6in4'
",
        )
        .unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        // A hand-configured proto startwrt doesn't manage reads back as
        // Disabled — it used to fail typed parsing and error the endpoint.
        let res = ipv6_get(ctx).await.unwrap();
        assert_eq!(res.mode, WanIpv6Mode::Disabled);
    }

    #[tokio::test]
    async fn ipv6_set_disabled() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        ipv6_set(
            ctx.clone(),
            DeserializeStdin(WanIpv6SetRequest {
                mode: WanIpv6Mode::Disabled,
                address: None,
                prefix: None,
                gateway: None,
                ip6prefix: None,
                ip6prefixlen: None,
                ip4prefixlen: None,
                border_relay: None,
                lan_prefix: None,
            }),
        )
        .await
        .unwrap();

        let res = ipv6_get(ctx).await.unwrap();
        assert_eq!(res.mode, WanIpv6Mode::Disabled);

        assert_eq!(
            wan6_on_disk(dir.path()).await,
            Some((InterfaceProto::DHCPV6, Some(false)))
        );
    }

    #[tokio::test]
    async fn ipv6_set_disabled_without_wan6() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("network"),
            "\
config interface 'wan'
\toption device 'eth1'
\toption proto 'dhcp'
",
        )
        .unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        ipv6_set(
            ctx.clone(),
            DeserializeStdin(WanIpv6SetRequest {
                mode: WanIpv6Mode::Disabled,
                address: None,
                prefix: None,
                gateway: None,
                ip6prefix: None,
                ip6prefixlen: None,
                ip4prefixlen: None,
                border_relay: None,
                lan_prefix: None,
            }),
        )
        .await
        .unwrap();

        let res = ipv6_get(ctx).await.unwrap();
        assert_eq!(res.mode, WanIpv6Mode::Disabled);

        assert_eq!(
            wan6_on_disk(dir.path()).await,
            Some((InterfaceProto::DHCPV6, Some(false)))
        );
    }

    #[tokio::test]
    async fn ipv6_set_gives_a_new_wan6_the_system_dns_mode() {
        const CUSTOM: &str = "config system_dns 'system_dns'\n\tlist servers '{\"address\":\"9.9.9.9\",\"ssl\":false}'\n";
        for (mode, startwrt, peerdns) in [
            (WanIpv6Mode::Disabled, CUSTOM, Some("0")),
            (WanIpv6Mode::Dhcpv6, CUSTOM, Some("0")),
            (WanIpv6Mode::Slaac, "", None),
        ] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("network"),
                "config interface 'wan'\n\toption device 'eth1'\n\toption proto 'dhcp'\n",
            )
            .unwrap();
            std::fs::write(dir.path().join("startwrt"), startwrt).unwrap();
            let ctx = TestContext(dir.path().to_path_buf());

            ipv6_set(
                ctx,
                DeserializeStdin(WanIpv6SetRequest {
                    mode: mode.clone(),
                    address: None,
                    prefix: None,
                    gateway: None,
                    ip6prefix: None,
                    ip6prefixlen: None,
                    ip4prefixlen: None,
                    border_relay: None,
                    lan_prefix: None,
                }),
            )
            .await
            .unwrap();

            let arena = Arena::new();
            let cfgs = parse_all(dir.path().to_path_buf(), &arena, &["network"])
                .await
                .unwrap();
            let wan6 = cfgs["network"]
                .sections
                .iter()
                .find(|s| s.name().as_deref() == Some(WAN6_INTERFACE))
                .and_then(|s| s.get_typed::<NetworkInterface>().unwrap())
                .unwrap();
            assert_eq!(wan6.peerdns.as_deref(), peerdns, "{mode:?}");
            assert!(wan6.dns.is_empty(), "{mode:?}");
        }
    }

    #[tokio::test]
    async fn ipv6_reenable_clears_autostart() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        for mode in [WanIpv6Mode::Disabled, WanIpv6Mode::Dhcpv6] {
            ipv6_set(
                ctx.clone(),
                DeserializeStdin(WanIpv6SetRequest {
                    mode,
                    address: None,
                    prefix: None,
                    gateway: None,
                    ip6prefix: None,
                    ip6prefixlen: None,
                    ip4prefixlen: None,
                    border_relay: None,
                    lan_prefix: None,
                }),
            )
            .await
            .unwrap();
        }

        let res = ipv6_get(ctx).await.unwrap();
        assert_eq!(res.mode, WanIpv6Mode::Dhcpv6);

        assert_eq!(
            wan6_on_disk(dir.path()).await,
            Some((InterfaceProto::DHCPV6, None))
        );
    }

    // ── MAC ──

    #[tokio::test]
    async fn mac_get_router_default() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        let res = mac_get(ctx).await.unwrap();
        assert_eq!(res.strategy, MacStrategy::Router);
    }

    #[tokio::test]
    async fn mac_set_custom() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        mac_set(
            ctx.clone(),
            DeserializeStdin(WanMacSetRequest {
                strategy: MacStrategy::Custom,
                mac: Some("AA:BB:CC:DD:EE:FF".to_string()),
            }),
        )
        .await
        .unwrap();

        let res = mac_get(ctx).await.unwrap();
        assert_eq!(res.strategy, MacStrategy::Custom);
        assert_eq!(res.mac, "AA:BB:CC:DD:EE:FF");
    }

    // ── DNS ──

    fn setup_startwrt(dir: &std::path::Path) {
        std::fs::write(
            dir.join("startwrt"),
            "\
config profile lan
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '1'
",
        )
        .unwrap();

        // dns_set now loads dhcp and firewall configs too
        if !dir.join("dhcp").exists() {
            std::fs::write(
                dir.join("dhcp"),
                "\
config dnsmasq
\toption domainneeded '1'
\toption localise_queries '1'
",
            )
            .unwrap();
        }
        if !dir.join("firewall").exists() {
            std::fs::write(
                dir.join("firewall"),
                "\
config zone
\toption name 'wan'
\tlist network 'wan'
\toption input 'REJECT'
\toption output 'ACCEPT'
\toption forward 'REJECT'

config zone
\toption name 'lan'
\tlist network 'lan'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'
",
            )
            .unwrap();
        }
    }

    #[tokio::test]
    async fn dns_get_isp_default() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        setup_startwrt(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        let res = dns_get(ctx).await.unwrap();
        assert_eq!(res.mode, DnsMode::Isp);
        assert!(res.servers.is_empty());
    }

    #[tokio::test]
    async fn dns_set_custom() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        setup_startwrt(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        dns_set(
            ctx.clone(),
            DeserializeStdin(WanDnsSetRequest {
                mode: DnsMode::Custom,
                servers: Some(vec![
                    DnsServer {
                        address: "1.1.1.1".into(),
                        ssl: false,
                    },
                    DnsServer {
                        address: "8.8.8.8".into(),
                        ssl: true,
                    },
                    DnsServer {
                        address: "2606:4700:4700::1111".into(),
                        ssl: false,
                    },
                ]),
            }),
        )
        .await
        .unwrap();

        let res = dns_get(ctx).await.unwrap();
        assert_eq!(res.mode, DnsMode::Custom);
        assert_eq!(
            res.servers,
            vec![
                DnsServer {
                    address: "1.1.1.1".into(),
                    ssl: false
                },
                DnsServer {
                    address: "8.8.8.8".into(),
                    ssl: true
                },
                DnsServer {
                    address: "2606:4700:4700::1111".into(),
                    ssl: false
                },
            ]
        );
    }

    // ── DDNS ──

    #[tokio::test]
    async fn ddns_get_existing() {
        let dir = tempfile::tempdir().unwrap();
        setup_ddns(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        let res = ddns_get(ctx).await.unwrap();
        assert!(res.enabled);
        assert_eq!(res.provider, DdnsProvider::Dyndns);
        assert_eq!(res.username.as_deref(), Some("myuser"));
        assert_eq!(res.hostname.as_deref(), Some("myhost.dyndns.org"));
    }

    #[tokio::test]
    async fn ddns_get_empty() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ddns"), "").unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        let res = ddns_get(ctx).await.unwrap();
        assert!(!res.enabled);
        assert_eq!(res.provider, DdnsProvider::Dyndns);
    }

    #[tokio::test]
    async fn ddns_get_stale_start9_reads_back_disabled() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("ddns"),
            "\
config service 'wan'
\toption enabled '1'
\toption service_name 'start9'
\toption ip_source 'network'
\toption ip_network 'wan'
",
        )
        .unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        let res = ddns_get(ctx).await.unwrap();
        assert!(!res.enabled);
        assert_eq!(res.provider, DdnsProvider::Dyndns);
        assert_eq!(res.hostname, None);
        assert_eq!(res.username, None);
        assert_eq!(res.password, None);
        assert_eq!(res.token, None);
    }

    #[tokio::test]
    async fn ddns_get_missing_service_name_reads_back_disabled() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("ddns"),
            "\
config service 'wan'
\toption enabled '1'
",
        )
        .unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        let res = ddns_get(ctx).await.unwrap();
        assert!(!res.enabled);
        assert_eq!(res.provider, DdnsProvider::Dyndns);
        assert_eq!(res.hostname, None);
    }

    #[tokio::test]
    async fn ddns_set_cloudflare() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ddns"), "").unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        ddns_set(
            ctx.clone(),
            DeserializeStdin(WanDdnsSetRequest {
                enabled: true,
                provider: DdnsProvider::Cloudflare,
                hostname: Some("mysite.example.com".to_string()),
                username: None,
                password: None,
                token: Some("cf-api-token-123".to_string()),
                zone: Some("example.com".to_string()),
            }),
        )
        .await
        .unwrap();

        // What ddns-scripts' cloudflare script requires on disk
        let raw = std::fs::read_to_string(dir.path().join("ddns")).unwrap();
        assert!(raw.contains("option username 'Bearer'"));
        assert!(raw.contains("option domain 'mysite@example.com'"));
        assert!(raw.contains("option lookup_host 'mysite.example.com'"));
        assert!(raw.contains("option interface 'wan'"));
        // Proxied records need the API check or every cycle looks stale
        assert!(raw.contains("option use_api_check '1'"));

        let res = ddns_get(ctx).await.unwrap();
        assert!(res.enabled);
        assert_eq!(res.provider, DdnsProvider::Cloudflare);
        assert_eq!(res.token.as_deref(), Some("cf-api-token-123"));
        assert_eq!(res.username, None);
        assert_eq!(res.hostname.as_deref(), Some("mysite.example.com"));
        assert_eq!(res.zone.as_deref(), Some("example.com"));
    }

    #[tokio::test]
    async fn ddns_set_cloudflare_apex_record() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ddns"), "").unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        ddns_set(
            ctx.clone(),
            DeserializeStdin(WanDdnsSetRequest {
                enabled: true,
                provider: DdnsProvider::Cloudflare,
                hostname: Some("example.com".to_string()),
                username: None,
                password: None,
                token: Some("cf-api-token-123".to_string()),
                zone: Some("example.com".to_string()),
            }),
        )
        .await
        .unwrap();

        let raw = std::fs::read_to_string(dir.path().join("ddns")).unwrap();
        assert!(raw.contains("option domain '@example.com'"));

        let res = ddns_get(ctx).await.unwrap();
        assert_eq!(res.hostname.as_deref(), Some("example.com"));
        assert_eq!(res.zone.as_deref(), Some("example.com"));
    }

    #[tokio::test]
    async fn ddns_set_cloudflare_requires_zone() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ddns"), "").unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        let err = ddns_set(
            ctx,
            DeserializeStdin(WanDdnsSetRequest {
                enabled: true,
                provider: DdnsProvider::Cloudflare,
                hostname: Some("mysite.example.com".to_string()),
                username: None,
                password: None,
                token: Some("cf-api-token-123".to_string()),
                zone: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("zone"));
    }

    #[tokio::test]
    async fn ddns_set_cloudflare_hostname_outside_zone_rejected() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ddns"), "").unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        for hostname in ["mysite.other.com", "fooexample.com", ".example.com"] {
            let err = ddns_set(
                ctx.clone(),
                DeserializeStdin(WanDdnsSetRequest {
                    enabled: true,
                    provider: DdnsProvider::Cloudflare,
                    hostname: Some(hostname.to_string()),
                    username: None,
                    password: None,
                    token: Some("cf-api-token-123".to_string()),
                    zone: Some("example.com".to_string()),
                }),
            )
            .await
            .unwrap_err();
            assert!(err.to_string().contains("end with"), "{hostname}");
        }
    }

    #[tokio::test]
    async fn ddns_get_legacy_cloudflare_bare_fqdn() {
        // Saved by builds that wrote the bare FQDN into domain (no '@')
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("ddns"),
            "\
config service 'wan'
\toption enabled '1'
\toption service_name 'cloudflare.com-v4'
\toption domain 'home.example.com'
\toption lookup_host 'home.example.com'
\toption password 'cf-api-token-123'
",
        )
        .unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        let res = ddns_get(ctx).await.unwrap();
        assert!(res.enabled);
        assert_eq!(res.provider, DdnsProvider::Cloudflare);
        assert_eq!(res.hostname.as_deref(), Some("home.example.com"));
        assert_eq!(res.token.as_deref(), Some("cf-api-token-123"));
        assert_eq!(res.zone, None);
    }

    #[tokio::test]
    async fn ddns_set_freedns_writes_keyauth_service() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ddns"), "").unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        ddns_set(
            ctx.clone(),
            DeserializeStdin(WanDdnsSetRequest {
                enabled: true,
                provider: DdnsProvider::Freedns,
                hostname: Some("myhost.mooo.com".to_string()),
                username: None,
                password: None,
                token: Some("freedns-update-key".to_string()),
                zone: None,
            }),
        )
        .await
        .unwrap();

        let raw = std::fs::read_to_string(dir.path().join("ddns")).unwrap();
        assert!(raw.contains("option service_name 'afraid.org-keyauth'"));
        assert!(raw.contains("option interface 'wan'"));
        // The API check is Cloudflare-specific
        assert!(!raw.contains("use_api_check"));

        let res = ddns_get(ctx).await.unwrap();
        assert!(res.enabled);
        assert_eq!(res.provider, DdnsProvider::Freedns);
        assert_eq!(res.token.as_deref(), Some("freedns-update-key"));
        assert_eq!(res.hostname.as_deref(), Some("myhost.mooo.com"));
    }

    #[tokio::test]
    async fn ddns_get_legacy_freedns_service_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("ddns"),
            "\
config service 'wan'
\toption enabled '1'
\toption service_name 'freedns.afraid.org'
\toption lookup_host 'myhost.mooo.com'
\toption password 'freedns-update-key'
",
        )
        .unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        let res = ddns_get(ctx).await.unwrap();
        assert!(res.enabled);
        assert_eq!(res.provider, DdnsProvider::Freedns);
        assert_eq!(res.token.as_deref(), Some("freedns-update-key"));
        assert_eq!(res.hostname.as_deref(), Some("myhost.mooo.com"));
    }

    #[tokio::test]
    async fn ipv4_static_auto_sets_gateway_as_wan_dns() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        setup_startwrt(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        for gateway in ["192.168.10.1", "192.168.10.254"] {
            ipv4_set(ctx.clone(), DeserializeStdin(static_wan(gateway)))
                .await
                .unwrap();
            assert_eq!(
                interface_resolvers(&ctx, WAN_INTERFACE).await.1,
                vec![gateway.to_string()]
            );
        }
        let res = dns_get(ctx).await.unwrap();
        assert_eq!(res.mode, DnsMode::Isp);
    }

    #[tokio::test]
    async fn ipv4_static_preserves_custom_dns() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        setup_startwrt(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        // Set custom system DNS first
        dns_set(
            ctx.clone(),
            DeserializeStdin(WanDnsSetRequest {
                mode: DnsMode::Custom,
                servers: Some(vec![DnsServer {
                    address: "1.1.1.1".into(),
                    ssl: false,
                }]),
            }),
        )
        .await
        .unwrap();

        // Switch to static — should NOT overwrite system DNS
        ipv4_set(
            ctx.clone(),
            DeserializeStdin(WanIpv4SetRequest {
                mode: WanIpv4Mode::Static,
                address: Some("192.168.10.69".to_string()),
                netmask: Some("255.255.255.0".to_string()),
                gateway: Some("192.168.10.1".to_string()),
                username: None,
                password: None,
                device: None,
            }),
        )
        .await
        .unwrap();

        let res = dns_get(ctx).await.unwrap();
        assert_eq!(res.mode, DnsMode::Custom);
        assert_eq!(
            res.servers,
            vec![DnsServer {
                address: "1.1.1.1".into(),
                ssl: false
            }]
        );
    }

    fn static_wan(gateway: &str) -> WanIpv4SetRequest {
        WanIpv4SetRequest {
            mode: WanIpv4Mode::Static,
            address: Some("192.168.10.69".to_string()),
            netmask: Some("255.255.255.0".to_string()),
            gateway: Some(gateway.to_string()),
            username: None,
            password: None,
            device: None,
        }
    }

    fn dns_request(mode: DnsMode) -> WanDnsSetRequest {
        WanDnsSetRequest {
            servers: (mode == DnsMode::Custom).then(|| {
                vec![DnsServer {
                    address: "9.9.9.9".into(),
                    ssl: false,
                }]
            }),
            mode,
        }
    }

    async fn interface_resolvers(ctx: &TestContext, name: &str) -> (Option<String>, Vec<String>) {
        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["network"])
            .await
            .unwrap();
        let iface = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some(name))
            .and_then(|s| s.get_typed::<NetworkInterface>().unwrap())
            .unwrap();
        (iface.peerdns, iface.dns)
    }

    #[tokio::test]
    async fn ipv4_set_preserves_wan6_resolvers() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("network"),
            "\
config interface 'wan'
\toption device 'eth1'
\toption proto 'dhcp'

config interface 'wan6'
\toption device '@wan'
\toption proto 'dhcpv6'
\toption peerdns '0'
\tlist dns '2001:db8::53'
",
        )
        .unwrap();
        setup_startwrt(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        ipv4_set(ctx.clone(), DeserializeStdin(static_wan("192.168.10.1")))
            .await
            .unwrap();
        assert_eq!(
            interface_resolvers(&ctx, WAN6_INTERFACE).await,
            (Some("0".into()), vec!["2001:db8::53".into()])
        );
    }

    #[tokio::test]
    async fn isp_dns_gives_a_static_wan_its_gateway_back() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        setup_startwrt(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        ipv4_set(ctx.clone(), DeserializeStdin(static_wan("192.168.10.1")))
            .await
            .unwrap();
        dns_set(ctx.clone(), DeserializeStdin(dns_request(DnsMode::Custom)))
            .await
            .unwrap();
        assert_eq!(
            interface_resolvers(&ctx, WAN_INTERFACE).await,
            (Some("0".into()), vec![]),
        );
        ipv4_set(ctx.clone(), DeserializeStdin(static_wan("192.168.10.254")))
            .await
            .unwrap();
        assert_eq!(
            interface_resolvers(&ctx, WAN_INTERFACE).await,
            (Some("0".into()), vec![]),
        );

        dns_set(ctx.clone(), DeserializeStdin(dns_request(DnsMode::Isp)))
            .await
            .unwrap();
        assert_eq!(
            interface_resolvers(&ctx, WAN_INTERFACE).await.1,
            vec!["192.168.10.254".to_string()]
        );
    }

    #[tokio::test]
    async fn dhcp_wan_after_static_takes_its_peers_resolvers() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        setup_startwrt(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        ipv4_set(ctx.clone(), DeserializeStdin(static_wan("192.168.10.1")))
            .await
            .unwrap();
        ipv4_set(
            ctx.clone(),
            DeserializeStdin(WanIpv4SetRequest {
                mode: WanIpv4Mode::Dhcp,
                address: None,
                netmask: None,
                gateway: None,
                username: None,
                password: None,
                device: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            interface_resolvers(&ctx, WAN_INTERFACE).await,
            (Some("1".into()), vec![])
        );
    }

    // ── IPv4 mode switching ──

    #[tokio::test]
    async fn ipv4_static_to_dhcp_clears_fields() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        // Set static first
        ipv4_set(
            ctx.clone(),
            DeserializeStdin(WanIpv4SetRequest {
                mode: WanIpv4Mode::Static,
                address: Some("10.0.0.2".to_string()),
                netmask: Some("255.255.255.0".to_string()),
                gateway: Some("10.0.0.1".to_string()),
                username: None,
                password: None,
                device: None,
            }),
        )
        .await
        .unwrap();

        // Switch back to DHCP
        ipv4_set(
            ctx.clone(),
            DeserializeStdin(WanIpv4SetRequest {
                mode: WanIpv4Mode::Dhcp,
                address: None,
                netmask: None,
                gateway: None,
                username: None,
                password: None,
                device: None,
            }),
        )
        .await
        .unwrap();

        let res = ipv4_get(ctx).await.unwrap();
        assert_eq!(res.mode, WanIpv4Mode::Dhcp);
        assert!(res.address.is_none(), "ipaddr should be cleared");
        assert!(res.netmask.is_none(), "netmask should be cleared");
        assert!(res.gateway.is_none(), "gateway should be cleared");
    }

    #[tokio::test]
    async fn ipv4_pppoe_to_dhcp_clears_fields() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        ipv4_set(
            ctx.clone(),
            DeserializeStdin(WanIpv4SetRequest {
                mode: WanIpv4Mode::Pppoe,
                address: None,
                netmask: None,
                gateway: None,
                username: Some("user@isp".to_string()),
                password: Some("secret".to_string()),
                device: None,
            }),
        )
        .await
        .unwrap();

        ipv4_set(
            ctx.clone(),
            DeserializeStdin(WanIpv4SetRequest {
                mode: WanIpv4Mode::Dhcp,
                address: None,
                netmask: None,
                gateway: None,
                username: None,
                password: None,
                device: None,
            }),
        )
        .await
        .unwrap();

        let res = ipv4_get(ctx).await.unwrap();
        assert_eq!(res.mode, WanIpv4Mode::Dhcp);
        assert!(res.username.is_none(), "username should be cleared");
        assert!(res.password.is_none(), "password should be cleared");
    }

    #[tokio::test]
    async fn ipv4_static_to_pppoe_clears_static_fields() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        ipv4_set(
            ctx.clone(),
            DeserializeStdin(WanIpv4SetRequest {
                mode: WanIpv4Mode::Static,
                address: Some("10.0.0.2".to_string()),
                netmask: Some("255.255.255.0".to_string()),
                gateway: Some("10.0.0.1".to_string()),
                username: None,
                password: None,
                device: None,
            }),
        )
        .await
        .unwrap();

        ipv4_set(
            ctx.clone(),
            DeserializeStdin(WanIpv4SetRequest {
                mode: WanIpv4Mode::Pppoe,
                address: None,
                netmask: None,
                gateway: None,
                username: Some("user@isp".to_string()),
                password: Some("secret".to_string()),
                device: None,
            }),
        )
        .await
        .unwrap();

        let res = ipv4_get(ctx).await.unwrap();
        assert_eq!(res.mode, WanIpv4Mode::Pppoe);
        assert_eq!(res.username.as_deref(), Some("user@isp"));
        assert!(res.address.is_none(), "ipaddr should be cleared");
        assert!(res.netmask.is_none(), "netmask should be cleared");
        assert!(res.gateway.is_none(), "gateway should be cleared");
    }

    // ── IPv6 all modes ──

    #[tokio::test]
    async fn ipv6_set_slaac() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        // Disable first, then set SLAAC
        ipv6_set(
            ctx.clone(),
            DeserializeStdin(WanIpv6SetRequest {
                mode: WanIpv6Mode::Disabled,
                address: None,
                prefix: None,
                gateway: None,
                ip6prefix: None,
                ip6prefixlen: None,
                ip4prefixlen: None,
                border_relay: None,
                lan_prefix: None,
            }),
        )
        .await
        .unwrap();

        ipv6_set(
            ctx.clone(),
            DeserializeStdin(WanIpv6SetRequest {
                mode: WanIpv6Mode::Slaac,
                address: None,
                prefix: None,
                gateway: None,
                ip6prefix: None,
                ip6prefixlen: None,
                ip4prefixlen: None,
                border_relay: None,
                lan_prefix: None,
            }),
        )
        .await
        .unwrap();

        let res = ipv6_get(ctx).await.unwrap();
        assert_eq!(res.mode, WanIpv6Mode::Slaac);
    }

    #[tokio::test]
    async fn ipv6_set_dhcpv6() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        ipv6_set(
            ctx.clone(),
            DeserializeStdin(WanIpv6SetRequest {
                mode: WanIpv6Mode::Dhcpv6,
                address: None,
                prefix: None,
                gateway: None,
                ip6prefix: None,
                ip6prefixlen: None,
                ip4prefixlen: None,
                border_relay: None,
                lan_prefix: None,
            }),
        )
        .await
        .unwrap();

        let res = ipv6_get(ctx).await.unwrap();
        assert_eq!(res.mode, WanIpv6Mode::Dhcpv6);
    }

    #[tokio::test]
    async fn ipv6_set_static() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        ipv6_set(
            ctx.clone(),
            DeserializeStdin(WanIpv6SetRequest {
                mode: WanIpv6Mode::Static,
                address: Some("fd00::2".to_string()),
                prefix: Some("/64".to_string()),
                gateway: Some("fd00::1".to_string()),
                ip6prefix: None,
                ip6prefixlen: None,
                ip4prefixlen: None,
                border_relay: None,
                lan_prefix: None,
            }),
        )
        .await
        .unwrap();

        let res = ipv6_get(ctx).await.unwrap();
        assert_eq!(res.mode, WanIpv6Mode::Static);
        assert_eq!(res.address.as_deref(), Some("fd00::2"));
        assert_eq!(res.prefix.as_deref(), Some("/64"));
        assert_eq!(res.gateway.as_deref(), Some("fd00::1"));
    }

    #[tokio::test]
    async fn ipv6_set_6rd() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        ipv6_set(
            ctx.clone(),
            DeserializeStdin(WanIpv6SetRequest {
                mode: WanIpv6Mode::SixRd,
                address: None,
                prefix: None,
                gateway: None,
                ip6prefix: Some("2001:db8::".to_string()),
                ip6prefixlen: Some("/32".to_string()),
                ip4prefixlen: Some("/0".to_string()),
                border_relay: Some("203.0.113.1".to_string()),
                lan_prefix: None,
            }),
        )
        .await
        .unwrap();

        let res = ipv6_get(ctx).await.unwrap();
        assert_eq!(res.mode, WanIpv6Mode::SixRd);
        assert_eq!(res.ip6prefix.as_deref(), Some("2001:db8::"));
        assert_eq!(res.ip6prefixlen.as_deref(), Some("/32"));
        assert_eq!(res.ip4prefixlen.as_deref(), Some("/0"));
        assert_eq!(res.border_relay.as_deref(), Some("203.0.113.1"));
    }

    // ── IPv6 mode switching ──

    #[tokio::test]
    async fn ipv6_static_to_slaac_clears_fields() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        ipv6_set(
            ctx.clone(),
            DeserializeStdin(WanIpv6SetRequest {
                mode: WanIpv6Mode::Static,
                address: Some("fd00::2".to_string()),
                prefix: Some("/64".to_string()),
                gateway: Some("fd00::1".to_string()),
                ip6prefix: None,
                ip6prefixlen: None,
                ip4prefixlen: None,
                border_relay: None,
                lan_prefix: None,
            }),
        )
        .await
        .unwrap();

        ipv6_set(
            ctx.clone(),
            DeserializeStdin(WanIpv6SetRequest {
                mode: WanIpv6Mode::Slaac,
                address: None,
                prefix: None,
                gateway: None,
                ip6prefix: None,
                ip6prefixlen: None,
                ip4prefixlen: None,
                border_relay: None,
                lan_prefix: None,
            }),
        )
        .await
        .unwrap();

        let res = ipv6_get(ctx).await.unwrap();
        assert_eq!(res.mode, WanIpv6Mode::Slaac);
        assert!(res.address.is_none(), "address should be cleared");
        assert!(res.gateway.is_none(), "gateway should be cleared");
    }

    #[tokio::test]
    async fn ipv6_6rd_to_disabled_keeps_fields() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        ipv6_set(
            ctx.clone(),
            DeserializeStdin(WanIpv6SetRequest {
                mode: WanIpv6Mode::SixRd,
                address: None,
                prefix: None,
                gateway: None,
                ip6prefix: Some("2001:db8::".to_string()),
                ip6prefixlen: Some("/32".to_string()),
                ip4prefixlen: Some("/0".to_string()),
                border_relay: Some("203.0.113.1".to_string()),
                lan_prefix: None,
            }),
        )
        .await
        .unwrap();

        ipv6_set(
            ctx.clone(),
            DeserializeStdin(WanIpv6SetRequest {
                mode: WanIpv6Mode::Disabled,
                address: None,
                prefix: None,
                gateway: None,
                ip6prefix: None,
                ip6prefixlen: None,
                ip4prefixlen: None,
                border_relay: None,
                lan_prefix: None,
            }),
        )
        .await
        .unwrap();

        let res = ipv6_get(ctx).await.unwrap();
        assert_eq!(res.mode, WanIpv6Mode::Disabled);
        assert_eq!(res.ip6prefix.as_deref(), Some("2001:db8::"));
        assert_eq!(res.ip6prefixlen.as_deref(), Some("/32"));
        assert_eq!(res.ip4prefixlen.as_deref(), Some("/0"));
        assert_eq!(res.border_relay.as_deref(), Some("203.0.113.1"));
    }

    // ── MAC revert ──

    #[tokio::test]
    async fn mac_custom_to_router_clears_macaddr() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        mac_set(
            ctx.clone(),
            DeserializeStdin(WanMacSetRequest {
                strategy: MacStrategy::Custom,
                mac: Some("AA:BB:CC:DD:EE:FF".to_string()),
            }),
        )
        .await
        .unwrap();

        mac_set(
            ctx.clone(),
            DeserializeStdin(WanMacSetRequest {
                strategy: MacStrategy::Router,
                mac: None,
            }),
        )
        .await
        .unwrap();

        let res = mac_get(ctx).await.unwrap();
        assert_eq!(res.strategy, MacStrategy::Router);
    }

    // ── DNS revert + dual interface ──

    #[tokio::test]
    async fn dns_custom_to_isp_clears_servers() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        setup_startwrt(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        dns_set(
            ctx.clone(),
            DeserializeStdin(WanDnsSetRequest {
                mode: DnsMode::Custom,
                servers: Some(vec![DnsServer {
                    address: "1.1.1.1".into(),
                    ssl: false,
                }]),
            }),
        )
        .await
        .unwrap();

        dns_set(
            ctx.clone(),
            DeserializeStdin(WanDnsSetRequest {
                mode: DnsMode::Isp,
                servers: None,
            }),
        )
        .await
        .unwrap();

        let res = dns_get(ctx).await.unwrap();
        assert_eq!(res.mode, DnsMode::Isp);
        assert!(res.servers.is_empty(), "servers should be cleared");
    }

    #[tokio::test]
    async fn dns_set_rejects_server_lists_the_form_refuses() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        setup_startwrt(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());
        let network = std::fs::read_to_string(dir.path().join("network")).unwrap();
        let startwrt = std::fs::read_to_string(dir.path().join("startwrt")).unwrap();
        let server = |address: &str| DnsServer {
            address: address.into(),
            ssl: false,
        };

        for servers in [
            None,
            Some(Vec::new()),
            Some(vec![server("dns.quad9.net")]),
            Some(vec![server("1.1.1.1"); 4]),
        ] {
            let err = dns_set(
                ctx.clone(),
                DeserializeStdin(WanDnsSetRequest {
                    mode: DnsMode::Custom,
                    servers,
                }),
            )
            .await
            .unwrap_err();
            assert_eq!(err.kind, ErrorKind::InvalidRequest);
        }
        assert_eq!(
            std::fs::read_to_string(dir.path().join("network")).unwrap(),
            network
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("startwrt")).unwrap(),
            startwrt
        );
    }

    #[tokio::test]
    async fn ipv4_set_rejects_a_static_wan_the_form_refuses() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        setup_startwrt(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());
        let network = std::fs::read_to_string(dir.path().join("network")).unwrap();

        for (address, netmask, gateway) in [
            (
                Some("192.168.001.050"),
                Some("255.255.255.0"),
                Some("192.168.1.1"),
            ),
            (None, Some("255.255.255.0"), Some("192.168.1.1")),
            (Some("192.168.1.50"), Some("24"), Some("192.168.1.1")),
            (
                Some("192.168.1.50"),
                Some("255.0.255.0"),
                Some("192.168.1.1"),
            ),
            (Some("192.168.1.50"), None, Some("192.168.1.1")),
            (
                Some("192.168.1.50"),
                Some("255.255.255.0"),
                Some("gw.example"),
            ),
            (Some("192.168.1.50"), Some("255.255.255.0"), None),
        ] {
            let err = ipv4_set(
                ctx.clone(),
                DeserializeStdin(WanIpv4SetRequest {
                    mode: WanIpv4Mode::Static,
                    address: address.map(Into::into),
                    netmask: netmask.map(Into::into),
                    gateway: gateway.map(Into::into),
                    username: None,
                    password: None,
                    device: None,
                }),
            )
            .await
            .unwrap_err();
            assert_eq!(
                err.kind,
                ErrorKind::InvalidRequest,
                "{address:?} {netmask:?} {gateway:?}"
            );
            if netmask == Some("255.0.255.0") {
                assert!(
                    err.to_string()
                        .contains("netmask \"255.0.255.0\" is not contiguous"),
                    "{err}"
                );
            }
        }
        assert_eq!(
            std::fs::read_to_string(dir.path().join("network")).unwrap(),
            network
        );
    }

    #[tokio::test]
    async fn dns_set_custom_rewrites_profile_dnsmasq() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        setup_startwrt(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        // Set system DNS to custom
        dns_set(
            ctx.clone(),
            DeserializeStdin(WanDnsSetRequest {
                mode: DnsMode::Custom,
                servers: Some(vec![DnsServer {
                    address: "9.9.9.9".into(),
                    ssl: false,
                }]),
            }),
        )
        .await
        .unwrap();

        // Verify that a per-profile dnsmasq section was created for the Admin profile
        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["dhcp", "network"])
            .await
            .unwrap();
        let has_dns_lan = cfgs["dhcp"]
            .sections
            .iter()
            .any(|s| s.name().as_deref() == Some("dns_lan"));
        assert!(
            has_dns_lan,
            "dns_set should create per-profile dnsmasq for existing profiles"
        );

        // Verify peerdns=0 on both WAN and WAN6
        for iface_name in &[WAN_INTERFACE, WAN6_INTERFACE] {
            let section = cfgs["network"]
                .sections
                .iter()
                .find(|s| s.name().as_deref() == Some(iface_name))
                .unwrap_or_else(|| panic!("missing {iface_name} section"));
            let iface = section.get_typed::<NetworkInterface>().unwrap().unwrap();
            assert_eq!(
                iface.peerdns.as_deref(),
                Some("0"),
                "peerdns should be 0 on {iface_name} in custom DNS mode"
            );
        }
    }

    #[tokio::test]
    async fn dns_set_isp_drops_profile_resolvers() {
        let dir = tempfile::tempdir().unwrap();
        setup_network(dir.path());
        setup_startwrt(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        // Set system DNS to custom first
        dns_set(
            ctx.clone(),
            DeserializeStdin(WanDnsSetRequest {
                mode: DnsMode::Custom,
                servers: Some(vec![DnsServer {
                    address: "9.9.9.9".into(),
                    ssl: false,
                }]),
            }),
        )
        .await
        .unwrap();

        // Switch back to ISP
        dns_set(
            ctx.clone(),
            DeserializeStdin(WanDnsSetRequest {
                mode: DnsMode::Isp,
                servers: None,
            }),
        )
        .await
        .unwrap();

        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["dhcp", "network"])
            .await
            .unwrap();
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
            "dns_set ISP should drop the custom resolvers"
        );
        assert_eq!(dns_lan.noresolv, None);

        // Verify peerdns=1 on both WAN and WAN6
        for iface_name in &[WAN_INTERFACE, WAN6_INTERFACE] {
            let section = cfgs["network"]
                .sections
                .iter()
                .find(|s| s.name().as_deref() == Some(iface_name))
                .unwrap_or_else(|| panic!("missing {iface_name} section"));
            let iface = section.get_typed::<NetworkInterface>().unwrap().unwrap();
            assert_eq!(
                iface.peerdns.as_deref(),
                Some("1"),
                "peerdns should be 1 on {iface_name} in ISP DNS mode"
            );
        }
    }

    // ── DDNS revert + provider switching ──

    #[tokio::test]
    async fn ddns_enable_then_disable() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ddns"), "").unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        ddns_set(
            ctx.clone(),
            DeserializeStdin(WanDdnsSetRequest {
                enabled: true,
                provider: DdnsProvider::Duckdns,
                hostname: Some("myhost".to_string()),
                username: None,
                password: None,
                token: Some("tok123".to_string()),
                zone: None,
            }),
        )
        .await
        .unwrap();

        ddns_set(
            ctx.clone(),
            DeserializeStdin(WanDdnsSetRequest {
                enabled: false,
                provider: DdnsProvider::Duckdns,
                hostname: None,
                username: None,
                password: None,
                token: None,
                zone: None,
            }),
        )
        .await
        .unwrap();

        let res = ddns_get(ctx).await.unwrap();
        assert!(!res.enabled);
    }

    #[tokio::test]
    async fn ddns_switch_provider_dyndns_to_duckdns() {
        let dir = tempfile::tempdir().unwrap();
        setup_ddns(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        // Start with dyndns (from setup_ddns), switch to duckdns
        ddns_set(
            ctx.clone(),
            DeserializeStdin(WanDdnsSetRequest {
                enabled: true,
                provider: DdnsProvider::Duckdns,
                hostname: Some("myhost.duckdns.org".to_string()),
                username: None,
                password: None,
                token: Some("duck-token".to_string()),
                zone: None,
            }),
        )
        .await
        .unwrap();

        let res = ddns_get(ctx).await.unwrap();
        assert_eq!(res.provider, DdnsProvider::Duckdns);
        assert_eq!(res.token.as_deref(), Some("duck-token"));
        assert_eq!(res.hostname.as_deref(), Some("myhost.duckdns.org"));
        assert!(
            res.username.is_none(),
            "username should not be set for token-based provider"
        );
    }

    #[tokio::test]
    async fn ddns_switch_away_from_cloudflare_clears_api_check() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ddns"), "").unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        ddns_set(
            ctx.clone(),
            DeserializeStdin(WanDdnsSetRequest {
                enabled: true,
                provider: DdnsProvider::Cloudflare,
                hostname: Some("mysite.example.com".to_string()),
                username: None,
                password: None,
                token: Some("cf-api-token-123".to_string()),
                zone: Some("example.com".to_string()),
            }),
        )
        .await
        .unwrap();

        ddns_set(
            ctx.clone(),
            DeserializeStdin(WanDdnsSetRequest {
                enabled: true,
                provider: DdnsProvider::Duckdns,
                hostname: Some("myhost.duckdns.org".to_string()),
                username: None,
                password: None,
                token: Some("duck-token".to_string()),
                zone: None,
            }),
        )
        .await
        .unwrap();

        let raw = std::fs::read_to_string(dir.path().join("ddns")).unwrap();
        assert!(!raw.contains("use_api_check"));
        assert!(!raw.contains("Bearer"));
        assert!(raw.contains("option interface 'wan'"));
    }
}
