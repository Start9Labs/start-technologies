//! Which gateway carries the router's own connections, and so those of every
//! profile without a gateway of its own.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::time::Duration;

use rpc_toolkit::{from_fn_async_local, HandlerExt, ParentHandler};
use serde::{Deserialize, Serialize};
use startos::util::FileLock;
use tracing::instrument;
use uciedit::openwrt::{FirewallZone, InterfaceProto, NetworkInterface, NetworkRule, NetworkRule6};
use uciedit::{dump_all, parse_all, Arena, Config, Configs, Section, TypedSection};

use crate::dns::{self, DnsServer};
use crate::prelude::*;
use crate::profiles::{self, DEFAULT_WAN_ZONE};
use crate::utils::{DeserializeStdin, HandlerExtSerde};
use crate::CtrlContext;

const SECTION: &str = "system_outbound";

/// Stored for a profile pinned to the WAN. Releases before the system gateway
/// stored `wan` on every profile that had not chosen a VPN.
const PINNED_WAN: &str = "direct";

/// Set by `router-outbound.nft` on the router's own connections.
const ROUTER_MARK: &str = "0x100/0x100";
const UNMARKED: &str = "0x0/0xffffffff";
/// Keeps transport and resolver sockets out of the router's VPN fallback.
pub(crate) const DIRECT_WAN_MARK: u32 = 0x200;
/// Installed by the package and the image. fw4 skips a missing include.
const NFT_PATH: &str = "/usr/share/startwrt/router-outbound.nft";
/// Names the sections package removal detaches from netifd and fw4.
const ROUTER_POLICY_PREFIX: &str = "router_outbound";
/// The chain of `router-outbound.nft` that drops marked packets bound for the WAN.
const DENY_CHAIN: &str = "startwrt_router_outbound_deny";
/// Prefixes the name of the rule that `live_protection` reads the gateway from.
const GATEWAY_RULE: &str = "StartWRT-Router-Gateway-";

const EGRESS_NFT_PATH: &str = "/usr/share/startwrt/vpn-egress.nft";
const EGRESS_PREFIX: &str = "startwrt_vpn_egress";
const EGRESS_DENY_CHAIN: &str = "startwrt_vpn_egress_deny";
const EGRESS_MARK: &str = "0x400/0x400";
const DNS_HOLD_PREFIX: &str = "startwrt_vpn_dns_hold";
const DNS_HOLD_CHAIN: &str = "startwrt_vpn_dns_hold";
const DNS_HOLD_MARK: &str = "0x800/0x800";
/// The set `router-outbound.nft` exempts.
const LOCAL_SET: &str = "router_outbound_local";
/// After the main table (32766) and the default table (32767).
const FALLBACK_PRIORITY: u32 = 32800;
const POLICY_LOCK: &str = "/var/lock/startwrt-outbound.lock";

pub(crate) fn direct_wan_fwmark() -> String {
    format!("{DIRECT_WAN_MARK:#x}")
}

pub(crate) async fn lock_policy() -> Result<FileLock, Error> {
    Ok(FileLock::new(POLICY_LOCK, true).await?)
}

pub(crate) async fn lock_live_policy(ctx: &impl CtrlContext) -> Result<Option<FileLock>, Error> {
    if ctx.effectful() {
        Ok(Some(lock_policy().await?))
    } else {
        Ok(None)
    }
}

#[derive(Debug, Default, TypedSection)]
#[uci(ty = "system_outbound")]
struct UciSystemOutbound {
    /// An outbound VPN's interface. Unset is the WAN.
    #[uci(default)]
    gateway: Option<String>,
    /// JSON-encoded `DnsServer`s for the router's own lookups alone.
    #[uci(default)]
    dns: Vec<String>,
}

/// The router's outbound settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct SystemOutbound {
    /// "wan" or an outbound VPN's interface. Profiles without a gateway of their
    /// own use it too.
    pub gateway: String,
    /// Servers for the router's own lookups, reached through `gateway`. Empty
    /// uses the gateway's DNS. Profiles never use them.
    pub dns: Vec<DnsServer>,
}
rpc_toolkit::reflect_ts!(SystemOutbound);

pub fn outbound<C: CtrlContext>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "get",
            from_fn_async_local(get::<C>).with_display_serializable(),
        )
        .subcommand("set", from_fn_async_local(set::<C>).no_display())
}

fn stored(startwrt: &Config<'_>) -> UciSystemOutbound {
    startwrt
        .sections
        .iter()
        .find(|section| section.name().as_deref() == Some(SECTION))
        .and_then(|section| section.get().ok())
        .unwrap_or_default()
}

pub(crate) fn system(startwrt: &Config<'_>) -> SystemOutbound {
    let stored = stored(startwrt);
    SystemOutbound {
        gateway: stored.gateway.unwrap_or_else(|| DEFAULT_WAN_ZONE.into()),
        dns: dns::parse_dns_server_list(&stored.dns),
    }
}

/// The gateway that carries a profile's traffic, given the one it chose.
pub(crate) fn effective(startwrt: &Config<'_>, chosen: Option<&str>) -> String {
    chosen.map_or_else(|| system(startwrt).gateway, str::to_owned)
}

/// The gateway a stored profile chose. None follows the system gateway.
pub(crate) fn from_stored(outbound: Option<&str>) -> Option<String> {
    match outbound {
        None | Some(DEFAULT_WAN_ZONE) => None,
        Some(PINNED_WAN) => Some(DEFAULT_WAN_ZONE.into()),
        Some(vpn) => Some(vpn.into()),
    }
}

pub(crate) fn to_stored(chosen: Option<&str>) -> Option<String> {
    chosen.map(|gateway| match gateway {
        DEFAULT_WAN_ZONE => PINNED_WAN.into(),
        vpn => vpn.into(),
    })
}

#[derive(TypedSection)]
#[uci(ty = "include")]
struct NftInclude {
    #[uci(rename = "type")]
    kind: String,
    path: String,
    position: String,
}

#[derive(TypedSection)]
#[uci(ty = "ipset")]
struct Ipset {
    name: String,
    family: String,
    #[uci(rename = "match")]
    matches: Vec<String>,
    #[uci(default)]
    entry: Vec<String>,
}

/// The IPv4 subnets of the interfaces outside the WAN, as `(address, prefix)`.
fn local_networks(cfgs: &Configs) -> Vec<(Ipv4Addr, u8)> {
    let wan: BTreeSet<String> = cfgs["firewall"]
        .sections
        .iter()
        .filter_map(|section| section.get::<FirewallZone>().ok())
        .filter(|zone| zone.name == DEFAULT_WAN_ZONE)
        .flat_map(|zone| zone.network)
        .collect();
    cfgs["network"]
        .sections
        .iter()
        .filter(|section| !section.name().is_some_and(|name| wan.contains(&*name)))
        .filter_map(|section| section.get::<NetworkInterface>().ok())
        .filter(|iface| iface.proto == InterfaceProto::STATIC)
        .filter_map(|iface| {
            let address = iface.ipv4().filter(|ip| !ip.is_loopback())?;
            let mask = u32::from(iface.ipv4_netmask()?);
            let subnet = Ipv4Addr::from(u32::from(address) & mask);
            Some((subnet, mask.count_ones() as u8))
        })
        .collect()
}

/// Removes generated policy, returning whether network and firewall changed.
pub(crate) fn remove_router_policy(cfgs: &mut Configs) -> (bool, bool) {
    remove_generated(
        cfgs,
        &[ROUTER_POLICY_PREFIX, EGRESS_PREFIX, DNS_HOLD_PREFIX],
    )
}

fn remove_generated(cfgs: &mut Configs, prefixes: &[&str]) -> (bool, bool) {
    let owned = |section: &Section<'_>| {
        matches!(&*section.ty(), "include" | "ipset" | "rule" | "rule6")
            && section
                .name()
                .is_some_and(|name| prefixes.iter().any(|prefix| name.starts_with(prefix)))
    };
    let mut remove = |name: &str| {
        let sections = &mut cfgs[name].sections;
        let before = sections.len();
        sections.retain(|section| !owned(section));
        sections.len() != before
    };
    (remove("network"), remove("firewall"))
}

/// Names the gateway that the ruleset was written for. nftables replaces rules on
/// every load, unlike a set's comment. Must accept: the output hook sees the WAN on
/// packets the mark reroutes to the VPN. `DENY_CHAIN` keeps the rest off the WAN.
#[derive(TypedSection)]
#[uci(ty = "rule")]
struct GatewayRule {
    name: String,
    dest: String,
    proto: Vec<String>,
    mark: String,
    target: String,
}

/// Keeps the router's own connections off the WAN, whatever routes exist.
fn append_protection(cfgs: &mut Configs, gateway: &str) -> Result<(), Error> {
    let entry = local_networks(cfgs)
        .into_iter()
        .map(|(subnet, prefix)| format!("{subnet}/{prefix}"))
        .collect();
    cfgs["firewall"].append(
        &Ipset {
            name: LOCAL_SET.into(),
            family: "ipv4".into(),
            matches: vec!["dest_net".into()],
            entry,
        },
        Some(LOCAL_SET),
    )?;
    cfgs["firewall"].append(
        &NftInclude {
            kind: "nftables".into(),
            path: NFT_PATH.into(),
            position: "table-pre".into(),
        },
        Some(ROUTER_POLICY_PREFIX),
    )?;
    cfgs["firewall"].append(
        &GatewayRule {
            name: format!("{GATEWAY_RULE}{gateway}"),
            dest: DEFAULT_WAN_ZONE.into(),
            proto: vec!["all".into()],
            mark: ROUTER_MARK.into(),
            target: "ACCEPT".into(),
        },
        Some(&format!("{ROUTER_POLICY_PREFIX}_gateway")),
    )?;
    Ok(())
}

/// Marks what the chains of `vpn-egress.nft` drop.
#[derive(TypedSection)]
#[uci(ty = "rule")]
struct MarkRule {
    name: String,
    src: String,
    #[uci(default)]
    dest: Option<String>,
    device: String,
    #[uci(default)]
    direction: Option<String>,
    proto: Vec<String>,
    #[uci(default)]
    dest_port: Option<String>,
    set_mark: String,
    target: String,
}

impl MarkRule {
    fn egress(device: String) -> [Self; 2] {
        ["in", "out"].map(|direction| Self {
            name: format!("StartWRT-VPN-Egress-{device}-{direction}"),
            src: "*".into(),
            dest: Some("*".into()),
            device: device.clone(),
            direction: Some(direction.into()),
            proto: vec!["all".into()],
            dest_port: None,
            set_mark: EGRESS_MARK.into(),
            target: "MARK".into(),
        })
    }

    fn dns_hold(device: String) -> Self {
        Self {
            name: format!("StartWRT-VPN-DNS-Hold-{device}"),
            src: "*".into(),
            dest: None,
            device,
            direction: None,
            proto: vec!["tcp".into(), "udp".into()],
            dest_port: Some("53".into()),
            set_mark: DNS_HOLD_MARK.into(),
            target: "MARK".into(),
        }
    }
}

/// Interfaces of the profiles that a VPN carries while `gateway` is the system gateway.
fn vpn_profiles(startwrt: &Config<'_>, gateway: &str) -> BTreeSet<String> {
    startwrt
        .sections
        .iter()
        .filter_map(|section| section.get::<profiles::UciProfile>().ok())
        .filter(|profile| {
            profile.chosen_gateway().as_deref().unwrap_or(gateway) != DEFAULT_WAN_ZONE
        })
        .map(|profile| profile.interface)
        .collect()
}

/// The devices that carry the profiles' clients, inbound VPN peers included.
fn ingress_devices(cfgs: &Configs, interfaces: &BTreeSet<String>) -> BTreeSet<String> {
    interfaces
        .iter()
        .map(|interface| profiles::interface_device(cfgs, interface))
        .chain(
            cfgs["startwrt"]
                .sections
                .iter()
                .filter_map(|section| section.get::<crate::vpn_server::UciVpnServer>().ok())
                .filter(|server| interfaces.contains(&server.profile_interface))
                .map(|server| server.interface),
        )
        .collect()
}

/// Call after changing a profile's gateway or devices.
pub(crate) fn reconcile_profile_guards(cfgs: &mut Configs) -> Result<(), Error> {
    let gateway = system(&cfgs["startwrt"]).gateway;
    let vpn = vpn_profiles(&cfgs["startwrt"], &gateway);
    let held = held_profiles(&cfgs["firewall"]);
    write_profile_guards(cfgs, vpn, held)
}

/// DNS holds belong to logical profiles, not their current devices.
fn held_profiles(firewall: &Config<'_>) -> BTreeSet<String> {
    firewall
        .sections
        .iter()
        .filter_map(|section| {
            let name = section.name()?;
            let suffix = name.strip_prefix(DNS_HOLD_PREFIX)?.strip_prefix('_')?;
            let (interface, _) = suffix.rsplit_once('_')?;
            Some(interface.to_owned())
        })
        .collect()
}

fn write_profile_guards(
    cfgs: &mut Configs,
    mut guarded: BTreeSet<String>,
    mut held: BTreeSet<String>,
) -> Result<(), Error> {
    held.retain(|interface| profiles::uci_profile(&cfgs["startwrt"], interface).is_some());
    guarded.extend(held.iter().cloned());
    remove_generated(cfgs, &[EGRESS_PREFIX, DNS_HOLD_PREFIX]);
    let devices = ingress_devices(cfgs, &guarded);
    if devices.is_empty() {
        return Ok(());
    }
    cfgs["firewall"].append(
        &NftInclude {
            kind: "nftables".into(),
            path: EGRESS_NFT_PATH.into(),
            position: "table-pre".into(),
        },
        Some(EGRESS_PREFIX),
    )?;
    append_marks(
        &mut cfgs["firewall"],
        EGRESS_PREFIX,
        devices.into_iter().flat_map(MarkRule::egress),
    )?;
    for interface in held {
        let prefix = format!("{DNS_HOLD_PREFIX}_{interface}");
        let devices = ingress_devices(cfgs, &BTreeSet::from([interface]));
        append_marks(
            &mut cfgs["firewall"],
            &prefix,
            devices.into_iter().map(MarkRule::dns_hold),
        )?;
    }
    Ok(())
}

fn append_marks(
    firewall: &mut Config<'_>,
    prefix: &str,
    rules: impl Iterator<Item = MarkRule>,
) -> Result<(), Error> {
    for (i, rule) in rules.enumerate() {
        firewall.append(&rule, Some(&format!("{prefix}_{i}")))?;
    }
    Ok(())
}

/// Load the WAN deny and DNS hold before saving a move onto a VPN.
/// The caller holds the policy lock and cancels an unsaved hold on failure.
pub(crate) async fn hold_profile(uci_root: &Path, interface: &str) -> Result<(), Error> {
    update_firewall(uci_root, |cfgs| stage_profile_hold(cfgs, interface)).await?;
    let held = async {
        crate::published_ports::reload_firewall_wait().await?;
        confirm_guards(uci_root).await
    }
    .await;
    held.map_err(|e| {
        tracing::error!("{e}");
        Error::new(
            eyre!(
                "The firewall could not hold the profile's traffic off the WAN, so the \
                 profile was not changed"
            ),
            ErrorKind::Network,
        )
    })
}

fn stage_profile_hold(cfgs: &mut Configs, interface: &str) -> Result<(), Error> {
    let gateway = system(&cfgs["startwrt"]).gateway;
    let vpn = vpn_profiles(&cfgs["startwrt"], &gateway);
    let mut held = held_profiles(&cfgs["firewall"]);
    held.insert(interface.to_owned());
    write_profile_guards(cfgs, vpn, held)
}

/// Cancels only this profile's unsaved hold.
pub(crate) async fn drop_unsaved_hold(uci_root: &Path, interface: &str) {
    let dropped = async {
        update_firewall(uci_root, |cfgs| release_unsaved_hold(cfgs, interface)).await?;
        crate::published_ports::reload_firewall_wait().await
    }
    .await;
    if let Err(e) = dropped {
        tracing::error!("Failed to restore the profile's firewall: {e}");
    }
}

fn release_unsaved_hold(cfgs: &mut Configs, interface: &str) -> Result<(), Error> {
    let gateway = system(&cfgs["startwrt"]).gateway;
    let vpn = vpn_profiles(&cfgs["startwrt"], &gateway);
    let mut held = held_profiles(&cfgs["firewall"]);
    if !vpn.contains(interface) && held.remove(interface) {
        write_profile_guards(cfgs, vpn, held)?;
    }
    Ok(())
}

/// Lets a moved profile look names up again, once no resolver runs with the
/// configuration from before the move. The caller holds the policy lock.
async fn finish_dns_hold(uci_root: &Path) -> Result<(), Error> {
    let held = {
        let arena = Arena::new();
        let cfgs = parse_all(uci_root, &arena, &["firewall"]).await?;
        !held_profiles(&cfgs["firewall"]).is_empty()
    };
    if !held {
        return Ok(());
    }
    crate::resolvers::replace(uci_root).await?;
    update_firewall(uci_root, |cfgs| {
        remove_generated(cfgs, &[DNS_HOLD_PREFIX]);
        reconcile_profile_guards(cfgs)
    })
    .await?;
    crate::published_ports::reload_firewall_wait().await
}

/// `finish_dns_hold` for a caller without the policy lock.
pub async fn heal_dns_hold(uci_root: &Path) -> Result<(), Error> {
    let _lock = lock_policy().await?;
    finish_dns_hold(uci_root).await
}

pub(crate) async fn finish_profile_move(uci_root: &Path) -> Result<(), Error> {
    confirm_guards(uci_root).await?;
    finish_dns_hold(uci_root).await
}

/// Writes only the firewall.
async fn update_firewall(
    uci_root: &Path,
    edit: impl Fn(&mut Configs) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(uci_root, &arena, PROTECTION_CONFIGS).await?;
        edit(&mut cfgs)?;
        cfgs.remove("network");
        cfgs.remove("startwrt");
        match dump_all(uci_root, cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => retries -= 1,
            Err(e) => return Err(e.into()),
            Ok(()) => return Ok(()),
        }
    }
}

/// Sends the router's own connections to the selected VPN.
/// The firewall holds them off WAN without the policy routes.
pub(crate) fn rewrite_router_policy(cfgs: &mut Configs) -> Result<(), Error> {
    remove_generated(cfgs, &[ROUTER_POLICY_PREFIX]);
    reconcile_profile_guards(cfgs)?;
    let gateway = system(&cfgs["startwrt"]).gateway;
    if gateway == DEFAULT_WAN_ZONE {
        return Ok(());
    }
    let table = routing_table(cfgs, &gateway)?;
    append_protection(cfgs, &gateway)?;
    let marked = || Some(ROUTER_MARK.to_string());
    let router = || Some("loopback".to_string());
    let refuse = || Some("unreachable".to_string());
    // Two reject priorities keep one installed while netifd replaces its rules.
    // Unmarked sockets can use the VPN when the main table has no route.
    let rules = [
        ("table", None, marked(), Some(table), None, 96),
        ("block", None, marked(), None, refuse(), 97),
        ("block_backup", None, marked(), None, refuse(), 98),
        (
            "fallback",
            router(),
            Some(UNMARKED.into()),
            Some(table),
            None,
            FALLBACK_PRIORITY,
        ),
    ];
    for (role, in_iface, mark, lookup, action, priority) in rules {
        cfgs["network"].append(
            &NetworkRule {
                in_iface: in_iface.clone(),
                mark: mark.clone(),
                lookup,
                action: action.clone(),
                priority: Some(priority),
                ..Default::default()
            },
            Some(&format!("{ROUTER_POLICY_PREFIX}_{role}")),
        )?;
        cfgs["network"].append(
            &NetworkRule6 {
                in_iface,
                mark,
                lookup,
                action,
                priority: Some(priority),
                ..Default::default()
            },
            Some(&format!("{ROUTER_POLICY_PREFIX}6_{role}")),
        )?;
    }
    Ok(())
}

fn routing_table(cfgs: &Configs, gateway: &str) -> Result<u32, Error> {
    crate::vpn_client::routing_table(cfgs, gateway).ok_or_else(|| {
        Error::new(
            eyre!("outbound VPN {gateway} has no routing table"),
            ErrorKind::NotFound,
        )
    })
}

#[derive(TypedSection)]
#[uci(ty = "timeserver")]
struct TimeServer {
    #[uci(default)]
    server: Vec<String>,
}

/// Names resolved over the WAN whatever gateway the router uses: the time
/// servers, and the servers of the VPNs that connect over the WAN. A tunnel
/// needs its server's address and a correct clock before it can come up.
pub(crate) fn wan_resolved_names(cfgs: &Configs) -> BTreeSet<String> {
    cfgs["system"]
        .sections
        .iter()
        .filter_map(|section| section.get::<TimeServer>().ok())
        .flat_map(|time| time.server)
        .chain(crate::vpn_client::wan_connected_server_hosts(cfgs))
        .filter(|name| name.parse::<IpAddr>().is_err() && !name.contains(['/', '#', '@']))
        .collect()
}

#[instrument(skip_all)]
pub async fn get<C: CtrlContext>(ctx: C) -> Result<SystemOutbound, Error> {
    let arena = Arena::new();
    let cfgs = uciedit::read_all(ctx.uci_root(), &["startwrt"])
        .await?
        .parse(&arena)?;
    Ok(system(&cfgs["startwrt"]))
}

fn set_config<C: CtrlContext>(
    ctx: &C,
    cfgs: &mut Configs,
    req: &SystemOutbound,
) -> Result<Change, Error> {
    crate::vpn_client::guard_outbound_available(cfgs, &req.gateway)?;

    let change = if system(&cfgs["startwrt"]).gateway == req.gateway {
        Change::Dns
    } else {
        Change::Gateway
    };
    profiles::upsert_named(
        &mut cfgs["startwrt"],
        SECTION,
        &UciSystemOutbound {
            gateway: (req.gateway != DEFAULT_WAN_ZONE).then(|| req.gateway.clone()),
            dns: dns::serialize_dns_server_list(&req.dns),
        },
    )?;
    if change == Change::Gateway {
        rewrite_followers(ctx, cfgs)?;
    }
    rewrite_router_policy(cfgs)?;
    profiles::rewrite_all_dns_forwarding(cfgs)?;
    Ok(change)
}

/// Rewrites the profiles that follow the system gateway for the stored one.
fn rewrite_followers<C: CtrlContext>(ctx: &C, cfgs: &mut Configs) -> Result<(), Error> {
    profiles::reapply_followers(ctx, cfgs)?;
    let gateway = system(&cfgs["startwrt"]).gateway;
    if gateway != DEFAULT_WAN_ZONE {
        profiles::ensure_vpn_outbound_zone(cfgs, &gateway)?;
    }
    profiles::cleanup_orphaned_vpn_zones(cfgs);
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Gateway,
    /// The router's own lookups alone.
    Dns,
}

const PROTECTION_CONFIGS: &[&str] = &["network", "firewall", "startwrt"];

fn stage_protection(cfgs: &mut Configs, gateway: &str) -> Result<(), Error> {
    remove_generated(cfgs, &[ROUTER_POLICY_PREFIX]);
    append_protection(cfgs, gateway)?;
    let vpn = vpn_profiles(&cfgs["startwrt"], gateway);
    let held = held_profiles(&cfgs["firewall"]);
    write_profile_guards(cfgs, vpn, held)
}

/// Loads the WAN denies of the router and its followers before the VPN is saved.
async fn protect(uci_root: &Path, gateway: &str) -> Result<(), Error> {
    update_firewall(uci_root, |cfgs| stage_protection(cfgs, gateway)).await?;
    reload_router_firewall(uci_root, Some(gateway)).await
}

async fn activate(uci_root: &Path, change: Change) -> Result<(), Error> {
    let saved = saved_vpn(uci_root).await?;
    reload_router_firewall(uci_root, saved.as_ref().map(|vpn| &*vpn.gateway)).await?;
    dns::regenerate_smartdns(uci_root).await?;
    // A retry of a saved gateway must still install its missing routes.
    if change == Change::Gateway || !router_rules_match(saved.as_ref()).await {
        profiles::reload_system_full().await?;
    } else {
        crate::devices::reload_dnsmasq_checked().await?;
    }
    confirm_active(saved.as_ref()).await?;
    finish_dns_hold(uci_root).await
}

struct SavedVpn {
    gateway: String,
    table: String,
}

/// None for the WAN.
async fn saved_vpn(uci_root: &Path) -> Result<Option<SavedVpn>, Error> {
    let arena = Arena::new();
    let cfgs = uciedit::read_all(uci_root, &["startwrt"])
        .await?
        .parse(&arena)?;
    let gateway = system(&cfgs["startwrt"]).gateway;
    if gateway == DEFAULT_WAN_ZONE {
        return Ok(None);
    }
    let table = routing_table(&cfgs, &gateway)?.to_string();
    Ok(Some(SavedVpn { gateway, table }))
}

/// Verifies the ruleset that is live. fw4 can skip the include, and can report
/// success for a ruleset nftables refused.
async fn reload_router_firewall(uci_root: &Path, gateway: Option<&str>) -> Result<(), Error> {
    crate::published_ports::reload_firewall_wait().await?;
    if live_protection().await.as_deref() != gateway {
        return Err(inactive_policy());
    }
    confirm_guards(uci_root).await
}

/// Whether the live ruleset holds every generated guard.
async fn confirm_guards(uci_root: &Path) -> Result<(), Error> {
    let names: Vec<String> = {
        let arena = Arena::new();
        let cfgs = parse_all(uci_root, &arena, &["firewall"]).await?;
        cfgs["firewall"]
            .sections
            .iter()
            .filter(|section| {
                section.name().is_some_and(|name| {
                    name.starts_with(EGRESS_PREFIX) || name.starts_with(DNS_HOLD_PREFIX)
                })
            })
            .filter_map(|section| section.get::<MarkRule>().ok())
            .map(|rule| rule.name)
            .collect()
    };
    let live = names.is_empty()
        || live_table()
            .await
            .is_some_and(|table| guards_are_live(&table, &names));
    if !live {
        return Err(inactive_policy());
    }
    Ok(())
}

fn guards_are_live(table: &str, names: &[String]) -> bool {
    [EGRESS_DENY_CHAIN, DNS_HOLD_CHAIN]
        .iter()
        .all(|name| chain(table, name).is_some_and(|body| body.contains(" drop")))
        && names
            .iter()
            .all(|name| table.contains(&format!("!fw4: {name}\"")))
}

/// netifd applies its rules after the reload command returns.
async fn confirm_active(saved: Option<&SavedVpn>) -> Result<(), Error> {
    let gateway = saved.map(|vpn| &*vpn.gateway);
    for _ in 0..40 {
        if live_protection().await.as_deref() == gateway && router_rules_match(saved).await {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Err(inactive_policy())
}

fn inactive_policy() -> Error {
    Error::new(
        eyre!("The gateway was saved, but its firewall or routing policy did not take effect"),
        ErrorKind::Network,
    )
}

async fn live_protection() -> Option<String> {
    live_gateway(&live_table().await?)
}

async fn live_table() -> Option<String> {
    let output = tokio::process::Command::new("nft")
        .args(["list", "table", "inet", "fw4"])
        .output()
        .await
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn chain<'a>(table: &'a str, name: &str) -> Option<&'a str> {
    let (_, body) = table.split_once(&format!("\n\tchain {name} {{"))?;
    Some(body.split_once("\n\t}")?.0)
}

/// The VPN whose deny is live. A reload empties the chains of an include it skips.
fn live_gateway(table: &str) -> Option<String> {
    if !chain(table, DENY_CHAIN)?.contains(" drop") {
        return None;
    }
    protected_gateway(chain(table, "output_wan")?)
}

fn protected_gateway(output_wan: &str) -> Option<String> {
    output_wan
        .lines()
        .find_map(|line| line.split_once(GATEWAY_RULE)?.1.strip_suffix('"'))
        .map(str::to_owned)
}

async fn router_rules_match(saved: Option<&SavedVpn>) -> bool {
    let lookup = saved.map(|vpn| &*vpn.table);
    for family in ["-4", "-6"] {
        let Ok(output) = tokio::process::Command::new("ip")
            .args([family, "rule"])
            .output()
            .await
        else {
            return false;
        };
        if !output.status.success()
            || !rule_listing_matches(&String::from_utf8_lossy(&output.stdout), lookup)
        {
            return false;
        }
    }
    true
}

fn rule_listing_matches(listing: &str, lookup: Option<&str>) -> bool {
    let mut marked = listing
        .lines()
        .filter(|line| line.split_whitespace().any(|word| word == ROUTER_MARK));
    let fallback_prefix = format!("{FALLBACK_PRIORITY}:");
    let mut fallback = listing
        .lines()
        .filter(|line| line.starts_with(&fallback_prefix) && line.contains(" iif lo "));
    let matches_lookup = |line: &str| {
        line.split_once(" lookup ")
            .and_then(|(_, rest)| rest.split_whitespace().next())
            == lookup
    };
    match lookup {
        Some(_) => marked.any(matches_lookup) && fallback.any(matches_lookup),
        None => marked.next().is_none() && fallback.next().is_none(),
    }
}

/// Restores the router's policy where the saved gateway lacks it, as after the
/// package is reinstalled.
pub async fn heal_router_policy<C: CtrlContext>(ctx: C) -> Result<(), Error> {
    let _lock = lock_live_policy(&ctx).await?;
    repair_router_policy(&ctx).await
}

/// Effectful callers hold the policy lock through the reload.
async fn repair_router_policy<C: CtrlContext>(ctx: &C) -> Result<(), Error> {
    let uci_root = ctx.uci_root();
    let changed = {
        let arena = Arena::new();
        let mut cfgs = parse_all(&uci_root, &arena, profiles::DNS_FORWARDING_CONFIGS).await?;
        let snapshot = |cfgs: &Configs| {
            ["network", "firewall"].map(|name| profiles::sections_snapshot(&cfgs[name]))
        };
        let before = snapshot(&cfgs);
        rewrite_router_policy(&mut cfgs)?;
        let changed = snapshot(&cfgs) != before;
        if changed {
            // An interrupted save can leave the followers' firewall for another gateway.
            rewrite_followers(ctx, &mut cfgs)?;
            dump_all(&uci_root, cfgs).await?;
        }
        changed
    };
    if ctx.effectful() {
        let saved = saved_vpn(&uci_root).await?;
        let gateway = saved.as_ref().map(|vpn| &*vpn.gateway);
        let rules_match = router_rules_match(saved.as_ref()).await;
        if changed
            || live_protection().await.as_deref() != gateway
            || confirm_guards(&uci_root).await.is_err()
            || !rules_match
        {
            reload_router_firewall(&uci_root, gateway).await?;
            if changed || !rules_match {
                crate::run_init_script(Path::new("/etc/init.d/network"), "reload").await?;
            }
            confirm_active(saved.as_ref()).await?;
        }
    }
    Ok(())
}

#[instrument(skip_all)]
pub async fn set<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(req): DeserializeStdin<SystemOutbound>,
) -> Result<(), Error> {
    let result = apply(&ctx, &req).await;
    match &result {
        Ok(()) => crate::activity::log(
            "outbound",
            "updated",
            true,
            &format!("Updated the router's outbound gateway: {}", req.gateway),
            None,
        ),
        Err(e) => crate::activity::log(
            "outbound",
            "updated",
            false,
            "Failed to update the router's outbound traffic settings",
            Some(&e.to_string()),
        ),
    }
    result
}

async fn apply<C: CtrlContext>(ctx: &C, req: &SystemOutbound) -> Result<(), Error> {
    let _lock = lock_live_policy(ctx).await?;
    let uci_root = ctx.uci_root();
    if ctx.effectful() && req.gateway != DEFAULT_WAN_ZONE {
        {
            let arena = Arena::new();
            let cfgs = parse_all(&uci_root, &arena, &["startwrt", "network"]).await?;
            crate::vpn_client::guard_outbound_available(&cfgs, &req.gateway)?;
        }
        if let Err(e) = protect(&uci_root, &req.gateway).await {
            tracing::error!("{e}");
            restore(ctx).await;
            return Err(Error::new(
                eyre!(
                    "The firewall could not hold the router's traffic off the WAN, so its \
                     outbound settings were not changed"
                ),
                ErrorKind::Network,
            ));
        }
    }
    let change = match save(ctx, req).await {
        Ok(change) => change,
        Err(e) => {
            restore(ctx).await;
            return Err(e);
        }
    };
    if change == Change::Gateway {
        profiles::sync_schedule_crontab(ctx).await;
    }
    if ctx.effectful() {
        activate(&uci_root, change).await?;
    }
    Ok(())
}

async fn restore<C: CtrlContext>(ctx: &C) {
    if let Err(e) = repair_router_policy(ctx).await {
        tracing::error!("Failed to restore the router's outbound policy: {e}");
    }
}

async fn save<C: CtrlContext>(ctx: &C, req: &SystemOutbound) -> Result<Change, Error> {
    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, profiles::DNS_FORWARDING_CONFIGS).await?;
        let change = set_config(ctx, &mut cfgs, req)?;
        match dump_all(ctx.uci_root(), cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => retries -= 1,
            Err(e) => return Err(e.into()),
            Ok(()) => return Ok(change),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use tokio::runtime::Runtime;
    use uciedit::openwrt::FirewallForwarding;

    use super::*;
    use crate::profiles::{Profile, ProfileIdOpt};

    #[derive(Clone)]
    struct TestContext(PathBuf);

    impl rpc_toolkit::Context for TestContext {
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

    /// Admin and Guest as an earlier release stored them, and one outbound VPN
    /// whose server is named by host.
    fn router() -> (tempfile::TempDir, TestContext) {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        write(
            "startwrt",
            "\
config profile 'lan'
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '1'
\toption outbound 'wan'
\toption lan_access 'all'

config profile 'guest'
\toption fullname 'Guest'
\toption interface 'guest'
\toption vlan_tag '101'
\toption outbound 'wan'
\toption lan_access 'same_profile'

config vpn_client
\toption interface 'wg_test'
\toption label 'Test'
\toption target 'Internet'
\toption chain_id '7'
\tlist dns '10.2.0.1'
",
        );
        write(
            "network",
            "\
config device
\toption name 'br-lan'
\toption type 'bridge'

config interface 'lan'
\toption device 'br-lan.1'
\toption proto 'static'
\toption ipaddr '192.168.0.1'
\toption netmask '255.255.255.0'

config interface 'guest'
\toption device 'br-lan.101'
\toption proto 'static'
\toption ipaddr '192.168.101.1'
\toption netmask '255.255.255.0'

config interface 'wan'
\toption device 'eth0'
\toption proto 'dhcp'

config interface 'wg_test'
\toption proto 'wireguard'
\toption private_key 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA='
\tlist addresses '10.2.0.2/32'

config wireguard_wg_test
\toption endpoint_host 'se.vpn.example'
",
        );
        write(
            "firewall",
            "\
config zone
\toption name 'lan'
\tlist network 'lan'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config zone
\toption name 'wan'
\tlist network 'wan'
\toption input 'REJECT'
\toption output 'ACCEPT'
\toption forward 'REJECT'
\toption masq '1'
",
        );
        write(
            "dhcp",
            "\
config dnsmasq
\toption resolvfile '/tmp/resolv.conf.d/resolv.conf.auto'
\tlist server '/corp.example/192.168.0.53'

config dhcp 'lan'
\toption interface 'lan'
",
        );
        write(
            "system",
            "\
config timeserver 'ntp'
\tlist server '0.openwrt.pool.ntp.org'
\tlist server '192.0.2.123'
",
        );
        let ctx = TestContext(dir.path().to_path_buf());
        (dir, ctx)
    }

    fn system_via(gateway: &str) -> SystemOutbound {
        SystemOutbound {
            gateway: gateway.into(),
            dns: Vec::new(),
        }
    }

    async fn choose(ctx: &TestContext, req: SystemOutbound) {
        set(ctx.clone(), DeserializeStdin(req)).await.unwrap();
    }

    async fn pin_guest(ctx: &TestContext, gateway: Option<&str>) {
        let guest = ProfileIdOpt {
            fullname: None,
            interface: Some("guest".into()),
            vlan_tag: None,
        };
        let mut profile: Profile<ProfileIdOpt> =
            profiles::get(ctx.clone(), guest).await.unwrap().into();
        profile.outbound = gateway.map(str::to_owned);
        profiles::set(
            ctx.clone(),
            DeserializeStdin(profiles::ProfileSetRequest {
                profile,
                force: false,
            }),
        )
        .await
        .unwrap();
    }

    fn text(root: &Path, config: &str) -> String {
        std::fs::read_to_string(root.join(config)).unwrap()
    }

    fn firewall_sections(ctx: &TestContext) -> Vec<String> {
        let arena = Arena::new();
        let firewall = text(&ctx.0, "firewall");
        profiles::sections_snapshot(&Config::parse_str(&arena, &firewall).unwrap())
    }

    async fn guest_egress(ctx: &TestContext) -> Vec<String> {
        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["firewall"])
            .await
            .unwrap();
        cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| s.get::<FirewallForwarding>().ok())
            .filter(|f| f.src.contains("guest") && (f.dest == "wan" || f.dest.starts_with("vpn_")))
            .map(|f| f.dest)
            .collect()
    }

    /// The `server` entries of the router's own dnsmasq, and its `noresolv`.
    async fn router_upstreams(ctx: &TestContext) -> (Vec<String>, bool) {
        #[derive(TypedSection)]
        #[uci(ty = "dnsmasq")]
        struct Main {
            #[uci(default)]
            server: Vec<String>,
            #[uci(default)]
            noresolv: Option<String>,
        }
        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["dhcp"]).await.unwrap();
        let main = cfgs["dhcp"]
            .sections
            .iter()
            .find(|s| profiles::is_main_dnsmasq(s))
            .unwrap()
            .get::<Main>()
            .unwrap();
        (main.server, main.noresolv.is_some())
    }

    #[tokio::test]
    async fn profiles_follow_the_system_gateway_unless_pinned() {
        let (_dir, ctx) = router();
        pin_guest(&ctx, None).await;
        assert_eq!(guest_egress(&ctx).await, ["wan"]);

        choose(&ctx, system_via("wg_test")).await;
        assert_eq!(guest_egress(&ctx).await, ["vpn_wg_test"]);

        pin_guest(&ctx, Some("wan")).await;
        assert_eq!(guest_egress(&ctx).await, ["wan"]);

        choose(&ctx, system_via("wan")).await;
        choose(&ctx, system_via("wg_test")).await;
        assert_eq!(
            guest_egress(&ctx).await,
            ["wan"],
            "a pin outlives the system setting"
        );

        choose(&ctx, system_via("wan")).await;
        pin_guest(&ctx, Some("wg_test")).await;
        assert_eq!(guest_egress(&ctx).await, ["vpn_wg_test"]);
    }

    #[tokio::test]
    async fn an_earlier_release_s_direct_profile_follows_the_system_gateway() {
        let (_dir, ctx) = router();
        for gateway in ["wan", "wg_test"] {
            choose(&ctx, system_via(gateway)).await;
            for id in profiles::list(ctx.clone()).await.unwrap() {
                let profile = profiles::get(ctx.clone(), id.into()).await.unwrap();
                assert_eq!(profile.outbound, None);
                assert_eq!(profile.gateway, gateway);
            }
        }
        assert!(text(&ctx.0, "network").contains("prt_lan"));
    }

    #[tokio::test]
    async fn router_rules_exist_only_while_a_vpn_is_the_system_gateway() {
        let (_dir, ctx) = router();
        choose(&ctx, system_via("wg_test")).await;
        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["network"])
            .await
            .unwrap();
        let rules = cfgs["network"].sections.iter().filter(|s| {
            s.name()
                .is_some_and(|n| n.starts_with(ROUTER_POLICY_PREFIX))
        });
        let mut v4: Vec<_> = rules
            .clone()
            .filter_map(|s| s.get::<NetworkRule>().ok())
            .map(|r| (r.priority, r.in_iface, r.mark, r.lookup, r.action))
            .collect();
        let mut v6: Vec<_> = rules
            .filter_map(|s| s.get::<NetworkRule6>().ok())
            .map(|r| (r.priority, r.in_iface, r.mark, r.lookup, r.action))
            .collect();
        v4.sort();
        v6.sort();
        assert_eq!(v4, v6);
        let mark = || Some(ROUTER_MARK.to_string());
        let refuse = || Some("unreachable".to_string());
        assert_eq!(
            v4,
            [
                (Some(96), None, mark(), Some(6007), None),
                (Some(97), None, mark(), None, refuse()),
                (Some(98), None, mark(), None, refuse()),
                (
                    Some(32800),
                    Some("loopback".into()),
                    Some(UNMARKED.into()),
                    Some(6007),
                    None,
                ),
            ],
            "marked traffic never consults the main table"
        );
        let firewall = text(&ctx.0, "firewall");
        assert!(firewall.contains(NFT_PATH));
        assert!(firewall.contains("192.168.101.0/24"));
        assert!(text(&ctx.0, "firewall").contains("vpn_wg_test"));
        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["firewall"])
            .await
            .unwrap();
        let gateway_rule = cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| s.get::<GatewayRule>().ok())
            .find(|rule| rule.name.starts_with(GATEWAY_RULE))
            .unwrap();
        assert_eq!(
            gateway_rule.target, "ACCEPT",
            "the WAN's output chain also sees packets rerouted to the VPN"
        );

        choose(&ctx, system_via("wan")).await;
        for config in ["network", "firewall"] {
            assert!(!text(&ctx.0, config).contains(ROUTER_POLICY_PREFIX));
        }
        assert!(!text(&ctx.0, "firewall").contains("vpn_wg_test"));
    }

    #[test]
    fn bootstrap_datagrams_use_the_direct_wan_mark() {
        let script = include_str!("../../files/usr/share/startwrt/router-outbound.nft");
        assert!(script.contains(&format!("meta mark set {} return", direct_wan_fwmark())));
    }

    #[test]
    fn tcp_resent_for_an_exited_program_is_marked() {
        let script = include_str!("../../files/usr/share/startwrt/router-outbound.nft");
        let (marks, _) = script
            .split_once("meta mark set meta mark or 0x100")
            .unwrap();
        assert!(marks.contains("\n\tmeta l4proto tcp ct mark set ct mark or 0x100\n"));
    }

    #[test]
    fn vpn_protection_closes_the_previous_wan_dns_port_for_both_transports() {
        let script = include_str!("../../files/usr/share/startwrt/router-outbound.nft");
        let block = format!(
            "ip daddr 127.0.0.1 meta l4proto {{ tcp, udp }} th dport {} drop",
            dns::SMARTDNS_SYSTEM_PORT
        );
        let (before, _) = script.split_once("oifname { \"lo\"").unwrap();
        assert!(before.contains(&block));
    }

    #[test]
    fn live_routes_must_match_the_saved_gateway() {
        let marked = "96:\tfrom all fwmark 0x100/0x100 lookup 6007";
        let fallback = "32800:\tfrom all fwmark 0x0 iif lo lookup 6007";
        let main = "32766:\tfrom all lookup main";
        let vpn = format!("{marked}\n{main}\n{fallback}");
        assert!(rule_listing_matches(&vpn, Some("6007")));
        assert!(!rule_listing_matches(&vpn, Some("6008")));
        assert!(!rule_listing_matches(marked, Some("6007")));
        assert!(!rule_listing_matches(&vpn, None));
        assert!(!rule_listing_matches(fallback, None));
        assert!(rule_listing_matches(main, None));
    }

    #[tokio::test]
    async fn the_router_resolves_through_its_gateway_except_what_a_tunnel_needs_first() {
        let (_dir, ctx) = router();
        let untouched = router_upstreams(&ctx).await;
        choose(&ctx, system_via("wg_test")).await;
        let (servers, noresolv) = router_upstreams(&ctx).await;
        assert!(noresolv, "the ISP's resolvers answer nothing else");
        assert_eq!(
            servers,
            [
                "/corp.example/192.168.0.53",
                "10.2.0.1@wg_test",
                "/0.openwrt.pool.ntp.org/127.0.0.1#5298",
                "/se.vpn.example/127.0.0.1#5298",
            ]
        );

        choose(&ctx, system_via("wan")).await;
        assert_eq!(router_upstreams(&ctx).await, untouched);
        assert!(!text(&ctx.0, "dhcp").contains("5298"));
    }

    #[tokio::test]
    async fn router_static_dns_on_wan_does_not_override_time_or_vpn_bootstrap() {
        let (_dir, ctx) = router();
        choose(
            &ctx,
            SystemOutbound {
                gateway: "wan".into(),
                dns: vec![DnsServer {
                    address: "9.9.9.9".into(),
                    ssl: true,
                }],
            },
        )
        .await;
        let (servers, noresolv) = router_upstreams(&ctx).await;
        assert!(noresolv);
        for server in [
            "127.0.0.1#5299",
            "/0.openwrt.pool.ntp.org/127.0.0.1#5300",
            "/se.vpn.example/127.0.0.1#5300",
        ] {
            assert!(servers.iter().any(|s| s == server), "missing {server}");
        }
        let groups = dns::load_smartdns_groups(ctx.uci_root()).await.unwrap();
        assert!(groups.iter().any(|g| {
            g.name == "isp" && g.port == 5300 && g.egress == dns::SmartDnsEgress::Unmarked
        }));
    }

    #[tokio::test]
    async fn startup_leaves_a_settled_dns_configuration_alone() {
        let (_dir, ctx) = router();
        choose(&ctx, system_via("wg_test")).await;
        let start = async || {
            profiles::heal_dns_forwarding(ctx.clone()).await.unwrap();
            crate::device_ident::ensure_uci_dhcpscript(ctx.uci_root())
                .await
                .unwrap()
        };
        start().await;
        start().await;
        let settled = text(&ctx.0, "dhcp");
        assert!(!start().await, "startup reloads dnsmasq on every boot");
        assert_eq!(text(&ctx.0, "dhcp"), settled);
    }

    #[tokio::test]
    async fn the_router_s_static_dns_is_its_own() {
        let (_dir, ctx) = router();
        let dns = vec![DnsServer {
            address: "9.9.9.9".into(),
            ssl: true,
        }];
        choose(
            &ctx,
            SystemOutbound {
                gateway: "wan".into(),
                dns: dns.clone(),
            },
        )
        .await;
        let groups = dns::load_smartdns_groups(ctx.uci_root()).await.unwrap();
        let conf = dns::generate_smartdns_conf(&groups);
        assert!(
            !conf.contains("-set-mark"),
            "WAN-era sockets have no exemption"
        );

        choose(
            &ctx,
            SystemOutbound {
                gateway: "wg_test".into(),
                dns: dns.clone(),
            },
        )
        .await;
        assert_eq!(get(ctx.clone()).await.unwrap().dns, dns);
        assert_eq!(router_upstreams(&ctx).await.0[1], "127.0.0.1#5299");

        let groups = dns::load_smartdns_groups(ctx.uci_root()).await.unwrap();
        let names: Vec<&str> = groups.iter().map(|group| &*group.name).collect();
        assert_eq!(names, ["isp", "router"], "followers use the VPN's own DNS");
        assert_eq!(groups[1].port, 5299);
        assert_eq!(
            groups[1].egress,
            dns::SmartDnsEgress::Tunnel("wg_test".into())
        );
        assert!(text(&ctx.0, "dhcp").contains("10.2.0.1@wg_test"));
    }

    #[tokio::test]
    async fn only_smartdns_asks_the_isp_while_a_vpn_is_the_gateway() {
        let (_dir, ctx) = router();
        pin_guest(&ctx, Some("wan")).await;
        let guest = |dhcp: &str| {
            let arena = Arena::new();
            let config = Config::parse_str(&arena, dhcp).unwrap();
            let section = config
                .sections
                .iter()
                .find(|s| s.name().as_deref() == Some("dns_guest"))
                .unwrap();
            (section.words("server"), section.words("noresolv"))
        };
        assert!(guest(&text(&ctx.0, "dhcp")).1.is_empty());

        choose(&ctx, system_via("wg_test")).await;
        let (servers, noresolv) = guest(&text(&ctx.0, "dhcp"));
        assert_eq!(servers[0], "127.0.0.1#5298");
        assert_eq!(noresolv, ["1"]);
        let groups = dns::load_smartdns_groups(ctx.uci_root()).await.unwrap();
        assert_eq!(groups[0].name, "isp");
        assert_eq!(groups[0].port, 5298);
        assert_eq!(groups[0].egress, dns::SmartDnsEgress::WanOnly);
        assert!(groups.iter().all(|group| group.port != 5300));
    }

    #[tokio::test]
    async fn a_dns_change_leaves_routing_alone() {
        let (_dir, ctx) = router();
        choose(&ctx, system_via("wg_test")).await;
        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, profiles::DNS_FORWARDING_CONFIGS)
            .await
            .unwrap();
        let network = profiles::sections_snapshot(&cfgs["network"]);
        let mut req = system_via("wg_test");
        req.dns.push(DnsServer {
            address: "9.9.9.9".into(),
            ssl: false,
        });
        assert_eq!(set_config(&ctx, &mut cfgs, &req).unwrap(), Change::Dns);
        assert_eq!(profiles::sections_snapshot(&cfgs["network"]), network);
        assert_eq!(
            set_config(&ctx, &mut cfgs, &system_via("wan")).unwrap(),
            Change::Gateway
        );
    }

    #[test]
    fn the_live_ruleset_names_the_gateway_it_was_written_for() {
        let chain = "\tchain output_wan {\n\
                     \t\tmeta mark & 0x00000100 == 0x00000100 counter packets 0 bytes 0 \
                     jump accept_to_wan comment \"!fw4: StartWRT-Router-Gateway-wg_test\"\n\
                     \t\tjump accept_to_wan\n\t}\n";
        assert_eq!(protected_gateway(chain).as_deref(), Some("wg_test"));
        assert_eq!(protected_gateway("\tchain output_wan {\n\t}\n"), None);
    }

    #[test]
    fn a_skipped_include_leaves_nothing_protected() {
        let table = |deny| {
            format!(
                "table inet fw4 {{\n\tchain {DENY_CHAIN} {{\n\t\t{deny}\n\t}}\n\
                 \tchain {EGRESS_DENY_CHAIN} {{\n\t\t{deny}\n\t}}\n\
                 \tchain {DNS_HOLD_CHAIN} {{\n\t\t{deny}\n\t}}\n\
                 \tchain mangle_forward {{\n\t\tcomment \"!fw4: guard-br-lan.1\"\n\t}}\n\
                 \tchain output_wan {{\n\t\tjump accept_to_wan comment \"!fw4: {GATEWAY_RULE}wg_test\"\n\t}}\n}}"
            )
        };
        let guard = |name: &str| [name.to_owned()];
        let live = table("counter drop");
        assert_eq!(live_gateway(&live).as_deref(), Some("wg_test"));
        assert!(guards_are_live(&live, &guard("guard-br-lan.1")));
        assert!(!guards_are_live(&live, &guard("guard-br-lan.10")));
        assert!(!guards_are_live(&live, &guard("guard-br-lan")));
        let skipped = table("");
        assert_eq!(live_gateway(&skipped), None);
        assert!(!guards_are_live(&skipped, &guard("guard-br-lan.1")));
    }

    async fn mark_rules(ctx: &TestContext, prefix: &str) -> Vec<MarkRule> {
        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["firewall"])
            .await
            .unwrap();
        cfgs["firewall"]
            .sections
            .iter()
            .filter(|s| s.name().is_some_and(|name| name.starts_with(prefix)))
            .filter_map(|s| s.get::<MarkRule>().ok())
            .collect()
    }

    async fn marked(ctx: &TestContext, prefix: &str) -> Vec<String> {
        mark_rules(ctx, prefix)
            .await
            .into_iter()
            .map(|rule| rule.device)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    #[tokio::test]
    async fn an_interrupted_save_is_undone() {
        let (_dir, ctx) = router();
        pin_guest(&ctx, None).await;
        for gateway in ["wg_test", "wan"] {
            choose(&ctx, system_via(gateway)).await;
        }
        let settled = firewall_sections(&ctx);

        update_firewall(&ctx.uci_root(), |cfgs| stage_protection(cfgs, "wg_test"))
            .await
            .unwrap();
        assert_eq!(
            marked(&ctx, EGRESS_PREFIX).await,
            ["br-lan.1", "br-lan.101"]
        );
        assert_eq!(get(ctx.clone()).await.unwrap().gateway, "wan");

        heal_router_policy(ctx.clone()).await.unwrap();
        assert_eq!(firewall_sections(&ctx), settled);
    }

    #[tokio::test]
    async fn every_profile_on_a_vpn_is_kept_off_the_wan_and_no_other() {
        let (_dir, ctx) = router();
        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, &["startwrt"])
            .await
            .unwrap();
        for (interface, listen_port) in [("lan", 51820), ("guest", 51821)] {
            cfgs["startwrt"]
                .append(
                    &crate::vpn_server::UciVpnServer {
                        interface: format!("wg_{interface}"),
                        profile_interface: interface.into(),
                        label: interface.into(),
                        listen_port,
                        endpoint: "vpn.example.com".into(),
                    },
                    None,
                )
                .unwrap();
        }
        dump_all(ctx.uci_root(), cfgs).await.unwrap();

        pin_guest(&ctx, Some(DEFAULT_WAN_ZONE)).await;
        assert!(marked(&ctx, EGRESS_PREFIX).await.is_empty());
        assert!(!text(&ctx.0, "firewall").contains(EGRESS_NFT_PATH));
        pin_guest(&ctx, Some("wg_test")).await;
        let marks = mark_rules(&ctx, EGRESS_PREFIX).await;
        let directions: Vec<_> = marks
            .iter()
            .map(|rule| (rule.device.as_str(), rule.direction.as_deref().unwrap()))
            .collect();
        assert_eq!(
            directions,
            [
                ("br-lan.101", "in"),
                ("br-lan.101", "out"),
                ("wg_guest", "in"),
                ("wg_guest", "out"),
            ]
        );
        assert!(text(&ctx.0, "firewall").contains(EGRESS_NFT_PATH));

        pin_guest(&ctx, Some(DEFAULT_WAN_ZONE)).await;
        choose(&ctx, system_via("wg_test")).await;
        assert_eq!(marked(&ctx, EGRESS_PREFIX).await, ["br-lan.1", "wg_lan"]);
        pin_guest(&ctx, None).await;
        assert_eq!(
            marked(&ctx, EGRESS_PREFIX).await,
            ["br-lan.1", "br-lan.101", "wg_guest", "wg_lan"]
        );
    }

    #[tokio::test]
    async fn a_profile_moving_to_a_vpn_is_held_until_its_resolvers_restart() {
        let (_dir, ctx) = router();
        pin_guest(&ctx, Some(DEFAULT_WAN_ZONE)).await;
        choose(&ctx, system_via("wg_test")).await;
        let settled = firewall_sections(&ctx);
        let hold = || async {
            update_firewall(&ctx.uci_root(), |cfgs| stage_profile_hold(cfgs, "guest"))
                .await
                .unwrap()
        };

        hold().await;
        assert_eq!(
            marked(&ctx, EGRESS_PREFIX).await,
            ["br-lan.1", "br-lan.101"]
        );
        assert_eq!(marked(&ctx, DNS_HOLD_PREFIX).await, ["br-lan.101"]);
        let cancel = || async {
            update_firewall(&ctx.uci_root(), |cfgs| release_unsaved_hold(cfgs, "guest"))
                .await
                .unwrap()
        };
        cancel().await;
        assert_eq!(
            firewall_sections(&ctx),
            settled,
            "the profile was not saved"
        );

        hold().await;
        pin_guest(&ctx, None).await;
        assert_eq!(marked(&ctx, DNS_HOLD_PREFIX).await, ["br-lan.101"]);
        cancel().await;
        heal_router_policy(ctx.clone()).await.unwrap();
        assert_eq!(
            marked(&ctx, DNS_HOLD_PREFIX).await,
            ["br-lan.101"],
            "a saved move stays held"
        );
    }

    #[tokio::test]
    async fn another_move_cannot_release_a_saved_hold() {
        let (_dir, ctx) = router();
        let root = ctx.uci_root();
        update_firewall(&root, |cfgs| stage_profile_hold(cfgs, "guest"))
            .await
            .unwrap();
        pin_guest(&ctx, Some("wg_test")).await;

        update_firewall(&root, |cfgs| stage_profile_hold(cfgs, "lan"))
            .await
            .unwrap();
        assert_eq!(
            marked(&ctx, DNS_HOLD_PREFIX).await,
            ["br-lan.1", "br-lan.101"]
        );
        update_firewall(&root, |cfgs| release_unsaved_hold(cfgs, "lan"))
            .await
            .unwrap();
        assert_eq!(marked(&ctx, DNS_HOLD_PREFIX).await, ["br-lan.101"]);
        assert_eq!(marked(&ctx, EGRESS_PREFIX).await, ["br-lan.101"]);
    }

    #[tokio::test]
    async fn a_dns_hold_follows_the_profiles_device() {
        let (_dir, ctx) = router();
        let root = ctx.uci_root();
        let arena = Arena::new();
        let mut cfgs = parse_all(&root, &arena, PROTECTION_CONFIGS).await.unwrap();
        cfgs["network"]
            .sections
            .iter_mut()
            .find(|section| section.name().as_deref() == Some("lan"))
            .unwrap()
            .set_option("device", "br-lan");
        stage_profile_hold(&mut cfgs, "lan").unwrap();
        profiles::attach_lan_to_vlan(&mut cfgs, "br-lan", 1).unwrap();
        reconcile_profile_guards(&mut cfgs).unwrap();
        dump_all(&root, cfgs).await.unwrap();

        assert_eq!(marked(&ctx, DNS_HOLD_PREFIX).await, ["br-lan.1"]);
        assert_eq!(marked(&ctx, EGRESS_PREFIX).await, ["br-lan.1"]);
    }

    #[tokio::test]
    async fn startup_restores_a_missing_policy() {
        let (_dir, ctx) = router();
        for gateway in ["wg_test", "wan", "wg_test"] {
            choose(&ctx, system_via(gateway)).await;
        }
        let settled = firewall_sections(&ctx);
        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, &["firewall"])
            .await
            .unwrap();
        cfgs["firewall"].sections.retain(|s| {
            !s.name()
                .is_some_and(|n| n.starts_with(ROUTER_POLICY_PREFIX))
        });
        dump_all(ctx.uci_root(), cfgs).await.unwrap();
        assert_ne!(firewall_sections(&ctx), settled);
        heal_router_policy(ctx.clone()).await.unwrap();
        assert_eq!(firewall_sections(&ctx), settled);
    }

    #[tokio::test]
    async fn an_unknown_gateway_changes_nothing() {
        let (_dir, ctx) = router();
        let before = text(&ctx.0, "startwrt");
        let err = set(ctx.clone(), DeserializeStdin(system_via("wg_gone")))
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
        assert_eq!(text(&ctx.0, "startwrt"), before);
    }
}
