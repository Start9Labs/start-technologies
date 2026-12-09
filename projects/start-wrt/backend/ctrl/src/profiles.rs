use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use clap::Parser;
use rpc_toolkit::{from_fn_async_local, HandlerExt as _, ParentHandler};
use serde::{Deserialize, Serialize};
use uciedit::openwrt::{
    DeviceType, Dhcp, FirewallForwarding, FirewallRedirect, FirewallRule, FirewallTarget,
    FirewallZone, InterfaceProto, NetworkBridgeVlan, NetworkDevice, NetworkInterface, NetworkRoute,
    NetworkRoute6, NetworkRule, NetworkRule6, NetworkVlanPort, NetworkVlanPortTagging,
    ProfileDnsmasq, WifiStation, WifiVlan,
};
use uciedit::{
    dump_all, parse_all, Arena, Configs, Line, LineComment, LockedConfig, Section, Token,
    TypedSection,
};

use crate::dns::{self, DnsServer};
use crate::ethernet::find_lan_bridge;
use crate::invoke::Invoke;
use crate::prelude::*;
use crate::system::UciPreferences;
use crate::utils::{DeserializeStdin, HandlerExtSerde};
use crate::wifi::parse_hhmm;
use crate::CtrlContext;

pub const DEFAULT_WAN_ZONE: &str = "wan";
/// Max length of a generated profile interface id. The binding constraint is the
/// WiFi VLAN netdev OpenWrt derives for a profile's `wifi-vlan`:
/// `<ap_ifname>-<iface>` (e.g. `phy0-ap0-<iface>`; see `iface_vlan` in
/// wifi-scripts' `ap.uc` / `hostapd.sh`). That name must fit Linux IFNAMSIZ
/// (15 chars). With a 2-digit phy/ap index the AP ifname is up to 9 chars,
/// leaving 5 for the id. (The VPN-server device `wg_<iface>` is looser, at 12.)
/// Do NOT raise this without re-checking every interface-derived netdev name.
pub const INTERFACE_NAME_LIMIT: usize = 5;

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitVariants)]
pub enum LanAccess<Id: Ord> {
    #[serde(rename = "ALL")]
    All,
    #[serde(rename = "SAME_PROFILE")]
    SameProfile,
    #[serde(rename = "other_profiles")]
    OtherProfiles(BTreeSet<Id>),
}
rpc_toolkit::reflect_ts!(impl [Id: Ord] for LanAccess<Id> where [BTreeSet<Id>: rpc_toolkit::ts::TS]);

#[derive(Debug, Serialize, Deserialize, Clone, visit_rs::VisitVariants)]
pub enum WanAccess {
    #[serde(rename = "ALL")]
    All,
    #[serde(rename = "NONE")]
    None,
    #[serde(rename = "whitelist")]
    Whitelist(Vec<String>), // List of allowed destination IPs/CIDRs
    #[serde(rename = "blacklist")]
    Blacklist(Vec<String>), // List of blocked destination IPs/CIDRs
}
rpc_toolkit::reflect_ts!(WanAccess);

#[derive(Debug, Serialize, Deserialize, Clone, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleWindow {
    pub start_time: String,
    pub end_time: String,
    pub days: [bool; 7],
}
rpc_toolkit::reflect_ts!(ScheduleWindow);

#[derive(Debug, Serialize, Deserialize, Clone, visit_rs::VisitFields)]
pub struct ScheduleWindows {
    pub interface: String,
    pub windows: Vec<ScheduleWindow>,
}
rpc_toolkit::reflect_ts!(ScheduleWindows);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct Profile<Id: Ord = ProfileId> {
    #[serde(flatten)]
    pub id: Id,
    pub gateway_ip: Ipv4Addr,
    pub outbound: String,
    pub lan_access: LanAccess<Id>,
    pub wan_access: WanAccess,
    #[serde(default)]
    pub dns_override: Vec<DnsServer>,
    #[serde(default)]
    pub dns_source: String,
    pub access_to_new_profiles: bool,
    pub owns_lan: bool,
}
rpc_toolkit::reflect_ts!(impl [Id: Ord] for Profile<Id> where [Id: rpc_toolkit::ts::TS, LanAccess<Id>: rpc_toolkit::ts::TS]);

#[derive(Debug, Deserialize, Serialize, visit_rs::VisitFields)]
pub struct ProfileSetRequest {
    #[serde(flatten)]
    pub profile: Profile<ProfileIdOpt>,
    #[serde(default)]
    pub force: bool,
}
rpc_toolkit::reflect_ts!(ProfileSetRequest);

pub fn profiles<C: CtrlContext>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "get",
            from_fn_async_local(get::<C>).with_display_serializable(),
        )
        .subcommand(
            "set",
            from_fn_async_local(set::<C>).with_display_serializable(),
        )
        .subcommand(
            "delete",
            from_fn_async_local(delete::<C>).with_display_serializable(),
        )
        .subcommand(
            "list",
            from_fn_async_local(list::<C>).with_display_serializable(),
        )
        .subcommand(
            "create",
            from_fn_async_local(create::<C>).with_display_serializable(),
        )
        .subcommand(
            "edit",
            from_fn_async_local(edit::<C>).with_display_serializable(),
        )
        .subcommand(
            "schedule-get",
            from_fn_async_local(schedule_get::<C>).with_display_serializable(),
        )
        .subcommand(
            "schedule-set",
            from_fn_async_local(schedule_set::<C>).no_display(),
        )
        .subcommand(
            "schedule-apply",
            from_fn_async_local(schedule_apply::<C>)
                .no_ts()
                .no_display(),
        )
        .subcommand(
            "wan-overlaps",
            from_fn_async_local(crate::subnets::overlaps::<C>).with_display_serializable(),
        )
}

#[derive(
    Debug,
    Deserialize,
    Serialize,
    Clone,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    visit_rs::VisitFields,
)]
pub struct ProfileId {
    pub fullname: String,
    pub interface: String,
    pub vlan_tag: u16,
}
rpc_toolkit::reflect_ts!(ProfileId);

#[derive(
    Debug,
    Deserialize,
    Serialize,
    Clone,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Parser,
    visit_rs::VisitFields,
)]
pub struct ProfileIdOpt {
    #[clap(short, long)]
    pub fullname: Option<String>,
    #[clap(short, long)]
    pub interface: Option<String>,
    #[clap(short, long)]
    pub vlan_tag: Option<u16>,
}
rpc_toolkit::reflect_ts!(ProfileIdOpt);

/// `profiles.delete` request. With `preview`, nothing is deleted.
#[derive(Debug, Clone, Deserialize, Serialize, Parser, visit_rs::VisitFields)]
pub struct ProfileDeleteRequest {
    #[serde(flatten)]
    #[clap(flatten)]
    pub id: ProfileIdOpt,
    #[serde(default)]
    #[clap(long)]
    pub preview: bool,
}
rpc_toolkit::reflect_ts!(ProfileDeleteRequest);

/// The reservations and published ports deleted with the profile.
#[derive(Debug, Clone, Default, Deserialize, Serialize, visit_rs::VisitFields)]
pub struct ProfileDeleteResult {
    pub reservations: Vec<DeletedReservation>,
    pub published_ports: Vec<crate::published_ports::DeletedPublishedPort>,
}
rpc_toolkit::reflect_ts!(ProfileDeleteResult);

#[derive(Debug, Clone, Deserialize, Serialize, visit_rs::VisitFields)]
pub struct DeletedReservation {
    pub mac: String,
    pub name: Option<String>,
    pub ipv4: String,
}
rpc_toolkit::reflect_ts!(DeletedReservation);

impl ProfileDeleteResult {
    fn name_devices(&mut self, names: &HashMap<String, String>) {
        for reservation in &mut self.reservations {
            reservation.name = names.get(&reservation.mac).cloned();
        }
        for port in &mut self.published_ports {
            port.name = names.get(&port.mac).cloned();
        }
    }
}

impl From<Profile> for Profile<ProfileIdOpt> {
    fn from(profile: Profile) -> Self {
        Profile {
            id: profile.id.into(),
            gateway_ip: profile.gateway_ip,
            outbound: profile.outbound,
            lan_access: match profile.lan_access {
                LanAccess::All => LanAccess::All,
                LanAccess::SameProfile => LanAccess::SameProfile,
                LanAccess::OtherProfiles(set) => {
                    LanAccess::OtherProfiles(set.into_iter().map(Into::into).collect())
                }
            },
            wan_access: profile.wan_access,
            dns_override: profile.dns_override,
            dns_source: String::new(),
            access_to_new_profiles: profile.access_to_new_profiles,
            owns_lan: profile.owns_lan,
        }
    }
}

impl From<ProfileId> for ProfileIdOpt {
    fn from(id: ProfileId) -> Self {
        ProfileIdOpt {
            fullname: Some(id.fullname),
            interface: Some(id.interface),
            vlan_tag: Some(id.vlan_tag),
        }
    }
}

impl ProfileIdOpt {
    pub fn matches(&self, other: &ProfileIdOpt) -> bool {
        let i = match (&self.interface, &other.interface) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        let v = match (self.vlan_tag, other.vlan_tag) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        let n = match (&self.fullname, &other.fullname) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        i && v && n
    }
}

#[derive(Debug, TypedSection)]
#[uci(ty = "profile")]
pub(crate) struct UciProfile {
    pub fullname: String,
    pub interface: String,
    pub vlan_tag: u16,
    pub outbound: Option<String>,
    #[uci(default_value = "false")]
    pub access_to_new_profiles: bool,
    /// Unset on a profile last saved before the mode was stored.
    #[uci(default)]
    pub lan_access: Option<LanAccessMode>,
    /// Interfaces of the whitelisted profiles.
    #[uci(default)]
    pub lan_access_list: Vec<String>,
    #[uci(default)]
    pub wan_access: Option<String>,
    #[uci(default)]
    pub wan_access_list: Vec<String>,
    #[uci(default)]
    pub dns_override: Vec<String>,
    #[uci(default)]
    pub wan_schedule: Vec<String>,
}

/// Snapshot of profile fields before an update, for activity log diffing.
#[derive(Debug)]
struct OldProfileState {
    outbound: Option<String>,
    wan_access: Option<String>,
    access_to_new_profiles: bool,
    dns_override: Vec<String>,
    gateway_ip: Option<Ipv4Addr>,
}

impl UciProfile {
    pub fn id(&self) -> ProfileId {
        ProfileId {
            fullname: self.fullname.clone(),
            interface: self.interface.clone(),
            vlan_tag: self.vlan_tag,
        }
    }

    pub(crate) fn wan_access(&self) -> WanAccess {
        match self.wan_access.as_deref() {
            Some("whitelist") => WanAccess::Whitelist(self.wan_access_list.clone()),
            Some("blacklist") => WanAccess::Blacklist(self.wan_access_list.clone()),
            Some("none") => WanAccess::None,
            _ => WanAccess::All,
        }
    }
}

/// Interfaces of the profiles whose WAN Access is None. Unreadable profile
/// sections are skipped.
pub(crate) fn without_wan_access(startwrt: &uciedit::Config<'_>) -> HashSet<String> {
    startwrt
        .sections
        .iter()
        .filter_map(|section| section.get_typed::<UciProfile>().ok().flatten())
        .filter(|profile| matches!(profile.wan_access(), WanAccess::None))
        .map(|profile| profile.interface)
        .collect()
}

fn grants_access_to_new_profiles<Id: Ord>(profile: &Profile<Id>) -> bool {
    match profile.lan_access {
        LanAccess::All => true,
        LanAccess::SameProfile => false,
        LanAccess::OtherProfiles(_) => profile.access_to_new_profiles,
    }
}

/// The stored `lan_access` option of a profile section.
#[derive(Debug, Clone, PartialEq, Eq, strum::EnumString, strum::Display)]
#[strum(serialize_all = "snake_case")]
pub(crate) enum LanAccessMode {
    All,
    SameProfile,
    Whitelist,
    /// A value StartWRT did not write, preserved verbatim and read as unset.
    #[strum(default)]
    Unknown(String),
}

fn store_lan_access(uci: &mut UciProfile, access: &LanAccess<ProfileId>, grants_new: bool) {
    let (mode, list) = match access {
        LanAccess::All => (LanAccessMode::All, Vec::new()),
        LanAccess::SameProfile => (LanAccessMode::SameProfile, Vec::new()),
        LanAccess::OtherProfiles(ids) => (
            LanAccessMode::Whitelist,
            ids.iter().map(|id| id.interface.clone()).collect(),
        ),
    };
    uci.lan_access = Some(mode);
    uci.lan_access_list = list;
    uci.access_to_new_profiles = grants_new;
    collapse_empty_whitelist(uci);
}

/// An empty whitelist without future access is stored as Same profile.
fn collapse_empty_whitelist(uci: &mut UciProfile) {
    if uci.lan_access == Some(LanAccessMode::Whitelist)
        && uci.lan_access_list.is_empty()
        && !uci.access_to_new_profiles
    {
        uci.lan_access = Some(LanAccessMode::SameProfile);
    }
}

fn persist_lan_access(
    cfgs: &mut Configs,
    id: &ProfileId,
    access: &LanAccess<ProfileId>,
    grants_new: bool,
) -> Result<(), Error> {
    for section in &mut cfgs["startwrt"].sections {
        if let Some(mut uci) = section.get_typed::<UciProfile>()? {
            if &uci.id() == id {
                store_lan_access(&mut uci, access, grants_new);
                section.set(&uci)?;
            }
        }
    }
    Ok(())
}

/// Returns `None` for an unset or unrecognized mode.
fn stored_lan_access(uci: &UciProfile, lookup: &Lookup) -> Option<(LanAccess<ProfileId>, bool)> {
    match uci.lan_access.as_ref()? {
        LanAccessMode::All => Some((LanAccess::All, true)),
        LanAccessMode::SameProfile => Some((LanAccess::SameProfile, false)),
        LanAccessMode::Whitelist => Some((
            LanAccess::OtherProfiles(
                uci.lan_access_list
                    .iter()
                    .filter(|iface| **iface != uci.interface)
                    .filter_map(|iface| lookup.from_interface(iface).cloned())
                    .collect(),
            ),
            uci.access_to_new_profiles,
        )),
        LanAccessMode::Unknown(_) => None,
    }
}

/// Reconstructs the mode of a profile saved before it was stored, from its
/// forwardings and future-access flag.
fn infer_lan_access(
    cfgs: &Configs,
    lookup: &Lookup,
    id: &ProfileId,
    stored_flag: bool,
) -> Result<(LanAccess<ProfileId>, bool), Error> {
    let mut this_zone_name = format!("vlan_{}", id.interface);
    cfgs["firewall"].each::<FirewallZone, Error>(|_, zone| {
        for zone_interface in zone.network {
            if id.interface == zone_interface {
                this_zone_name = zone.name.clone();
            }
        }
    })?;
    let mut forwarding = BTreeSet::new();
    cfgs["firewall"].each::<FirewallForwarding, Error>(|_, FirewallForwarding { src, dest }| {
        if src == this_zone_name && src != dest {
            forwarding.insert(dest);
        }
    })?;
    let mut other_profiles = BTreeSet::new();
    cfgs["firewall"].each::<FirewallZone, Error>(|_, FirewallZone { name, network, .. }| {
        if forwarding.contains(&name) {
            for other_interface in network {
                if let Some(other) = lookup.from_interface(&other_interface) {
                    other_profiles.insert(other.clone());
                }
            }
        }
    })?;
    Ok(
        if other_profiles.is_empty() && (lookup.list().len() > 1 || !stored_flag) {
            (LanAccess::SameProfile, false)
        } else if (other_profiles.len() + 1) >= lookup.list().len() && stored_flag {
            (LanAccess::All, true)
        } else {
            (LanAccess::OtherProfiles(other_profiles), stored_flag)
        },
    )
}

fn read_lan_access(
    cfgs: &Configs,
    lookup: &Lookup,
    id: &ProfileId,
    uci: Option<&UciProfile>,
) -> Result<(LanAccess<ProfileId>, bool), Error> {
    if let Some(stored) = uci.and_then(|uci| stored_lan_access(uci, lookup)) {
        return Ok(stored);
    }
    infer_lan_access(
        cfgs,
        lookup,
        id,
        uci.map_or(false, |uci| uci.access_to_new_profiles),
    )
}

fn wan_access_type_str(wa: &WanAccess) -> String {
    match wa {
        WanAccess::All => "all".into(),
        WanAccess::None => "none".into(),
        WanAccess::Whitelist(_) => "whitelist".into(),
        WanAccess::Blacklist(_) => "blacklist".into(),
    }
}

fn wan_access_destinations(wa: &WanAccess) -> Vec<String> {
    match wa {
        WanAccess::Whitelist(d) | WanAccess::Blacklist(d) => d.clone(),
        _ => Vec::new(),
    }
}

fn profile_dns(cfgs: &Configs, profile: &Profile) -> dns::ProfileDns {
    dns::profile_dns(cfgs, &profile.outbound, &profile.dns_override)
}

/// Rewrite DNS forwarding (dnsmasq sections) for ALL profiles.
/// Call after any operation that changes system DNS settings.
pub(crate) fn rewrite_all_dns_forwarding(cfgs: &mut Configs) -> Result<(), Error> {
    // Collect all profiles first to avoid borrow issues
    let profiles: Vec<Profile> = cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|section| {
            let uci_profile = section.get::<UciProfile>().ok()?;
            let dns_override = dns::parse_dns_server_list(&uci_profile.dns_override);
            Some(Profile {
                id: uci_profile.id(),
                gateway_ip: {
                    // Look up gateway from network config
                    let interface = &uci_profile.interface;
                    cfgs["network"]
                        .sections
                        .iter()
                        .find_map(|s| {
                            if s.name().as_deref() == Some(interface) {
                                s.get::<NetworkInterface>().ok().and_then(|i| i.ipv4())
                            } else {
                                None
                            }
                        })
                        .unwrap_or(Ipv4Addr::new(0, 0, 0, 0))
                },
                outbound: uci_profile.outbound.unwrap_or_else(|| "wan".into()),
                lan_access: LanAccess::All, // Not used by rewrite_dns_forwarding
                wan_access: WanAccess::All, // Not used by rewrite_dns_forwarding
                dns_override,
                dns_source: String::new(),
                access_to_new_profiles: false,
                owns_lan: false,
            })
        })
        .collect();

    for profile in &profiles {
        rewrite_dns_forwarding(cfgs, profile)?;
        rewrite_dns_redirect(cfgs, profile)?;
    }
    Ok(())
}

pub async fn heal_dns_forwarding<C: CtrlContext>(ctx: C) -> Result<(), Error> {
    let (changed, interfaces) = rewrite_dns_forwarding_at(&ctx.uci_root()).await?;
    if changed && ctx.effectful() {
        prepare_dnsmasq_reload(&interfaces).await?;
        crate::devices::reload_dnsmasq();
    }
    Ok(())
}

/// Reloads the firewall and dnsmasq even when the config was already current.
pub(crate) async fn establish_dns_forwarding(uci_root: &Path) -> Result<(), Error> {
    let (_, interfaces) = rewrite_dns_forwarding_at(uci_root).await?;
    prepare_dnsmasq_reload(&interfaces).await?;
    crate::devices::reload_dnsmasq_checked().await
}

async fn prepare_dnsmasq_reload(interfaces: &[String]) -> Result<(), Error> {
    for interface in interfaces {
        crate::dns_inject::ensure_hosts_file(interface).await;
    }
    crate::published_ports::reload_firewall_wait().await
}

/// Whether the write changed anything, and every profile interface.
async fn rewrite_dns_forwarding_at(uci_root: &Path) -> Result<(bool, Vec<String>), Error> {
    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(
            uci_root,
            &arena,
            &["startwrt", "network", "dhcp", "firewall"],
        )
        .await?;
        let before = dns_forwarding_snapshot(&cfgs);
        rewrite_all_dns_forwarding(&mut cfgs)?;
        let interfaces: Vec<String> = cfgs["startwrt"]
            .sections
            .iter()
            .filter_map(|s| s.get::<UciProfile>().ok())
            .map(|p| p.interface)
            .collect();
        if dns_forwarding_snapshot(&cfgs) == before {
            return Ok((false, interfaces));
        }
        match dump_all(uci_root, cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
            }
            Err(err) => return Err(err.into()),
            Ok(()) => return Ok((true, interfaces)),
        }
    }
}

fn dns_forwarding_snapshot(cfgs: &Configs) -> [Vec<String>; 2] {
    ["dhcp", "firewall"].map(|name| sections_snapshot(&cfgs[name]))
}

/// Ignores section order and blank lines.
pub(crate) fn sections_snapshot(config: &uciedit::Config<'_>) -> Vec<String> {
    let mut sections: Vec<String> = config
        .sections
        .iter()
        .map(|section| {
            section
                .lines
                .iter()
                .filter(|line| !matches!(line, Line::Empty))
                .map(|line| format!("{line}\n"))
                .collect()
        })
        .collect();
    sections.sort();
    sections
}

/// Rewrite the DNS-Override DNAT redirect rule for a single profile.
/// Adds or removes the redirect based on whether the profile needs DNS hijacking.
fn rewrite_dns_redirect(cfgs: &mut Configs, profile: &Profile) -> Result<(), Error> {
    let zone_name = find_zone_for_interface(&cfgs["firewall"], &profile.id.interface);
    reconcile_dns_redirect(cfgs, profile, zone_name)
}

fn reconcile_dns_redirect(
    cfgs: &mut Configs,
    profile: &Profile,
    zone_name: String,
) -> Result<(), Error> {
    let name = owned_name(&profile.id.interface, "dns_override");
    let mut desired = Vec::new();
    if profile_dns(cfgs, profile).redirects() {
        desired.push((
            name.clone(),
            FirewallRedirect {
                name: format!("DNS-Override-{}", profile.id.fullname.replace(" ", "-"),),
                src: zone_name,
                proto: vec!["tcp".into(), "udp".into()],
                src_dport: Some("53".into()),
                dest_ip: Some(profile.gateway_ip.to_string()),
                dest_port: Some("53".into()),
                target: "DNAT".into(),
                ..Default::default()
            },
        ));
    }
    reconcile_owned(&mut cfgs["firewall"], &name, &desired)
}

/// Every firewall section a profile generates is named with this prefix; a
/// profile save leaves sections without it in place.
pub(crate) fn owned_prefix(interface: &str) -> String {
    format!("profile_{interface}_")
}

fn owned_name(interface: &str, role: &str) -> String {
    format!("{}{role}", owned_prefix(interface))
}

/// Stock forwarding must use this name once the profile owns WAN access.
pub(crate) fn wan_forwarding_name(interface: &str) -> String {
    owned_name(interface, "wan")
}

fn zone_of<'z>(
    all_zones: &'z BTreeMap<String, String>,
    interface: &str,
) -> Result<&'z String, Error> {
    all_zones.get(interface).ok_or_else(|| {
        Error::new(
            eyre!("missing firewall zone for interface: {interface}"),
            ErrorKind::MissingFirewallZone,
        )
    })
}

fn lan_forwarding_name(interface: &str, dest_zone: &str) -> String {
    let dest: String = dest_zone
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    owned_name(interface, &format!("to_{dest}"))
}

fn upsert_named<'a, T: TypedSection<'a>>(
    config: &mut uciedit::Config<'a>,
    name: &str,
    value: &T,
) -> Result<(), Error> {
    match config
        .sections
        .iter_mut()
        .find(|s| T::is_type(&s.ty()) && s.name().as_deref() == Some(name))
    {
        Some(section) => section.set(value)?,
        None => config.append(value, Some(name))?,
    }
    Ok(())
}

/// Makes the sections of type `T` named with `prefix` exactly `desired`, in
/// that order. A kept section stays in place and keeps the options `T` does
/// not model; a new one joins them, or goes last when there are none.
fn reconcile_owned<'a, T: TypedSection<'a>>(
    config: &mut uciedit::Config<'a>,
    prefix: &str,
    desired: &[(String, T)],
) -> Result<(), Error> {
    let named =
        |s: &Section<'a>, name: &str| T::is_type(&s.ty()) && s.name().as_deref() == Some(name);
    let wanted = |s: &Section<'a>| desired.iter().any(|(name, _)| named(s, name));
    let owned =
        |s: &Section<'a>| T::is_type(&s.ty()) && s.name().is_some_and(|n| n.starts_with(prefix));
    let mut cursor = config.sections.iter().position(|s| owned(s) || wanted(s));
    config.sections.retain(|s| !owned(s) || wanted(s));
    for (name, value) in desired {
        let found = config.sections.iter().position(|s| named(s, name));
        cursor = Some(match (found, cursor) {
            (Some(index), Some(cursor)) if index < cursor => {
                let mut section = config.sections.remove(index);
                section.set(value)?;
                config.sections.insert(cursor - 1, section);
                cursor
            }
            (Some(index), _) => {
                config.sections[index].set(value)?;
                index + 1
            }
            (None, Some(cursor)) => {
                config.insert(cursor, value, Some(name.as_str()))?;
                cursor + 1
            }
            (None, None) => {
                config.append(value, Some(name.as_str()))?;
                config.sections.len()
            }
        });
    }
    Ok(())
}

pub(crate) fn dnsmasq_section_name(interface: &str) -> String {
    format!("dns_{interface}")
}

pub(crate) fn rewrite_dns_forwarding(cfgs: &mut Configs, profile: &Profile) -> Result<(), Error> {
    let section_name = dnsmasq_section_name(&profile.id.interface);

    // Remove any existing per-profile dnsmasq section
    cfgs["dhcp"]
        .sections
        .retain(|s| s.name().as_deref() != Some(&section_name));

    // Remove notinterface entry for this profile from main dnsmasq
    for section in &mut cfgs["dhcp"].sections {
        if section.ty() == "dnsmasq"
            && !section
                .name()
                .map(|n| n.starts_with("dns_"))
                .unwrap_or(false)
        {
            section.lines.retain(|line| {
                !matches!(line, Line::List { list, item, .. }
                    if list.as_str() == "notinterface"
                        && item.as_str() == profile.id.interface.as_str())
            });
            break;
        }
    }

    let servers: Vec<String> = match profile_dns(cfgs, profile) {
        dns::ProfileDns::Group { .. } => vec![format!(
            "127.0.0.1#{}",
            dns::smartdns_port_for_vlan(profile.id.vlan_tag)
        )],
        dns::ProfileDns::Vpn { servers, via } => servers
            .into_iter()
            .map(|ip| format!("{ip}@{via}"))
            .collect(),
        dns::ProfileDns::System => vec![format!("127.0.0.1#{}", dns::SMARTDNS_SYSTEM_PORT)],
        dns::ProfileDns::Isp => vec![],
    };

    // Every profile has its own instance: its addn-hosts file is where the
    // names of devices it can reach are served. With no `server` list and
    // `noresolv` unset it forwards to resolv.conf.auto like the main one.
    let isp = servers.is_empty();
    let noresolv = (!isp).then(|| "1".to_string());
    // A custom or VPN resolver may answer with private addresses.
    let filter_private = Some(if isp { "1" } else { "0" }.to_string());
    let mut server = servers;
    // Firefox's DoH canary: an NXDOMAIN here turns off its default-enabled
    // DNS-over-HTTPS on this network.
    server.push("/use-application-dns.net/".to_string());
    cfgs["dhcp"].append(
        &ProfileDnsmasq {
            noresolv,
            server,
            // An unscoped instance serves every profile's DHCP pool.
            interface: vec![profile.id.interface.clone()],
            localservice: Some("1".to_string()),
            nonwildcard: Some("1".to_string()),
            // Answers the router's name with this profile's own IPv4 gateway.
            localise_queries: Some("1".to_string()),
            listen_address: vec![profile.gateway_ip.to_string()],
            notinterface: vec!["loopback".to_string()],
            rebind_domain: vec![],
            rebind_protection: filter_private.clone(),
            rebind_localhost: isp.then(|| "1".to_string()),
            authoritative: Some("1".to_string()),
            domainneeded: Some("1".to_string()),
            cachesize: Some("1000".to_string()),
            ednspacket_max: Some("1232".to_string()),
            localuse: Some("0".to_string()),
            leasefile: Some(format!("/tmp/dhcp.leases.{}", section_name)),
            domain: Some("lan".to_string()),
            expandhosts: Some("1".to_string()),
            boguspriv: filter_private,
            local: Some("/lan/".to_string()),
            dhcpscript: Some(crate::device_ident::FINGERPRINT_SCRIPT_PATH.to_string()),
            addnhosts: vec![crate::dns_inject::inject_hosts_path(&profile.id.interface)],
        },
        Some(&section_name),
    )?;

    // Add notinterface to main dnsmasq
    for section in &mut cfgs["dhcp"].sections {
        if section.ty() == "dnsmasq"
            && !section
                .name()
                .map(|n| n.starts_with("dns_"))
                .unwrap_or(false)
        {
            let arena = section.arena;
            section.lines.push(Line::List {
                list: Token::from_string("notinterface".to_string(), arena),
                item: Token::from_string(profile.id.interface.clone(), arena),
                comment: uciedit::LineComment::None,
            });
            break;
        }
    }

    Ok(())
}

#[instrument(skip_all)]
pub async fn get<C: CtrlContext>(ctx: C, query: ProfileIdOpt) -> Result<Profile, Error> {
    let arena = Arena::new();
    let cfgs = parse_all(ctx.uci_root(), &arena, &["startwrt", "network", "firewall"]).await?;
    get_config(ctx, &cfgs, query)
}

pub(crate) fn get_config(
    ctx: impl CtrlContext,
    cfgs: &Configs,
    query: ProfileIdOpt,
) -> Result<Profile, Error> {
    let lookup = Lookup::parse(ctx.clone(), cfgs)?;
    let id = lookup.resolve(&query)?;
    let mut uciprofile = None;
    cfgs["startwrt"].each::<UciProfile, Error>(|_, profile| {
        if &profile.id() == id {
            uciprofile = Some(profile);
        }
    })?;
    let mut wip_profile = Profile {
        id: id.clone(),
        owns_lan: id.interface == "lan",
        gateway_ip: Ipv4Addr::new(0, 0, 0, 0),
        outbound: match &uciprofile {
            Some(p) => p.outbound.clone().unwrap_or_else(|| "wan".to_string()),
            None => "wan".to_string(),
        },
        lan_access: LanAccess::SameProfile,
        wan_access: WanAccess::None,
        dns_override: uciprofile
            .as_ref()
            .map(|p| dns::parse_dns_server_list(&p.dns_override))
            .unwrap_or_default(),
        dns_source: String::new(),
        access_to_new_profiles: false,
    };
    let mut found = false;
    for section in &cfgs["network"].sections {
        if let Ok(iface) = section.get::<NetworkInterface>() {
            let Some(name) = section.name() else { continue };
            if name == id.interface {
                if iface.proto != InterfaceProto::STATIC {
                    return Err(Error::new(
                        eyre!("corrupted profile: {query:?}"),
                        ErrorKind::CorruptedProfile,
                    ));
                }
                if let Some(ip) = iface.ipv4() {
                    wip_profile.gateway_ip = ip;
                } else {
                    return Err(Error::new(
                        eyre!("corrupted profile: {query:?}"),
                        ErrorKind::CorruptedProfile,
                    ));
                }
                found = true;
                break;
            }
        }
    }
    if !found {
        return Err(Error::new(
            eyre!("corrupted profile: {query:?}"),
            ErrorKind::CorruptedProfile,
        ));
    }
    wip_profile.wan_access = uciprofile
        .as_ref()
        .map_or(WanAccess::All, UciProfile::wan_access);
    (wip_profile.lan_access, wip_profile.access_to_new_profiles) =
        read_lan_access(cfgs, &lookup, id, uciprofile.as_ref())?;
    wip_profile.dns_source = profile_dns(cfgs, &wip_profile).source().into();
    Ok(wip_profile)
}

#[instrument(skip_all)]
pub async fn delete<C: CtrlContext>(
    ctx: C,
    ProfileDeleteRequest { id, preview }: ProfileDeleteRequest,
) -> Result<ProfileDeleteResult, Error> {
    let name = id.fullname.clone().unwrap_or_default();
    const CONFIGS: &[&str] = &["startwrt", "network", "firewall", "dhcp", "wireless"];

    if preview {
        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, CONFIGS).await?;
        let mut deleted = delete_config(ctx.clone(), &mut cfgs, &id)?;
        deleted.name_devices(&crate::port_control::device_display_names(&cfgs["dhcp"])?);
        return Ok(deleted);
    }

    // Resolve the profile interface name before the retry loop so we can
    // use it for ifdown after dump_all succeeds (delete_config consumes the query).
    let interface_name = {
        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["startwrt"]).await?;
        let lookup = Lookup::parse(ctx.clone(), &cfgs)?;
        lookup.resolve(&id)?.interface.clone()
    };
    let wg_interface_name = format!("wg_{}", interface_name);

    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, CONFIGS).await?;
        let mut deleted = match delete_config(ctx.clone(), &mut cfgs, &id) {
            Ok(deleted) => deleted,
            Err(e) => {
                crate::activity::log(
                    "profile",
                    "deleted",
                    false,
                    &format!("Failed to delete profile '{name}'"),
                    Some(&e.to_string()),
                );
                return Err(e);
            }
        };
        deleted.name_devices(&crate::port_control::device_display_names(&cfgs["dhcp"])?);
        let dump_result = dump_all(ctx.uci_root(), cfgs).await;
        drop(arena);
        match dump_result {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                crate::activity::log(
                    "profile",
                    "deleted",
                    false,
                    &format!("Failed to delete profile '{name}'"),
                    Some(&err.to_string()),
                );
                return Err(err.into());
            }
            Ok(()) => {
                if ctx.effectful() {
                    // Regenerate SmartDNS config after UCI dump so the deleted
                    // profile's group is removed.
                    let smartdns_groups = dns::load_smartdns_groups(ctx.uci_root()).await?;
                    dns::apply_smartdns_groups(smartdns_groups).await?;

                    // Bring down the WireGuard interface before reloading services.
                    // reload_system() alone won't tear down an active WireGuard tunnel.
                    let _ = crate::run_quiet_async(
                        tokio::process::Command::new("ifdown").arg(&wg_interface_name),
                    )
                    .await;
                    crate::published_ports::sync_v6_mac_bind_logged(ctx.uci_root()).await;
                    if let Err(e) = crate::lan_guard::sync_ra_allow(ctx.uci_root()).await {
                        tracing::error!(
                            "lan-guard: router-advertisement allow list not updated: {e}"
                        );
                    }
                    crate::dns_inject::permission_changed();
                    reload_system_and_wifi().await?;
                }
                // Regenerate schedule crontab to remove deleted profile's entries
                if let Err(e) = regenerate_schedule_crontab(&ctx).await {
                    tracing::error!(
                        "Failed to regenerate schedule crontab after profile delete: {e}"
                    );
                }
                if ctx.effectful() {
                    let _ = crate::run_quiet_async(
                        tokio::process::Command::new("/etc/init.d/cron").arg("restart"),
                    )
                    .await;
                }
                crate::activity::log(
                    "profile",
                    "deleted",
                    true,
                    &format!("Deleted profile '{name}'"),
                    None,
                );
                return Ok(deleted);
            }
        }
    }
}

/// Returns the reservations and published ports deleted with the profile,
/// unnamed.
fn delete_config(
    ctx: impl CtrlContext,
    cfgs: &mut Configs,
    query: &ProfileIdOpt,
) -> Result<ProfileDeleteResult, Error> {
    let wan_v4 = ctx.wan_ipv4_addrs();
    let lookup = Lookup::parse(ctx, cfgs)?;
    let id = lookup.resolve(query)?.clone();

    // Prevent deleting the LAN owner profile
    if id.interface == "lan" {
        return Err(Error::new(
            eyre!("cannot delete LAN owner profile"),
            ErrorKind::CannotDeleteLanOwner,
        ));
    }

    let subnet = crate::reservations::profile_networks(cfgs, &lookup)
        .into_iter()
        .find(|p| p.vlan == id.vlan_tag)
        .and_then(|p| p.address);
    let published_ports = crate::published_ports::remove_profile_ports(cfgs, &lookup, &id.fullname);
    let reservations = match subnet {
        Some(subnet) => crate::reservations::remove_in_subnet(&mut cfgs["dhcp"], subnet)?,
        None => Vec::new(),
    }
    .into_iter()
    .map(|(mac, ip)| DeletedReservation {
        mac,
        name: None,
        ipv4: ip.to_string(),
    })
    .collect();
    crate::permissions::revoke_on(&mut cfgs["dhcp"], &id.interface)?;

    // Remove profile and its VPN server metadata from startwrt config
    let wg_interface_name = format!("wg_{}", id.interface);
    cfgs["startwrt"].sections.retain(|section| {
        if let Ok(profile) = section.get::<UciProfile>() {
            if profile.id() == id {
                return false;
            }
        }
        // Remove VPN server metadata for this profile's WireGuard interface
        if section.ty() == "vpn_server" {
            if section.lines.iter().any(|line| {
                matches!(line, uciedit::Line::Option { option, value, .. }
                    if option.as_str() == "interface" && value.as_str() == wg_interface_name.as_str())
            }) {
                return false;
            }
        }
        true
    });

    for section in &mut cfgs["startwrt"].sections {
        if let Some(mut uci) = section.get_typed::<UciProfile>()? {
            if !uci.lan_access_list.contains(&id.interface) {
                continue;
            }
            uci.lan_access_list.retain(|iface| iface != &id.interface);
            collapse_empty_whitelist(&mut uci);
            section.set(&uci)?;
        }
    }

    // Remove network interface, bridge-vlan, and WireGuard interface + peers
    let wg_peer_type = format!("wireguard_{}", wg_interface_name);
    cfgs["network"].sections.retain(|section| {
        if section.get::<NetworkInterface>().is_ok() {
            if section.name().as_deref() == Some(&id.interface) {
                return false;
            }
        }
        // Remove WireGuard interface for this profile (checked separately because
        // WireGuard interfaces lack a `device` field so NetworkInterface parsing fails)
        if section.ty() == "interface"
            && section.name().as_deref() == Some(wg_interface_name.as_str())
        {
            return false;
        }
        if let Ok(vlan) = section.get::<NetworkBridgeVlan>() {
            if vlan.vlan == id.vlan_tag {
                return false;
            }
        }
        // Remove WireGuard peer sections for this profile's VPN server
        if section.ty() == wg_peer_type {
            return false;
        }
        true
    });

    // Find the firewall zone name for this profile's interface
    let mut zone_name = None;
    for section in &cfgs["firewall"].sections {
        let Ok(zone) = section.get::<FirewallZone>() else {
            continue;
        };
        if zone.network.iter().any(|n| n == &id.interface) {
            zone_name = Some(zone.name.clone());
            break;
        }
    }

    let guard_rules: Vec<String> = GUARD_MARKS
        .iter()
        .map(|mark| guard_rule_name(&id.interface, mark))
        .collect();
    cfgs["firewall"].sections.retain(|section| {
        !section
            .name()
            .is_some_and(|name| guard_rules.iter().any(|rule| *rule == name))
    });

    // Remove zone, its DHCP/DNS rule, and all forwarding rules from/to this zone
    if let Some(zone_name) = &zone_name {
        cfgs["firewall"].sections.retain(|section| {
            if let Ok(zone) = section.get::<FirewallZone>() {
                if &zone.name == zone_name {
                    return false;
                }
            }
            if let Ok(rule) = section.get::<FirewallRule>() {
                if &rule.src == zone_name {
                    return false;
                }
            }
            if let Ok(fwd) = section.get::<FirewallForwarding>() {
                if &fwd.src == zone_name || &fwd.dest == zone_name {
                    return false;
                }
            }
            if let Ok(redir) = section.get::<FirewallRedirect>() {
                if &redir.src == zone_name {
                    return false;
                }
            }
            true
        });
    }

    // Remove DHCP server for this interface
    cfgs["dhcp"].sections.retain(|section| {
        let Ok(dhcp) = section.get::<Dhcp>() else {
            return true;
        };
        dhcp.interface != id.interface
    });

    // Remove per-profile dnsmasq section
    let dns_section_name = dnsmasq_section_name(&id.interface);
    cfgs["dhcp"]
        .sections
        .retain(|s| s.name().as_deref() != Some(dns_section_name.as_str()));

    // Remove notinterface entry from main dnsmasq
    for section in &mut cfgs["dhcp"].sections {
        if section.ty() == "dnsmasq"
            && !section
                .name()
                .map(|n| n.starts_with("dns_"))
                .unwrap_or(false)
        {
            section.lines.retain(|line| {
                !matches!(line, Line::List { list, item, .. }
                    if list.as_str() == "notinterface"
                        && item.as_str() == id.interface.as_str())
            });
            break;
        }
    }

    // Remove WiFi stations and VLAN sections referencing this profile's VLAN tag
    cfgs["wireless"].sections.retain(|section| {
        if let Ok(station) = section.get::<WifiStation>() {
            if station.vid == Some(id.vlan_tag) {
                return false;
            }
        }
        if let Ok(vlan) = section.get::<WifiVlan>() {
            if vlan.vid == id.vlan_tag {
                return false;
            }
        }
        true
    });

    // Remove policy routing entries for this profile
    let route_name = format!("prt_{}", id.interface);
    let local_route_name = format!("plr_{}", id.interface);
    let rule_name = format!("prr_{}", id.interface);
    cfgs["network"].sections.retain(|s| {
        let n = s.name();
        n.as_deref() != Some(route_name.as_str())
            && n.as_deref() != Some(local_route_name.as_str())
            && n.as_deref() != Some(rule_name.as_str())
    });

    // Remove WireGuard WAN firewall rule (src: "wan", not caught by zone cleanup above)
    crate::vpn_server::remove_wireguard_firewall_rule(cfgs, &wg_interface_name)?;

    // Rebuild cross-subnet routes (the deleted profile's subnet is removed,
    // and remaining VPN profiles no longer need a route to it)
    sync_cross_subnet_routes(cfgs)?;
    crate::vpn_server::sync_vpn_peer_cross_routes(cfgs)?;

    // Clean up orphaned VPN interfaces from WAN zone
    cleanup_orphaned_vpn_zones(cfgs);

    // The zone and its forwardings are gone; drop them from every
    // published-port/auto-forward hairpin projection, or fw4 rejects those
    // redirects outright over the now-unknown name.
    crate::published_ports::sync_hairpin(&mut cfgs["firewall"], &wan_v4)?;

    Ok(ProfileDeleteResult {
        reservations,
        published_ports,
    })
}

#[instrument(skip_all)]
pub async fn list<C: CtrlContext>(ctx: C) -> Result<Vec<ProfileId>, Error> {
    let arena = Arena::new();
    let cfgs = parse_all(ctx.uci_root(), &arena, &["startwrt"]).await?;
    list_config(ctx, &cfgs)
}

/// The VLAN tags of every profile on record.
fn profile_vlans(ctx: &impl CtrlContext, cfgs: &Configs) -> Result<BTreeSet<u16>, Error> {
    Ok(list_config(ctx.clone(), cfgs)?
        .into_iter()
        .map(|id| id.vlan_tag)
        .collect())
}

pub(crate) fn list_config(_ctx: impl CtrlContext, cfgs: &Configs) -> Result<Vec<ProfileId>, Error> {
    let mut found = Vec::new();
    for section in &cfgs["startwrt"].sections {
        let Ok(UciProfile {
            fullname,
            interface,
            vlan_tag,
            ..
        }) = section.get()
        else {
            continue;
        };
        found.push(ProfileId {
            fullname,
            interface,
            vlan_tag,
        })
    }
    Ok(found)
}

pub async fn reload_system() -> Result<(), Error> {
    reload_system_inner(false).await
}

/// Like [`reload_system`] but does a full `network restart` instead of `reload`.
/// Profile create/edit may add or change an interface's `ip6assign`; netifd only
/// recomputes its global IPv6 prefix distribution on a process restart, so a plain
/// `reload` leaves a newly v6-eligible profile without its delegated /64 (and
/// odhcpd with no prefix to advertise) until the next full restart.
pub async fn reload_system_full() -> Result<(), Error> {
    reload_system_inner(true).await
}

async fn reload_system_inner(restart_network: bool) -> Result<(), Error> {
    // Before the network is touched: if this edit turned a profile's RA off
    // (moved it onto an IPv4-only VPN, say), this is the only moment its clients
    // can be told to drop the prefix — once netifd removes it there is nothing
    // left to withdraw. See deprecate_odhcpd_prefixes. A no-op when nothing
    // about IPv6 changed, beyond one extra RA.
    crate::deprecate_odhcpd_prefixes().await;
    if restart_network {
        crate::wifi::restart_network().await;
    } else {
        let _ = crate::run_quiet_async(
            tokio::process::Command::new("/etc/init.d/network").arg("reload"),
        )
        .await;
    }
    // odhcpd holds RA/DHCPv6 config in memory; restart so dhcp.*.ra_default
    // (and other v6 advertisement changes) actually take effect.
    let _ =
        crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/odhcpd").arg("restart"))
            .await;
    let _ = crate::run_quiet_async(
        tokio::process::Command::new(crate::dns::smartdns_init_script()).arg("restart"),
    )
    .await;
    let _ =
        crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/firewall").arg("restart"))
            .await;
    crate::devices::reload_dnsmasq_now().await;
    // Re-apply WAN schedules — firewall restart rebuilds the nftables ruleset
    reapply_schedules_after_reload().await;
    Ok(())
}

/// Combined reload for operations that also need a WiFi restart (profile create/delete).
/// Runs everything sequentially in one thread to avoid race conditions — the `wifi` command
/// tears down and recreates wireless interfaces, which destabilizes the network if the
/// firewall reloads concurrently.
pub async fn reload_system_and_wifi() -> Result<(), Error> {
    reload_system_and_wifi_inner(false).await
}

/// Full-restart variant of [`reload_system_and_wifi`] — see [`reload_system_full`]
/// for why profile create needs `network restart` rather than `reload`.
pub async fn reload_system_and_wifi_full() -> Result<(), Error> {
    reload_system_and_wifi_inner(true).await
}

async fn reload_system_and_wifi_inner(restart_network: bool) -> Result<(), Error> {
    // Before the network is touched: deleting a profile removes its interface
    // and `ip6assign`, so this is the only moment its clients (still associated
    // until `wifi` tears the SSID down, or wired on the VLAN) can be told to
    // drop the prefix. See deprecate_odhcpd_prefixes. A no-op on profile
    // create, beyond one extra RA.
    crate::deprecate_odhcpd_prefixes().await;
    if restart_network {
        crate::wifi::restart_network().await;
    } else {
        let _ = crate::run_quiet_async(
            tokio::process::Command::new("/etc/init.d/network").arg("reload"),
        )
        .await;
    }
    if let Err(e) = crate::wifi::reload_wifi("/etc/config", crate::wifi::WifiReload::Restart).await
    {
        tracing::warn!("WiFi restart failed: {e}");
    }
    // odhcpd holds RA/DHCPv6 config in memory; restart so dhcp.*.ra_default
    // (and other v6 advertisement changes) actually take effect.
    let _ =
        crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/odhcpd").arg("restart"))
            .await;
    let _ = crate::run_quiet_async(
        tokio::process::Command::new(crate::dns::smartdns_init_script()).arg("restart"),
    )
    .await;
    let _ =
        crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/firewall").arg("restart"))
            .await;
    crate::devices::reload_dnsmasq_now().await;
    // Re-apply WAN schedules — firewall restart rebuilds the nftables ruleset
    reapply_schedules_after_reload().await;
    Ok(())
}

/// Helper for reload functions (which have no CtrlContext) to re-apply WAN schedules
/// after a firewall restart. The schedule rules are already in UCI, so this just
/// ensures the current time-based state is correct.
async fn reapply_schedules_after_reload() {
    #[derive(Clone)]
    struct ReloadCtx;
    impl rpc_toolkit::Context for ReloadCtx {}
    impl CtrlContext for ReloadCtx {
        fn uci_root(&self) -> PathBuf {
            PathBuf::from("/etc/config/")
        }
        fn effectful(&self) -> bool {
            true
        }
    }
    if let Err(e) = evaluate_and_apply_schedules(&ReloadCtx).await {
        tracing::error!("Failed to re-apply WAN schedules after firewall reload: {e}");
    }
}

/// When the first bridge-vlan is about to be created on a bridge, we must also create
/// a VLAN 1 entry with all existing bridge ports. Once VLAN filtering is active, any
/// port without an explicit VLAN entry loses all traffic.
fn ensure_vlan_filtering(cfgs: &mut Configs, bridge_name: &str) -> Result<(), Error> {
    let has_any = cfgs["network"].sections.iter().any(|s| {
        s.get::<NetworkBridgeVlan>()
            .map(|v| v.device == bridge_name)
            .unwrap_or(false)
    });
    if has_any {
        return Ok(());
    }

    // Get bridge ports
    let bridge_ports: Vec<String> = cfgs["network"]
        .sections
        .iter()
        .filter_map(|s| {
            s.get::<NetworkDevice>()
                .ok()
                .filter(|d| d.ty == Some(DeviceType::BRIDGE) && d.name == bridge_name)
                .map(|d| d.ports)
        })
        .next()
        .unwrap_or_default();

    // Create VLAN 1 with all bridge ports as PRIMARY (untagged + PVID)
    if !bridge_ports.is_empty() {
        cfgs["network"].append(
            &NetworkBridgeVlan {
                device: bridge_name.to_string(),
                vlan: 1,
                ports: bridge_ports
                    .into_iter()
                    .map(|port| NetworkVlanPort {
                        port,
                        tagging: Some(NetworkVlanPortTagging::PRIMARY),
                    })
                    .collect(),
            },
            None,
        )?;
    }

    attach_lan_to_vlan1(cfgs, bridge_name)
}

/// Moves the `lan` interface from the bare bridge onto its VLAN 1 device,
/// where a filtering bridge delivers the Admin VLAN.
pub(crate) fn attach_lan_to_vlan1(cfgs: &mut Configs, bridge_name: &str) -> Result<(), Error> {
    for section in &mut cfgs["network"].sections {
        if let Ok(mut iface) = section.get::<NetworkInterface>() {
            if section.name().as_deref() == Some("lan") && iface.device == bridge_name {
                iface.device = format!("{bridge_name}.1");
                section.set(&iface)?;
            }
        }
    }
    Ok(())
}

/// Updates retain the resolved interface's LAN ownership.
#[instrument(skip_all)]
pub async fn set<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(req): DeserializeStdin<ProfileSetRequest>,
) -> Result<ProfileId, Error> {
    let mut profile = req.profile;
    let force = req.force;
    let name = profile.id.fullname.clone().unwrap_or_default();
    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await?;
        let before = crate::subnets::Subnets::of(&cfgs);
        profile.owns_lan = Lookup::parse(ctx.clone(), &cfgs)?
            .resolve(&profile.id)?
            .interface
            == crate::lan::LAN_INTERFACE;

        let old_lan_ip = if profile.owns_lan {
            get_lan_ip(&cfgs)
        } else {
            None
        };

        let (out, old_state) = match set_config(ctx.clone(), &mut cfgs, &profile) {
            Ok(result) => result,
            Err(e) => {
                crate::activity::log(
                    "profile",
                    "updated",
                    false,
                    &format!("Failed to update profile '{name}'"),
                    Some(&e.to_string()),
                );
                return Err(e);
            }
        };

        // Detect admin IP change and propagate block changes to sibling profiles
        let admin_ip_changed =
            profile.owns_lan && old_lan_ip.is_some() && old_lan_ip != Some(profile.gateway_ip);
        let block_changed = match (admin_ip_changed, old_lan_ip) {
            (true, Some(old)) => {
                old.octets()[0] != profile.gateway_ip.octets()[0]
                    || old.octets()[1] != profile.gateway_ip.octets()[1]
            }
            _ => false,
        };
        let restart_ifaces: Vec<String> = if block_changed {
            let pi: std::collections::HashSet<String> = list_config(ctx.clone(), &cfgs)?
                .into_iter()
                .filter(|p| p.interface != crate::lan::LAN_INTERFACE)
                .map(|p| p.interface)
                .collect();
            crate::lan::update_profile_ips_for_block_change(
                &mut cfgs,
                old_lan_ip.unwrap(),
                profile.gateway_ip,
                &pi,
            )?;
            let mut v = vec![crate::lan::LAN_INTERFACE.to_string()];
            v.extend(pi);
            v
        } else {
            vec![crate::lan::LAN_INTERFACE.to_string()]
        };

        crate::subnets::check(&before, &cfgs)?;

        let ip_changed = old_state
            .as_ref()
            .and_then(|s| s.gateway_ip)
            .map(|old| old != profile.gateway_ip)
            .unwrap_or(false);
        let removed_vpns = if ip_changed || block_changed {
            let affected: Vec<&str> = if block_changed {
                restart_ifaces.iter().map(|s| s.as_str()).collect()
            } else {
                vec![out.interface.as_str()]
            };
            crate::vpn_server::guard_vpn_peers(&mut cfgs, &affected, force)?
        } else {
            Default::default()
        };

        let dump_result = dump_all(ctx.uci_root(), cfgs).await;
        drop(arena);
        match dump_result {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                crate::activity::log(
                    "profile",
                    "updated",
                    false,
                    &format!("Failed to update profile '{name}'"),
                    Some(&err.to_string()),
                );
                return Err(err.into());
            }
            Ok(()) => {
                if ctx.effectful() {
                    // Regenerate SmartDNS config after UCI dump so it reflects
                    // any dns_override changes on this profile.
                    let smartdns_groups = dns::load_smartdns_groups(ctx.uci_root()).await?;
                    dns::apply_smartdns_groups(smartdns_groups).await?;

                    if admin_ip_changed {
                        crate::lan::restart_network_services(restart_ifaces).await;
                    } else {
                        // Full network restart (not reload) so an outbound change
                        // that flips IPv6 eligibility re-runs netifd prefix
                        // distribution (adds/removes the profile's /64).
                        reload_system_full().await?;
                        if ip_changed {
                            let ports = crate::lan::ports_of(&[out.interface.clone()]).await;
                            crate::ethernet::bounce_ports(&ports).await;
                        }
                    }
                    removed_vpns.apply_post_reload().await;
                }
                let mut changes = Vec::new();
                if let Some(ref old) = old_state {
                    if old.outbound.as_deref() != Some(&profile.outbound) {
                        changes.push(format!("outbound: {}", profile.outbound));
                    }
                    let new_wan = wan_access_type_str(&profile.wan_access);
                    if old.wan_access.as_deref() != Some(&new_wan) {
                        changes.push(format!("WAN access: {}", new_wan));
                    }
                    if old.access_to_new_profiles != grants_access_to_new_profiles(&profile) {
                        changes.push(format!(
                            "access to new profiles: {}",
                            grants_access_to_new_profiles(&profile)
                        ));
                    }
                    if old.gateway_ip.is_some() && old.gateway_ip != Some(profile.gateway_ip) {
                        changes.push(format!("gateway: {}", profile.gateway_ip));
                    }
                    if old.dns_override != dns::serialize_dns_server_list(&profile.dns_override) {
                        changes.push("DNS".to_string());
                    }
                }
                let summary = if changes.is_empty() {
                    format!("Updated profile '{name}'")
                } else {
                    format!("Updated profile '{name}' — {}", changes.join(", "))
                };
                crate::activity::log("profile", "updated", true, &summary, None);
                return Ok(out);
            }
        }
    }
}

/// Read the current LAN interface IP from parsed configs.
pub(crate) fn get_lan_ip(cfgs: &uciedit::Configs) -> Option<Ipv4Addr> {
    for section in &cfgs["network"].sections {
        if section.name().as_deref() == Some(crate::lan::LAN_INTERFACE) {
            if let Ok(Some(iface)) = section.get_typed::<NetworkInterface>() {
                return iface.ipv4();
            }
        }
    }
    None
}

/// The LAN's address, else the factory default.
pub(crate) async fn read_lan_ip(uci_root: &Path) -> Ipv4Addr {
    configured_lan_ip(uci_root)
        .await
        .unwrap_or(Ipv4Addr::new(192, 168, 0, 1))
}

/// `None` when the LAN is addressed by DHCP or absent.
pub(crate) async fn configured_lan_ip(uci_root: &Path) -> Option<Ipv4Addr> {
    let bytes = uciedit::read_all(uci_root, &["network"]).await.ok()?;
    let arena = uciedit::Arena::new();
    let cfgs = bytes.parse(&arena).ok()?;
    get_lan_ip(&cfgs)
}

fn set_config<C: CtrlContext>(
    ctx: C,
    cfgs: &mut Configs,
    profile: &Profile<ProfileIdOpt>,
) -> Result<(ProfileId, Option<OldProfileState>), Error> {
    crate::vpn_client::guard_outbound_available(cfgs, &profile.outbound)?;
    let ipv6 = is_ipv6_enabled(cfgs) && outbound_supports_ipv6(cfgs, &profile.outbound);
    // Check fullname uniqueness before renaming
    if let Some(given_fullname) = &profile.id.fullname {
        let pre_lookup = Lookup::parse(ctx.clone(), cfgs)?;
        if let Some(existing) = pre_lookup.from_fullname(given_fullname) {
            // Only error if the name belongs to a different profile
            if !profile.id.matches(&existing.clone().into()) {
                return Err(Error::new(
                    eyre!("duplicate profile name: {given_fullname}"),
                    ErrorKind::DuplicateFullname,
                ));
            }
        }
    }
    let mut old_state: Option<OldProfileState> = None;
    for section in &mut cfgs["startwrt"].sections {
        if let Some(mut existing_profile) = section.get_typed::<UciProfile>()? {
            if let Some(given_fullname) = &profile.id.fullname {
                if &existing_profile.fullname != given_fullname
                    && Some(&existing_profile.vlan_tag) == profile.id.vlan_tag.as_ref()
                    && Some(&existing_profile.interface) == profile.id.interface.as_ref()
                {
                    // rename
                    existing_profile.fullname = given_fullname.clone();
                }
            }
            if profile.id.matches(&existing_profile.id().into()) {
                old_state = Some(OldProfileState {
                    outbound: existing_profile.outbound.clone(),
                    wan_access: existing_profile.wan_access.clone(),
                    access_to_new_profiles: existing_profile.access_to_new_profiles,
                    dns_override: existing_profile.dns_override.clone(),
                    gateway_ip: None, // filled from network config below
                });
                existing_profile.access_to_new_profiles = grants_access_to_new_profiles(profile);
                existing_profile.outbound = Some(profile.outbound.clone());
                existing_profile.wan_access = Some(wan_access_type_str(&profile.wan_access));
                existing_profile.wan_access_list = wan_access_destinations(&profile.wan_access);
                existing_profile.dns_override =
                    dns::serialize_dns_server_list(&profile.dns_override);
                section.set(&existing_profile)?;
            }
        }
    }
    // only do lookup after potentially handling renames
    let lookup = Lookup::parse(ctx.clone(), &cfgs)?;
    let profile = Profile {
        id: lookup.resolve(&profile.id)?.clone(),
        gateway_ip: profile.gateway_ip,
        outbound: profile.outbound.clone(),
        lan_access: match &profile.lan_access {
            LanAccess::All => LanAccess::All,
            LanAccess::SameProfile => LanAccess::SameProfile,
            LanAccess::OtherProfiles(set) => LanAccess::OtherProfiles(
                set.into_iter()
                    .map(|p| lookup.resolve(&p).cloned())
                    .collect::<Result<_, _>>()?,
            ),
        },
        wan_access: profile.wan_access.clone(),
        dns_override: profile.dns_override.clone(),
        dns_source: String::new(),
        access_to_new_profiles: grants_access_to_new_profiles(profile),
        owns_lan: profile.owns_lan,
    };
    persist_lan_access(
        cfgs,
        &profile.id,
        &profile.lan_access,
        profile.access_to_new_profiles,
    )?;
    if profile.owns_lan {
        crate::lan::move_router_lan_record(cfgs, profile.gateway_ip);
    }
    let found_bridge = find_lan_bridge(cfgs)?.map(|dev| dev.name);
    let mut found_interface = false;
    for section in &mut cfgs["network"].sections {
        if let Some(mut iface) = section.get_typed::<NetworkInterface>()? {
            let Some(name) = section.name() else { continue };
            if name == profile.id.interface {
                if let Some(ref mut old) = old_state {
                    old.gateway_ip = iface.ipv4();
                }
                iface.proto = InterfaceProto::STATIC;
                iface.ipaddr = Some(profile.gateway_ip.into());
                iface.netmask = Some(Ipv4Addr::new(255, 255, 255, 0));
                // The admin LAN's prefix delegation is owned by lan::ipv6_set
                // (the LAN IPv6 page) and uses the user-configured prefix — don't
                // reset it here. Non-admin VLANs get a /64, gated on whether their
                // outbound carries v6. (A VPN-routed admin still fails v6 closed
                // via the kill-switch route in rewrite_routing.)
                if !profile.owns_lan {
                    iface.ip6assign = if ipv6 { Some("64".into()) } else { None };
                }
                section.set(&iface)?;
                found_interface = true;
            }
        }
    }
    if !found_interface {
        let found_bridge = found_bridge
            .clone()
            .ok_or_else(|| Error::new(eyre!("missing LAN bridge"), ErrorKind::MissingLanBridge))?;
        cfgs["network"].append(
            &NetworkInterface {
                device: format!("{}.{}", found_bridge, profile.id.vlan_tag),
                proto: InterfaceProto::STATIC,
                ipaddr: Some(profile.gateway_ip.into()),
                netmask: Some(Ipv4Addr::new(255, 255, 255, 0)),
                ip6assign: if ipv6 { Some("64".into()) } else { None },
                ..Default::default()
            },
            Some(&profile.id.interface),
        )?;
    }
    // Ensure a portless bridge-vlan exists for this profile's VLAN
    if !profile.owns_lan {
        let bridge_name = found_bridge
            .as_ref()
            .ok_or_else(|| Error::new(eyre!("missing LAN bridge"), ErrorKind::MissingLanBridge))?;
        // Transition to VLAN filtering: ensure VLAN 1 exists for existing bridge ports
        ensure_vlan_filtering(cfgs, bridge_name)?;
        let has_bridge_vlan = cfgs["network"].sections.iter().any(|s| {
            s.get::<NetworkBridgeVlan>()
                .map(|v| v.vlan == profile.id.vlan_tag && v.device == *bridge_name)
                .unwrap_or(false)
        });
        if !has_bridge_vlan {
            let ports = crate::trunk::trunk_ports(cfgs, bridge_name, &profile_vlans(&ctx, cfgs)?)?
                .iter()
                .map(|port| crate::trunk::member(port, true))
                .collect();
            cfgs["network"].append(
                &NetworkBridgeVlan {
                    device: bridge_name.clone(),
                    vlan: profile.id.vlan_tag,
                    ports,
                },
                None,
            )?;
        }
    }
    rewrite_firewall(&ctx, cfgs, &profile, &[], false)?;
    rewrite_dhcp(&ctx, cfgs, &profile)?;
    rewrite_dns_forwarding(cfgs, &profile)?;
    rewrite_routing(&ctx, cfgs, &profile)?;
    sync_cross_subnet_routes(cfgs)?;
    crate::vpn_server::sync_vpn_peer_cross_routes(cfgs)?;
    cleanup_orphaned_vpn_zones(cfgs);
    Ok((profile.id, old_state))
}

/// Re-apply a profile's full firewall/dhcp/dns/routing config from its current
/// UCI state. Used after a profile's outbound is reset to "wan" (because its VPN
/// was deleted or disabled) so the dedicated-vpn-zone forwarding (`<zone> →
/// vpn_<wg>`) is rebuilt as `<zone> → wan`. Mirrors the rewrite sequence at the
/// tail of `set_config`; the VPN delete/disable paths previously ran only
/// `rewrite_routing` + `rewrite_dns_forwarding`, leaving the profile with no
/// `→ wan` forwarding (fw4 then dropped all of its WAN traffic).
pub(crate) fn reapply_profile_config<C: CtrlContext>(
    ctx: &C,
    cfgs: &mut Configs,
    query: ProfileIdOpt,
) -> Result<(), Error> {
    let profile = get_config(ctx.clone(), cfgs, query)?;
    rewrite_firewall(ctx, cfgs, &profile, &[], false)?;
    rewrite_dhcp(ctx, cfgs, &profile)?;
    rewrite_dns_forwarding(cfgs, &profile)?;
    rewrite_routing(ctx, cfgs, &profile)?;
    Ok(())
}

/// Restores saved WAN policy without changing LAN-to-LAN permissions.
pub(crate) fn rewrite_admin_egress<C: CtrlContext>(
    ctx: &C,
    cfgs: &mut Configs,
    lan_zone: &str,
) -> Result<Profile, Error> {
    let query = ProfileIdOpt {
        fullname: None,
        interface: Some(crate::lan::LAN_INTERFACE.into()),
        vlan_tag: None,
    };
    let profile = get_config(ctx.clone(), cfgs, query)?;
    let interface = &profile.id.interface;
    let outbound_zone = resolve_outbound_zone(&profile.outbound);
    let forwarding = profile_wan_forwarding(&profile, lan_zone, &outbound_zone);
    reconcile_owned(
        &mut cfgs["firewall"],
        &wan_forwarding_name(interface),
        forwarding.as_slice(),
    )?;
    reconcile_profile_wan_rules(&mut cfgs["firewall"], &profile, lan_zone, &outbound_zone)?;
    rewrite_routing(ctx, cfgs, &profile)?;
    let firewall = &mut cfgs["firewall"];
    retarget_active_blackout(firewall, interface, lan_zone, &outbound_zone)?;
    crate::published_ports::sync_hairpin(firewall, &ctx.wan_ipv4_addrs())?;
    Ok(profile)
}

#[instrument(skip_all)]
pub async fn create<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(profile): DeserializeStdin<Profile<ProfileIdOpt>>,
) -> Result<ProfileId, Error> {
    let name = profile.id.fullname.clone().unwrap_or_default();
    // Pre-allocate the interface id before the retry loop to avoid holding the
    // !Send Arena across an .await point. Gather the ids already in use (in their
    // own arena scope, dropped before the loop) so the random allocation avoids
    // them instead of hard-failing in create_config — every id is random, so a
    // freed-then-reused profile name, or two names that sanitize to the same
    // prefix, each get a distinct id.
    let pre_allocated_interface = if !profile.owns_lan {
        let taken = {
            let arena = Arena::new();
            let cfgs = parse_all(ctx.uci_root(), &arena, &["network", "startwrt"]).await?;
            reserved_interface_names(&cfgs)
        };
        Some(allocate_interface_name(&ctx, &taken).await?)
    } else {
        None
    };
    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await?;
        let before = crate::subnets::Subnets::of(&cfgs);
        let out = match create_config(
            ctx.clone(),
            &mut cfgs,
            &profile,
            pre_allocated_interface.clone(),
        )
        .and_then(|out| crate::subnets::check(&before, &cfgs).map(|()| out))
        {
            Ok(out) => out,
            Err(e) => {
                crate::activity::log(
                    "profile",
                    "created",
                    false,
                    &format!("Failed to create profile '{name}'"),
                    Some(&e.to_string()),
                );
                return Err(e);
            }
        };
        let dump_result = dump_all(ctx.uci_root(), cfgs).await;
        drop(arena);
        match dump_result {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                crate::activity::log(
                    "profile",
                    "created",
                    false,
                    &format!("Failed to create profile '{name}'"),
                    Some(&err.to_string()),
                );
                return Err(err.into());
            }
            Ok(()) => {
                if ctx.effectful() {
                    // Regenerate SmartDNS config after UCI dump so it reflects
                    // any dns_override on the new profile.
                    let smartdns_groups = dns::load_smartdns_groups(ctx.uci_root()).await?;
                    dns::apply_smartdns_groups(smartdns_groups).await?;

                    crate::dns_inject::ensure_hosts_file(&out.interface).await;
                    // Full network restart (not reload) so netifd re-runs IPv6
                    // prefix distribution and the new profile's VLAN gets its /64.
                    reload_system_and_wifi_full().await?;
                }
                crate::activity::log(
                    "profile",
                    "created",
                    true,
                    &format!("Created profile '{name}'"),
                    None,
                );
                return Ok(out);
            }
        }
    }
}

fn create_config(
    ctx: impl CtrlContext,
    cfgs: &mut Configs,
    profile: &Profile<ProfileIdOpt>,
    pre_allocated_interface: Option<String>,
) -> Result<ProfileId, Error> {
    crate::vpn_client::guard_outbound_available(cfgs, &profile.outbound)?;
    let ipv6 = is_ipv6_enabled(cfgs) && outbound_supports_ipv6(cfgs, &profile.outbound);
    let interface = if profile.owns_lan {
        if Lookup::parse(ctx.clone(), cfgs)?.lan_owner.is_some() {
            return Err(Error::new(
                eyre!("LAN owner already exists"),
                ErrorKind::LanOwnerExists,
            ));
        }
        "lan".into()
    } else {
        pre_allocated_interface.ok_or_else(|| {
            Error::new(
                eyre!("missing pre-allocated interface name"),
                ErrorKind::Filesystem,
            )
        })?
    };
    let fullname = profile
        .id
        .fullname
        .clone()
        .unwrap_or_else(|| "Untitled".into());
    // Check fullname uniqueness
    {
        let lookup = Lookup::parse(ctx.clone(), cfgs)?;
        if lookup.from_fullname(&fullname).is_some() {
            return Err(Error::new(
                eyre!("duplicate profile name: {fullname}"),
                ErrorKind::DuplicateFullname,
            ));
        }
    }
    let mut existing_tags = BTreeSet::new();
    for section in &cfgs["network"].sections {
        match &*section.ty() {
            NetworkInterface::TY => {
                let Some(name) = section.name() else { continue };
                if name == interface && !profile.owns_lan {
                    return Err(Error::new(
                        eyre!("interface name conflict: {interface}"),
                        ErrorKind::InterfaceNameConflict,
                    ));
                }
            }
            NetworkBridgeVlan::TY => {
                if let Ok(vlan) = section.get::<NetworkBridgeVlan>() {
                    existing_tags.insert(vlan.vlan);
                }
            }
            _ => (),
        }
    }
    // A profile whose VLAN has no bridge-vlan section — Admin on a bridge
    // without VLAN filtering — still owns its tag.
    for id in list_config(ctx.clone(), cfgs)? {
        existing_tags.insert(id.vlan_tag);
    }
    let found_bridge = find_lan_bridge(cfgs)?
        .map(|dev| dev.name)
        .ok_or_else(|| Error::new(eyre!("missing LAN bridge"), ErrorKind::MissingLanBridge))?;
    let vlan_tag = match profile.id.vlan_tag {
        Some(chosen_tag) => {
            // 802.1Q reserves 0 and 4095.
            if chosen_tag == 0 || chosen_tag >= 4095 {
                return Err(Error::new(
                    eyre!("VLAN tag out of range: {chosen_tag}"),
                    ErrorKind::ReservedVlanTag,
                ));
            }
            if existing_tags.contains(&chosen_tag) {
                return Err(Error::new(
                    eyre!("duplicate VLAN tag: {chosen_tag}"),
                    ErrorKind::DuplicateVlanTag,
                ));
            }
            chosen_tag
        }
        None => (101..4095_u16)
            .find(|t| !existing_tags.contains(t))
            .expect("we somehow exausted all vlan tags, that should be impossible"),
    };
    if profile.owns_lan {
        let mut found_lan_interface = false;
        for section in &mut cfgs["network"].sections {
            if let Ok(mut iface) = section.get::<NetworkInterface>() {
                if section.name().as_deref() != Some("lan") {
                    continue;
                }
                found_lan_interface = true;
                iface.device = format!("{found_bridge}.{vlan_tag}");
                section.set(&iface)?;
            }
        }
        if !found_lan_interface {
            return Err(Error::new(
                eyre!("missing LAN interface"),
                ErrorKind::MissingLanInterface,
            ));
        }
        // Create bridge-vlan with all bridge ports so ethernet devices reach the LAN owner
        let bridge_ports: Vec<String> = cfgs["network"]
            .sections
            .iter()
            .filter_map(|s| {
                s.get::<NetworkDevice>()
                    .ok()
                    .filter(|d| d.ty == Some(DeviceType::BRIDGE) && d.name == found_bridge)
                    .map(|d| d.ports)
            })
            .next()
            .unwrap_or_default();
        let trunks = crate::trunk::trunk_ports(cfgs, &found_bridge, &profile_vlans(&ctx, cfgs)?)?;
        cfgs["network"].append(
            &NetworkBridgeVlan {
                device: found_bridge.clone(),
                vlan: vlan_tag,
                ports: bridge_ports
                    .iter()
                    .map(|port| crate::trunk::member(port, trunks.contains(port)))
                    .collect(),
            },
            None,
        )?;
    } else {
        cfgs["network"].append(
            &NetworkInterface {
                device: format!("{found_bridge}.{vlan_tag}"),
                proto: InterfaceProto::STATIC,
                ipaddr: Some(profile.gateway_ip.into()),
                netmask: Some(Ipv4Addr::new(255, 255, 255, 0)),
                ip6assign: if ipv6 { Some("64".into()) } else { None },
                ..Default::default()
            },
            Some(&interface),
        )?;
        // Transition to VLAN filtering: ensure VLAN 1 exists for existing bridge ports
        ensure_vlan_filtering(cfgs, &found_bridge)?;
        // Create the bridge-vlan so br-lan.<vlan> can exist; only trunks are members
        let ports = crate::trunk::trunk_ports(cfgs, &found_bridge, &profile_vlans(&ctx, cfgs)?)?
            .iter()
            .map(|port| crate::trunk::member(port, true))
            .collect();
        cfgs["network"].append(
            &NetworkBridgeVlan {
                device: found_bridge.clone(),
                vlan: vlan_tag,
                ports,
            },
            None,
        )?;
        // Create wifi-vlan sections so hostapd knows about this VLAN at boot
        for iface_name in crate::wifi::find_ap_interface_names(cfgs)? {
            cfgs["wireless"].append(
                &WifiVlan {
                    name: interface.clone(),
                    network: interface.clone(),
                    vid: vlan_tag,
                    iface: Some(iface_name),
                },
                None,
            )?;
        }
    }
    let mut granting = Vec::new();
    for section in &cfgs["startwrt"].sections {
        if let Some(other_profile) = section.get_typed::<UciProfile>()? {
            let other = get_config(ctx.clone(), cfgs, other_profile.id().into())?;
            if grants_access_to_new_profiles(&other) {
                granting.push(other);
            }
        }
    }
    cfgs["startwrt"].append(
        &UciProfile {
            fullname: fullname.clone(),
            interface: interface.clone(),
            vlan_tag,
            outbound: Some(profile.outbound.clone()),
            access_to_new_profiles: grants_access_to_new_profiles(profile),
            lan_access: None,
            lan_access_list: Vec::new(),
            wan_access: Some(wan_access_type_str(&profile.wan_access)),
            wan_access_list: wan_access_destinations(&profile.wan_access),
            dns_override: dns::serialize_dns_server_list(&profile.dns_override),
            wan_schedule: Vec::new(),
        },
        Some(&interface),
    )?;
    let lookup = Lookup::parse(ctx.clone(), &cfgs)?; // only lookup after pushing, in case there is a self-reference
    let profile = Profile {
        id: ProfileId {
            fullname,
            interface,
            vlan_tag,
        },
        gateway_ip: profile.gateway_ip,
        outbound: profile.outbound.clone(),
        lan_access: match &profile.lan_access {
            LanAccess::All => LanAccess::All,
            LanAccess::SameProfile => LanAccess::SameProfile,
            LanAccess::OtherProfiles(set) => LanAccess::OtherProfiles(
                set.into_iter()
                    .map(|p| lookup.resolve(&p).cloned())
                    .collect::<Result<_, _>>()?,
            ),
        },
        wan_access: profile.wan_access.clone(),
        dns_override: profile.dns_override.clone(),
        dns_source: String::new(),
        access_to_new_profiles: grants_access_to_new_profiles(profile),
        owns_lan: profile.owns_lan,
    };
    persist_lan_access(
        cfgs,
        &profile.id,
        &profile.lan_access,
        profile.access_to_new_profiles,
    )?;
    let mut wants_access = Vec::new();
    for mut other in granting {
        if let LanAccess::OtherProfiles(ids) = &mut other.lan_access {
            ids.insert(profile.id.clone());
        }
        persist_lan_access(cfgs, &other.id, &other.lan_access, true)?;
        wants_access.push(other.id);
    }
    rewrite_firewall(&ctx, cfgs, &profile, &wants_access, true)?;
    rewrite_dhcp(&ctx, cfgs, &profile)?;
    rewrite_dns_forwarding(cfgs, &profile)?;
    rewrite_routing(&ctx, cfgs, &profile)?;
    sync_cross_subnet_routes(cfgs)?;
    crate::vpn_server::sync_vpn_peer_cross_routes(cfgs)?;
    cleanup_orphaned_vpn_zones(cfgs);
    Ok(profile.id)
}

fn rewrite_firewall(
    ctx: &impl CtrlContext,
    cfgs: &mut Configs,
    profile: &Profile,
    wants_access: &[ProfileId],
    remake_zone: bool,
) -> Result<(), Error> {
    let profile_interfaces: BTreeSet<_> = list_config(ctx.clone(), cfgs)?
        .into_iter()
        .map(|id| id.interface)
        .collect();
    let mut found_wan = false;
    let mut this_zone_name = format!("vlan_{}", profile.id.interface);
    let mut all_zones = BTreeMap::new();
    let mut existing_zone_index = None;
    for (index, section) in cfgs["firewall"].sections.iter().enumerate() {
        let Ok(zone) = section.get::<FirewallZone>() else {
            continue;
        };
        if zone.name == DEFAULT_WAN_ZONE {
            found_wan = true;
        } else if zone.name == this_zone_name {
            existing_zone_index = Some(index);
        } else {
            for zone_interface in zone.network {
                if profile.id.interface == zone_interface {
                    this_zone_name = zone.name.clone();
                    existing_zone_index = Some(index);
                }
                if profile_interfaces.contains(&zone_interface) {
                    all_zones.insert(zone_interface, zone.name.clone());
                }
            }
        }
    }
    if !found_wan {
        return Err(Error::new(
            eyre!("missing WAN interface"),
            ErrorKind::MissingWanInterface,
        ));
    }
    if remake_zone || existing_zone_index.is_none() {
        if let Some(index) = existing_zone_index {
            let removed = cfgs["firewall"].sections.remove(index);
            assert!(removed.ty() == FirewallZone::TY);
        }
        cfgs["firewall"].append(
            &FirewallZone {
                name: this_zone_name.clone(),
                input: FirewallTarget::ACCEPT,
                output: FirewallTarget::ACCEPT,
                forward: FirewallTarget::ACCEPT,
                network: vec![profile.id.interface.clone()],
                masq: None,
                masq6: None,
                mtu_fix: None,
            },
            None,
        )?;
    }

    // Egress zone for this profile's internet-bound traffic.
    // "wan" for wan-routed profiles; "vpn_<wg_X>" (a dedicated NAT66-enabled
    // zone, ensured by ensure_vpn_outbound_zone in rewrite_routing) for
    // VPN-routed profiles — the dedicated zone carries masq6=1 so NAT applies
    // on VPN egress without touching wan6.
    let outbound_zone = resolve_outbound_zone(&profile.outbound);

    let interface = &profile.id.interface;
    let fullname = firewall_profile_label(&profile.id);

    let dhcp_dns = owned_name(interface, "dhcp_dns");
    reconcile_owned(
        &mut cfgs["firewall"],
        &dhcp_dns,
        &[(
            dhcp_dns.clone(),
            FirewallRule {
                name: format!("Allow-DHCP-DNS-{fullname}"),
                src: this_zone_name.clone(),
                dest_port: Some("53 67 68".into()),
                proto: vec!["tcp".into(), "udp".into(), "icmp".into()],
                target: FirewallTarget::ACCEPT,
                ..Default::default()
            },
        )],
    )?;

    // DNS hijacking: redirect all port 53 traffic to the profile's gateway,
    // where per-profile dnsmasq handles .lan locally and forwards the rest
    // via SmartDNS (for custom/system DNS) or directly (for VPN DNS).
    reconcile_dns_redirect(cfgs, profile, this_zone_name.clone())?;

    let mut forwardings = Vec::new();
    let lan_zones: BTreeSet<&String> = match &profile.lan_access {
        LanAccess::All => all_zones
            .values()
            .filter(|zone| **zone != this_zone_name)
            .collect(),
        LanAccess::SameProfile => BTreeSet::new(),
        LanAccess::OtherProfiles(profile_ids) => profile_ids
            .iter()
            .map(|other| zone_of(&all_zones, &other.interface))
            .collect::<Result<_, _>>()?,
    };
    for dest in lan_zones {
        forwardings.push((
            lan_forwarding_name(interface, dest),
            FirewallForwarding {
                src: this_zone_name.clone(),
                dest: dest.clone(),
            },
        ));
    }

    // Setup forwarding for wan access. `outbound_zone` is "wan" for wan-routed
    // profiles and "vpn_<wg_X>" for VPN-routed ones; routing sends the traffic
    // out the corresponding interface, so the forward chain must permit it to
    // that zone.
    //
    // TODO(ipv6/nat66): a wan-routed non-admin profile on a /64-only ISP can only
    // get a ULA (the single GUA /64 goes to the admin LAN) and the `wan` zone has
    // no masq6, so its IPv6 is local-only — no internet path. To give such
    // profiles v6 internet without a larger PD, NAT66 their ULA out wan (e.g. a
    // dedicated wan-egress zone with masq6=1, mirroring ensure_vpn_outbound_zone).
    // Today v6 internet for non-admin profiles works only via a GUA (larger ISP
    // delegation) or VPN egress (masq6 on the vpn_<X> zone).
    forwardings.extend(profile_wan_forwarding(
        profile,
        &this_zone_name,
        &outbound_zone,
    ));
    // Forwardings keep their places; fw4 applies them in any order.
    forwardings.sort_by_cached_key(|(name, _)| {
        cfgs["firewall"]
            .sections
            .iter()
            .position(|s| s.name().as_deref() == Some(name.as_str()))
            .unwrap_or(usize::MAX)
    });
    reconcile_owned(
        &mut cfgs["firewall"],
        &owned_prefix(interface),
        &forwardings,
    )?;

    for other_profile in wants_access {
        let other_zone = zone_of(&all_zones, &other_profile.interface)?;
        upsert_named(
            &mut cfgs["firewall"],
            &lan_forwarding_name(&other_profile.interface, &this_zone_name),
            &FirewallForwarding {
                src: other_zone.clone(),
                dest: this_zone_name.clone(),
            },
        )?;
    }

    reconcile_profile_wan_rules(
        &mut cfgs["firewall"],
        profile,
        &this_zone_name,
        &outbound_zone,
    )?;
    retarget_active_blackout(
        &mut cfgs["firewall"],
        interface,
        &this_zone_name,
        &outbound_zone,
    )?;
    crate::published_ports::sync_hairpin(&mut cfgs["firewall"], &ctx.wan_ipv4_addrs())?;
    Ok(())
}

fn profile_wan_forwarding(
    profile: &Profile,
    src_zone: &str,
    outbound_zone: &str,
) -> Option<(String, FirewallForwarding)> {
    (!matches!(profile.wan_access, WanAccess::None)).then(|| {
        (
            wan_forwarding_name(&profile.id.interface),
            FirewallForwarding {
                src: src_zone.into(),
                dest: outbound_zone.into(),
            },
        )
    })
}

fn firewall_profile_label(id: &ProfileId) -> String {
    id.fullname.replace(' ', "-")
}

fn reconcile_profile_wan_rules(
    firewall: &mut uciedit::Config<'_>,
    profile: &Profile,
    src_zone: &str,
    outbound_zone: &str,
) -> Result<(), Error> {
    let interface = &profile.id.interface;
    let fullname = firewall_profile_label(&profile.id);
    let wan_rule = |name: String, dest_ip: Option<&String>, target| FirewallRule {
        name,
        src: src_zone.into(),
        dest: Some(outbound_zone.into()),
        dest_ip: dest_ip.cloned(),
        proto: vec!["all".into()],
        target,
        ..Default::default()
    };
    let mut wan_rules = Vec::new();
    match &profile.wan_access {
        WanAccess::All | WanAccess::None => (),
        WanAccess::Whitelist(destinations) => {
            for (index, dest_ip) in destinations.iter().enumerate() {
                wan_rules.push((
                    owned_name(interface, &format!("wan_allow_{index}")),
                    wan_rule(
                        format!("WAN-WL-{fullname}-{dest_ip}"),
                        Some(dest_ip),
                        FirewallTarget::ACCEPT,
                    ),
                ));
            }
            wan_rules.push((
                owned_name(interface, "wan_reject"),
                wan_rule(
                    format!("WAN-WL-{fullname}-reject"),
                    None,
                    FirewallTarget::REJECT,
                ),
            ));
        }
        WanAccess::Blacklist(destinations) => {
            for (index, dest_ip) in destinations.iter().enumerate() {
                wan_rules.push((
                    owned_name(interface, &format!("wan_block_{index}")),
                    wan_rule(
                        format!("WAN-BL-{fullname}-{dest_ip}"),
                        Some(dest_ip),
                        FirewallTarget::REJECT,
                    ),
                ));
            }
        }
    }
    reconcile_owned(firewall, &owned_name(interface, "wan_"), &wan_rules)
}

fn blackout_rule_name(interface: &str) -> String {
    format!("{SCHEDULE_RULE_PREFIX}{interface}")
}

/// The rule's `name`, which fw4 carries into the loaded rule's comment.
fn blackout_label(interface: &str) -> String {
    format!("WAN-Schedule-{interface}")
}

/// One of a blackout guard's MARK rules.
struct GuardMark {
    suffix: &'static str,
    /// Outside StartWRT's other marks and the default masks of pbr and mwan3.
    mark: u32,
    /// Runs from the profile's zone to the egress zone, not back.
    outbound: bool,
}

/// The guard rejects the profile's own direction and drops the replies.
const GUARD_MARKS: [GuardMark; 2] = [
    GuardMark {
        suffix: "out",
        mark: 0x4000,
        outbound: true,
    },
    GuardMark {
        suffix: "in",
        mark: 0x8000,
        outbound: false,
    },
];

const GUARD_COMMENT: &str = "!startwrt: WAN blackout guard";

fn guard_rule_name(interface: &str, mark: &GuardMark) -> String {
    format!("{SCHEDULE_GUARD_PREFIX}{interface}_{}", mark.suffix)
}

fn guard_label(interface: &str, mark: &GuardMark) -> String {
    format!("{}-{}", blackout_label(interface), mark.suffix)
}

fn section_index(firewall: &uciedit::Config<'_>, name: &str) -> Option<usize> {
    firewall
        .sections
        .iter()
        .position(|s| s.name().as_deref() == Some(name))
}

fn has_guard(firewall: &uciedit::Config<'_>, interface: &str) -> bool {
    GUARD_MARKS
        .iter()
        .any(|mark| section_index(firewall, &guard_rule_name(interface, mark)).is_some())
}

/// Writes the blackout ahead of the profile's destination rules, followed by
/// its guard's MARK rules when `guard` holds.
fn place_blackout(
    firewall: &mut uciedit::Config<'_>,
    interface: &str,
    src_zone: &str,
    outbound_zone: &str,
    guard: bool,
) -> Result<(), Error> {
    let name = blackout_rule_name(interface);
    let rule = FirewallRule {
        name: blackout_label(interface),
        src: src_zone.into(),
        dest: Some(outbound_zone.into()),
        proto: vec!["all".into()],
        target: FirewallTarget::REJECT,
        ..Default::default()
    };
    let prefix = owned_name(interface, "wan_");
    let first_wan_rule = firewall
        .sections
        .iter()
        .position(|s| s.ty() == "rule" && s.name().is_some_and(|n| n.starts_with(&prefix)));
    let existing = firewall
        .sections
        .iter()
        .position(|s| s.name().as_deref() == Some(name.as_str()));
    match (existing, first_wan_rule) {
        (Some(index), Some(before)) if before < index => {
            let mut section = firewall.sections.remove(index);
            section.set(&rule)?;
            firewall.sections.insert(before, section);
        }
        (Some(index), _) => firewall.sections[index].set(&rule)?,
        (None, Some(before)) => firewall.insert(before, &rule, Some(&name))?,
        (None, None) => firewall.append(&rule, Some(&name))?,
    }
    let mut previous = name;
    for mark in &GUARD_MARKS {
        let name = guard_rule_name(interface, mark);
        let existing = section_index(firewall, &name);
        if !guard {
            if let Some(index) = existing {
                firewall.sections.remove(index);
            }
            continue;
        }
        let (src, dest) = if mark.outbound {
            (src_zone, outbound_zone)
        } else {
            (outbound_zone, src_zone)
        };
        let rule = FirewallRule {
            name: guard_label(interface, mark),
            src: src.into(),
            dest: Some(dest.into()),
            proto: vec!["all".into()],
            target: FirewallTarget::MARK,
            set_mark: Some(format!("{0:#x}/{0:#x}", mark.mark)),
            ..Default::default()
        };
        match existing {
            Some(index) => firewall.sections[index].set(&rule)?,
            None => {
                let after =
                    section_index(firewall, &previous).map_or(firewall.sections.len(), |i| i + 1);
                firewall.insert(after, &rule, Some(&name))?;
            }
        }
        previous = name;
    }
    Ok(())
}

/// Leaves a profile outside its blackout untouched. A guard toward another
/// egress zone waits for the next evaluation.
fn retarget_active_blackout(
    firewall: &mut uciedit::Config<'_>,
    interface: &str,
    src_zone: &str,
    outbound_zone: &str,
) -> Result<(), Error> {
    let Some(index) = section_index(firewall, &blackout_rule_name(interface)) else {
        return Ok(());
    };
    let same_egress = firewall.sections[index]
        .get_typed::<FirewallRule>()?
        .is_some_and(|rule| rule.dest.as_deref() == Some(outbound_zone));
    let guard = same_egress && has_guard(firewall, interface);
    place_blackout(firewall, interface, src_zone, outbound_zone, guard)
}

pub(crate) fn is_ipv6_enabled(cfgs: &Configs) -> bool {
    cfgs["dhcp"].sections.iter().any(|s| {
        s.name().as_deref() == Some("lan")
            && s.get_typed::<Dhcp>()
                .ok()
                .flatten()
                .and_then(|d| d.ra)
                .map(|ra| ra == "server")
                .unwrap_or(false)
    })
}

/// Check whether an outbound VPN interface has IPv6 addresses configured.
/// If the outbound is "wan" or the VPN has at least one IPv6 address, returns true.
/// If the VPN has no IPv6 addresses, returns false (IPv6 would leak outside the tunnel).
pub(crate) fn outbound_supports_ipv6(cfgs: &Configs, outbound: &str) -> bool {
    use crate::vpn_server::WgInterface;
    if outbound == "wan" {
        return true;
    }
    cfgs["network"]
        .sections
        .iter()
        .find(|s| s.name().as_deref() == Some(outbound))
        .and_then(|s| s.get::<WgInterface>().ok())
        .filter(|wg| wg.is_wireguard())
        .map(|wg| wg.addresses.iter().any(|addr| addr.contains(':')))
        .unwrap_or(true) // if we can't find the interface, don't restrict
}

pub fn rewrite_dhcp(
    _ctx: &impl CtrlContext,
    cfgs: &mut Configs,
    profile: &Profile,
) -> Result<(), Error> {
    let ipv6 = is_ipv6_enabled(cfgs) && outbound_supports_ipv6(cfgs, &profile.outbound);
    let ra_value = if ipv6 { "server" } else { "disabled" }.to_string();
    let dhcpv6_value = if ipv6 { "server" } else { "disabled" }.to_string();
    // When IPv6 routes through a VPN, force odhcpd to advertise this router as
    // the IPv6 default. Without this, downstream-without-PD setups (where wan6
    // has no default route) make odhcpd suppress the Default Router Lifetime,
    // so LAN clients have no IPv6 default route and traffic never reaches the
    // policy-routing layer. `wan` keeps odhcpd's default behavior (mode 2 —
    // advertise only if wan6 has a default), so we don't override there.
    let ra_default_value = if ipv6 && profile.outbound != "wan" {
        Some("1".to_string())
    } else {
        None
    };

    let mut found_dhcp = false;
    for section in &mut cfgs["dhcp"].sections {
        let Ok(mut dhcp) = section.get::<Dhcp>() else {
            continue;
        };
        if dhcp.interface == profile.id.interface {
            let mut changed = false;
            // The admin LAN's RA/DHCPv6 are owned by lan::ipv6_set (the LAN
            // IPv6 page) — never re-gate them on the outbound here, or editing
            // the admin profile onto a v4-only VPN silently disables LAN IPv6
            // (and, because is_ipv6_enabled reads this very option, keeps it
            // off even after switching back). A VPN-routed admin fails v6
            // closed via the kill-switch route in rewrite_routing.
            if !profile.owns_lan
                && (dhcp.ra.as_deref() != Some(&ra_value)
                    || dhcp.dhcpv6.as_deref() != Some(&dhcpv6_value))
            {
                dhcp.ra = Some(ra_value.clone());
                dhcp.dhcpv6 = Some(dhcpv6_value.clone());
                changed = true;
            }
            if dhcp.ra_default != ra_default_value {
                dhcp.ra_default = ra_default_value.clone();
                changed = true;
            }
            // Enforce DHCP pool bounds (avoid overlap with VPN peer range .200-.253)
            if dhcp.start != 2 || dhcp.limit != 198 {
                dhcp.start = 2;
                dhcp.limit = 198;
                changed = true;
            }
            if dhcp.force != Some(true) {
                dhcp.force = Some(true);
                changed = true;
            }
            if changed {
                section.set(&dhcp)?;
            }
            found_dhcp = true;
        }
    }
    if !found_dhcp {
        cfgs["dhcp"].append(
            &Dhcp {
                interface: profile.id.interface.clone(),
                start: 2,
                limit: 198,
                leasetime: "12h".into(),
                ra: Some(ra_value),
                dhcpv6: Some(dhcpv6_value),
                ra_management: None,
                ra_default: ra_default_value,
                force: Some(true),
            },
            Some(&profile.id.interface),
        )?;
    }
    Ok(())
}

pub(crate) fn rewrite_routing(
    _ctx: &impl CtrlContext,
    cfgs: &mut Configs,
    profile: &Profile,
) -> Result<(), Error> {
    let route_name = format!("prt_{}", profile.id.interface);
    let route_block_name = format!("prtb_{}", profile.id.interface);
    let local_route_name = format!("plr_{}", profile.id.interface);
    let rule_name = format!("prr_{}", profile.id.interface);
    let route6_name = format!("prt6_{}", profile.id.interface);
    let route6_block_name = format!("prt6b_{}", profile.id.interface);
    let local6_rule_name = format!("prl6_{}", profile.id.interface);
    let rule6_name = format!("prr6_{}", profile.id.interface);
    let mark_rule_name = format!("dnat_mark_{}", profile.id.interface);

    // 1. Remove old route/rule/mark for this profile (both v4 and v6 siblings,
    //    incl. the kill-switch fallback routes)
    cfgs["network"].sections.retain(|s| {
        let n = s.name();
        n.as_deref() != Some(route_name.as_str())
            && n.as_deref() != Some(route_block_name.as_str())
            && n.as_deref() != Some(local_route_name.as_str())
            && n.as_deref() != Some(rule_name.as_str())
            && n.as_deref() != Some(route6_name.as_str())
            && n.as_deref() != Some(route6_block_name.as_str())
            && n.as_deref() != Some(local6_rule_name.as_str())
            && n.as_deref() != Some(rule6_name.as_str())
    });
    cfgs["firewall"]
        .sections
        .retain(|s| s.name().as_deref() != Some(mark_rule_name.as_str()));

    // 2. If outbound is "wan", main table suffices — no policy routing needed
    if profile.outbound == "wan" {
        // Clean up any stale VPN peer routes from when this profile used a VPN outbound
        crate::vpn_server::sync_peer_policy_routes(cfgs, &profile.id.interface)?;
        return Ok(());
    }

    // Whether this VPN carries IPv6. The v6 policy routing (rules + unreachable
    // fallback) is installed for every VPN-routed profile so v6 always fails
    // closed; the per-VLAN default points at the tunnel only when the VPN
    // actually carries v6 (otherwise the unreachable fallback is the only
    // default). RA/address service stays gated by is_ipv6_enabled in
    // rewrite_dhcp — that controls whether clients GET v6, independent of where
    // v6 routes if present.
    let vpn_has_v6 = outbound_supports_ipv6(cfgs, &profile.outbound);

    // 3. The per-VLAN table's defaults: through the VPN, else unreachable.
    append_fail_closed_defaults(
        cfgs,
        &profile.outbound,
        profile.id.vlan_tag as u32,
        vpn_has_v6,
        FailClosedDefaults {
            route: &route_name,
            block: &route_block_name,
            route6: &route6_name,
            block6: &route6_block_name,
        },
    )?;

    // 4. Create connected route for the profile's local subnet so LAN traffic
    //    stays local instead of being sent through the VPN tunnel:
    //    config route 'plr_<interface>'
    //      option interface '<interface>'
    //      option target '<network>/24'
    //      option table '<vlan_tag>'
    let octets = profile.gateway_ip.octets();
    let network_addr = format!("{}.{}.{}.0/24", octets[0], octets[1], octets[2]);
    cfgs["network"].append(
        &NetworkRoute {
            interface: profile.id.interface.clone(),
            target: network_addr.clone(),
            table: Some(profile.id.vlan_tag as u32),
            ..Default::default()
        },
        Some(&local_route_name),
    )?;

    // 5. Create ip rule:
    //    config rule 'prr_<interface>'
    //      option src '<network_addr>/24'
    //      option lookup '<vlan_tag>'
    //      option priority '200'
    cfgs["network"].append(
        &NetworkRule {
            src: Some(network_addr),
            lookup: Some(profile.id.vlan_tag as u32),
            priority: Some(VPN_ROUTING_PRIORITY),
            ..Default::default()
        },
        Some(&rule_name),
    )?;

    // 5b. IPv6 policy routing. Installed for EVERY VPN-routed profile (mirrors
    //     the always-on v4 fallback above), independent of whether IPv6 is
    //     globally served — so v6 fails closed in all states (global v6 off,
    //     v4-only VPN, tunnel interface down). We can't mirror IPv4's
    //     `src=<prefix>` matcher because LAN /64s are dynamic under DHCPv6-PD,
    //     so two rule6 sections instead:
    //       * `prl6_<iface>`: lookup main, suppress_prefixlength=0 — match any
    //         specific route (e.g. on-link /64 to a sibling LAN) but fall
    //         through on default-route-only matches. Lets cross-VLAN and
    //         link-local traffic stay local instead of being captured by the
    //         per-VLAN table's ::/0 → VPN entry.
    //         NOTE (v4/v6 asymmetry, accepted): this escape can also reach the
    //         WAN interface's own on-link /64 (e.g. an upstream ULA/GUA segment)
    //         directly, bypassing the tunnel. It only ever permits on-link
    //         destinations — public-internet traffic has no specific main-table
    //         route, so it is always captured by `prr6_` below (tunnel or
    //         unreachable) and never leaks. The v4 path has no equivalent
    //         because its per-VLAN table is seeded with explicit local/sibling
    //         routes (plr_/pxr_). This matches upstream `pbr`'s escape rule.
    //       * `prr6_<iface>`: lookup <vlan_tag>, the per-VLAN table holding
    //         the VPN default route (or the unreachable kill switch).
    //     netifd matches `in: <logical_iface>` against logical interface names
    //     (iprule.c:194) and substitutes the kernel netdev at install time
    //     (iprule.c:134), so we pass the profile interface name directly.
    cfgs["network"].append(
        &NetworkRule6 {
            in_iface: Some(profile.id.interface.clone()),
            lookup: Some(254), // main
            suppress_prefixlength: Some(0),
            priority: Some(VPN_ROUTING_V6_LOCAL_PRIORITY),
            ..Default::default()
        },
        Some(&local6_rule_name),
    )?;
    cfgs["network"].append(
        &NetworkRule6 {
            in_iface: Some(profile.id.interface.clone()),
            lookup: Some(profile.id.vlan_tag as u32),
            priority: Some(VPN_ROUTING_PRIORITY),
            ..Default::default()
        },
        Some(&rule6_name),
    )?;

    // 6. DNAT-return marking: replies to inbound port-forwarded connections must
    //    route via the main table, not the VPN tunnel. The marks are set by
    //    static nftables chains (fw4 has no UCI option for `ct status dnat` /
    //    connmark matching); here we only ensure the matching ip rules.
    //      * IPv4: 10-startwrt-dnat-mark.nft marks `ct status dnat` packets;
    //        dnat_return routes fwmark 0x80 -> main.
    //      * IPv6: 11-startwrt-inbound6-mark.nft connection-marks WAN-initiated
    //        flows (v6 port-forwards aren't DNAT'd, so there's no dnat status to
    //        key on); dnat_return6 routes fwmark 0x80 -> main, ahead of prl6_/
    //        prr6_, so a published-port reply leaves via wan6 instead of the VPN.
    ensure_dnat_return_rule(cfgs)?;
    ensure_dnat_return6_rule(cfgs)?;

    // 7. Ensure a dedicated firewall zone exists for the VPN outbound, carrying
    //    masq=1/masq6=1. The per-profile forwardings created by rewrite_firewall
    //    target this zone (not wan), so NAT (incl. NAT66) applies on the VPN
    //    egress while wan6's GUA path and inbound port-forwards stay intact.
    ensure_vpn_outbound_zone(cfgs, &profile.outbound)?;

    // 8. Add /32 peer routes so locally-generated responses (DNS, HTTP) reach
    //    VPN clients via wg_X instead of being caught by the /24 subnet route
    crate::vpn_server::sync_peer_policy_routes(cfgs, &profile.id.interface)?;

    Ok(())
}

/// Section names of the defaults `append_fail_closed_defaults` writes.
pub(crate) struct FailClosedDefaults<'a> {
    pub route: &'a str,
    pub block: &'a str,
    pub route6: &'a str,
    pub block6: &'a str,
}

/// Appends a routing table's defaults through `outbound`, above `unreachable`
/// defaults on loopback. netifd removes the routes through `outbound` while it
/// is down, so the table then refuses traffic rather than falling through to
/// the main table. The IPv6 route through `outbound` needs `carries_ipv6`.
pub(crate) fn append_fail_closed_defaults(
    cfgs: &mut Configs,
    outbound: &str,
    table: u32,
    carries_ipv6: bool,
    names: FailClosedDefaults,
) -> Result<(), Error> {
    cfgs["network"].append(
        &NetworkRoute {
            interface: outbound.to_string(),
            target: "0.0.0.0/0".to_string(),
            metric: Some(VPN_DEFAULT_ROUTE_METRIC),
            table: Some(table),
            ..Default::default()
        },
        Some(names.route),
    )?;
    cfgs["network"].append(
        &NetworkRoute {
            interface: "loopback".to_string(),
            target: "0.0.0.0/0".to_string(),
            metric: Some(VPN_KILLSWITCH_METRIC),
            table: Some(table),
            kind: Some("unreachable".to_string()),
            ..Default::default()
        },
        Some(names.block),
    )?;
    if carries_ipv6 {
        cfgs["network"].append(
            &NetworkRoute6 {
                interface: outbound.to_string(),
                target: "::/0".to_string(),
                metric: Some(VPN_DEFAULT_ROUTE_METRIC),
                table: Some(table),
                ..Default::default()
            },
            Some(names.route6),
        )?;
    }
    cfgs["network"].append(
        &NetworkRoute6 {
            interface: "loopback".to_string(),
            target: "::/0".to_string(),
            metric: Some(VPN_KILLSWITCH_METRIC),
            table: Some(table),
            kind: Some("unreachable".to_string()),
            ..Default::default()
        },
        Some(names.block6),
    )?;
    Ok(())
}

const DNAT_RETURN_RULE: &str = "dnat_return";
const DNAT_RETURN_RULE6: &str = "dnat_return6";
const DNAT_RETURN_MARK: &str = "0x80/0x80";
/// Must be lower (higher priority) than VPN_ROUTING_PRIORITY so that the
/// fwmark rule is evaluated before source-based VPN routing rules.
const DNAT_RETURN_PRIORITY: u32 = 100;
/// Explicit priority for source-based VPN ip rules, ensuring they don't
/// collide with DNAT_RETURN_PRIORITY through netifd auto-assignment.
pub(crate) const VPN_ROUTING_PRIORITY: u32 = 200;
/// IPv6 cross-VLAN escape rule: must fire before VPN_ROUTING_PRIORITY so
/// specific (sibling-LAN /64) destinations escape to the main table before
/// the per-VLAN default route captures them.
pub(crate) const VPN_ROUTING_V6_LOCAL_PRIORITY: u32 = 150;
/// Metric for the per-VLAN `dev <wg>` default route. Lower than
/// VPN_KILLSWITCH_METRIC so the tunnel route is preferred whenever the WG
/// interface is up.
const VPN_DEFAULT_ROUTE_METRIC: u32 = 1;
/// Metric for the fail-closed `unreachable` fallback in the per-VLAN table.
/// Higher than VPN_DEFAULT_ROUTE_METRIC and any netifd-default (≈1024), so it
/// only wins when the `dev <wg>` route is absent (interface down / v4-only VPN).
const VPN_KILLSWITCH_METRIC: u32 = 2048;

/// Ensure a single `ip rule` exists that routes fwmark 0x80 packets via the
/// main routing table.  This cooperates with the static nftables chain
/// (/usr/share/nftables.d/table-pre/10-startwrt-dnat-mark.nft), which marks DNAT-state packets
/// with 0x80, to prevent DNAT reply traffic from being captured by source-based
/// VPN policy routing rules.
fn ensure_dnat_return_rule(cfgs: &mut Configs) -> Result<(), Error> {
    // Remove-then-append so the rule is always rewritten from the current
    // constants. A name-only existence check would let a stale definition
    // (an old priority/mark from a prior release, or a manual edit) survive
    // forever on already-provisioned devices, silently breaking the ordering
    // invariant with the source-based VPN rules.
    cfgs["network"]
        .sections
        .retain(|s| s.name().as_deref() != Some(DNAT_RETURN_RULE));
    cfgs["network"].append(
        &NetworkRule {
            lookup: Some(254), // main table
            mark: Some(DNAT_RETURN_MARK.to_string()),
            priority: Some(DNAT_RETURN_PRIORITY),
            ..Default::default()
        },
        Some(DNAT_RETURN_RULE),
    )?;
    Ok(())
}

/// Ensure a single `ip -6 rule` exists that routes fwmark 0x80 packets via the
/// main routing table.  This is the IPv6 sibling of [`ensure_dnat_return_rule`]:
/// it cooperates with the static nftables chain
/// (/usr/share/nftables.d/table-pre/11-startwrt-inbound6-mark.nft), which connection-marks
/// IPv6 flows initiated from WAN, so that replies to inbound port-forwarded
/// connections route out wan6 instead of being captured by the per-VLAN VPN
/// policy rules (prr6_*). Priority 100 (DNAT_RETURN_PRIORITY) keeps it ahead of
/// both prl6_ (150) and prr6_ (200).
fn ensure_dnat_return6_rule(cfgs: &mut Configs) -> Result<(), Error> {
    // Remove-then-append: see ensure_dnat_return_rule for why a name-only
    // existence check is insufficient.
    cfgs["network"]
        .sections
        .retain(|s| s.name().as_deref() != Some(DNAT_RETURN_RULE6));
    cfgs["network"].append(
        &NetworkRule6 {
            lookup: Some(254), // main table
            mark: Some(DNAT_RETURN_MARK.to_string()),
            priority: Some(DNAT_RETURN_PRIORITY),
            ..Default::default()
        },
        Some(DNAT_RETURN_RULE6),
    )?;
    Ok(())
}

/// Ensure each VPN-routed profile's routing table has routes for all sibling
/// profile subnets, so cross-VLAN traffic to/from the router stays local
/// instead of being sent through the VPN tunnel's default route.
///
/// Without these routes, a response from the router's admin IP (e.g. 192.168.0.1)
/// to a guest device (e.g. 192.168.8.X) would match the admin profile's
/// source-based policy rule and exit through the VPN instead of br-lan.101.
pub(crate) fn sync_cross_subnet_routes(cfgs: &mut Configs) -> Result<(), Error> {
    // 1. Remove all old cross-subnet routes
    cfgs["network"]
        .sections
        .retain(|s| !s.name().as_deref().map_or(false, |n| n.starts_with("pxr_")));

    // 2. Collect profiles with VPN routing (outbound != "wan")
    let vpn_profiles: Vec<(String, u16)> = cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|s| {
            let p = s.get::<UciProfile>().ok()?;
            let outbound = p.outbound.as_deref().unwrap_or("wan");
            if outbound != "wan" {
                Some((p.interface.clone(), p.vlan_tag))
            } else {
                None
            }
        })
        .collect();

    if vpn_profiles.is_empty() {
        return Ok(());
    }

    // 3. Collect all profile subnets from static bridge network interfaces
    let subnets: Vec<(String, String)> = cfgs["network"]
        .sections
        .iter()
        .filter_map(|s| {
            let iface = s.get::<NetworkInterface>().ok()?;
            let name = s.name()?.to_string();
            if iface.proto != InterfaceProto::STATIC {
                return None;
            }
            // Only include profile interfaces (br-lan / br-lan.N), not loopback etc.
            if !iface.device.starts_with("br-lan") {
                return None;
            }
            let ip = iface.ipv4()?;
            let o = ip.octets();
            Some((name, format!("{}.{}.{}.0/24", o[0], o[1], o[2])))
        })
        .collect();

    // 4. For each VPN profile, add routes for all sibling subnets
    for (vpn_iface, vlan_tag) in &vpn_profiles {
        for (sibling_iface, subnet) in &subnets {
            if sibling_iface == vpn_iface {
                continue; // self-route already handled by rewrite_routing
            }
            cfgs["network"].append(
                &NetworkRoute {
                    interface: sibling_iface.clone(),
                    target: subnet.clone(),
                    table: Some(*vlan_tag as u32),
                    ..Default::default()
                },
                Some(&format!("pxr_{}_{}", vpn_iface, sibling_iface)),
            )?;
        }
    }

    Ok(())
}

/// The firewall zone name for a profile's outbound:
///   - `"wan"` when outbound is `"wan"`.
///   - `"vpn_<wg_name>"` (a dedicated NAT66-enabled zone) otherwise.
///
/// Used in `rewrite_firewall`/`evaluate_and_apply_schedules` to compute
/// forwarding/rule `dest` fields and in `ensure_vpn_outbound_zone` to manage
/// the zone lifecycle.
pub(crate) fn resolve_outbound_zone(outbound: &str) -> String {
    if outbound == DEFAULT_WAN_ZONE {
        DEFAULT_WAN_ZONE.to_string()
    } else {
        format!("vpn_{outbound}")
    }
}

/// Ensure a dedicated firewall zone exists for a VPN outbound, with v4 and v6
/// masquerade enabled. Returns the zone name.
///
/// The separate zone (vs. dumping the wg interface into `wan`) is what lets us
/// apply NAT66 to VPN-routed traffic without touching wan6 — preserving the
/// admin LAN's GUA path and inbound port-forwards.
///
/// Side effects: creates `vpn_<wg_name>` if missing; strips `wg_name` from any
/// other zone's `network` (notably leftover `wan` membership from before this
/// layout).
pub(crate) fn ensure_vpn_outbound_zone(cfgs: &mut Configs, wg_name: &str) -> Result<String, Error> {
    let zone_name = resolve_outbound_zone(wg_name);

    // Strip wg_name from any zone that isn't ours (esp. wan).
    for section in &mut cfgs["firewall"].sections {
        let Ok(mut zone) = section.get::<FirewallZone>() else {
            continue;
        };
        if zone.name == zone_name {
            continue;
        }
        if zone.network.iter().any(|n| n == wg_name) {
            zone.network.retain(|n| n != wg_name);
            section.set(&zone)?;
        }
    }

    // Find or update the dedicated zone.
    let mut exists = false;
    for section in &mut cfgs["firewall"].sections {
        let Ok(mut zone) = section.get::<FirewallZone>() else {
            continue;
        };
        if zone.name != zone_name {
            continue;
        }
        exists = true;
        let mut changed = false;
        if !zone.network.iter().any(|n| n == wg_name) {
            zone.network.push(wg_name.to_string());
            changed = true;
        }
        if zone.masq != Some(true) {
            zone.masq = Some(true);
            changed = true;
        }
        if zone.masq6 != Some(true) {
            zone.masq6 = Some(true);
            changed = true;
        }
        // MSS-clamp forwarded TCP to the tunnel's route MTU so a tunnel MTU
        // smaller than the LAN's doesn't silently black-hole large packets.
        if zone.mtu_fix != Some(true) {
            zone.mtu_fix = Some(true);
            changed = true;
        }
        if changed {
            section.set(&zone)?;
        }
        break;
    }
    if !exists {
        cfgs["firewall"].append(
            &FirewallZone {
                name: zone_name.clone(),
                input: FirewallTarget::REJECT,
                output: FirewallTarget::ACCEPT,
                forward: FirewallTarget::REJECT,
                network: vec![wg_name.to_string()],
                masq: Some(true),
                masq6: Some(true),
                mtu_fix: Some(true),
            },
            None,
        )?;
    }

    Ok(zone_name)
}

/// VPN interfaces that some profile routes its outbound traffic through.
fn profile_vpn_outbounds(cfgs: &Configs) -> std::collections::HashSet<String> {
    let mut referenced_vpns = std::collections::HashSet::new();
    for section in &cfgs["startwrt"].sections {
        if section.ty() != "profile" {
            continue;
        }
        if let Ok(profile) = section.get::<UciProfile>() {
            let outbound = profile.outbound.unwrap_or_else(|| "wan".to_string());
            if outbound != "wan" {
                referenced_vpns.insert(outbound);
            }
        }
    }
    referenced_vpns
}

/// Removes `wg_X` entries no profile routes through from the wan zone.
/// Returns whether the firewall config changed.
pub(crate) fn strip_unreferenced_wan_zone_vpns(cfgs: &mut Configs) -> Result<bool, Error> {
    let referenced_vpns = profile_vpn_outbounds(cfgs);
    for section in &mut cfgs["firewall"].sections {
        if let Ok(mut zone) = section.get::<FirewallZone>() {
            if zone.name == DEFAULT_WAN_ZONE {
                let before_len = zone.network.len();
                zone.network
                    .retain(|n| !n.starts_with("wg_") || referenced_vpns.contains(n));
                if zone.network.len() == before_len {
                    return Ok(false);
                }
                section.set(&zone)?;
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// After routing changes, remove `vpn_<X>` zones (and any forwardings or rules
/// that reference them) when no profile uses `wg_X` as outbound.
pub(crate) fn cleanup_orphaned_vpn_zones(cfgs: &mut Configs) {
    let referenced_vpns = profile_vpn_outbounds(cfgs);
    let referenced_zone_names: std::collections::HashSet<String> = referenced_vpns
        .iter()
        .map(|wg| resolve_outbound_zone(wg))
        .collect();

    // 1. Collect orphaned vpn_<X> zone names.
    let mut orphaned_zone_names: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    for section in &cfgs["firewall"].sections {
        let Ok(zone) = section.get::<FirewallZone>() else {
            continue;
        };
        if !zone.name.starts_with("vpn_") {
            continue;
        }
        if !referenced_zone_names.contains(&zone.name) {
            orphaned_zone_names.insert(zone.name);
        }
    }

    // 2. Drop orphaned zones + any forwarding/rule referencing them.
    cfgs["firewall"].sections.retain(|section| {
        if let Ok(zone) = section.get::<FirewallZone>() {
            if orphaned_zone_names.contains(&zone.name) {
                return false;
            }
        }
        if let Ok(fwd) = section.get::<FirewallForwarding>() {
            if orphaned_zone_names.contains(&fwd.src) || orphaned_zone_names.contains(&fwd.dest) {
                return false;
            }
        }
        if let Ok(rule) = section.get::<FirewallRule>() {
            if orphaned_zone_names.contains(&rule.src)
                || rule
                    .dest
                    .as_ref()
                    .map_or(false, |d| orphaned_zone_names.contains(d))
            {
                return false;
            }
        }
        true
    });

    // 3. The global DNAT-return ip rules exist only to keep port-forward replies
    //    on the main table for VPN-routed profiles. With no VPN-routed profile
    //    left they have no consumer — tear them down so they exist iff at least
    //    one VPN-routed profile does, mirroring the zone lifecycle above.
    if referenced_vpns.is_empty() {
        cfgs["network"].sections.retain(|s| {
            let n = s.name();
            n.as_deref() != Some(DNAT_RETURN_RULE) && n.as_deref() != Some(DNAT_RETURN_RULE6)
        });
    }
}

/// A random `INTERFACE_NAME_LIMIT`-char lowercase interface id. Always starts
/// with a letter (the alphabet is `a..=z`), so it is a valid UCI section name.
fn random_interface_name() -> String {
    String::from_iter([(); INTERFACE_NAME_LIMIT].map(|_| rand::random_range('a'..='z')))
}

/// True if a kernel network device with this name currently exists. An
/// ambiguous error is treated as "exists" so the caller picks another name.
async fn netdev_exists(name: &str) -> bool {
    // `ip link show <name>` exits non-zero with a "device not found" message
    // when no such device exists.
    match tokio::process::Command::new("ip")
        .arg("link")
        .arg("show")
        .arg(name)
        .invoke(ErrorKind::Network.into())
        .await
    {
        Err(e)
            if e.to_string().contains("can't find device")
                || e.to_string().contains("does not exist") =>
        {
            false
        }
        Err(_) | Ok(_) => true,
    }
}

/// The interface ids already in use, so a newly created profile can avoid them.
/// Mirrors the conflict surface checked in `create_config`: every `network`
/// interface section name (`lan`, `wan`, `wan6`, `loopback`, `wg_*` VPN ifaces,
/// other profiles' ifaces, …) plus every existing profile's interface.
fn reserved_interface_names(cfgs: &Configs) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    for section in &cfgs["network"].sections {
        if &*section.ty() == NetworkInterface::TY {
            if let Some(name) = section.name() {
                set.insert(name.to_string());
            }
        }
    }
    for section in &cfgs["startwrt"].sections {
        if let Ok(Some(profile)) = section.get_typed::<UciProfile>() {
            set.insert(profile.interface);
        }
    }
    set
}

/// Allocate a random UCI interface id that collides with neither an existing
/// UCI interface/profile id (`taken`) nor a live kernel netdev.
///
/// The id is opaque and never shown in the UI — profiles are displayed by their
/// separate, freely-renamable `fullname` — so it is always random rather than
/// derived from the profile name. That carries no UX cost and means the id is
/// never re-derived on rename, which is what keeps a renamed profile's
/// WireGuard device, firewall zone, and DHCP/route names stable.
pub async fn allocate_interface_name(
    ctx: &impl CtrlContext,
    taken: &BTreeSet<String>,
) -> Result<String, Error> {
    let mut name = random_interface_name();
    for _ in 0..100 {
        if !taken.contains(&name) && !(ctx.effectful() && netdev_exists(&name).await) {
            return Ok(name);
        }
        // Collides with a reserved id or a live device — try another random one.
        name = random_interface_name();
    }
    Err(Error::new(
        eyre!("gave up looking for a new interface name"),
        ErrorKind::InterfaceNameConflict,
    ))
}

pub struct Lookup {
    list: Vec<ProfileId>,
    lan_owner: Option<ProfileId>,
    from_vlan: OnceCell<HashMap<u16, ProfileId>>,
    from_interface: OnceCell<HashMap<String, ProfileId>>,
    from_fullname: OnceCell<HashMap<String, ProfileId>>,
}

impl Lookup {
    pub fn parse<C: CtrlContext>(ctx: C, cfgs: &Configs) -> Result<Self, Error> {
        let list = list_config(ctx, cfgs)?;
        let system = list.iter().find(|p| p.interface == "lan").cloned();
        Ok(Self {
            list,
            lan_owner: system,
            from_vlan: OnceCell::new(),
            from_interface: OnceCell::new(),
            from_fullname: OnceCell::new(),
        })
    }

    pub fn list(&self) -> &[ProfileId] {
        &self.list
    }

    pub fn resolve(
        &self,
        q @ ProfileIdOpt {
            fullname,
            interface,
            vlan_tag,
        }: &ProfileIdOpt,
    ) -> Result<&ProfileId, Error> {
        if let Some(q) = interface {
            if let Some(o) = self.from_interface(q) {
                return Ok(o);
            }
        }
        if let Some(q) = vlan_tag {
            if let Some(o) = self.from_vlan(*q) {
                return Ok(o);
            }
        }
        if let Some(q) = fullname {
            if let Some(o) = self.from_fullname(q) {
                return Ok(o);
            }
        }
        Err(Error::new(
            eyre!("missing profile: {q:?}"),
            ErrorKind::MissingProfile,
        ))
    }

    pub fn from_vlan(&self, vlan_tag: u16) -> Option<&ProfileId> {
        self.from_vlan
            .get_or_init(|| {
                self.list
                    .iter()
                    .map(|id| (id.vlan_tag, id.clone()))
                    .collect()
            })
            .get(&vlan_tag)
    }

    pub fn from_interface(&self, interface: &str) -> Option<&ProfileId> {
        self.from_interface
            .get_or_init(|| {
                self.list
                    .iter()
                    .map(|id| (id.interface.clone(), id.clone()))
                    .collect()
            })
            .get(interface)
    }

    pub fn from_fullname(&self, fullname: &str) -> Option<&ProfileId> {
        self.from_fullname
            .get_or_init(|| {
                self.list
                    .iter()
                    .map(|id| (id.fullname.clone(), id.clone()))
                    .collect()
            })
            .get(fullname)
    }
}

/// Recognizes the LAN owner even when a typed read would fail.
fn owns_admin_lan(section: &Section<'_>) -> bool {
    section.ty() == UciProfile::TY
        && (section.name().as_deref() == Some(crate::lan::LAN_INTERFACE)
            || section.lines.iter().any(|line| {
                matches!(line, Line::Option { option, value, .. }
                    if option.as_str() == "interface"
                        && value.as_str() == crate::lan::LAN_INTERFACE)
            }))
}

fn default_admin_profile() -> UciProfile {
    UciProfile {
        fullname: "Admin".into(),
        interface: crate::lan::LAN_INTERFACE.into(),
        vlan_tag: 1,
        outbound: Some(DEFAULT_WAN_ZONE.into()),
        access_to_new_profiles: true,
        lan_access: Some(LanAccessMode::All),
        lan_access_list: Vec::new(),
        wan_access: Some("all".into()),
        wan_access_list: Vec::new(),
        dns_override: Vec::new(),
        wan_schedule: Vec::new(),
    }
}

/// Whether stock forwarding alone implements the Admin profile's WAN policy.
pub(crate) fn admin_allows_unrestricted_wan(startwrt: &uciedit::Config<'_>) -> Result<bool, Error> {
    let profile = match startwrt
        .sections
        .iter()
        .find(|section| owns_admin_lan(section))
    {
        Some(section) => section.get::<UciProfile>()?,
        None => default_admin_profile(),
    };
    let outbound = profile.outbound.as_deref().unwrap_or(DEFAULT_WAN_ZONE);
    Ok(outbound == DEFAULT_WAN_ZONE && matches!(profile.wan_access(), WanAccess::All))
}

/// Registers the LAN as Admin in `startwrt` alone. An existing LAN owner stays unchanged.
pub async fn bootstrap_admin_profile(uci_root: impl AsRef<Path>) -> Result<(), Error> {
    let uci_root = uci_root.as_ref();
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root, &arena, &["startwrt"]).await?;
    if cfgs["startwrt"].sections.iter().any(owns_admin_lan) {
        return Ok(());
    }
    cfgs["startwrt"].append(&default_admin_profile(), Some(crate::lan::LAN_INTERFACE))?;
    cfgs["startwrt"].append(&UciPreferences::default(), Some("preferences"))?;
    dump_all(uci_root, cfgs).await?;
    Ok(())
}

/// Stores the LAN Access mode of every profile saved before the mode was
/// stored, inferred from its forwardings. Leaves the firewall unchanged.
pub(crate) fn migrate_lan_access_mode(
    ctx: impl CtrlContext,
    cfgs: &mut Configs,
) -> Result<bool, Error> {
    let lookup = Lookup::parse(ctx, cfgs)?;
    let mut migrated = Vec::new();
    for section in &cfgs["startwrt"].sections {
        if let Some(uci) = section.get_typed::<UciProfile>()? {
            if stored_lan_access(&uci, &lookup).is_none() {
                let id = uci.id();
                let (access, grants_new) =
                    infer_lan_access(cfgs, &lookup, &id, uci.access_to_new_profiles)?;
                migrated.push((id, access, grants_new));
            }
        }
    }
    for (id, access, grants_new) in &migrated {
        persist_lan_access(cfgs, id, access, *grants_new)?;
    }
    Ok(!migrated.is_empty())
}

/// Names each unnamed firewall section an earlier release generated for a
/// profile. Sections it does not recognize stay unnamed.
pub(crate) fn name_profile_firewall_sections(cfgs: &mut Configs) -> Result<bool, Error> {
    let static_interfaces: BTreeSet<String> = cfgs["network"]
        .sections
        .iter()
        .filter(|s| {
            s.get::<NetworkInterface>()
                .is_ok_and(|iface| iface.proto == InterfaceProto::STATIC)
        })
        .filter_map(|s| Some(s.name()?.into_owned()))
        .collect();
    let mut static_zones = BTreeMap::new();
    for zone in cfgs["firewall"]
        .sections
        .iter()
        .filter_map(|s| s.get::<FirewallZone>().ok())
    {
        for network in zone.network {
            if static_interfaces.contains(&network) {
                static_zones.insert(network, zone.name.clone());
            }
        }
    }
    let mut owners = BTreeMap::new();
    for section in &cfgs["startwrt"].sections {
        if let Some(profile) = section.get_typed::<UciProfile>()? {
            let zone = find_zone_for_interface(&cfgs["firewall"], &profile.interface);
            let egress = resolve_outbound_zone(profile.outbound.as_deref().unwrap_or("wan"));
            let lan_zones: BTreeSet<String> = match profile.lan_access {
                Some(LanAccessMode::SameProfile) => BTreeSet::new(),
                Some(LanAccessMode::Whitelist) => profile
                    .lan_access_list
                    .iter()
                    .filter_map(|iface| static_zones.get(iface).cloned())
                    .collect(),
                _ => static_zones.values().cloned().collect(),
            };
            owners.insert(zone, (profile.interface, egress, lan_zones));
        }
    }
    let mut taken: BTreeSet<String> = cfgs["firewall"]
        .sections
        .iter()
        .filter_map(|s| Some(s.name()?.into_owned()))
        .collect();
    let mut counts = BTreeMap::new();
    let mut renames = Vec::new();
    for (index, section) in cfgs["firewall"].sections.iter().enumerate() {
        if section.name().is_some() {
            continue;
        }
        let mut count = |interface: &str, role: &'static str| {
            let n = counts.entry((interface.to_string(), role)).or_insert(0);
            *n += 1;
            owned_name(interface, &format!("{role}_{}", *n - 1))
        };
        let name = if let Ok(rule) = section.get::<FirewallRule>() {
            let Some((interface, _, _)) = owners.get(&rule.src) else {
                continue;
            };
            if rule.name.starts_with("Allow-DHCP-DNS-") {
                owned_name(interface, "dhcp_dns")
            } else if rule.name.starts_with("WAN-WL-")
                && rule.target == FirewallTarget::REJECT
                && rule.dest_ip.is_none()
            {
                owned_name(interface, "wan_reject")
            } else if rule.name.starts_with("WAN-WL-") {
                count(interface, "wan_allow")
            } else if rule.name.starts_with("WAN-BL-") {
                count(interface, "wan_block")
            } else {
                continue;
            }
        } else if let Ok(redirect) = section.get::<FirewallRedirect>() {
            match owners.get(&redirect.src) {
                Some((interface, _, _)) if redirect.name.starts_with("DNS-Override-") => {
                    owned_name(interface, "dns_override")
                }
                _ => continue,
            }
        } else if let Ok(fwd) = section.get::<FirewallForwarding>() {
            let Some((interface, egress, lan_zones)) = owners.get(&fwd.src) else {
                continue;
            };
            if fwd.dest == *egress {
                wan_forwarding_name(interface)
            } else if fwd.dest != fwd.src
                && (fwd.dest == DEFAULT_WAN_ZONE
                    || fwd.dest.starts_with("vpn_")
                    || lan_zones.contains(&fwd.dest))
            {
                lan_forwarding_name(interface, &fwd.dest)
            } else {
                continue;
            }
        } else {
            continue;
        };
        let mut unique = name.clone();
        for k in 1.. {
            if taken.insert(unique.clone()) {
                break;
            }
            unique = format!("{name}_{k}");
        }
        renames.push((index, unique));
    }
    for (index, name) in &renames {
        cfgs["firewall"].sections[*index].set_name(name);
    }
    Ok(!renames.is_empty())
}

/// Turns IPv6 off on every profile VLAN still advertising it while the LAN says
/// it is off, a state a pre-1.0.2 profile rewrite could leave behind. Runs only
/// when `dhcp.lan` reads and has both `ra` and `dhcpv6` off, so a relay or a
/// hand-written LAN section is left alone. A no-op once consistent.
pub async fn heal_ipv6_state(uci_root: &str) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root, &arena, &["network", "dhcp", "startwrt"]).await?;
    let repaired = heal_ipv6_state_in_cfgs(&mut cfgs)?;

    if repaired.is_empty() {
        return Ok(());
    }

    dump_all(uci_root, cfgs).await?;
    drop(arena);

    crate::activity::log(
        "lan",
        "ipv6-repaired",
        true,
        &format!(
            "Turned IPv6 off for {} — the LAN IPv6 setting was off but these were still advertising",
            repaired.join(", ")
        ),
        None,
    );

    // reload_system_full withdraws the prefixes from clients before netifd
    // removes them (see deprecate_odhcpd_prefixes) and does the `network
    // restart` netifd needs to actually drop an `ip6assign`. Only ever reached
    // on the repair path, so a healthy router pays nothing.
    reload_system_full().await?;

    Ok(())
}

/// The LAN's IPv6 is in the off state StartWRT writes. An unreadable `dhcp.lan`,
/// or one relaying in LuCI, is not.
fn lan_ipv6_off(cfgs: &Configs) -> bool {
    let off = |mode: &Option<String>| matches!(mode.as_deref(), None | Some("disabled"));
    cfgs["dhcp"].sections.iter().any(|s| {
        s.name().as_deref() == Some(crate::lan::LAN_INTERFACE)
            && s.get_typed::<Dhcp>()
                .ok()
                .flatten()
                .is_some_and(|d| off(&d.ra) && off(&d.dhcpv6))
    })
}

/// The config half of [`heal_ipv6_state`], split out so it can be tested
/// without spawning init scripts. Returns the interfaces it changed, sorted;
/// empty means the state was already consistent and nothing should be applied.
fn heal_ipv6_state_in_cfgs(cfgs: &mut Configs) -> Result<Vec<String>, Error> {
    if !lan_ipv6_off(cfgs) {
        return Ok(Vec::new());
    }

    // Profile interfaces, minus the admin LAN — its `ip6assign` is handled
    // separately below and its RA is what we just tested.
    let profile_interfaces: BTreeSet<String> = cfgs["startwrt"]
        .sections
        .iter()
        .filter_map(|s| s.get::<UciProfile>().ok())
        .map(|p| p.interface)
        .filter(|i| i != crate::lan::LAN_INTERFACE)
        .collect();

    let mut repaired = Vec::new();

    for section in &mut cfgs["dhcp"].sections {
        let Some(name) = section.name().map(|n| n.to_string()) else {
            continue;
        };
        if !profile_interfaces.contains(&name) {
            continue;
        }
        let Some(mut dhcp) = section.get_typed::<Dhcp>()? else {
            continue;
        };
        if dhcp.ra.as_deref() == Some("server") || dhcp.dhcpv6.as_deref() == Some("server") {
            dhcp.ra = Some("disabled".to_string());
            dhcp.dhcpv6 = Some("disabled".to_string());
            section.set(&dhcp)?;
            repaired.push(name);
        }
    }

    // Clear every stranded prefix assignment, the admin LAN's included: with RA
    // off it serves no client, but it still holds an address on the bridge and
    // would silently come back as a live prefix the moment RA returned.
    for section in &mut cfgs["network"].sections {
        let Some(name) = section.name().map(|n| n.to_string()) else {
            continue;
        };
        let is_lan = name == crate::lan::LAN_INTERFACE;
        if !is_lan && !profile_interfaces.contains(&name) {
            continue;
        }
        let Some(mut iface) = section.get_typed::<NetworkInterface>()? else {
            continue;
        };
        if iface.ip6assign.is_some() {
            iface.ip6assign = None;
            section.set(&iface)?;
            if !repaired.contains(&name) {
                repaired.push(name);
            }
        }
    }

    repaired.sort();
    Ok(repaired)
}

#[derive(Debug, Parser, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct EditArgs {
    #[clap(flatten)]
    pub get: ProfileIdOpt,
    #[clap(long)]
    pub create: bool,
}
rpc_toolkit::reflect_ts!(EditArgs);

#[instrument(skip_all)]
pub async fn edit<C: CtrlContext>(ctx: C, args: EditArgs) -> Result<ProfileId, Error> {
    if args.create {
        let template = Profile {
            id: args.get.clone(),
            gateway_ip: std::net::Ipv4Addr::new(192, 168, 1, 1),
            outbound: "wan".to_string(),
            lan_access: LanAccess::All,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: true,
            owns_lan: list(ctx.clone()).await?.is_empty(),
        };
        let modified_profile: Profile<ProfileIdOpt> = crate::utils::edit_in_editor(&template)?;
        create(ctx, DeserializeStdin(modified_profile)).await
    } else {
        // Edit mode: get existing profile, edit, then set
        let current_profile: Profile<ProfileIdOpt> = get(ctx.clone(), args.get).await?.into();
        let modified_profile = crate::utils::edit_in_editor(&current_profile)?;
        set(
            ctx,
            DeserializeStdin(ProfileSetRequest {
                profile: modified_profile,
                force: false,
            }),
        )
        .await
    }
}

// ── Schedule helpers ──────────────────────────────────────────────────

const SCHEDULE_TAG: &str = "# start-wrt-wan-schedule";
const CRONTAB_PATH: &str = "/etc/crontabs/root";
const SCHEDULE_RULE_PREFIX: &str = "sched_";
const SCHEDULE_GUARD_PREFIX: &str = "schedmark_";
const SCHEDULE_APPLY: &str = "/usr/bin/startwrt-cli profiles schedule-apply";

fn schedule_crontab_path(ctx: &impl CtrlContext) -> PathBuf {
    if ctx.effectful() {
        PathBuf::from(CRONTAB_PATH)
    } else {
        ctx.uci_root().join("crontab_root")
    }
}

/// Is `(day, minute)` inside the window described by `start_min`/`end_min` and
/// the weekday `mask`? Wrap-aware: a window with `end < start` crosses midnight,
/// and `end == start` is a full 24h window — both block from `start` on their own
/// day through `end` the *following* day, so the after-midnight tail is gated on
/// the previous day's mask bit. This mirrors the edge logic in
/// `regenerate_schedule_crontab` (which shifts the unblock edge forward a day) so
/// the boot/reload reconciler agrees with the cron edges.
pub(crate) fn window_contains(
    start_min: u32,
    end_min: u32,
    mask: &[bool; 7],
    day: usize,
    minute: u32,
) -> bool {
    let prev_day = (day + 6) % 7;
    if start_min < end_min {
        mask[day] && minute >= start_min && minute < end_min
    } else {
        (mask[day] && minute >= start_min) || (mask[prev_day] && minute < end_min)
    }
}

fn serialize_schedule_windows(windows: &[ScheduleWindow]) -> Vec<String> {
    crate::wifi::serialize_windows(
        windows
            .iter()
            .map(|w| (w.start_time.as_str(), w.end_time.as_str(), &w.days)),
    )
}

fn parse_schedule_windows(raw: &[String]) -> Vec<ScheduleWindow> {
    crate::wifi::parse_windows(raw)
        .into_iter()
        .map(|(start_time, end_time, days)| ScheduleWindow {
            start_time,
            end_time,
            days,
        })
        .collect()
}

#[derive(Debug, Deserialize, Serialize, visit_rs::VisitFields)]
pub struct ScheduleGetParams {
    interface: String,
}
rpc_toolkit::reflect_ts!(ScheduleGetParams);

/// Read schedule data for a single profile from UCI.
#[instrument(skip_all)]
pub async fn schedule_get<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(params): DeserializeStdin<ScheduleGetParams>,
) -> Result<Vec<ScheduleWindow>, Error> {
    let arena = Arena::new();
    let cfgs = parse_all(ctx.uci_root(), &arena, &["startwrt"]).await?;

    for section in &cfgs["startwrt"].sections {
        if let Some(profile) = section.get_typed::<UciProfile>()? {
            if profile.interface == params.interface {
                return Ok(parse_schedule_windows(&profile.wan_schedule));
            }
        }
    }
    Err(Error::new(
        eyre!("missing profile: {}", params.interface),
        ErrorKind::MissingProfile,
    ))
}

/// Write schedule data for a single profile, regenerate crontab and firewall rules.
#[instrument(skip_all)]
pub async fn schedule_set<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(params): DeserializeStdin<ScheduleWindows>,
) -> Result<(), Error> {
    // Validate all times before writing to UCI. end < start denotes a window
    // that crosses midnight; end == start denotes a full 24-hour window. Both
    // are allowed.
    let mut parsed: Vec<(u32, u32, [bool; 7])> = Vec::with_capacity(params.windows.len());
    for window in &params.windows {
        let (start_h, start_m) = parse_hhmm(&window.start_time)?;
        let (end_h, end_m) = parse_hhmm(&window.end_time)?;
        let start_min = start_h * 60 + start_m;
        let end_min = end_h * 60 + end_m;
        parsed.push((start_min, end_min, window.days));
    }
    if crate::wifi::windows_overlap(&parsed) {
        return Err(Error::new(
            eyre!("schedule windows overlap"),
            ErrorKind::InvalidValue,
        ));
    }
    if crate::wifi::covers_full_week(&parsed) {
        return Err(Error::new(
            eyre!("schedule covers the entire week with no gap; disable WAN for this profile directly instead"),
            ErrorKind::InvalidValue,
        ));
    }

    let serialized = serialize_schedule_windows(&params.windows);

    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, &["startwrt"]).await?;

        let mut found = false;
        for section in &mut cfgs["startwrt"].sections {
            if let Some(profile) = section.get_typed::<UciProfile>()? {
                if profile.interface == params.interface {
                    // Remove existing wan_schedule list entries
                    section.lines.retain(|line| {
                        !matches!(line, Line::List { list, .. } if list.as_str() == "wan_schedule")
                    });
                    // Add new entries
                    let arena = section.arena;
                    for val in &serialized {
                        section.lines.push(Line::List {
                            list: Token::from_string("wan_schedule".to_string(), arena),
                            item: Token::from_string(val.clone(), arena),
                            comment: LineComment::None,
                        });
                    }
                    found = true;
                    break;
                }
            }
        }
        if !found {
            return Err(Error::new(
                eyre!("missing profile: {}", params.interface),
                ErrorKind::MissingProfile,
            ));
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
                    "profile",
                    "schedule-updated",
                    false,
                    "Failed to update WAN schedule",
                    Some(&err.to_string()),
                );
                return Err(err.into());
            }
            Ok(()) => break,
        }
    }

    // Regenerate crontab entries for all profile schedules
    regenerate_schedule_crontab(&ctx).await?;

    // Evaluate current schedule state and apply UCI firewall rules
    if ctx.effectful() {
        evaluate_and_apply_schedules(&ctx).await?;
        crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/cron").arg("restart"))
            .await
            .map_err(|e| Error::new(eyre!("restarting cron: {e}"), ErrorKind::Filesystem))?;
    }

    crate::activity::log(
        "profile",
        "schedule-updated",
        true,
        &format!("Updated WAN schedule for profile {}", params.interface),
        None,
    );
    Ok(())
}

/// Regenerate all profile schedule crontab entries from UCI.
pub(crate) async fn regenerate_schedule_crontab(ctx: &impl CtrlContext) -> Result<(), Error> {
    let path = schedule_crontab_path(ctx);
    let content = tokio::fs::read_to_string(&path).await.unwrap_or_default();

    // Remove old schedule entries
    let filtered: Vec<&str> = content
        .lines()
        .filter(|l| !l.contains(SCHEDULE_TAG))
        .collect();
    let mut new_content = filtered.join("\n");
    if !new_content.is_empty() && !new_content.ends_with('\n') {
        new_content.push('\n');
    }

    let arena = Arena::new();
    let cfgs = parse_all(ctx.uci_root(), &arena, &["startwrt"]).await?;

    // Every run applies all profiles' schedules.
    let mut edges: BTreeMap<u32, [bool; 7]> = BTreeMap::new();
    for section in &cfgs["startwrt"].sections {
        if let Some(profile) = section.get_typed::<UciProfile>()? {
            let windows = crate::wifi::parse_windows(&profile.wan_schedule);
            let minute_windows = crate::wifi::windows_to_minutes(&windows);
            let (downs, ups) = crate::wifi::deconflict_edges(&minute_windows);
            for (&min, mask) in downs.iter().chain(&ups) {
                let days = edges.entry(min).or_default();
                for (day, on) in days.iter_mut().zip(mask) {
                    *day |= on;
                }
            }
        }
    }
    for (min, days) in &edges {
        new_content.push_str(&format!(
            "{} {} * * {} {SCHEDULE_APPLY} {SCHEDULE_TAG}\n",
            min % 60,
            min / 60,
            crate::wifi::days_to_cron(days),
        ));
    }

    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(&path, &new_content).await?;
    Ok(())
}

fn find_zone_for_interface(firewall: &uciedit::Config<'_>, interface: &str) -> String {
    firewall
        .sections
        .iter()
        .find_map(|s| {
            let zone = s.get::<FirewallZone>().ok()?;
            zone.network
                .iter()
                .any(|n| n == interface)
                .then(|| zone.name.clone())
        })
        .unwrap_or_else(|| format!("vlan_{interface}"))
}

/// The zones fw4 binds to at least one device, by netifd's interfaces. A MARK
/// rule loses its device match on a zone without one.
fn zones_with_devices(
    firewall: &uciedit::Config<'_>,
    interfaces: &serde_json::Value,
) -> BTreeSet<String> {
    let present: Vec<&serde_json::Value> = interfaces
        .as_array()
        .into_iter()
        .flatten()
        .filter(|interface| crate::live_firewall::interface_device(interface).is_some())
        .collect();
    firewall
        .sections
        .iter()
        .filter_map(|section| {
            let zone = section.get_typed::<FirewallZone>().ok().flatten()?;
            let named = section
                .words("device")
                .iter()
                .any(|device| !device.starts_with('!'));
            let networked = present.iter().any(|interface| {
                zone.network
                    .iter()
                    .any(|network| interface["interface"] == network.as_str())
                    || interface["data"]["zone"] == zone.name.as_str()
            });
            (named || networked).then_some(zone.name)
        })
        .collect()
}

/// A profile inside its WAN blackout.
struct Blackout {
    interface: String,
    zone: String,
    egress_zone: String,
    guard: bool,
}

/// Writes every profile's blackout as the time requires and returns the
/// profiles blacked out. A blackout takes its guard when both of its zones
/// have a device, and keeps the guard it has when that is unknown.
fn reconcile_blackouts(
    firewall: &mut uciedit::Config<'_>,
    profiles: &uciedit::Config<'_>,
    (day, minute): (usize, u32),
    zones_bound: Option<&BTreeSet<String>>,
) -> Result<Vec<Blackout>, Error> {
    let mut blocked: BTreeMap<String, String> = BTreeMap::new();
    for section in &profiles.sections {
        let Some(profile) = section.get_typed::<UciProfile>()? else {
            continue;
        };
        let windows = crate::wifi::parse_windows(&profile.wan_schedule);
        if crate::wifi::windows_contain_now(&windows, day, minute) {
            blocked.insert(
                profile.interface,
                resolve_outbound_zone(profile.outbound.as_deref().unwrap_or("wan")),
            );
        }
    }

    let wanted: BTreeSet<String> = blocked
        .keys()
        .flat_map(|interface| {
            std::iter::once(blackout_rule_name(interface)).chain(
                GUARD_MARKS
                    .iter()
                    .map(|mark| guard_rule_name(interface, mark)),
            )
        })
        .collect();
    firewall.sections.retain(|s| match s.name() {
        Some(name)
            if name.starts_with(SCHEDULE_RULE_PREFIX)
                || name.starts_with(SCHEDULE_GUARD_PREFIX) =>
        {
            wanted.contains(name.as_ref())
        }
        _ => true,
    });
    let mut blackouts = Vec::new();
    for (interface, egress_zone) in blocked {
        let zone = find_zone_for_interface(firewall, &interface);
        let guard = match zones_bound {
            Some(zones) => zones.contains(&zone) && zones.contains(&egress_zone),
            None => has_guard(firewall, &interface),
        };
        place_blackout(firewall, &interface, &zone, &egress_zone, guard)?;
        blackouts.push(Blackout {
            interface,
            zone,
            egress_zone,
            guard,
        });
    }
    Ok(blackouts)
}

fn blackout_loaded(ruleset: &serde_json::Value, blackout: &Blackout) -> bool {
    let chain = format!("forward_{}", blackout.zone);
    let comment = format!("!fw4: {}", blackout_label(&blackout.interface));
    let accept = format!("accept_to_{}", blackout.egress_zone);
    let reject = format!("reject_to_{}", blackout.egress_zone);
    let rules = crate::live_firewall::rules(ruleset).filter(|rule| rule["chain"] == chain.as_str());
    for rule in rules {
        let Some((verdict, conditions)) = rule["expr"].as_array().and_then(|e| e.split_last())
        else {
            continue;
        };
        let target = verdict["jump"]["target"].as_str();
        if target == Some(accept.as_str()) {
            return false;
        }
        if target == Some(reject.as_str())
            && rule["comment"] == comment.as_str()
            && conditions.iter().all(|statement| {
                statement.get("counter").is_some()
                    || statement["match"]["left"]["meta"]["key"] == "nfproto"
            })
        {
            return true;
        }
    }
    false
}

/// Whether fw4 loaded the MARK rule bound to a device on each side.
fn guard_mark_loaded(ruleset: &serde_json::Value, comment: &str, mark: u32) -> bool {
    crate::live_firewall::rules(ruleset).any(|rule| {
        let Some(expr) = rule["expr"].as_array() else {
            return false;
        };
        let device = |statement: &serde_json::Value, key: &str| {
            statement["match"]["left"]["meta"]["key"] == key
        };
        let marks = |statement: &serde_json::Value| {
            statement["mangle"]["key"]["meta"]["key"] == "mark"
                && statement["mangle"]["value"]["|"][1] == mark
        };
        rule["chain"] == "mangle_forward"
            && rule["comment"] == comment
            && expr.iter().any(|s| device(s, "iifname"))
            && expr.iter().any(|s| device(s, "oifname"))
            && expr.iter().any(marks)
            && expr.iter().all(|s| {
                s.get("counter").is_some()
                    || device(s, "iifname")
                    || device(s, "oifname")
                    || marks(s)
            })
    })
}

/// Whether fw4's loaded ruleset holds each blackout and guard as configured,
/// and no other.
fn blackouts_loaded(ruleset: &serde_json::Value, blackouts: &[Blackout]) -> bool {
    let mut expected = BTreeSet::new();
    for blackout in blackouts {
        if !blackout_loaded(ruleset, blackout) {
            return false;
        }
        expected.insert(format!("!fw4: {}", blackout_label(&blackout.interface)));
        if blackout.guard {
            for mark in &GUARD_MARKS {
                let comment = format!("!fw4: {}", guard_label(&blackout.interface, mark));
                if !guard_mark_loaded(ruleset, &comment, mark.mark) {
                    return false;
                }
                expected.insert(comment);
            }
        }
    }
    let any_label = format!("!fw4: {}", blackout_label(""));
    crate::live_firewall::rules(ruleset)
        .filter_map(|rule| rule["comment"].as_str())
        .filter(|comment| comment.starts_with(&any_label))
        .all(|comment| expected.contains(comment))
}

/// Whether the guard include is in fw4's `mangle_forward` chain.
fn guard_loaded(ruleset: &serde_json::Value) -> bool {
    GUARD_MARKS.iter().all(|mark| {
        crate::live_firewall::rules(ruleset).any(|rule| {
            rule["chain"] == "mangle_forward"
                && rule["comment"] == GUARD_COMMENT
                && rule["expr"].as_array().into_iter().flatten().any(|s| {
                    s["match"]["left"]["&"][1] == mark.mark && s["match"]["right"] == mark.mark
                })
        })
    })
}

/// Run by cron at every WAN-schedule window boundary and by the interface
/// hotplug hook during a blackout.
pub async fn schedule_apply<C: CtrlContext>(ctx: C) -> Result<(), Error> {
    evaluate_and_apply_schedules(&ctx).await
}

/// Reconciles active WAN blackout rules without changing schedule intent.
pub(crate) async fn evaluate_and_apply_schedules(ctx: &impl CtrlContext) -> Result<(), Error> {
    let live = ctx.effectful().then_some(crate::live_firewall::System);
    apply_schedules(ctx, chrono_now, live.as_ref()).await
}

/// Reloads the firewall when the configuration changed or fw4's loaded ruleset
/// does not hold it.
async fn apply_schedules<Now: Future<Output = Result<(usize, u32), Error>>>(
    ctx: &impl CtrlContext,
    clock: impl Fn() -> Now,
    live: Option<&impl crate::live_firewall::LiveFirewall>,
) -> Result<(), Error> {
    let root = ctx.uci_root();
    // Schedule decisions sample time and interfaces in firewall write order.
    let mut firewall_file = LockedConfig::open(root.join("firewall")).await?;
    let mut profiles_file = LockedConfig::open(root.join("startwrt")).await?;
    let now = clock().await?;
    let interfaces = match live {
        Some(live) => live
            .interfaces()
            .await
            .map_err(|e| tracing::warn!("WAN schedule cannot read the interfaces: {e}"))
            .ok(),
        None => None,
    };
    let arena = Arena::new();
    let profiles = profiles_file.parse(&arena).await?;
    let mut firewall = firewall_file.parse(&arena).await?;
    let before = firewall.dump_str();
    let zones_bound = interfaces
        .as_ref()
        .map(|interfaces| zones_with_devices(&firewall, interfaces));
    let blackouts = reconcile_blackouts(&mut firewall, &profiles, now, zones_bound.as_ref())?;
    let changed = firewall.dump_str() != before;
    if changed {
        crate::published_ports::sync_hairpin(&mut firewall, &ctx.wan_ipv4_addrs())?;
        firewall_file.dump(&firewall).await?;
    }
    drop(profiles_file);
    // fw4 takes a shared lock when reading through libuci.
    drop(firewall_file);

    let Some(live) = live else {
        return Ok(());
    };
    let ruleset = match live.ruleset().await {
        Ok(ruleset) if !changed && blackouts_loaded(&ruleset, &blackouts) => ruleset,
        _ => {
            live.reload().await?;
            let ruleset = live.ruleset().await?;
            if !blackouts_loaded(&ruleset, &blackouts) {
                tracing::warn!("the reloaded firewall does not hold the WAN schedule");
            }
            ruleset
        }
    };
    if blackouts.iter().any(|blackout| blackout.guard) && !guard_loaded(&ruleset) {
        tracing::warn!("WAN blackout guard is not loaded; open connections stay open");
    }
    Ok(())
}

/// Returns (day_of_week 0=Sun..6=Sat, minutes_since_midnight).
pub(crate) async fn chrono_now() -> Result<(usize, u32), Error> {
    // Use the `date` command for portability on OpenWrt (no chrono crate).
    let output = tokio::process::Command::new("date")
        .args(["+%w %H %M"])
        .invoke(ErrorKind::Filesystem.into())
        .await?;
    let output = String::from_utf8_lossy(&output);
    let mut parts = output.split_whitespace().map(str::parse::<u32>);
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Ok(dow)), Some(Ok(h)), Some(Ok(m)), None) if dow < 7 && h < 24 && m < 60 => {
            Ok((dow as usize, h * 60 + m))
        }
        _ => Err(Error::new(
            eyre!("unreadable `date` output: {output:?}"),
            ErrorKind::Filesystem,
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use rpc_toolkit::Context;

    use super::*;

    /// Write a network/dhcp/startwrt fixture, run the config half of the IPv6
    /// heal over it, and hand back what it changed plus the resulting files.
    /// Uses the pure inner function, so no init script is ever spawned.
    async fn run_ipv6_heal(
        network: &str,
        dhcp: &str,
        startwrt: &str,
    ) -> (Vec<String>, String, String) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("network"), network).unwrap();
        std::fs::write(dir.path().join("dhcp"), dhcp).unwrap();
        std::fs::write(dir.path().join("startwrt"), startwrt).unwrap();

        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "dhcp", "startwrt"])
            .await
            .unwrap();
        let repaired = heal_ipv6_state_in_cfgs(&mut cfgs).unwrap();
        dump_all(dir.path(), cfgs).await.unwrap();
        drop(arena);

        (
            repaired,
            std::fs::read_to_string(dir.path().join("network")).unwrap(),
            std::fs::read_to_string(dir.path().join("dhcp")).unwrap(),
        )
    }

    /// A router left in the pre-1.0.2 diverged state: the LAN says IPv6 is off,
    /// both profile VLANs are still advertising, every ip6assign survives.
    const HEAL_NETWORK_DIVERGED: &str = "\
config interface 'lan'
\toption device 'br-lan.1'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption ip6assign '60'

config interface 'guest'
\toption device 'br-lan.101'
\toption proto 'static'
\toption ipaddr '192.168.101.1'
\toption ip6assign '64'

config interface 'iot'
\toption device 'br-lan.102'
\toption proto 'static'
\toption ipaddr '192.168.102.1'
\toption ip6assign '64'
";

    const HEAL_STARTWRT: &str = "\
config profile lan
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '1'
\toption outbound 'wan'

config profile guest
\toption fullname 'Guest'
\toption interface 'guest'
\toption vlan_tag '101'
\toption outbound 'wan'

config profile iot
\toption fullname 'IoT'
\toption interface 'iot'
\toption vlan_tag '102'
\toption outbound 'wan'
";

    fn heal_dhcp(lan_ra: &str, profile_ra: &str) -> String {
        format!(
            "\
config dhcp 'lan'
\toption interface 'lan'
\toption start '2'
\toption limit '198'
\toption leasetime '12h'
\toption ra '{lan_ra}'
\toption dhcpv6 '{lan_ra}'

config dhcp 'guest'
\toption interface 'guest'
\toption start '2'
\toption limit '198'
\toption leasetime '12h'
\toption ra '{profile_ra}'
\toption dhcpv6 '{profile_ra}'

config dhcp 'iot'
\toption interface 'iot'
\toption start '2'
\toption limit '198'
\toption leasetime '12h'
\toption ra '{profile_ra}'
\toption dhcpv6 '{profile_ra}'
"
        )
    }

    #[tokio::test]
    async fn heal_ipv6_converges_the_diverged_state() {
        let (repaired, network, dhcp) = run_ipv6_heal(
            HEAL_NETWORK_DIVERGED,
            &heal_dhcp("disabled", "server"),
            HEAL_STARTWRT,
        )
        .await;

        assert_eq!(repaired, vec!["guest", "iot", "lan"]);
        assert!(
            !network.contains("ip6assign"),
            "every stranded prefix assignment must go, the admin LAN's included:\n{network}"
        );
        assert!(
            !dhcp.contains("'server'"),
            "no VLAN may still be advertising:\n{dhcp}"
        );
    }

    #[tokio::test]
    async fn heal_ipv6_leaves_a_working_configuration_alone() {
        // The critical negative case. LAN IPv6 on, profiles advertising, every
        // ip6assign in place — the normal consistent state, which the heal must
        // never touch or it would break IPv6 for everyone on every boot.
        let (repaired, network, dhcp) = run_ipv6_heal(
            HEAL_NETWORK_DIVERGED,
            &heal_dhcp("server", "server"),
            HEAL_STARTWRT,
        )
        .await;

        assert!(repaired.is_empty(), "healed a healthy router: {repaired:?}");
        assert_eq!(network.matches("ip6assign").count(), 3);
        assert_eq!(dhcp.matches("'server'").count(), 6);
    }

    #[tokio::test]
    async fn heal_ipv6_is_a_noop_when_already_off_everywhere() {
        let network = HEAL_NETWORK_DIVERGED.replace("\toption ip6assign '60'\n", "");
        let network = network.replace("\toption ip6assign '64'\n", "");
        let (repaired, network_out, dhcp) =
            run_ipv6_heal(&network, &heal_dhcp("disabled", "disabled"), HEAL_STARTWRT).await;

        assert!(repaired.is_empty(), "nothing to repair: {repaired:?}");
        assert!(!network_out.contains("ip6assign"));
        assert!(!dhcp.contains("'server'"));
    }

    #[tokio::test]
    async fn bootstrap_keeps_an_unreadable_admin_profile() {
        let dir = tempfile::tempdir().unwrap();
        let startwrt = "config profile 'lan'\n\toption fullname 'Admin'\n\toption interface 'lan'\n\toption vlan_tag 'one'\n";
        std::fs::write(dir.path().join("startwrt"), startwrt).unwrap();
        bootstrap_admin_profile(dir.path().to_str().unwrap())
            .await
            .unwrap();
        let after = std::fs::read_to_string(dir.path().join("startwrt")).unwrap();
        assert_eq!(after, startwrt);
    }

    #[tokio::test]
    async fn bootstrap_turns_remote_access_off() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("startwrt"), "").unwrap();
        bootstrap_admin_profile(dir.path().to_str().unwrap())
            .await
            .unwrap();
        let after = std::fs::read_to_string(dir.path().join("startwrt")).unwrap();
        assert!(after.contains("option remote_access 'never'"), "{after}");
    }

    #[tokio::test]
    async fn heal_ipv6_leaves_a_lan_it_cannot_read_alone() {
        let relaying = heal_dhcp("relay", "server");
        let unreadable =
            heal_dhcp("disabled", "server").replacen("\toption leasetime '12h'\n", "", 1);
        for dhcp in [relaying, unreadable] {
            let (repaired, network, _) =
                run_ipv6_heal(HEAL_NETWORK_DIVERGED, &dhcp, HEAL_STARTWRT).await;
            assert!(repaired.is_empty(), "healed {dhcp}: {repaired:?}");
            assert_eq!(network.matches("ip6assign").count(), 3);
        }
    }

    #[tokio::test]
    async fn heal_ipv6_is_idempotent() {
        // Feed the first run's own output back in: the second pass must report
        // no change, or the heal would restart the network on every boot.
        let (first, network, dhcp) = run_ipv6_heal(
            HEAL_NETWORK_DIVERGED,
            &heal_dhcp("disabled", "server"),
            HEAL_STARTWRT,
        )
        .await;
        assert!(!first.is_empty());

        let (second, _, _) = run_ipv6_heal(&network, &dhcp, HEAL_STARTWRT).await;
        assert!(second.is_empty(), "second pass repaired again: {second:?}");
    }

    #[test]
    fn test_window_contains_non_wrap() {
        // 09:00-17:00 on Monday (day 1) only.
        let mut mon = [false; 7];
        mon[1] = true;
        let (s, e) = (9 * 60, 17 * 60);
        assert!(window_contains(s, e, &mon, 1, 12 * 60)); // Mon noon: blocked
        assert!(!window_contains(s, e, &mon, 1, 8 * 60)); // Mon 08:00: before
        assert!(!window_contains(s, e, &mon, 1, 17 * 60)); // Mon 17:00: half-open end
        assert!(!window_contains(s, e, &mon, 2, 12 * 60)); // Tue: wrong day
    }

    #[test]
    fn test_window_contains_wrap() {
        // 22:00-06:00 on Saturday (day 6) only; tail spills into Sunday (day 0).
        let mut sat = [false; 7];
        sat[6] = true;
        let (s, e) = (22 * 60, 6 * 60);
        // Head: Saturday night, gated on Saturday's mask bit.
        assert!(window_contains(s, e, &sat, 6, 23 * 60)); // Sat 23:00: blocked
        assert!(!window_contains(s, e, &sat, 6, 21 * 60)); // Sat 21:00: before start
                                                           // Tail: Sunday morning, gated on the *previous* day (Saturday) — this is
                                                           // the case the old reconciler missed (it checked days[Sunday]).
        assert!(window_contains(s, e, &sat, 0, 2 * 60)); // Sun 02:00: blocked
        assert!(!window_contains(s, e, &sat, 0, 6 * 60)); // Sun 06:00: half-open end
        assert!(!window_contains(s, e, &sat, 0, 8 * 60)); // Sun 08:00: after end
                                                          // Sunday-night must NOT be blocked: neither Sun nor Mon mask is set.
        assert!(!window_contains(s, e, &sat, 0, 23 * 60));
    }

    #[test]
    fn test_window_contains_full_day() {
        // 09:00-09:00 on Monday (day 1): a full 24h window blocking Mon 09:00
        // through Tue 09:00. Equal start/end routes through the wrap branch.
        let mut mon = [false; 7];
        mon[1] = true;
        let (s, e) = (9 * 60, 9 * 60);
        // Head: from 09:00 to midnight on Monday itself.
        assert!(window_contains(s, e, &mon, 1, 12 * 60)); // Mon noon: blocked
        assert!(window_contains(s, e, &mon, 1, 9 * 60)); // Mon 09:00: start, blocked
        assert!(!window_contains(s, e, &mon, 1, 8 * 60)); // Mon 08:00: before start
                                                          // Tail: from midnight to 09:00 on Tuesday, gated on Monday's mask bit.
        assert!(window_contains(s, e, &mon, 2, 2 * 60)); // Tue 02:00: blocked
        assert!(window_contains(s, e, &mon, 2, 8 * 60)); // Tue 08:00: blocked
        assert!(!window_contains(s, e, &mon, 2, 9 * 60)); // Tue 09:00: half-open end
        assert!(!window_contains(s, e, &mon, 2, 10 * 60)); // Tue 10:00: after end
    }
    use std::sync::Arc;

    use tokio::runtime::Runtime;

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

    /// Write all five UCI configs used by profile delete.
    /// Two profiles: Admin (lan, vlan 99) and Guest (guest, vlan 101).
    /// The Guest profile has a WiFi station + VLAN section in wireless.
    fn setup_configs(dir: &std::path::Path) {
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

config vpn_client
\toption interface 'wg_test'
\toption label 'Test VPN'
\toption target 'Internet'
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

config bridge-vlan
\toption device 'br-lan'
\toption vlan '99'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '101'

config interface 'wg_test'
\toption proto 'wireguard'
\toption private_key 'aGkmAm6PEDDjyZx/Lwc8AfwlVWuJOaKB6E5Hp+JqgVc='
\toption disabled '0'
\toption defaultroute '0'
\toption peerdns '0'
\tlist addresses '10.1.0.2/32'
",
        )
        .unwrap();

        std::fs::write(
            dir.join("firewall"),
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

config zone
\toption name 'vlan_guest'
\tlist network 'guest'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config forwarding 'profile_lan_wan'
\toption src 'lan'
\toption dest 'wan'

config forwarding 'profile_guest_wan'
\toption src 'vlan_guest'
\toption dest 'wan'

config rule 'profile_guest_dhcp_dns'
\toption name 'Allow-DHCP-DNS-Guest'
\toption src 'vlan_guest'
\toption dest_port '53 67 68'
\tlist proto 'tcp'
\tlist proto 'udp'
\tlist proto 'icmp'
\toption target 'ACCEPT'
",
        )
        .unwrap();

        std::fs::write(
            dir.join("dhcp"),
            "\
config dhcp 'lan'
\toption interface 'lan'
\toption start '100'
\toption limit '150'
\toption leasetime '12h'

config dhcp 'guest'
\toption interface 'guest'
\toption start '100'
\toption limit '150'
\toption leasetime '12h'
",
        )
        .unwrap();

        std::fs::write(
            dir.join("wireless"),
            "\
config wifi-device 'radio0'
\toption type 'mac80211'
\toption band '2g'
\toption channel '1'

config wifi-iface 'default_radio0'
\toption device 'radio0'
\toption mode 'ap'
\toption ssid 'TestNet'
\toption encryption 'psk2'
\toption key 'adminpass1'
\toption dynamic_vlan '1'

config wifi-station
\toption key 'guestpass1'
\toption vid '101'
\toption iface 'default_radio0'
\toption label 'Guest WiFi'

config wifi-vlan
\toption name 'guest'
\toption network 'guest'
\toption vid '101'
\toption iface 'default_radio0'
",
        )
        .unwrap();
    }

    /// `setup_configs`' firewall plus the reflection fixtures: optionally the
    /// forwarding that grants Guest Access to the admin LAN, a published port
    /// into `lan`, and an automatic (UPnP) forward — both hairpin lists
    /// matching the granted state.
    fn seed_reflection_firewall(dir: &std::path::Path, with_guest_access: bool) {
        let mut fw = std::fs::read_to_string(dir.join("firewall")).unwrap();
        // The shipped wan zone masquerades; `setup_configs` leaves it out.
        let wan = "\toption name 'wan'\n\tlist network 'wan'\n";
        assert_eq!(fw.matches(wan).count(), 1);
        fw = fw.replace(wan, &format!("{wan}\toption masq '1'\n"));
        if with_guest_access {
            fw.push_str(
                "\nconfig forwarding 'profile_guest_to_lan'\n\toption src 'vlan_guest'\n\toption dest 'lan'\n",
            );
        }
        let zones = if with_guest_access {
            "\tlist reflection_zone 'lan'\n\tlist reflection_zone 'vlan_guest'\n"
        } else {
            "\tlist reflection_zone 'lan'\n"
        };
        fw.push_str(&format!(
            "\nconfig redirect 'pp_x'\n\toption name 'Server'\n\toption src 'wan'\n\toption dest 'lan'\n\toption target 'DNAT'\n\tlist proto 'tcp'\n\toption src_dport '8443'\n\toption dest_ip '192.168.1.10'\n\toption dest_port '8443'\n\toption _pp_id 'x'\n\toption _pp_mac 'AA:BB:CC:DD:EE:FF'\n{zones}"
        ));
        fw.push_str(&format!(
            "\nconfig redirect 'apf_aabbccddeeff_9000'\n\toption name 'Auto forward (UPnP)'\n\toption src 'wan'\n\toption dest 'lan'\n\toption target 'DNAT'\n\tlist proto 'tcp'\n\tlist proto 'udp'\n\toption src_dport '9000'\n\toption dest_ip '192.168.1.10'\n\toption dest_port '9000'\n\toption enabled '1'\n\toption _apf_label 'UPnP'\n\toption _apf_mac 'AA:BB:CC:DD:EE:FF'\n{zones}"
        ));
        std::fs::write(dir.join("firewall"), fw).unwrap();
    }

    fn reflection_list(cfgs: &Configs, section: &str) -> Vec<String> {
        cfgs["firewall"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some(section))
            .and_then(|s| s.get::<FirewallRedirect>().ok())
            .map(|r| r.reflection_zone)
            .unwrap_or_else(|| panic!("missing redirect section {section}"))
    }

    fn guest_profile(lan_access: LanAccess<ProfileIdOpt>) -> Profile<ProfileIdOpt> {
        guest_profile_with_wan(lan_access, WanAccess::All)
    }

    fn guest_profile_with_wan(
        lan_access: LanAccess<ProfileIdOpt>,
        wan_access: WanAccess,
    ) -> Profile<ProfileIdOpt> {
        Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wan".into(),
            lan_access,
            wan_access,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        }
    }

    /// A test context that knows the router's WAN address.
    #[derive(Clone)]
    struct WanTestContext(PathBuf, Vec<Ipv4Addr>);

    impl Context for WanTestContext {
        fn runtime(&self) -> Option<Arc<Runtime>> {
            None
        }
    }

    impl CtrlContext for WanTestContext {
        fn uci_root(&self) -> PathBuf {
            self.0.clone()
        }
        fn effectful(&self) -> bool {
            false
        }
        fn wan_ipv4_addrs(&self) -> Vec<Ipv4Addr> {
            self.1.clone()
        }
    }

    async fn guest_hairpin_after(
        dir: &std::path::Path,
        profile: &Profile<ProfileIdOpt>,
    ) -> (Vec<String>, Vec<String>) {
        guest_hairpin_after_with(WanTestContext(dir.to_path_buf(), Vec::new()), profile).await
    }

    async fn guest_hairpin_after_with(
        ctx: WanTestContext,
        profile: &Profile<ProfileIdOpt>,
    ) -> (Vec<String>, Vec<String>) {
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();
        set_config(ctx.clone(), &mut cfgs, profile).unwrap();
        (
            reflection_list(&cfgs, "pp_x"),
            reflection_list(&cfgs, "apf_aabbccddeeff_9000"),
        )
    }

    /// A profile keeps the hairpin on either ground: Access to the target's
    /// profile, or Internet access. Losing both strips its zone from every
    /// hairpin list — published ports and automatic forwards alike — or that
    /// profile keeps reaching the port via the WAN address.
    #[tokio::test]
    async fn hairpin_follows_access_and_internet_grounds() {
        let dir = tempfile::tempdir().unwrap();
        setup_configs(dir.path());
        seed_reflection_firewall(dir.path(), true);

        let both = vec!["lan".to_string(), "vlan_guest".into()];
        let lan_only = vec!["lan".to_string()];

        // Access revoked, Internet kept: still eligible.
        let profile = guest_profile(LanAccess::SameProfile);
        assert_eq!(
            guest_hairpin_after(dir.path(), &profile).await,
            (both.clone(), both.clone())
        );
        // Internet revoked, Access kept: still eligible.
        let access = LanAccess::OtherProfiles(BTreeSet::from([ProfileIdOpt {
            fullname: None,
            interface: Some("lan".into()),
            vlan_tag: None,
        }]));
        let profile = guest_profile_with_wan(access, WanAccess::None);
        assert_eq!(
            guest_hairpin_after(dir.path(), &profile).await,
            (both.clone(), both)
        );
        // Neither: gone.
        let profile = guest_profile_with_wan(LanAccess::SameProfile, WanAccess::None);
        assert_eq!(
            guest_hairpin_after(dir.path(), &profile).await,
            (lan_only.clone(), lan_only.clone())
        );
        // A Whitelist is not Internet access: its catch-all reject stands
        // ahead of the forwarding.
        let profile = guest_profile_with_wan(
            LanAccess::SameProfile,
            WanAccess::Whitelist(vec!["1.1.1.1".into()]),
        );
        assert_eq!(
            guest_hairpin_after(dir.path(), &profile).await,
            (lan_only.clone(), lan_only.clone())
        );
        // A Blacklist is: it only rejects named destinations.
        let profile = guest_profile_with_wan(
            LanAccess::SameProfile,
            WanAccess::Blacklist(vec!["1.1.1.1".into()]),
        );
        let both = vec!["lan".to_string(), "vlan_guest".into()];
        assert_eq!(
            guest_hairpin_after(dir.path(), &profile).await,
            (both.clone(), both.clone())
        );

        // The entries are read against the router's WAN address: a Whitelist
        // naming it is Internet access to the port, a Blacklist naming it is
        // not — and with the address unknown, neither entry covers anything.
        let wan_ip: Ipv4Addr = "203.0.113.7".parse().unwrap();
        let with_wan = || WanTestContext(dir.path().to_path_buf(), vec![wan_ip]);
        let profile = guest_profile_with_wan(
            LanAccess::SameProfile,
            WanAccess::Whitelist(vec!["1.1.1.1".into(), wan_ip.to_string()]),
        );
        assert_eq!(
            guest_hairpin_after_with(with_wan(), &profile).await,
            (both.clone(), both.clone())
        );
        assert_eq!(
            guest_hairpin_after(dir.path(), &profile).await,
            (lan_only.clone(), lan_only.clone())
        );
        let profile = guest_profile_with_wan(
            LanAccess::SameProfile,
            WanAccess::Blacklist(vec!["203.0.113.0/24".into()]),
        );
        assert_eq!(
            guest_hairpin_after_with(with_wan(), &profile).await,
            (lan_only.clone(), lan_only.clone())
        );
        assert_eq!(
            guest_hairpin_after(dir.path(), &profile).await,
            (both.clone(), both)
        );
    }

    fn schedule_profile(dir: &std::path::Path, vlan_tag: &str, window: &str) {
        let startwrt = std::fs::read_to_string(dir.join("startwrt")).unwrap();
        let tag = format!("\toption vlan_tag '{vlan_tag}'\n");
        assert_eq!(startwrt.matches(&tag).count(), 1);
        std::fs::write(
            dir.join("startwrt"),
            startwrt.replace(&tag, &format!("{tag}\tlist wan_schedule '{window}'\n")),
        )
        .unwrap();
    }

    const GUEST_WINDOW: &str = "22:00|06:00|0,1,2,3,4,5,6";
    const INSIDE_GUEST_WINDOW: (usize, u32) = (1, 23 * 60);
    const OUTSIDE_GUEST_WINDOW: (usize, u32) = (1, 12 * 60);

    async fn apply_schedules_at(ctx: &impl CtrlContext, now: (usize, u32)) -> Result<(), Error> {
        apply_schedules(
            ctx,
            || std::future::ready(Ok(now)),
            None::<&RecordedFirewall>,
        )
        .await
    }

    /// Serves interfaces and a ruleset, and counts reloads.
    struct RecordedFirewall {
        interfaces: std::cell::RefCell<serde_json::Value>,
        ruleset: std::cell::RefCell<serde_json::Value>,
        /// What a reload leaves loaded; fw4 can keep the previous ruleset.
        reloaded: std::cell::RefCell<serde_json::Value>,
        reloads: std::cell::Cell<usize>,
    }

    impl RecordedFirewall {
        fn new(loaded: serde_json::Value, reloaded: serde_json::Value) -> Self {
            Self {
                interfaces: interface_dump().into(),
                ruleset: loaded.into(),
                reloaded: reloaded.into(),
                reloads: Default::default(),
            }
        }
    }

    impl crate::live_firewall::LiveFirewall for RecordedFirewall {
        async fn interfaces(&self) -> Result<serde_json::Value, Error> {
            Ok(self.interfaces.borrow().clone())
        }
        async fn ruleset(&self) -> Result<serde_json::Value, Error> {
            Ok(self.ruleset.borrow().clone())
        }
        async fn reload(&self) -> Result<(), Error> {
            self.reloads.set(self.reloads.get() + 1);
            *self.ruleset.borrow_mut() = self.reloaded.borrow().clone();
            Ok(())
        }
    }

    fn interface_dump() -> serde_json::Value {
        serde_json::json!([
            { "interface": "lan", "l3_device": "br-lan.99", "device": "br-lan.99" },
            { "interface": "guest", "l3_device": "br-lan.101", "device": "br-lan.101" },
            { "interface": "wan", "l3_device": "eth1", "device": "eth1" },
            { "interface": "wg_test", "up": false },
        ])
    }

    fn table(rules: Vec<serde_json::Value>) -> serde_json::Value {
        let mut items = vec![serde_json::json!({ "metainfo": { "json_schema_version": 1 } })];
        items.extend(
            rules
                .into_iter()
                .map(|rule| serde_json::json!({ "rule": rule })),
        );
        serde_json::json!({ "nftables": items })
    }

    /// fw4's rule for the guest profile's blackout toward `egress`.
    fn blackout_rule(egress: &str) -> serde_json::Value {
        serde_json::json!({
            "family": "inet",
            "table": "fw4",
            "chain": "forward_vlan_guest",
            "comment": "!fw4: WAN-Schedule-guest",
            "expr": [
                { "counter": { "packets": 0, "bytes": 0 } },
                { "jump": { "target": format!("reject_to_{egress}") } },
            ],
        })
    }

    fn loaded_blackout(egress: &str) -> serde_json::Value {
        table(vec![blackout_rule(egress)])
    }

    /// fw4's MARK rule between two devices; an empty side has no device match.
    fn mark_rule(label: &str, input: &str, output: &str, mark: u32) -> serde_json::Value {
        let mut expr = Vec::new();
        for (key, device) in [("iifname", input), ("oifname", output)] {
            if !device.is_empty() {
                expr.push(serde_json::json!({ "match": {
                    "op": "==", "left": { "meta": { "key": key } }, "right": device,
                } }));
            }
        }
        expr.push(serde_json::json!({ "counter": { "packets": 0, "bytes": 0 } }));
        expr.push(serde_json::json!({ "mangle": {
            "key": { "meta": { "key": "mark" } },
            "value": { "|": [{ "meta": { "key": "mark" } }, mark] },
        } }));
        serde_json::json!({
            "family": "inet",
            "table": "fw4",
            "chain": "mangle_forward",
            "comment": format!("!fw4: {label}"),
            "expr": expr,
        })
    }

    /// The guard include's rules as fw4 loads them.
    fn guard_rules() -> Vec<serde_json::Value> {
        GUARD_MARKS
            .iter()
            .map(|mark| {
                serde_json::json!({
                    "family": "inet",
                    "table": "fw4",
                    "chain": "mangle_forward",
                    "comment": GUARD_COMMENT,
                    "expr": [
                        { "match": {
                            "op": "==",
                            "left": { "&": [{ "meta": { "key": "mark" } }, mark.mark] },
                            "right": mark.mark,
                        } },
                        { "drop": null },
                    ],
                })
            })
            .collect()
    }

    /// The guest profile's blackout toward the WAN with its guard, bound
    /// to the guest bridge and the WAN port.
    fn guarded_rules() -> Vec<serde_json::Value> {
        let mut rules = vec![
            blackout_rule("wan"),
            mark_rule("WAN-Schedule-guest-out", "br-lan.101", "eth1", 0x4000),
            mark_rule("WAN-Schedule-guest-in", "eth1", "br-lan.101", 0x8000),
        ];
        rules.extend(guard_rules());
        rules
    }

    #[tokio::test]
    async fn queued_wan_schedule_uses_the_window_after_admission() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        schedule_profile(dir.path(), "101", GUEST_WINDOW);

        let writer = LockedConfig::open(dir.path().join("firewall"))
            .await
            .unwrap();
        let clock = std::cell::Cell::new(INSIDE_GUEST_WINDOW);
        let apply = apply_schedules(
            &ctx,
            || async { Ok(clock.get()) },
            None::<&RecordedFirewall>,
        );
        tokio::pin!(apply);
        std::future::poll_fn(|cx| {
            assert!(apply.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        clock.set(OUTSIDE_GUEST_WINDOW);
        drop(writer);
        apply.await.unwrap();

        let rules = guest_wan_rules(dir.path()).await;
        assert!(rules.iter().all(|(name, _)| name != "sched_guest"));
    }

    #[tokio::test]
    async fn queued_wan_schedule_uses_the_interfaces_after_admission() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        schedule_profile(dir.path(), "101", GUEST_WINDOW);
        let live = RecordedFirewall::new(table(Vec::new()), table(guarded_rules()));

        let writer = LockedConfig::open(dir.path().join("firewall"))
            .await
            .unwrap();
        let apply = apply_schedules(
            &ctx,
            || std::future::ready(Ok(INSIDE_GUEST_WINDOW)),
            Some(&live),
        );
        tokio::pin!(apply);
        std::future::poll_fn(|cx| {
            assert!(apply.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        *live.interfaces.borrow_mut() = serde_json::json!([
            { "interface": "lan", "l3_device": "br-lan.99" },
            { "interface": "wan", "l3_device": "eth1" },
        ]);
        drop(writer);
        apply.await.unwrap();

        let rules = guest_wan_rules(dir.path()).await;
        assert!(rules.iter().any(|(name, _)| name == "sched_guest"));
        assert!(rules
            .iter()
            .all(|(name, _)| !name.starts_with("schedmark_guest_")));
    }

    /// The include rejects a packet carrying a guard bit whatever set it.
    #[test]
    fn guard_marks_avoid_the_bits_other_marks_use() {
        const DNAT_RETURN: u32 = 0x80;
        const SNI_DIVERT: u32 = 0x0054_0001;
        const PBR_DEFAULT_MASK: u32 = 0x00ff_0000;
        const MWAN3_DEFAULT_MASK: u32 = 0x3f00;
        let taken = DNAT_RETURN
            | SNI_DIVERT
            | crate::vpn_client::CHAIN_MARK_MASK
            | PBR_DEFAULT_MASK
            | MWAN3_DEFAULT_MASK;
        for mark in &GUARD_MARKS {
            assert_eq!(mark.mark & taken, 0, "{:#x}", mark.mark);
        }
        assert_eq!(GUARD_MARKS[0].mark & GUARD_MARKS[1].mark, 0);
    }

    async fn save_guest<C: CtrlContext>(ctx: &C, profile: &Profile<ProfileIdOpt>) {
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();
        set_config(ctx.clone(), &mut cfgs, profile).unwrap();
        dump_all(ctx.uci_root(), cfgs).await.unwrap();
    }

    /// Guest's blackout and WAN rules, in file order.
    async fn guest_wan_rules(dir: &std::path::Path) -> Vec<(String, FirewallRule)> {
        let arena = Arena::new();
        let cfgs = parse_all(dir, &arena, &["firewall"]).await.unwrap();
        cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| {
                let name = s.name()?.into_owned();
                if name != "sched_guest"
                    && !name.starts_with("schedmark_guest_")
                    && !name.starts_with("profile_guest_wan_")
                {
                    return None;
                }
                Some((name, s.get_typed::<FirewallRule>().ok()??))
            })
            .collect()
    }

    fn guest_blackout(egress: &str) -> FirewallRule {
        FirewallRule {
            name: "WAN-Schedule-guest".into(),
            src: "vlan_guest".into(),
            dest: Some(egress.into()),
            proto: vec!["all".into()],
            target: FirewallTarget::REJECT,
            ..Default::default()
        }
    }

    fn guest_guard(suffix: &str, src: &str, dest: &str, mark: &str) -> FirewallRule {
        FirewallRule {
            name: format!("WAN-Schedule-guest-{suffix}"),
            src: src.into(),
            dest: Some(dest.into()),
            proto: vec!["all".into()],
            target: FirewallTarget::MARK,
            set_mark: Some(format!("{mark}/{mark}")),
            ..Default::default()
        }
    }

    /// Every window boundary runs the schedule evaluator, once per tick.
    #[tokio::test]
    async fn schedule_crontab_runs_the_evaluator_at_every_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        schedule_profile(dir.path(), "101", GUEST_WINDOW);
        schedule_profile(dir.path(), "99", "06:00|07:00|1");

        regenerate_schedule_crontab(&ctx).await.unwrap();

        let crontab = std::fs::read_to_string(dir.path().join("crontab_root")).unwrap();
        let apply = "/usr/bin/startwrt-cli profiles schedule-apply # start-wrt-wan-schedule";
        assert_eq!(
            crontab.lines().collect::<Vec<_>>(),
            [
                format!("0 6 * * 0,1,2,3,4,5,6 {apply}"),
                format!("0 7 * * 1 {apply}"),
                format!("0 22 * * 0,1,2,3,4,5,6 {apply}"),
            ],
        );
    }

    /// fw4 takes a zone's rules in file order and gives a rule without a
    /// protocol only TCP and UDP.
    #[tokio::test]
    async fn blackout_precedes_the_whitelist_and_covers_every_protocol() {
        use std::os::unix::fs::MetadataExt as _;

        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        schedule_profile(dir.path(), "101", GUEST_WINDOW);
        save_guest(&ctx, &whitelisted_guest(&["1.1.1.1"])).await;
        let profiles = dir.path().join("startwrt");
        let inode = std::fs::metadata(&profiles).unwrap().ino();

        apply_schedules_at(&ctx, INSIDE_GUEST_WINDOW).await.unwrap();
        assert_eq!(std::fs::metadata(&profiles).unwrap().ino(), inode);
        let rules = guest_wan_rules(dir.path()).await;
        let names: Vec<&str> = rules.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            [
                "sched_guest",
                "profile_guest_wan_allow_0",
                "profile_guest_wan_reject"
            ]
        );
        assert_eq!(rules[0].1, guest_blackout("wan"));

        apply_schedules_at(&ctx, OUTSIDE_GUEST_WINDOW)
            .await
            .unwrap();
        let rules = guest_wan_rules(dir.path()).await;
        assert!(rules.iter().all(|(name, _)| name != "sched_guest"));
    }

    async fn apply_with(ctx: &impl CtrlContext, now: (usize, u32), live: &RecordedFirewall) {
        apply_schedules(ctx, || std::future::ready(Ok(now)), Some(live))
            .await
            .unwrap();
    }

    fn guest_section_names(rules: &[(String, FirewallRule)]) -> Vec<&str> {
        rules.iter().map(|(name, _)| name.as_str()).collect()
    }

    /// fw4 puts a MARK rule between two zones in `mangle_forward`, ahead of
    /// flow offload and the established accept.
    #[tokio::test]
    async fn blackout_marks_both_directions_between_its_zones() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        schedule_profile(dir.path(), "101", GUEST_WINDOW);
        save_guest(&ctx, &whitelisted_guest(&["1.1.1.1"])).await;
        let live = RecordedFirewall::new(table(Vec::new()), table(guarded_rules()));

        apply_with(&ctx, INSIDE_GUEST_WINDOW, &live).await;
        let rules = guest_wan_rules(dir.path()).await;
        assert_eq!(
            guest_section_names(&rules),
            [
                "sched_guest",
                "schedmark_guest_out",
                "schedmark_guest_in",
                "profile_guest_wan_allow_0",
                "profile_guest_wan_reject",
            ]
        );
        assert_eq!(rules[0].1, guest_blackout("wan"));
        assert_eq!(
            rules[1].1,
            guest_guard("out", "vlan_guest", "wan", "0x4000")
        );
        assert_eq!(rules[2].1, guest_guard("in", "wan", "vlan_guest", "0x8000"));
        assert_eq!(live.reloads.get(), 1);

        *live.reloaded.borrow_mut() = table(Vec::new());
        apply_with(&ctx, OUTSIDE_GUEST_WINDOW, &live).await;
        assert_eq!(
            guest_section_names(&guest_wan_rules(dir.path()).await),
            ["profile_guest_wan_allow_0", "profile_guest_wan_reject"]
        );
        assert_eq!(live.reloads.get(), 2);
    }

    /// fw4 drops a MARK rule's device match on a zone without a device.
    #[tokio::test]
    async fn blackout_guard_needs_a_device_in_both_zones() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        schedule_profile(dir.path(), "101", GUEST_WINDOW);
        let live = RecordedFirewall::new(table(Vec::new()), table(guarded_rules()));
        let guarded = ["sched_guest", "schedmark_guest_out", "schedmark_guest_in"];

        apply_with(&ctx, INSIDE_GUEST_WINDOW, &live).await;
        assert_eq!(
            guest_section_names(&guest_wan_rules(dir.path()).await),
            guarded
        );

        *live.interfaces.borrow_mut() = serde_json::json!([
            { "interface": "lan", "l3_device": "br-lan.99" },
            { "interface": "wan", "l3_device": "eth1" },
        ]);
        apply_with(&ctx, INSIDE_GUEST_WINDOW, &live).await;
        assert_eq!(
            guest_section_names(&guest_wan_rules(dir.path()).await),
            ["sched_guest"]
        );

        *live.interfaces.borrow_mut() = serde_json::json!([
            { "interface": "guest", "l3_device": "br-lan.101" },
            { "interface": "wan", "up": false },
        ]);
        apply_with(&ctx, INSIDE_GUEST_WINDOW, &live).await;
        assert_eq!(
            guest_section_names(&guest_wan_rules(dir.path()).await),
            ["sched_guest"]
        );

        *live.interfaces.borrow_mut() = interface_dump();
        apply_with(&ctx, INSIDE_GUEST_WINDOW, &live).await;
        assert_eq!(
            guest_section_names(&guest_wan_rules(dir.path()).await),
            guarded
        );

        apply_schedules_at(&ctx, INSIDE_GUEST_WINDOW).await.unwrap();
        assert_eq!(
            guest_section_names(&guest_wan_rules(dir.path()).await),
            guarded
        );
    }

    #[test]
    fn zones_bind_through_netifd_devices_or_their_own() {
        let arena = Arena::new();
        let mut content = String::new();
        for (name, options) in [
            ("lan", "\tlist network 'lan'\n"),
            ("wan", "\tlist network 'wan'\n\tlist network 'wan6'\n"),
            ("vpn_wg_test", "\tlist network 'wg_test'\n"),
            ("named", "\tlist device 'eth9'\n"),
            ("negated", "\tlist device '!eth9'\n"),
            ("claimed", ""),
            ("unknown", "\tlist network 'nosuch'\n"),
        ] {
            content.push_str(&format!(
                "config zone\n\toption name '{name}'\n{options}\toption input 'REJECT'\n\toption output 'ACCEPT'\n\toption forward 'REJECT'\n\n"
            ));
        }
        let firewall = uciedit::Config::parse_str(&arena, &content).unwrap();
        let interfaces = serde_json::json!([
            { "interface": "lan", "l3_device": "br-lan.99" },
            { "interface": "wan", "up": false },
            { "interface": "wan6", "device": "eth1" },
            { "interface": "wg_test", "up": false },
            { "interface": "wwan", "l3_device": "phy0-sta0", "data": { "zone": "claimed" } },
        ]);
        assert_eq!(
            zones_with_devices(&firewall, &interfaces),
            ["claimed", "lan", "named", "wan"].map(String::from).into(),
        );
    }

    /// fw4 can keep the previous ruleset through a reload that reports
    /// success, so each evaluation compares the loaded ruleset.
    #[tokio::test]
    async fn evaluation_reloads_until_the_blackout_is_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        schedule_profile(dir.path(), "101", GUEST_WINDOW);
        let live = RecordedFirewall::new(table(Vec::new()), table(Vec::new()));

        apply_with(&ctx, INSIDE_GUEST_WINDOW, &live).await;
        assert_eq!(live.reloads.get(), 1);
        apply_with(&ctx, INSIDE_GUEST_WINDOW, &live).await;
        assert_eq!(live.reloads.get(), 2);

        *live.reloaded.borrow_mut() = table(guarded_rules());
        apply_with(&ctx, INSIDE_GUEST_WINDOW, &live).await;
        assert_eq!(live.reloads.get(), 3);
        apply_with(&ctx, INSIDE_GUEST_WINDOW, &live).await;
        assert_eq!(live.reloads.get(), 3);
    }

    #[tokio::test]
    async fn evaluation_reloads_until_an_ended_blackout_is_unloaded() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        schedule_profile(dir.path(), "101", GUEST_WINDOW);
        let live = RecordedFirewall::new(table(guarded_rules()), table(guarded_rules()));

        apply_with(&ctx, OUTSIDE_GUEST_WINDOW, &live).await;
        assert_eq!(live.reloads.get(), 1);
        apply_with(&ctx, OUTSIDE_GUEST_WINDOW, &live).await;
        assert_eq!(live.reloads.get(), 2);

        *live.reloaded.borrow_mut() = table(guard_rules());
        apply_with(&ctx, OUTSIDE_GUEST_WINDOW, &live).await;
        assert_eq!(live.reloads.get(), 3);
        apply_with(&ctx, OUTSIDE_GUEST_WINDOW, &live).await;
        assert_eq!(live.reloads.get(), 3);
    }

    fn guest_blackout_state(guard: bool) -> Blackout {
        Blackout {
            interface: "guest".into(),
            zone: "vlan_guest".into(),
            egress_zone: "wan".into(),
            guard,
        }
    }

    /// fw4 keeps the previous ruleset when it rejects the upgrade transaction.
    #[test]
    fn a_blackout_is_loaded_only_ahead_of_accepts_for_every_protocol() {
        let blackout = [guest_blackout_state(false)];
        let mut legacy = blackout_rule("wan");
        legacy["expr"].as_array_mut().unwrap().insert(
            0,
            serde_json::json!({ "match": {
                "op": "==", "left": { "meta": { "key": "l4proto" } }, "right": "tcp",
            } }),
        );
        let whitelist = serde_json::json!({
            "family": "inet",
            "table": "fw4",
            "chain": "forward_vlan_guest",
            "comment": "!fw4: WAN-WL-Guest-1.1.1.1",
            "expr": [
                { "match": {
                    "op": "==",
                    "left": { "payload": { "protocol": "ip", "field": "daddr" } },
                    "right": "1.1.1.1",
                } },
                { "jump": { "target": "accept_to_wan" } },
            ],
        });
        assert!(blackouts_loaded(&loaded_blackout("wan"), &blackout));
        for ruleset in [
            table(Vec::new()),
            loaded_blackout("lan"),
            table(vec![legacy]),
            table(vec![whitelist, blackout_rule("wan")]),
        ] {
            assert!(!blackouts_loaded(&ruleset, &blackout));
        }
    }

    #[test]
    fn a_guard_is_loaded_only_bound_to_both_zones_and_marking() {
        let blackout = [guest_blackout_state(true)];
        assert!(blackouts_loaded(&table(guarded_rules()), &blackout));
        assert!(!blackouts_loaded(&loaded_blackout("wan"), &blackout));

        let with_marks = |out: serde_json::Value, back: serde_json::Value| {
            table(vec![blackout_rule("wan"), out, back])
        };
        let out = |input, output, mark| mark_rule("WAN-Schedule-guest-out", input, output, mark);
        let back = |input, output, mark| mark_rule("WAN-Schedule-guest-in", input, output, mark);
        let mut narrowed = out("br-lan.101", "eth1", 0x4000);
        narrowed["expr"].as_array_mut().unwrap().insert(
            0,
            serde_json::json!({ "match": {
                "op": "==", "left": { "meta": { "key": "l4proto" } }, "right": "tcp",
            } }),
        );
        for ruleset in [
            with_marks(
                out("br-lan.101", "", 0x4000),
                back("eth1", "br-lan.101", 0x8000),
            ),
            with_marks(out("", "eth1", 0x4000), back("eth1", "br-lan.101", 0x8000)),
            with_marks(
                out("br-lan.101", "eth1", 0x4000),
                back("", "br-lan.101", 0x8000),
            ),
            with_marks(
                out("br-lan.101", "eth1", 0x8000),
                back("eth1", "br-lan.101", 0x4000),
            ),
            with_marks(narrowed, back("eth1", "br-lan.101", 0x8000)),
            table(vec![
                blackout_rule("wan"),
                out("br-lan.101", "eth1", 0x4000),
            ]),
        ] {
            assert!(!blackouts_loaded(&ruleset, &blackout));
        }

        assert!(guard_loaded(&table(guarded_rules())));
        assert!(!guard_loaded(&loaded_blackout("wan")));
    }

    #[test]
    fn a_loaded_blackout_outside_its_window_disagrees() {
        assert!(blackouts_loaded(&table(guard_rules()), &[]));
        assert!(!blackouts_loaded(&loaded_blackout("wan"), &[]));
        assert!(!blackouts_loaded(
            &table(vec![mark_rule(
                "WAN-Schedule-guest-in",
                "eth1",
                "br-lan.101",
                0x8000
            )]),
            &[guest_blackout_state(false)],
        ));
    }

    /// The include acts on the bits the MARK rules set.
    #[test]
    fn guard_include_acts_on_the_guard_marks() {
        let include =
            include_str!("../../nftables/chain-post/mangle_forward/10-startwrt-blackout-guard.nft");
        let [out, back] = &GUARD_MARKS;
        assert!(out.outbound && !back.outbound);
        let (out, back) = (out.mark, back.mark);
        for rule in [
            format!("meta mark & {out:#010x} == {out:#010x} ct direction original meta l4proto tcp reject with tcp reset"),
            format!("meta mark & {out:#010x} == {out:#010x} ct direction original reject"),
            format!("meta mark & {back:#010x} == {back:#010x} ct direction reply meta l4proto tcp reject with tcp reset"),
            format!("meta mark & {back:#010x} == {back:#010x} ct direction reply drop"),
            format!(
                "meta mark & {:#010x} != 0 meta mark set meta mark & {:#010x}",
                out | back,
                !(out | back)
            ),
        ] {
            assert!(
                include.contains(&format!("{rule} comment \"{GUARD_COMMENT}\"\n")),
                "{rule}"
            );
        }
        assert_eq!(include.lines().filter(|l| !l.starts_with('#')).count(), 5);
    }

    #[tokio::test]
    async fn deleting_a_blacked_out_profile_removes_its_guard() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        schedule_profile(dir.path(), "101", GUEST_WINDOW);
        let live = RecordedFirewall::new(table(Vec::new()), table(guarded_rules()));
        apply_with(&ctx, INSIDE_GUEST_WINDOW, &live).await;
        assert_eq!(guest_wan_rules(dir.path()).await.len(), 3);

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();
        delete_config(
            ctx.clone(),
            &mut cfgs,
            &ProfileIdOpt {
                fullname: None,
                interface: Some("guest".into()),
                vlan_tag: None,
            },
        )
        .unwrap();
        assert!(!cfgs["firewall"]
            .sections
            .iter()
            .any(|s| s.name().is_some_and(|name| name.starts_with("sched"))));
    }

    /// A blackout an earlier release appended behind the Whitelist moves ahead
    /// of it, and an evaluation with nothing to change writes nothing.
    #[tokio::test]
    async fn schedule_evaluation_repairs_a_misplaced_blackout_once() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        schedule_profile(dir.path(), "101", GUEST_WINDOW);
        save_guest(&ctx, &whitelisted_guest(&["1.1.1.1"])).await;
        let firewall = dir.path().join("firewall");
        let mut fw = std::fs::read_to_string(&firewall).unwrap();
        fw.push_str(
            "\nconfig rule 'sched_guest'\n\toption name 'WAN-Schedule-guest'\n\toption src 'vlan_guest'\n\toption dest 'wan'\n\toption target 'REJECT'\n",
        );
        std::fs::write(&firewall, fw).unwrap();

        apply_schedules_at(&ctx, INSIDE_GUEST_WINDOW).await.unwrap();
        let rules = guest_wan_rules(dir.path()).await;
        assert_eq!(rules[0], ("sched_guest".to_string(), guest_blackout("wan")));
        assert_eq!(rules.len(), 3);

        let settled = std::fs::metadata(&firewall).unwrap().modified().unwrap();
        apply_schedules_at(&ctx, INSIDE_GUEST_WINDOW).await.unwrap();
        assert_eq!(
            std::fs::metadata(&firewall).unwrap().modified().unwrap(),
            settled
        );
    }

    #[tokio::test]
    async fn profile_save_retargets_the_blackout_without_rebuilding_cron() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        schedule_profile(dir.path(), "101", GUEST_WINDOW);
        let live = RecordedFirewall::new(table(Vec::new()), table(guarded_rules()));
        apply_with(&ctx, INSIDE_GUEST_WINDOW, &live).await;
        let guarded = ["sched_guest", "schedmark_guest_out", "schedmark_guest_in"];

        let save = |profile| {
            set(
                ctx.clone(),
                DeserializeStdin(ProfileSetRequest {
                    profile,
                    force: false,
                }),
            )
        };
        save(whitelisted_guest(&["1.1.1.1"])).await.unwrap();
        assert_eq!(
            guest_section_names(&guest_wan_rules(dir.path()).await)[..3],
            guarded
        );

        save(Profile {
            outbound: "wg_test".into(),
            ..whitelisted_guest(&["1.1.1.1"])
        })
        .await
        .unwrap();

        assert!(!dir.path().join("crontab_root").exists());
        let rules = guest_wan_rules(dir.path()).await;
        let names: Vec<&str> = rules.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            [
                "sched_guest",
                "profile_guest_wan_allow_0",
                "profile_guest_wan_reject"
            ]
        );
        assert_eq!(rules[0].1, guest_blackout("vpn_wg_test"));

        live.interfaces.borrow_mut()[3] =
            serde_json::json!({ "interface": "wg_test", "l3_device": "wg_test" });
        apply_with(&ctx, INSIDE_GUEST_WINDOW, &live).await;
        let rules = guest_wan_rules(dir.path()).await;
        assert_eq!(guest_section_names(&rules)[..3], guarded);
        assert_eq!(
            rules[1].1,
            guest_guard("out", "vlan_guest", "vpn_wg_test", "0x4000")
        );
        assert_eq!(
            rules[2].1,
            guest_guard("in", "vpn_wg_test", "vlan_guest", "0x8000")
        );
    }

    /// A blackout takes the hairpin from a Whitelist naming the WAN address.
    #[tokio::test]
    async fn blackout_takes_the_hairpin_from_a_whitelisted_wan_address() {
        let dir = tempfile::tempdir().unwrap();
        setup_configs(dir.path());
        seed_reflection_firewall(dir.path(), false);
        schedule_profile(dir.path(), "101", GUEST_WINDOW);
        let wan_ip: Ipv4Addr = "203.0.113.7".parse().unwrap();
        let ctx = WanTestContext(dir.path().to_path_buf(), vec![wan_ip]);
        save_guest(&ctx, &whitelisted_guest(&[&wan_ip.to_string()])).await;

        let hairpin = || async {
            let arena = Arena::new();
            let cfgs = parse_all(dir.path(), &arena, &["firewall"]).await.unwrap();
            (
                reflection_list(&cfgs, "pp_x"),
                reflection_list(&cfgs, "apf_aabbccddeeff_9000"),
            )
        };
        let both = vec!["lan".to_string(), "vlan_guest".into()];
        let lan_only = vec!["lan".to_string()];
        assert_eq!(hairpin().await, (both.clone(), both.clone()));

        apply_schedules_at(&ctx, INSIDE_GUEST_WINDOW).await.unwrap();
        assert_eq!(hairpin().await, (lan_only.clone(), lan_only));

        apply_schedules_at(&ctx, OUTSIDE_GUEST_WINDOW)
            .await
            .unwrap();
        assert_eq!(hairpin().await, (both.clone(), both));
    }

    /// Deleting a profile removes its zone; every hairpin list naming it must
    /// be rewritten in the same transaction — fw4 treats one unknown name as
    /// an invalid option and drops the whole redirect, WAN DNAT included.
    #[tokio::test]
    async fn deleting_profile_resyncs_reflection_zones() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        seed_reflection_firewall(dir.path(), true);

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();

        delete_config(
            ctx.clone(),
            &mut cfgs,
            &ProfileIdOpt {
                fullname: None,
                interface: Some("guest".into()),
                vlan_tag: None,
            },
        )
        .unwrap();

        assert_eq!(reflection_list(&cfgs, "pp_x"), vec!["lan".to_string()]);
        assert_eq!(
            reflection_list(&cfgs, "apf_aabbccddeeff_9000"),
            vec!["lan".to_string()]
        );
    }

    /// `setup_configs` plus two devices with Guest reservations, one also
    /// reserved on Admin, and published ports into each profile.
    fn seed_profile_owned_settings(dir: &std::path::Path) {
        seed_reflection_firewall(dir, false);
        let mut fw = std::fs::read_to_string(dir.join("firewall")).unwrap();
        fw.push_str(
            "
config redirect 'pp_y'
\toption name 'Phone Admin'
\toption src 'wan'
\toption dest 'lan'
\toption target 'DNAT'
\tlist proto 'tcp'
\toption src_dport '8080'
\toption dest_ip '192.168.1.20'
\toption dest_port '8080'
\toption _pp_id 'y'
\toption _pp_mac 'AA:BB:CC:DD:EE:01'

config redirect 'pp_g'
\toption name 'Phone Guest'
\toption src 'wan'
\toption dest 'vlan_guest'
\toption target 'DNAT'
\tlist proto 'tcp'
\toption src_dport '443'
\toption dest_ip '192.168.101.20'
\toption dest_port '443'
\toption _pp_id 'g'
\toption _pp_mac 'AA:BB:CC:DD:EE:01'

config rule 'pp_g_v6'
\toption name 'Phone Guest'
\toption family 'ipv6'
\toption src 'wan'
\toption dest 'vlan_guest'
\toption dest_ip '2001:db8:101::20'
\toption dest_port '443'
\tlist proto 'tcp'
\toption target 'ACCEPT'
\toption _pp_id 'g'
\toption _pp_mac 'AA:BB:CC:DD:EE:01'

config rule 'pp_h_v6'
\toption name 'Tablet Guest'
\toption family 'ipv6'
\toption src 'wan'
\toption dest 'vlan_guest'
\toption dest_ip '2001:db8:101::30'
\toption dest_port '22'
\tlist proto 'tcp'
\toption target 'ACCEPT'
\toption _pp_id 'h'
\toption _pp_mac 'AA:BB:CC:DD:EE:02'
",
        );
        std::fs::write(dir.join("firewall"), fw).unwrap();
        let mut dhcp = std::fs::read_to_string(dir.join("dhcp")).unwrap();
        dhcp.push_str(
            "
config host 'host_aabbccddee01'
\toption mac 'AA:BB:CC:DD:EE:01'
\toption ip '192.168.101.20'
\toption name 'phone'
\toption _allow_pcp 'lan'

config host 'host_aabbccddee01_2'
\toption mac 'AA:BB:CC:DD:EE:01'
\toption ip '192.168.1.20'
\toption name 'phone'

config host 'host_aabbccddee02'
\toption mac 'AA:BB:CC:DD:EE:02'
\toption ip '192.168.101.30'
\toption name 'tablet'
\toption _allow_dns_inject 'guest'
",
        );
        std::fs::write(dir.join("dhcp"), dhcp).unwrap();
    }

    fn guest_query() -> ProfileIdOpt {
        ProfileIdOpt {
            fullname: None,
            interface: Some("guest".into()),
            vlan_tag: None,
        }
    }

    #[tokio::test]
    async fn deleting_profile_deletes_its_reservations_and_published_ports() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        seed_profile_owned_settings(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();

        let deleted = delete_config(ctx.clone(), &mut cfgs, &guest_query()).unwrap();

        let reservations: Vec<(&str, &str)> = deleted
            .reservations
            .iter()
            .map(|r| (r.mac.as_str(), r.ipv4.as_str()))
            .collect();
        assert_eq!(
            reservations,
            vec![
                ("AA:BB:CC:DD:EE:01", "192.168.101.20"),
                ("AA:BB:CC:DD:EE:02", "192.168.101.30"),
            ]
        );
        let ports: Vec<(&str, &str, &str)> = deleted
            .published_ports
            .iter()
            .map(|p| (p.id.as_str(), p.label.as_str(), p.mac.as_str()))
            .collect();
        assert_eq!(
            ports,
            vec![
                ("g", "Phone Guest", "AA:BB:CC:DD:EE:01"),
                ("h", "Tablet Guest", "AA:BB:CC:DD:EE:02"),
            ]
        );

        let hosts: Vec<uciedit::openwrt::DhcpHost> = cfgs["dhcp"]
            .sections
            .iter()
            .filter_map(|s| s.get_typed::<uciedit::openwrt::DhcpHost>().ok().flatten())
            .collect();
        let phone: Vec<&uciedit::openwrt::DhcpHost> = hosts
            .iter()
            .filter(|h| h.mac == "AA:BB:CC:DD:EE:01")
            .collect();
        assert_eq!(phone.len(), 1);
        assert_eq!(phone[0].ip.as_deref(), Some("192.168.1.20"));
        assert_eq!(phone[0].name.as_deref(), Some("phone"));
        assert_eq!(phone[0]._allow_pcp.as_deref(), Some("lan"));
        let tablet: Vec<&uciedit::openwrt::DhcpHost> = hosts
            .iter()
            .filter(|h| h.mac == "AA:BB:CC:DD:EE:02")
            .collect();
        assert_eq!(tablet.len(), 1);
        assert_eq!(tablet[0].ip, None);
        assert_eq!(tablet[0].name.as_deref(), Some("tablet"));
        assert_eq!(
            tablet[0]._allow_dns_inject, None,
            "a grant naming the deleted profile goes with it"
        );

        let names: Vec<String> = cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| s.name().map(|n| n.into_owned()))
            .filter(|n| n.starts_with("pp_"))
            .collect();
        assert_eq!(names, vec!["pp_x".to_string(), "pp_y".to_string()]);
    }

    #[tokio::test]
    async fn previewing_profile_delete_lists_settings_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        seed_profile_owned_settings(dir.path());
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
        let before: Vec<String> = ["startwrt", "network", "firewall", "dhcp", "wireless"]
            .iter()
            .map(|c| read(c))
            .collect();

        let deleted = delete(
            ctx,
            ProfileDeleteRequest {
                id: guest_query(),
                preview: true,
            },
        )
        .await
        .unwrap();

        assert_eq!(deleted.reservations.len(), 2);
        assert_eq!(deleted.reservations[0].name.as_deref(), Some("phone"));
        assert_eq!(deleted.published_ports.len(), 2);
        assert_eq!(deleted.published_ports[1].name.as_deref(), Some("tablet"));
        let after: Vec<String> = ["startwrt", "network", "firewall", "dhcp", "wireless"]
            .iter()
            .map(|c| read(c))
            .collect();
        assert_eq!(before, after);
    }

    /// The reverse transition: granting a profile Access to the LAN must add
    /// its zone to the hairpin lists of ports already published there, so the
    /// feature applies to profiles reconfigured after the port was created.
    #[tokio::test]
    async fn granting_access_resyncs_reflection_zones() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        seed_reflection_firewall(dir.path(), false);

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        let access = LanAccess::OtherProfiles(BTreeSet::from([ProfileIdOpt {
            fullname: None,
            interface: Some("lan".into()),
            vlan_tag: None,
        }]));
        set_config(ctx.clone(), &mut cfgs, &guest_profile(access)).unwrap();

        assert_eq!(
            reflection_list(&cfgs, "pp_x"),
            vec!["lan".to_string(), "vlan_guest".into()]
        );
        assert_eq!(
            reflection_list(&cfgs, "apf_aabbccddeeff_9000"),
            vec!["lan".to_string(), "vlan_guest".into()]
        );
    }

    #[tokio::test]
    async fn test_delete_removes_wireless_sections() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();

        // Verify wireless sections exist before delete
        let mut station_count = 0;
        let mut vlan_count = 0;
        for section in &cfgs["wireless"].sections {
            if let Ok(s) = section.get::<WifiStation>() {
                if s.vid == Some(101) {
                    station_count += 1;
                }
            }
            if let Ok(v) = section.get::<WifiVlan>() {
                if v.vid == 101 {
                    vlan_count += 1;
                }
            }
        }
        assert_eq!(
            station_count, 1,
            "expected 1 WifiStation with vid=101 before delete"
        );
        assert_eq!(
            vlan_count, 1,
            "expected 1 WifiVlan with vid=101 before delete"
        );

        // Delete the guest profile
        delete_config(
            ctx,
            &mut cfgs,
            &ProfileIdOpt {
                fullname: None,
                interface: Some("guest".into()),
                vlan_tag: None,
            },
        )
        .unwrap();

        // WifiStation and WifiVlan for vid=101 must be gone
        for section in &cfgs["wireless"].sections {
            if let Ok(s) = section.get::<WifiStation>() {
                assert_ne!(
                    s.vid,
                    Some(101),
                    "WifiStation with vid=101 should have been removed"
                );
            }
            if let Ok(v) = section.get::<WifiVlan>() {
                assert_ne!(v.vid, 101, "WifiVlan with vid=101 should have been removed");
            }
        }

        // wifi-device and wifi-iface sections must survive
        let remaining_types: Vec<String> = cfgs["wireless"]
            .sections
            .iter()
            .map(|s| s.ty().to_string())
            .collect();
        assert!(
            remaining_types.contains(&"wifi-device".to_string()),
            "wifi-device should survive delete"
        );
        assert!(
            remaining_types.contains(&"wifi-iface".to_string()),
            "wifi-iface should survive delete"
        );
    }

    #[tokio::test]
    async fn test_delete_preserves_other_profile_wireless() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());

        // Add a second profile "kids" with vlan 102 and its own wireless sections
        std::fs::write(
            dir.path().join("startwrt"),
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

config profile kids
\toption fullname 'Kids'
\toption interface 'kids'
\toption vlan_tag '102'
",
        )
        .unwrap();

        // Append kids wireless sections alongside guest's
        std::fs::write(
            dir.path().join("wireless"),
            "\
config wifi-device 'radio0'
\toption type 'mac80211'
\toption band '2g'
\toption channel '1'

config wifi-iface 'default_radio0'
\toption device 'radio0'
\toption mode 'ap'
\toption ssid 'TestNet'
\toption encryption 'psk2'
\toption key 'adminpass1'
\toption dynamic_vlan '1'

config wifi-station
\toption key 'guestpass1'
\toption vid '101'
\toption iface 'default_radio0'

config wifi-vlan
\toption name 'guest'
\toption network 'guest'
\toption vid '101'
\toption iface 'default_radio0'

config wifi-station
\toption key 'kidspass1'
\toption vid '102'
\toption iface 'default_radio0'

config wifi-vlan
\toption name 'kids'
\toption network 'kids'
\toption vid '102'
\toption iface 'default_radio0'
",
        )
        .unwrap();

        // Also need network/firewall/dhcp entries for kids so Lookup doesn't fail
        std::fs::write(
            dir.path().join("network"),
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

config interface 'kids'
\toption device 'br-lan.102'
\toption proto 'static'
\toption ipaddr '192.168.102.1'
\toption netmask '255.255.255.0'
",
        )
        .unwrap();

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();

        // Delete guest (vlan 101)
        delete_config(
            ctx,
            &mut cfgs,
            &ProfileIdOpt {
                fullname: None,
                interface: Some("guest".into()),
                vlan_tag: None,
            },
        )
        .unwrap();

        // Kids wireless sections (vid=102) must survive
        let mut found_kids_station = false;
        let mut found_kids_vlan = false;
        for section in &cfgs["wireless"].sections {
            if let Ok(s) = section.get::<WifiStation>() {
                assert_ne!(s.vid, Some(101), "guest station should be gone");
                if s.vid == Some(102) {
                    found_kids_station = true;
                }
            }
            if let Ok(v) = section.get::<WifiVlan>() {
                assert_ne!(v.vid, 101, "guest vlan should be gone");
                if v.vid == 102 {
                    found_kids_vlan = true;
                }
            }
        }
        assert!(
            found_kids_station,
            "kids WifiStation (vid=102) should survive"
        );
        assert!(found_kids_vlan, "kids WifiVlan (vid=102) should survive");
    }

    #[tokio::test]
    async fn test_delete_cannot_delete_lan_owner() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();

        let result = delete_config(
            ctx,
            &mut cfgs,
            &ProfileIdOpt {
                fullname: None,
                interface: Some("lan".into()),
                vlan_tag: None,
            },
        );
        assert!(result.is_err(), "deleting lan owner should fail");
    }

    #[tokio::test]
    async fn test_set_config_prefers_br_lan_bridge() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        // Network with two bridges: br-guest first, then br-lan
        std::fs::write(
            dir.path().join("network"),
            "\
config device
\toption name 'br-guest'
\toption type 'bridge'
\tlist ports 'eth1'

config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'

config interface 'lan'
\toption device 'br-lan.99'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption netmask '255.255.255.0'
",
        )
        .unwrap();

        std::fs::write(
            dir.path().join("startwrt"),
            "\
config profile lan
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '99'
\toption access_to_new_profiles '1'

config profile newp
\toption fullname 'NewProfile'
\toption interface 'newp'
\toption vlan_tag '200'
",
        )
        .unwrap();

        std::fs::write(
            dir.path().join("firewall"),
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

config forwarding 'profile_lan_wan'
\toption src 'lan'
\toption dest 'wan'
",
        )
        .unwrap();

        std::fs::write(
            dir.path().join("dhcp"),
            "\
config dhcp 'lan'
\toption interface 'lan'
\toption start '100'
\toption limit '150'
\toption leasetime '12h'
",
        )
        .unwrap();

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        // set_config for "newp" — interface doesn't exist yet, so it must
        // pick a bridge. With the fix, it should prefer br-lan over br-guest.
        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("NewProfile".into()),
                interface: Some("newp".into()),
                vlan_tag: Some(200),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 200, 1),
            outbound: "wan".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };

        set_config(ctx.clone(), &mut cfgs, &profile).unwrap();

        // Read the newly created interface directly — no dump+parse round-trip needed.
        let found_device = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("newp"))
            .and_then(|s| s.get::<NetworkInterface>().ok())
            .map(|iface| iface.device);
        assert_eq!(
            found_device.as_deref(),
            Some("br-lan.200"),
            "set_config should prefer br-lan even when br-guest appears first"
        );
    }

    #[tokio::test]
    async fn fullname_only_gateway_updates_preserve_vpn_peers() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().into());
        setup_configs(dir.path());
        let startwrt = dir.path().join("startwrt");
        let mut metadata = std::fs::read_to_string(&startwrt).unwrap();
        metadata.push_str(
            "\nconfig vpn_server 'guest_server'\n option interface 'wg_guest'\n option profile_interface 'guest'\n option label 'Guest'\n option listen_port '51820'\n option endpoint 'vpn.example.com'\n",
        );
        std::fs::write(startwrt, metadata).unwrap();
        let network_path = dir.path().join("network");
        let mut network = std::fs::read_to_string(&network_path).unwrap();
        network.push_str(
            "\nconfig interface 'wg_guest'\n option proto 'wireguard'\n option private_key 'aGkmAm6PEDDjyZx/Lwc8AfwlVWuJOaKB6E5Hp+JqgVc='\n option listen_port '51820'\n list addresses '192.168.101.254/32'\n\nconfig wireguard_wg_guest 'guest_peer'\n option public_key 'aGkmAm6PEDDjyZx/Lwc8AfwlVWuJOaKB6E5Hp+JqgVc='\n list allowed_ips '192.168.101.200/32'\n",
        );
        std::fs::write(&network_path, &network).unwrap();
        let mut profile: Profile<ProfileIdOpt> = get(
            ctx.clone(),
            ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: None,
                vlan_tag: None,
            },
        )
        .await
        .unwrap()
        .into();
        profile.id.interface = None;
        profile.id.vlan_tag = None;
        profile.gateway_ip = Ipv4Addr::new(192, 168, 102, 1);

        let error = set(
            ctx,
            DeserializeStdin(ProfileSetRequest {
                profile,
                force: false,
            }),
        )
        .await
        .unwrap_err();

        assert_eq!(error.kind, ErrorKind::VpnPeersWouldBreak);
        assert_eq!(std::fs::read_to_string(network_path).unwrap(), network);
    }

    #[tokio::test]
    async fn set_rejects_out_of_block_subnet() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path()); // LAN is 192.168.1.1
        let network = std::fs::read_to_string(dir.path().join("network")).unwrap();

        let profile = |interface: &str, gateway_ip: Ipv4Addr, owns_lan: bool| Profile {
            id: ProfileIdOpt {
                fullname: None,
                interface: Some(interface.into()),
                vlan_tag: None,
            },
            gateway_ip,
            outbound: "wan".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan,
        };
        for (escaping, why) in [
            (
                profile("guest", Ipv4Addr::new(10, 0, 5, 1), false),
                "non-admin subnet outside the LAN /16 must be rejected",
            ),
            (
                profile("lan", Ipv4Addr::new(8, 8, 8, 8), true),
                "admin gateway outside RFC 1918 ranges must be rejected",
            ),
        ] {
            let err = set(
                ctx.clone(),
                DeserializeStdin(ProfileSetRequest {
                    profile: escaping,
                    force: false,
                }),
            )
            .await
            .unwrap_err();
            assert_eq!(err.kind, ErrorKind::InvalidRequest, "{why}");
            assert_eq!(
                std::fs::read_to_string(dir.path().join("network")).unwrap(),
                network
            );
        }
    }

    #[tokio::test]
    async fn test_whitelist_firewall_rules() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wan".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::Whitelist(vec!["1.1.1.1/32".into(), "8.8.8.8/32".into()]),
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };

        set_config(ctx, &mut cfgs, &profile).unwrap();

        // Should have a forwarding to wan (needed for rule matching)
        let has_wan_fwd = cfgs["firewall"].sections.iter().any(|s| {
            s.get::<FirewallForwarding>()
                .map(|f| f.src == "vlan_guest" && f.dest == DEFAULT_WAN_ZONE)
                .unwrap_or(false)
        });
        assert!(has_wan_fwd, "whitelist should create forwarding to wan");

        // Should have ACCEPT rules for each destination
        let accept_rules: Vec<_> = cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| s.get::<FirewallRule>().ok())
            .filter(|r| {
                r.src == "vlan_guest"
                    && r.dest.as_deref() == Some(DEFAULT_WAN_ZONE)
                    && r.target == FirewallTarget::ACCEPT
                    && r.dest_ip.is_some()
            })
            .collect();
        assert_eq!(
            accept_rules.len(),
            2,
            "should have 2 ACCEPT rules for whitelisted IPs"
        );
        assert_eq!(accept_rules[0].dest_ip.as_deref(), Some("1.1.1.1/32"));
        assert_eq!(accept_rules[1].dest_ip.as_deref(), Some("8.8.8.8/32"));

        // Should have a catch-all REJECT rule
        let reject_rule = cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| s.get::<FirewallRule>().ok())
            .find(|r| {
                r.src == "vlan_guest"
                    && r.dest.as_deref() == Some(DEFAULT_WAN_ZONE)
                    && r.target == FirewallTarget::REJECT
                    && r.dest_ip.is_none()
            });
        assert!(
            reject_rule.is_some(),
            "whitelist should have a catch-all REJECT rule"
        );
    }

    #[tokio::test]
    async fn test_blacklist_firewall_rules() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wan".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::Blacklist(vec!["10.0.0.0/8".into()]),
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };

        set_config(ctx, &mut cfgs, &profile).unwrap();

        // Should have forwarding to wan (default allow)
        let has_wan_fwd = cfgs["firewall"].sections.iter().any(|s| {
            s.get::<FirewallForwarding>()
                .map(|f| f.src == "vlan_guest" && f.dest == DEFAULT_WAN_ZONE)
                .unwrap_or(false)
        });
        assert!(has_wan_fwd, "blacklist should create forwarding to wan");

        // Should have REJECT rules for blocked destinations
        let reject_rules: Vec<_> = cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| s.get::<FirewallRule>().ok())
            .filter(|r| {
                r.src == "vlan_guest"
                    && r.dest.as_deref() == Some(DEFAULT_WAN_ZONE)
                    && r.target == FirewallTarget::REJECT
                    && r.dest_ip.is_some()
            })
            .collect();
        assert_eq!(
            reject_rules.len(),
            1,
            "should have 1 REJECT rule for blacklisted IP"
        );
        assert_eq!(reject_rules[0].dest_ip.as_deref(), Some("10.0.0.0/8"));

        // Should NOT have a catch-all reject (blacklist allows everything else)
        let catchall_reject = cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| s.get::<FirewallRule>().ok())
            .find(|r| {
                r.src == "vlan_guest"
                    && r.dest.as_deref() == Some(DEFAULT_WAN_ZONE)
                    && r.target == FirewallTarget::REJECT
                    && r.dest_ip.is_none()
            });
        assert!(
            catchall_reject.is_none(),
            "blacklist should NOT have a catch-all REJECT"
        );
    }

    #[tokio::test]
    async fn test_wan_access_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        // Set guest profile with whitelist
        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wan".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::Whitelist(vec!["1.1.1.1/32".into(), "8.8.8.8/32".into()]),
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };

        set_config(ctx.clone(), &mut cfgs, &profile).unwrap();

        // Dump and re-parse to simulate a real round-trip
        dump_all(ctx.uci_root(), cfgs).await.unwrap();
        let arena2 = Arena::new();
        let cfgs2 = parse_all(
            ctx.uci_root(),
            &arena2,
            &["startwrt", "network", "firewall"],
        )
        .await
        .unwrap();

        let result = get_config(
            ctx,
            &cfgs2,
            ProfileIdOpt {
                fullname: None,
                interface: Some("guest".into()),
                vlan_tag: None,
            },
        )
        .unwrap();

        match &result.wan_access {
            WanAccess::Whitelist(dests) => {
                assert_eq!(dests, &["1.1.1.1/32", "8.8.8.8/32"]);
            }
            other => panic!("expected Whitelist, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_set_persists_outbound() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        // Set guest profile with non-default outbound
        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wg_test".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };

        set_config(ctx.clone(), &mut cfgs, &profile).unwrap();

        // Dump and re-parse
        dump_all(ctx.uci_root(), cfgs).await.unwrap();
        let arena2 = Arena::new();
        let cfgs2 = parse_all(
            ctx.uci_root(),
            &arena2,
            &["startwrt", "network", "firewall"],
        )
        .await
        .unwrap();

        let result = get_config(
            ctx,
            &cfgs2,
            ProfileIdOpt {
                fullname: None,
                interface: Some("guest".into()),
                vlan_tag: None,
            },
        )
        .unwrap();

        assert_eq!(
            result.outbound, "wg_test",
            "outbound should persist through set_config"
        );
    }

    #[tokio::test]
    async fn test_set_config_preserves_admin_lan_prefix() {
        // The admin LAN's ip6assign prefix is owned by lan::ipv6_set (the LAN
        // IPv6 page). Editing the admin profile must not clobber it. Regression
        // for the /60 → /64 reset.
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        // Seed the LAN with a user-configured /60 and enable IPv6 (ra=server).
        // With IPv6 enabled the old code reset ip6assign to "64".
        for section in &mut cfgs["network"].sections {
            if section.name().as_deref() == Some("lan") {
                let mut iface = section.get_typed::<NetworkInterface>().unwrap().unwrap();
                iface.ip6assign = Some("60".into());
                section.set(&iface).unwrap();
            }
        }
        for section in &mut cfgs["dhcp"].sections {
            if section.name().as_deref() == Some("lan") {
                let mut dhcp = section.get_typed::<Dhcp>().unwrap().unwrap();
                dhcp.ra = Some("server".into());
                section.set(&dhcp).unwrap();
            }
        }

        // Edit the admin profile (owns_lan).
        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Admin".into()),
                interface: Some("lan".into()),
                vlan_tag: Some(99),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 1, 1),
            outbound: "wan".into(),
            lan_access: LanAccess::All,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: true,
            owns_lan: true,
        };
        set_config(ctx.clone(), &mut cfgs, &profile).unwrap();

        let lan = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("lan"))
            .and_then(|s| s.get_typed::<NetworkInterface>().ok().flatten())
            .expect("lan interface");
        assert_eq!(
            lan.ip6assign.as_deref(),
            Some("60"),
            "editing the admin profile must preserve the LAN's configured ip6assign"
        );
    }

    #[tokio::test]
    async fn test_outbound_vpn_creates_routing() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        // Set guest profile with VPN outbound
        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wg_test".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };

        set_config(ctx, &mut cfgs, &profile).unwrap();

        // Verify route section was created
        let route = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("prt_guest"))
            .expect("route section prt_guest should exist");
        let route_data = route.get::<NetworkRoute>().unwrap();
        assert_eq!(route_data.interface, "wg_test");
        assert_eq!(route_data.target, "0.0.0.0/0");
        assert_eq!(route_data.table, Some(101));

        // Verify rule section was created
        let rule = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("prr_guest"))
            .expect("rule section prr_guest should exist");
        let rule_data = rule.get::<NetworkRule>().unwrap();
        assert_eq!(rule_data.src.as_deref(), Some("192.168.101.0/24"));
        assert_eq!(rule_data.lookup, Some(101));
        assert_eq!(rule_data.priority, Some(200));

        // Verify dnat_return ip rule was created for port-forward reply routing
        let dnat_rule = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("dnat_return"))
            .expect("dnat_return rule should exist when VPN routing is active");
        let dnat_data = dnat_rule.get::<NetworkRule>().unwrap();
        assert_eq!(dnat_data.mark.as_deref(), Some("0x80/0x80"));
        assert_eq!(dnat_data.lookup, Some(254));
        assert_eq!(dnat_data.priority, Some(100));
        assert!(dnat_data.src.is_none());

        // The DNAT-return mark is no longer a per-profile UCI firewall rule —
        // it moved to a static nftables chain (10-startwrt-dnat-mark.nft)
        // because fw4 has no UCI option for `ct status dnat` matching.
        assert!(
            !cfgs["firewall"]
                .sections
                .iter()
                .any(|s| s.name().as_deref() == Some("dnat_mark_guest")),
            "per-profile dnat_mark rule should no longer be written (moved to nftables.d)"
        );

        // The VPN outbound lives in a dedicated vpn_<wg> zone with masq/masq6,
        // and the profile's wan-access forwarding targets that zone (not wan).
        let vpn_zone = cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| s.get::<FirewallZone>().ok())
            .find(|z| z.name == "vpn_wg_test")
            .expect("vpn_wg_test zone should exist");
        assert_eq!(vpn_zone.network, vec!["wg_test".to_string()]);
        assert_eq!(vpn_zone.masq, Some(true));
        assert_eq!(vpn_zone.masq6, Some(true));

        let fwd_to_vpn = cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| s.get::<FirewallForwarding>().ok())
            .any(|f| f.src == "vlan_guest" && f.dest == "vpn_wg_test");
        assert!(
            fwd_to_vpn,
            "VPN-routed profile forwarding must target the vpn_<wg> zone"
        );
    }

    #[tokio::test]
    async fn test_rewrite_routing_v4_killswitch_fallback() {
        // A VPN-routed profile gets both the `dev <wg>` v4 default (metric 1)
        // and an `unreachable` fallback on loopback (metric 2048) so v4 fails
        // closed if the WG interface goes down instead of falling through to WAN.
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wg_test".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };

        set_config(ctx, &mut cfgs, &profile).unwrap();

        // dev-wg default: metric 1, no special type.
        let dev = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("prt_guest"))
            .expect("prt_guest should exist")
            .get::<NetworkRoute>()
            .unwrap();
        assert_eq!(dev.interface, "wg_test");
        assert_eq!(dev.target, "0.0.0.0/0");
        assert_eq!(dev.metric, Some(VPN_DEFAULT_ROUTE_METRIC));
        assert!(dev.kind.is_none());

        // Fallback: unreachable on loopback, higher metric, same table.
        let fallback = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("prtb_guest"))
            .expect("prtb_guest kill-switch fallback should exist")
            .get::<NetworkRoute>()
            .unwrap();
        assert_eq!(fallback.target, "0.0.0.0/0");
        assert_eq!(fallback.interface, "loopback");
        assert_eq!(fallback.kind.as_deref(), Some("unreachable"));
        assert_eq!(fallback.table, Some(101));
        assert_eq!(fallback.metric, Some(VPN_KILLSWITCH_METRIC));
    }

    #[tokio::test]
    async fn test_outbound_wan_no_routing() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        // Set guest profile with WAN outbound
        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wan".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };

        set_config(ctx, &mut cfgs, &profile).unwrap();

        // No route or rule sections should exist
        let has_route = cfgs["network"]
            .sections
            .iter()
            .any(|s| s.name().as_deref() == Some("prt_guest"));
        let has_rule = cfgs["network"]
            .sections
            .iter()
            .any(|s| s.name().as_deref() == Some("prr_guest"));
        assert!(!has_route, "WAN outbound should not create route");
        assert!(!has_rule, "WAN outbound should not create rule");
    }

    #[tokio::test]
    async fn test_outbound_change_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        // First: set guest to VPN
        let profile_vpn = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wg_test".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };
        set_config(ctx.clone(), &mut cfgs, &profile_vpn).unwrap();

        // Verify route exists
        assert!(
            cfgs["network"]
                .sections
                .iter()
                .any(|s| s.name().as_deref() == Some("prt_guest")),
            "route should exist after VPN assignment"
        );

        // Now switch back to WAN
        let profile_wan = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wan".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };
        set_config(ctx, &mut cfgs, &profile_wan).unwrap();

        // Route and rule should be cleaned up
        assert!(
            !cfgs["network"]
                .sections
                .iter()
                .any(|s| s.name().as_deref() == Some("prt_guest")),
            "route should be removed after switching to WAN"
        );
        assert!(
            !cfgs["network"]
                .sections
                .iter()
                .any(|s| s.name().as_deref() == Some("prr_guest")),
            "rule should be removed after switching to WAN"
        );
    }

    #[tokio::test]
    async fn test_dnat_return_rule_recreated_from_constants() {
        // A stale dnat_return (an old priority/mark from a prior release, or a
        // manual edit) must be rewritten from the current constants — a
        // name-only existence check would leave it in place forever.
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        // Pre-seed a stale dnat_return rule with wrong mark/lookup/priority.
        cfgs["network"]
            .append(
                &NetworkRule {
                    lookup: Some(99),
                    mark: Some("0xdead/0xdead".into()),
                    priority: Some(999),
                    ..Default::default()
                },
                Some("dnat_return"),
            )
            .unwrap();

        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wg_test".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };
        set_config(ctx, &mut cfgs, &profile).unwrap();

        let dnat_rules: Vec<_> = cfgs["network"]
            .sections
            .iter()
            .filter(|s| s.name().as_deref() == Some("dnat_return"))
            .collect();
        assert_eq!(
            dnat_rules.len(),
            1,
            "stale dnat_return must be replaced, not duplicated"
        );
        let data = dnat_rules[0].get::<NetworkRule>().unwrap();
        assert_eq!(data.mark.as_deref(), Some("0x80/0x80"));
        assert_eq!(data.lookup, Some(254));
        assert_eq!(data.priority, Some(100));
        assert!(data.src.is_none());
    }

    #[tokio::test]
    async fn test_dnat_return_rules_removed_when_no_vpn_profile() {
        // The global dnat_return / dnat_return6 ip rules should exist iff at
        // least one VPN-routed profile does. Switching the last VPN profile back
        // to WAN must tear them down.
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        let profile_vpn = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wg_test".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };
        set_config(ctx.clone(), &mut cfgs, &profile_vpn).unwrap();
        assert!(
            cfgs["network"]
                .sections
                .iter()
                .any(|s| s.name().as_deref() == Some("dnat_return")),
            "dnat_return should exist while a VPN profile is active"
        );

        // Switch the only VPN-routed profile back to WAN.
        let profile_wan = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wan".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };
        set_config(ctx, &mut cfgs, &profile_wan).unwrap();

        assert!(
            !cfgs["network"]
                .sections
                .iter()
                .any(|s| s.name().as_deref() == Some("dnat_return")),
            "dnat_return must be removed once no VPN profile remains"
        );
        assert!(
            !cfgs["network"]
                .sections
                .iter()
                .any(|s| s.name().as_deref() == Some("dnat_return6")),
            "dnat_return6 must be removed once no VPN profile remains"
        );
    }

    #[tokio::test]
    async fn test_outbound_vpn_creates_dedicated_zone() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wg_test".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };

        set_config(ctx, &mut cfgs, &profile).unwrap();

        // VPN interface lives in a dedicated vpn_<wg> zone (NOT the wan zone),
        // with masq + masq6 so NAT/NAT66 applies on VPN egress while wan6 stays
        // untouched.
        let vpn_zone = cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| s.get::<FirewallZone>().ok())
            .find(|z| z.name == "vpn_wg_test")
            .expect("vpn_wg_test zone should exist");
        assert_eq!(vpn_zone.network, vec!["wg_test".to_string()]);
        assert_eq!(vpn_zone.masq, Some(true));
        assert_eq!(vpn_zone.masq6, Some(true));

        // WAN zone must NOT contain the VPN interface.
        let wan_zone = cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| s.get::<FirewallZone>().ok())
            .find(|z| z.name == DEFAULT_WAN_ZONE)
            .expect("WAN zone should exist");
        assert!(
            !wan_zone.network.contains(&"wg_test".to_string()),
            "VPN interface must not be in the WAN zone, got: {:?}",
            wan_zone.network
        );
    }

    #[tokio::test]
    async fn set_config_rejects_disabled_outbound_vpn() {
        // A disabled VPN's WireGuard interface never comes up, so routing a
        // profile through it blackholes the profile. The UI only offers enabled
        // VPNs; the RPC/CLI must refuse the rest rather than write the config.
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        let network = std::fs::read_to_string(dir.path().join("network"))
            .unwrap()
            .replace("\toption disabled '0'", "\toption disabled '1'");
        std::fs::write(dir.path().join("network"), network).unwrap();

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wg_test".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };

        let err = set_config(ctx, &mut cfgs, &profile).unwrap_err();
        assert_eq!(err.kind, ErrorKind::VpnDisabled);
        assert!(
            !cfgs["network"]
                .sections
                .iter()
                .any(|s| s.name().as_deref() == Some("prt_guest")),
            "a rejected outbound must not leave policy routing behind"
        );
    }

    #[tokio::test]
    async fn test_reapply_restores_wan_forwarding_after_vpn_reset() {
        // Reproduces the VPN-delete/disable cleanup bug: a profile routed through
        // a VPN, once its outbound is reset to "wan", must get its firewall
        // forwarding rebuilt as `<zone> → wan` (not left pointing at the removed
        // vpn_<wg> zone) and its kill-switch routes removed — otherwise all WAN
        // traffic is dropped.
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs_with_ipv6_vpn(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        // 1. Route the guest profile through a v6-capable VPN.
        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wg_v6".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };
        set_config(ctx.clone(), &mut cfgs, &profile).unwrap();

        // Sanity: forwarding now targets the dedicated vpn zone, kill switch present.
        let fwd_to_vpn = |cfgs: &Configs| {
            cfgs["firewall"]
                .sections
                .iter()
                .filter_map(|s| s.get::<FirewallForwarding>().ok())
                .any(|f| f.src == "vlan_guest" && f.dest == "vpn_wg_v6")
        };
        assert!(
            fwd_to_vpn(&cfgs),
            "precondition: vlan_guest → vpn_wg_v6 forwarding"
        );
        assert!(
            cfgs["network"]
                .sections
                .iter()
                .any(|s| s.name().as_deref() == Some("prt6b_guest")),
            "precondition: v6 kill switch present"
        );

        // 2. Simulate the VPN delete/disable reset: outbound → "wan" in UCI
        //    (what reset_profiles_using_vpn does), then the fixed cleanup path.
        for section in &mut cfgs["startwrt"].sections {
            if let Some(mut p) = section.get_typed::<UciProfile>().unwrap() {
                if p.interface == "guest" {
                    p.outbound = Some("wan".to_string());
                    section.set(&p).unwrap();
                }
            }
        }
        reapply_profile_config(
            &ctx,
            &mut cfgs,
            ProfileIdOpt {
                fullname: None,
                interface: Some("guest".into()),
                vlan_tag: None,
            },
        )
        .unwrap();
        cleanup_orphaned_vpn_zones(&mut cfgs);

        // 3. WAN forwarding restored; vpn zone + its forwarding + kill switch gone.
        assert!(
            cfgs["firewall"]
                .sections
                .iter()
                .filter_map(|s| s.get::<FirewallForwarding>().ok())
                .any(|f| f.src == "vlan_guest" && f.dest == "wan"),
            "vlan_guest → wan forwarding must be restored"
        );
        assert!(
            !fwd_to_vpn(&cfgs),
            "stale vlan_guest → vpn_wg_v6 forwarding must be gone"
        );
        assert!(
            !cfgs["firewall"]
                .sections
                .iter()
                .filter_map(|s| s.get::<FirewallZone>().ok())
                .any(|z| z.name == "vpn_wg_v6"),
            "orphaned vpn_wg_v6 zone must be removed"
        );
        for name in &[
            "prt_guest",
            "prtb_guest",
            "prr_guest",
            "prt6_guest",
            "prt6b_guest",
            "prr6_guest",
            "prl6_guest",
        ] {
            assert!(
                !cfgs["network"]
                    .sections
                    .iter()
                    .any(|s| s.name().as_deref() == Some(*name)),
                "{name} kill-switch/policy section must be removed after reset to wan"
            );
        }
    }

    #[tokio::test]
    async fn test_delete_profile_removes_routing() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());

        // Set guest outbound to VPN first
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wg_test".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };
        set_config(ctx.clone(), &mut cfgs, &profile).unwrap();
        dump_all(ctx.uci_root(), cfgs).await.unwrap();

        // Now delete the guest profile
        let arena2 = Arena::new();
        let mut cfgs2 = parse_all(
            ctx.uci_root(),
            &arena2,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();

        delete_config(
            ctx,
            &mut cfgs2,
            &ProfileIdOpt {
                fullname: None,
                interface: Some("guest".into()),
                vlan_tag: None,
            },
        )
        .unwrap();

        // Route and rule should be gone
        assert!(
            !cfgs2["network"]
                .sections
                .iter()
                .any(|s| s.name().as_deref() == Some("prt_guest")),
            "route should be removed on profile delete"
        );
        assert!(
            !cfgs2["network"]
                .sections
                .iter()
                .any(|s| s.name().as_deref() == Some("prr_guest")),
            "rule should be removed on profile delete"
        );
    }

    #[tokio::test]
    async fn test_dns_override_creates_redirect() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wan".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: vec![DnsServer {
                address: "1.1.1.1".into(),
                ssl: false,
            }],
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };

        set_config(ctx, &mut cfgs, &profile).unwrap();

        let redirects: Vec<_> = cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| s.get::<FirewallRedirect>().ok())
            .filter(|r| r.name.contains("DNS-Override") && r.src == "vlan_guest")
            .collect();
        assert_eq!(redirects.len(), 1, "should have 1 DNS override redirect");
        assert_eq!(redirects[0].dest.as_deref(), None);
        assert_eq!(redirects[0].dest_ip.as_deref(), Some("192.168.101.1"));
        assert_eq!(redirects[0].dest_port.as_deref(), Some("53"));
        assert_eq!(redirects[0].src_dport.as_deref(), Some("53"));
        assert_eq!(redirects[0].target, "DNAT");
        assert_eq!(redirects[0].proto, vec!["tcp", "udp"]);
    }

    #[tokio::test]
    async fn test_dns_override_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wan".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: vec![
                DnsServer {
                    address: "1.1.1.1".into(),
                    ssl: false,
                },
                DnsServer {
                    address: "8.8.8.8".into(),
                    ssl: false,
                },
            ],
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };

        set_config(ctx.clone(), &mut cfgs, &profile).unwrap();
        dump_all(ctx.uci_root(), cfgs).await.unwrap();

        // Re-parse and read back via get_config
        let arena2 = Arena::new();
        let cfgs2 = parse_all(
            ctx.uci_root(),
            &arena2,
            &["startwrt", "network", "firewall"],
        )
        .await
        .unwrap();

        let got = get_config(
            ctx,
            &cfgs2,
            ProfileIdOpt {
                fullname: None,
                interface: Some("guest".into()),
                vlan_tag: None,
            },
        )
        .unwrap();

        assert_eq!(
            got.dns_override,
            vec![
                DnsServer {
                    address: "1.1.1.1".into(),
                    ssl: false
                },
                DnsServer {
                    address: "8.8.8.8".into(),
                    ssl: false
                },
            ],
            "dns_override should round-trip through UCI"
        );
    }

    #[tokio::test]
    async fn test_dns_override_empty_no_redirect() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wan".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };

        set_config(ctx, &mut cfgs, &profile).unwrap();

        let redirect_count = cfgs["firewall"]
            .sections
            .iter()
            .filter(|s| {
                s.get::<FirewallRedirect>()
                    .map(|r| r.name.contains("DNS-Override"))
                    .unwrap_or(false)
            })
            .count();
        assert_eq!(
            redirect_count, 0,
            "empty dns_override should not create any redirect sections"
        );
    }

    #[tokio::test]
    async fn test_delete_removes_vpn_server_resources() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        use crate::wg::{Base64, WgKey};
        let server_key = Base64::new(WgKey::generate()).to_base64();
        let peer_key = Base64::new(WgKey::generate()).to_base64();

        // Write configs with VPN server resources for Guest profile
        std::fs::write(
            dir.path().join("startwrt"),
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

config vpn_server 'wg_guest'
\toption interface 'wg_guest'
\toption profile_interface 'guest'
\toption label 'Guest VPN'
\toption listen_port '51820'
\toption endpoint 'vpn.example.com'
",
        )
        .unwrap();

        std::fs::write(
            dir.path().join("network"),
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

config bridge-vlan
\toption device 'br-lan'
\toption vlan '99'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '101'

config interface 'wg_guest'
\toption proto 'wireguard'
\toption private_key '{server_key}'
\toption listen_port '51820'
\tlist addresses '192.168.101.254/32'

config wireguard_wg_guest 'wg_guest_0'
\toption public_key '{peer_key}'
\toption description 'Phone'
\toption persistent_keepalive '25'
\toption route_allowed_ips '1'
\tlist allowed_ips '192.168.101.200/32'
"
            ),
        )
        .unwrap();

        std::fs::write(
            dir.path().join("firewall"),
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

config zone
\toption name 'vlan_guest'
\tlist network 'guest'
\tlist network 'wg_guest'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config forwarding 'profile_lan_wan'
\toption src 'lan'
\toption dest 'wan'

config forwarding 'profile_guest_wan'
\toption src 'vlan_guest'
\toption dest 'wan'

config rule 'profile_guest_dhcp_dns'
\toption name 'Allow-DHCP-DNS-Guest'
\toption src 'vlan_guest'
\toption dest_port '53 67 68'
\tlist proto 'tcp'
\tlist proto 'udp'
\tlist proto 'icmp'
\toption target 'ACCEPT'

config rule 'allow_wireguard_wg_guest'
\toption name 'Allow-WireGuard-wg_guest'
\toption src 'wan'
\toption dest_port '51820'
\tlist proto 'udp'
\toption target 'ACCEPT'
",
        )
        .unwrap();

        std::fs::write(
            dir.path().join("dhcp"),
            "\
config dhcp 'lan'
\toption interface 'lan'
\toption start '100'
\toption limit '150'
\toption leasetime '12h'

config dhcp 'guest'
\toption interface 'guest'
\toption start '100'
\toption limit '150'
\toption leasetime '12h'
",
        )
        .unwrap();

        std::fs::write(
            dir.path().join("wireless"),
            "\
config wifi-device 'radio0'
\toption type 'mac80211'
\toption band '2g'
\toption channel '1'

config wifi-iface 'default_radio0'
\toption device 'radio0'
\toption mode 'ap'
\toption ssid 'TestNet'
\toption encryption 'psk2'
\toption key 'adminpass1'
\toption dynamic_vlan '1'
",
        )
        .unwrap();

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();

        // Delete Guest profile
        delete_config(
            ctx,
            &mut cfgs,
            &ProfileIdOpt {
                fullname: None,
                interface: Some("guest".into()),
                vlan_tag: None,
            },
        )
        .unwrap();

        // 1. No vpn_server section with interface=wg_guest in startwrt
        let has_vpn_meta = cfgs["startwrt"]
            .sections
            .iter()
            .any(|s| s.ty() == "vpn_server");
        assert!(!has_vpn_meta, "vpn_server metadata should be removed");

        // 2. No wg_guest interface section in network
        let has_wg_iface = cfgs["network"]
            .sections
            .iter()
            .any(|s| s.name().as_deref() == Some("wg_guest"));
        assert!(!has_wg_iface, "wg_guest interface should be removed");

        // 3. No wireguard_wg_guest peer sections in network
        let has_peers = cfgs["network"]
            .sections
            .iter()
            .any(|s| s.ty() == "wireguard_wg_guest");
        assert!(!has_peers, "wireguard peer sections should be removed");

        // 4. No allow_wireguard_wg_guest rule in firewall (the specific bug that was fixed)
        let has_wg_rule = cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| s.get::<FirewallRule>().ok())
            .any(|r| r.name == "Allow-WireGuard-wg_guest");
        assert!(
            !has_wg_rule,
            "WireGuard WAN firewall rule should be removed on profile deletion"
        );

        // 5. Admin profile resources untouched
        let admin_exists = cfgs["startwrt"]
            .sections
            .iter()
            .any(|s| s.ty() == "profile");
        assert!(admin_exists, "Admin profile should survive");

        let admin_iface = cfgs["network"]
            .sections
            .iter()
            .any(|s| s.name().as_deref() == Some("lan"));
        assert!(admin_iface, "Admin network interface should survive");
    }

    #[tokio::test]
    async fn test_collect_smartdns_groups_with_profile_dns() {
        let dir = tempfile::tempdir().unwrap();
        // Create startwrt config with a profile that has dns_override
        std::fs::write(
            dir.path().join("startwrt"),
            "\
config profile lan
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '1'

config profile guest
\toption fullname 'Guest'
\toption interface 'guest'
\toption vlan_tag '101'
\tlist dns_override '{\"address\":\"1.1.1.1\",\"ssl\":false}'
\tlist dns_override '{\"address\":\"8.8.8.8\",\"ssl\":true}'

config system_dns system_dns
\tlist servers '{\"address\":\"9.9.9.9\",\"ssl\":false}'
",
        )
        .unwrap();

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["startwrt"]).await.unwrap();
        let groups = dns::collect_smartdns_groups(&cfgs);

        // Should have both system and profile groups
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].name, "system");
        assert_eq!(groups[0].port, dns::SMARTDNS_SYSTEM_PORT);
        assert_eq!(groups[1].name, "profile_guest");
        assert_eq!(groups[1].port, dns::smartdns_port_for_vlan(101));
        assert_eq!(groups[1].servers.len(), 2);
    }

    #[tokio::test]
    async fn test_collect_smartdns_groups_no_profile_dns() {
        let dir = tempfile::tempdir().unwrap();
        // Profile without dns_override should not produce a SmartDNS group
        std::fs::write(
            dir.path().join("startwrt"),
            "\
config profile lan
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '1'
",
        )
        .unwrap();

        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["startwrt"]).await.unwrap();
        let groups = dns::collect_smartdns_groups(&cfgs);

        assert!(groups.is_empty(), "No groups when no system or profile DNS");
    }

    #[tokio::test]
    async fn test_rewrite_all_dns_forwarding_creates_dnsmasq_for_system_dns() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("startwrt"),
            "\
config profile lan
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '1'

config profile guest
\toption fullname 'Guest'
\toption interface 'guest'
\toption vlan_tag '101'

config system_dns system_dns
\tlist servers '{\"address\":\"1.1.1.1\",\"ssl\":false}'
",
        )
        .unwrap();

        std::fs::write(
            dir.path().join("network"),
            "\
config interface 'lan'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption device 'br-lan.1'
\toption netmask '255.255.255.0'

config interface 'guest'
\toption proto 'static'
\toption ipaddr '192.168.101.1'
\toption device 'br-lan.101'
\toption netmask '255.255.255.0'
",
        )
        .unwrap();

        std::fs::write(
            dir.path().join("dhcp"),
            "\
config dnsmasq
\toption domainneeded '1'
",
        )
        .unwrap();

        std::fs::write(
            dir.path().join("firewall"),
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

config zone
\toption name 'vlan_guest'
\tlist network 'guest'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'
",
        )
        .unwrap();

        let arena = Arena::new();
        let mut cfgs = parse_all(
            dir.path(),
            &arena,
            &["startwrt", "network", "dhcp", "firewall"],
        )
        .await
        .unwrap();
        rewrite_all_dns_forwarding(&mut cfgs).unwrap();

        // Both profiles should get per-profile dnsmasq sections pointing to SmartDNS
        let dns_lan = cfgs["dhcp"]
            .sections
            .iter()
            .any(|s| s.name().as_deref() == Some("dns_lan"));
        let dns_guest = cfgs["dhcp"]
            .sections
            .iter()
            .any(|s| s.name().as_deref() == Some("dns_guest"));
        assert!(dns_lan, "Admin profile should get per-profile dnsmasq");
        assert!(dns_guest, "Guest profile should get per-profile dnsmasq");

        // The instance serves exactly its own bridge: an unscoped instance
        // picks up every profile's `config dhcp` pool.
        let section = cfgs["dhcp"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("dns_lan"))
            .unwrap()
            .get::<ProfileDnsmasq>()
            .unwrap();
        assert_eq!(section.interface, vec!["lan".to_string()]);
        assert_eq!(section.noresolv.as_deref(), Some("1"));
        assert_eq!(
            section.addnhosts,
            vec![crate::dns_inject::inject_hosts_path("lan")]
        );
        assert_eq!(section.authoritative.as_deref(), Some("1"));
        assert_eq!(section.localise_queries.as_deref(), Some("1"));
        assert_eq!(section.cachesize.as_deref(), Some("1000"));
        assert_eq!(
            (
                section.rebind_protection.as_deref(),
                section.rebind_localhost.as_deref(),
                section.boguspriv.as_deref()
            ),
            (Some("0"), None, Some("0")),
            "a custom resolver may answer with private addresses"
        );
    }

    /// Write the ISP-mode base fixture: no system DNS, no overrides.
    fn setup_isp_mode_configs(dir: &std::path::Path) {
        std::fs::write(
            dir.join("startwrt"),
            "\
config profile lan
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '1'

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
config interface 'lan'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption device 'br-lan.1'

config interface 'guest'
\toption proto 'static'
\toption ipaddr '192.168.101.1'
\toption device 'br-lan.101'
",
        )
        .unwrap();
        std::fs::write(
            dir.join("dhcp"),
            "config dnsmasq\n\toption domainneeded '1'\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("firewall"),
            "\
config zone
\toption name 'lan'
\tlist network 'lan'

config zone
\toption name 'vlan_guest'
\tlist network 'guest'
",
        )
        .unwrap();
    }

    #[tokio::test]
    async fn isp_mode_profiles_get_their_own_instances() {
        let dir = tempfile::tempdir().unwrap();
        setup_isp_mode_configs(dir.path());
        let arena = Arena::new();
        let mut cfgs = parse_all(
            dir.path(),
            &arena,
            &["startwrt", "network", "dhcp", "firewall"],
        )
        .await
        .unwrap();
        rewrite_all_dns_forwarding(&mut cfgs).unwrap();

        for (name, iface) in [("dns_lan", "lan"), ("dns_guest", "guest")] {
            let section = cfgs["dhcp"]
                .sections
                .iter()
                .find(|s| s.name().as_deref() == Some(name))
                .unwrap_or_else(|| panic!("{name} instance created in ISP mode"))
                .get::<ProfileDnsmasq>()
                .unwrap();
            assert_eq!(
                section.addnhosts,
                vec![crate::dns_inject::inject_hosts_path(iface)]
            );
            assert_eq!(section.interface, vec![iface.to_string()]);
            assert_eq!(section.localise_queries.as_deref(), Some("1"));
            assert_eq!(
                section.server,
                vec!["/use-application-dns.net/".to_string()],
                "ISP mode: no upstream override, only the Firefox DoH canary"
            );
            assert_eq!(
                section.noresolv, None,
                "falls back to resolv.conf.auto like the main instance"
            );
            assert_eq!(
                (
                    section.authoritative.as_deref(),
                    section.domainneeded.as_deref(),
                    section.localise_queries.as_deref(),
                    section.cachesize.as_deref(),
                    section.ednspacket_max.as_deref(),
                    section.rebind_protection.as_deref(),
                    section.rebind_localhost.as_deref(),
                    section.boguspriv.as_deref(),
                ),
                (
                    Some("1"),
                    Some("1"),
                    Some("1"),
                    Some("1000"),
                    Some("1232"),
                    Some("1"),
                    Some("1"),
                    Some("1"),
                ),
                "the ISP's answers are filtered as the main instance filters them"
            );
        }
        // The main instance stays off the profile bridges.
        let main = cfgs["dhcp"]
            .sections
            .iter()
            .find(|s| s.ty() == "dnsmasq" && s.name().is_none())
            .unwrap();
        let notinterface: Vec<_> = main
            .lines
            .iter()
            .filter_map(|line| match line {
                Line::List { list, item, .. } if list.as_str() == "notinterface" => {
                    Some(item.as_str().to_string())
                }
                _ => None,
            })
            .collect();
        assert!(notinterface.contains(&"lan".to_string()));
        assert!(notinterface.contains(&"guest".to_string()));

        // ISP mode never hijacks port-53 traffic.
        assert!(
            !cfgs["firewall"].sections.iter().any(|s| s
                .get::<FirewallRedirect>()
                .is_ok_and(|r| r.name.contains("DNS-Override"))),
            "no DNS-Override redirect in ISP mode"
        );
    }

    // === IPv6 routing tests ===
    //
    // These exercise the v6 leg of rewrite_routing: route6 prt6_*, rule6 prl6_*
    // (suppress_prefixlength=0 escape), and rule6 prr6_* (VPN default).

    /// Augment setup_configs by adding two WG client interfaces (v6-capable
    /// `wg_v6` and v4-only `wg_v4`) and switching the LAN dhcp to RA=server so
    /// `is_ipv6_enabled` returns true.
    fn setup_configs_with_ipv6_vpn(dir: &std::path::Path) {
        setup_configs(dir);

        // Register both tunnels as outbound VPN clients — a profile may only
        // route through an interface that has vpn_client metadata.
        let mut startwrt = std::fs::read_to_string(dir.join("startwrt")).unwrap();
        startwrt.push_str(
            "\n\
config vpn_client
\toption interface 'wg_v6'
\toption label 'V6 VPN'
\toption target 'Internet'

config vpn_client
\toption interface 'wg_v4'
\toption label 'V4 VPN'
\toption target 'Internet'
",
        );
        std::fs::write(dir.join("startwrt"), startwrt).unwrap();

        // Append WG interfaces to network config
        let mut network = std::fs::read_to_string(dir.join("network")).unwrap();
        network.push_str(
            "\n\
config interface 'wg_v6'
\toption proto 'wireguard'
\toption private_key 'aGkmAm6PEDDjyZx/Lwc8AfwlVWuJOaKB6E5Hp+JqgVc='
\toption disabled '0'
\toption defaultroute '0'
\toption peerdns '0'
\tlist addresses '10.2.0.2/32'
\tlist addresses 'fd00:2::2/128'

config wireguard_wg_v6 'v6_peer0'
\toption public_key 'aGkmAm6PEDDjyZx/Lwc8AfwlVWuJOaKB6E5Hp+JqgVc='
\toption endpoint_host 'vpn.example.com'
\toption endpoint_port '51820'
\toption route_allowed_ips '0'
\tlist allowed_ips '0.0.0.0/0'
\tlist allowed_ips '::/0'

config interface 'wg_v4'
\toption proto 'wireguard'
\toption private_key 'aGkmAm6PEDDjyZx/Lwc8AfwlVWuJOaKB6E5Hp+JqgVc='
\toption disabled '0'
\toption defaultroute '0'
\toption peerdns '0'
\tlist addresses '10.3.0.2/32'

config wireguard_wg_v4 'v4_peer0'
\toption public_key 'aGkmAm6PEDDjyZx/Lwc8AfwlVWuJOaKB6E5Hp+JqgVc='
\toption endpoint_host 'v4vpn.example.com'
\toption endpoint_port '51820'
\toption route_allowed_ips '0'
\tlist allowed_ips '0.0.0.0/0'
",
        );
        std::fs::write(dir.join("network"), network).unwrap();

        // Flip lan DHCP to RA/dhcpv6 server (is_ipv6_enabled looks at 'lan').
        std::fs::write(
            dir.join("dhcp"),
            "\
config dhcp 'lan'
\toption interface 'lan'
\toption start '100'
\toption limit '150'
\toption leasetime '12h'
\toption ra 'server'
\toption dhcpv6 'server'

config dhcp 'guest'
\toption interface 'guest'
\toption start '100'
\toption limit '150'
\toption leasetime '12h'
\toption ra 'server'
\toption dhcpv6 'server'
",
        )
        .unwrap();
    }

    #[tokio::test]
    async fn test_rewrite_routing_emits_ipv6_when_vpn_supports_it() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs_with_ipv6_vpn(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wg_v6".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };

        set_config(ctx, &mut cfgs, &profile).unwrap();

        // prt6_guest: ::/0 via wg_v6, table 101
        let route6 = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("prt6_guest"))
            .expect("prt6_guest route6 should exist");
        let route6_data = route6.get::<NetworkRoute6>().unwrap();
        assert_eq!(route6_data.interface, "wg_v6");
        assert_eq!(route6_data.target, "::/0");
        assert_eq!(route6_data.table, Some(101));
        assert_eq!(route6_data.metric, Some(VPN_DEFAULT_ROUTE_METRIC));
        assert!(
            route6_data.kind.is_none(),
            "dev-wg route is not unreachable"
        );

        // prt6b_guest: the fail-closed fallback that backstops the dev-wg route
        // if the WG interface goes down (higher metric, loopback, unreachable).
        let fallback = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("prt6b_guest"))
            .expect("prt6b_guest fallback route should exist")
            .get::<NetworkRoute6>()
            .unwrap();
        assert_eq!(fallback.target, "::/0");
        assert_eq!(fallback.interface, "loopback");
        assert_eq!(fallback.kind.as_deref(), Some("unreachable"));
        assert_eq!(fallback.table, Some(101));
        assert_eq!(fallback.metric, Some(VPN_KILLSWITCH_METRIC));

        // prl6_guest: lookup main with suppress_prefixlength=0 — the cross-VLAN
        // escape rule that lets connected /64s be matched ahead of ::/0 dev VPN.
        let escape = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("prl6_guest"))
            .expect("prl6_guest rule6 should exist");
        let escape_data = escape.get::<NetworkRule6>().unwrap();
        assert_eq!(escape_data.in_iface.as_deref(), Some("guest"));
        assert_eq!(escape_data.lookup, Some(254));
        assert_eq!(escape_data.suppress_prefixlength, Some(0));
        assert_eq!(escape_data.priority, Some(150));

        // prr6_guest: the per-VLAN VPN rule
        let rule6 = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("prr6_guest"))
            .expect("prr6_guest rule6 should exist");
        let rule6_data = rule6.get::<NetworkRule6>().unwrap();
        assert_eq!(rule6_data.in_iface.as_deref(), Some("guest"));
        assert_eq!(rule6_data.lookup, Some(101));
        assert_eq!(rule6_data.priority, Some(200));
        assert!(rule6_data.suppress_prefixlength.is_none());

        // Phase 5a: dhcp.guest should have ra_default='1' so odhcpd announces
        // Router B as the IPv6 default — required when downstream has no PD.
        let dhcp_guest = cfgs["dhcp"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("guest"))
            .expect("dhcp 'guest' should exist")
            .get::<Dhcp>()
            .unwrap();
        assert_eq!(
            dhcp_guest.ra_default.as_deref(),
            Some("1"),
            "ra_default=1 required so odhcpd advertises default router"
        );

        // IPv6 SNAT (ULA → tunnel GUA) is handled by the dedicated vpn_<wg>
        // egress zone carrying masq6=1 (NAT66), so VPN-routed v6 traffic is
        // masqueraded to the tunnel address without touching wan6.
        let vpn_zone = cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| s.get::<FirewallZone>().ok())
            .find(|z| z.name == "vpn_wg_v6")
            .expect("vpn_wg_v6 zone should exist");
        assert_eq!(vpn_zone.masq, Some(true));
        assert_eq!(vpn_zone.masq6, Some(true));
    }

    #[tokio::test]
    async fn test_rewrite_routing_creates_dnat_return6_rule() {
        // A VPN-routed profile must get the global `dnat_return6` ip6 rule
        // (fwmark 0x80 -> main, priority 100) so that replies to inbound IPv6
        // port-forwards leave via wan6 instead of being captured by prr6_.
        // Created for every VPN-routed profile (the inbound problem exists even
        // for a v4-only VPN, since the device can still hold a wan6-PD GUA).
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs_with_ipv6_vpn(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wg_v6".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };
        set_config(ctx, &mut cfgs, &profile).unwrap();

        let rule6 = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("dnat_return6"))
            .expect("dnat_return6 rule6 should exist for a VPN-routed profile")
            .get::<NetworkRule6>()
            .unwrap();
        assert_eq!(
            rule6.lookup,
            Some(254),
            "dnat_return6 must look up the main table"
        );
        assert_eq!(rule6.mark.as_deref(), Some("0x80/0x80"));
        assert_eq!(
            rule6.priority,
            Some(100),
            "must beat prl6_ (150) and prr6_ (200)"
        );
        // It's a global, unconditional rule — not scoped to one interface/source.
        assert!(rule6.in_iface.is_none());
        assert!(rule6.src.is_none());

        // The v4 sibling is still there too.
        assert!(
            cfgs["network"]
                .sections
                .iter()
                .any(|s| s.name().as_deref() == Some("dnat_return")),
            "v4 dnat_return rule should still be created"
        );
    }

    #[tokio::test]
    async fn test_rewrite_routing_no_dnat_return6_for_wan_profile() {
        // A wan-routed profile takes the early return in rewrite_routing before
        // any DNAT-return rule is ensured, so a config with only wan profiles
        // never gains dnat_return6.
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs_with_ipv6_vpn(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wan".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };
        set_config(ctx, &mut cfgs, &profile).unwrap();

        assert!(
            !cfgs["network"]
                .sections
                .iter()
                .any(|s| s.name().as_deref() == Some("dnat_return6")),
            "wan-routed profile should not create dnat_return6"
        );
    }

    #[tokio::test]
    async fn test_rewrite_routing_killswitch_when_vpn_v4_only() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs_with_ipv6_vpn(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wg_v4".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };

        set_config(ctx, &mut cfgs, &profile).unwrap();

        // IPv4 routing should still be created
        assert!(
            cfgs["network"]
                .sections
                .iter()
                .any(|s| s.name().as_deref() == Some("prt_guest")),
            "IPv4 route should still exist for v4-only VPN"
        );

        // The v6 source rules ARE installed (kill switch is active whenever IPv6
        // is globally enabled), but there is NO `dev <wg>` v6 default route.
        for name in &["prl6_guest", "prr6_guest"] {
            assert!(
                cfgs["network"]
                    .sections
                    .iter()
                    .any(|s| s.name().as_deref() == Some(*name)),
                "{} should exist (v6 policy routing installed for fail-closed)",
                name
            );
        }
        assert!(
            !cfgs["network"]
                .sections
                .iter()
                .any(|s| s.name().as_deref() == Some("prt6_guest")),
            "prt6_guest (dev wg v6 default) must NOT exist for a v4-only VPN"
        );

        // The v6 kill switch: an `unreachable ::/0` in the per-VLAN table,
        // attached to loopback. This blocks IPv6 egress so the ISP's v6 can't
        // leak when the VPN can't carry v6.
        let ks = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("prt6b_guest"))
            .expect("prt6b_guest kill-switch route should exist")
            .get::<NetworkRoute6>()
            .unwrap();
        assert_eq!(ks.target, "::/0");
        assert_eq!(ks.interface, "loopback");
        assert_eq!(ks.kind.as_deref(), Some("unreachable"));
        assert_eq!(ks.table, Some(101));
        assert_eq!(ks.metric, Some(VPN_KILLSWITCH_METRIC));

        // dhcp.ra_default should NOT be set when the VPN is v4-only — RA/DHCPv6
        // stay disabled on the profile; the kill switch is the active backstop.
        let dhcp_guest = cfgs["dhcp"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("guest"))
            .and_then(|s| s.get::<Dhcp>().ok());
        if let Some(dhcp) = dhcp_guest {
            assert!(
                dhcp.ra_default.is_none(),
                "ra_default should not be set when VPN is v4-only"
            );
        }
    }

    #[tokio::test]
    async fn test_rewrite_routing_cleans_ipv6_on_wan_switch() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs_with_ipv6_vpn(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        // First: outbound = wg_v6 → IPv6 sections appear
        let profile_vpn = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wg_v6".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };
        set_config(ctx.clone(), &mut cfgs, &profile_vpn).unwrap();
        assert!(cfgs["network"]
            .sections
            .iter()
            .any(|s| s.name().as_deref() == Some("prt6_guest")));

        // Then: switch back to wan → IPv6 sections should be removed
        let profile_wan = Profile {
            outbound: "wan".into(),
            ..profile_vpn
        };
        set_config(ctx, &mut cfgs, &profile_wan).unwrap();

        for name in &["prt6_guest", "prl6_guest", "prr6_guest"] {
            assert!(
                !cfgs["network"]
                    .sections
                    .iter()
                    .any(|s| s.name().as_deref() == Some(*name)),
                "{} should be removed after switching to WAN",
                name
            );
        }

        // ra_default should be removed after switching to wan — odhcpd's
        // default mode 2 behavior resumes (announce only if wan6 has default).
        let dhcp_guest = cfgs["dhcp"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("guest"))
            .and_then(|s| s.get::<Dhcp>().ok())
            .expect("dhcp 'guest' should exist");
        assert!(
            dhcp_guest.ra_default.is_none(),
            "ra_default should be cleared when outbound is wan"
        );
    }

    #[tokio::test]
    async fn test_rewrite_routing_installs_v6_killswitch_even_when_globally_disabled() {
        // Even with IPv6 globally disabled (no ra=server on lan), a VPN-routed
        // profile still gets the v6 policy routing + unreachable kill switch, so
        // a client with a residual/static v6 address can't leak out wan6. This
        // mirrors the always-on v4 fallback (fail closed in all states).
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path()); // baseline: no ra=server on lan

        // Add a v6-capable WG interface but leave dhcp baseline
        let mut network = std::fs::read_to_string(dir.path().join("network")).unwrap();
        network.push_str(
            "\nconfig interface 'wg_v6'
\toption proto 'wireguard'
\toption private_key 'aGkmAm6PEDDjyZx/Lwc8AfwlVWuJOaKB6E5Hp+JqgVc='
\tlist addresses 'fd00:2::2/128'
",
        );
        std::fs::write(dir.path().join("network"), network).unwrap();
        let mut startwrt = std::fs::read_to_string(dir.path().join("startwrt")).unwrap();
        startwrt.push_str(
            "\nconfig vpn_client
\toption interface 'wg_v6'
\toption label 'V6 VPN'
\toption target 'Internet'
",
        );
        std::fs::write(dir.path().join("startwrt"), startwrt).unwrap();

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        let profile = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wg_v6".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };

        set_config(ctx, &mut cfgs, &profile).unwrap();

        // The v6 source rules and the unreachable kill switch are installed even
        // though global IPv6 is off — fail closed regardless of RA state.
        for name in &["prl6_guest", "prr6_guest", "prt6b_guest"] {
            assert!(
                cfgs["network"]
                    .sections
                    .iter()
                    .any(|s| s.name().as_deref() == Some(*name)),
                "{} should exist even when IPv6 is globally disabled (fail closed)",
                name
            );
        }
        // This VPN advertises a v6 address, so the dev-wg default is present too.
        assert!(
            cfgs["network"]
                .sections
                .iter()
                .any(|s| s.name().as_deref() == Some("prt6_guest")),
            "prt6_guest dev-wg route present for a v6-capable VPN"
        );
        // The kill switch is an unreachable route on loopback.
        let ks = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("prt6b_guest"))
            .unwrap()
            .get::<NetworkRoute6>()
            .unwrap();
        assert_eq!(ks.kind.as_deref(), Some("unreachable"));
        assert_eq!(ks.interface, "loopback");
    }

    #[tokio::test]
    async fn test_rewrite_routing_converts_to_killswitch_on_switch_to_v4_only_vpn() {
        // Switching outbound from a v6-capable VPN to a v4-only VPN must drop the
        // `dev <wg>` v6 default (prt6_) but KEEP the v6 source rules and convert
        // the per-VLAN default to the `unreachable` kill switch (prt6b_).
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs_with_ipv6_vpn(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        // First: outbound = wg_v6 → v6 sections appear.
        let profile_v6 = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wg_v6".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };
        set_config(ctx.clone(), &mut cfgs, &profile_v6).unwrap();
        assert!(cfgs["network"]
            .sections
            .iter()
            .any(|s| s.name().as_deref() == Some("prt6_guest")));

        // Then: switch outbound to v4-only wg_v4. v4 routing must persist; v6
        // sections must be cleaned up because outbound_supports_ipv6 gates off.
        let profile_v4 = Profile {
            outbound: "wg_v4".into(),
            ..profile_v6
        };
        set_config(ctx, &mut cfgs, &profile_v4).unwrap();

        assert!(
            cfgs["network"]
                .sections
                .iter()
                .any(|s| s.name().as_deref() == Some("prt_guest")),
            "v4 route should still exist after switching to v4-only VPN"
        );
        // The dev-wg v6 default is gone; the source rules and the kill-switch
        // fallback remain.
        assert!(
            !cfgs["network"]
                .sections
                .iter()
                .any(|s| s.name().as_deref() == Some("prt6_guest")),
            "prt6_guest (dev wg v6 default) should be removed after switching to v4-only VPN"
        );
        for name in &["prl6_guest", "prr6_guest", "prt6b_guest"] {
            assert!(
                cfgs["network"]
                    .sections
                    .iter()
                    .any(|s| s.name().as_deref() == Some(*name)),
                "{} should persist after switching to v4-only VPN",
                name
            );
        }
        let ks = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("prt6b_guest"))
            .unwrap()
            .get::<NetworkRoute6>()
            .unwrap();
        assert_eq!(ks.kind.as_deref(), Some("unreachable"));
        assert_eq!(ks.interface, "loopback");
    }

    #[tokio::test]
    async fn rewrite_dhcp_preserves_admin_lan_ra_on_v4_only_outbound() {
        // Regression: editing the LAN-owning (admin) profile onto a v4-only
        // VPN used to re-gate dhcp.lan.ra/dhcpv6 on the outbound, silently
        // disabling LAN IPv6 — and keeping it off, since is_ipv6_enabled reads
        // that very option. Non-admin profiles must still be gated.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("network"),
            "\
config interface 'lan'
\toption device 'br-lan'
\toption proto 'static'
\toption ipaddr '192.168.1.1'

config interface 'wg0'
\toption proto 'wireguard'
\toption private_key 'testkey'
\tlist addresses '10.69.119.218/32'
",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("dhcp"),
            "\
config dhcp 'lan'
\toption interface 'lan'
\toption start '100'
\toption limit '150'
\toption leasetime '12h'
\toption ra 'server'
\toption dhcpv6 'server'

config dhcp 'guest'
\toption interface 'guest'
\toption start '2'
\toption limit '198'
\toption leasetime '12h'
\toption ra 'server'
\toption dhcpv6 'server'
",
        )
        .unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, &["network", "dhcp"])
            .await
            .unwrap();

        let admin = Profile {
            id: ProfileId {
                fullname: "Admin".into(),
                interface: "lan".into(),
                vlan_tag: 1,
            },
            gateway_ip: Ipv4Addr::new(192, 168, 1, 1),
            outbound: "wg0".into(),
            lan_access: LanAccess::All,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: true,
            owns_lan: true,
        };
        rewrite_dhcp(&ctx, &mut cfgs, &admin).unwrap();

        let guest = Profile {
            id: ProfileId {
                fullname: "Guest".into(),
                interface: "guest".into(),
                vlan_tag: 101,
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wg0".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };
        rewrite_dhcp(&ctx, &mut cfgs, &guest).unwrap();

        let dhcp_of = |name: &str| -> Dhcp {
            cfgs["dhcp"]
                .sections
                .iter()
                .find(|s| s.name().as_deref() == Some(name))
                .unwrap()
                .get::<Dhcp>()
                .unwrap()
        };
        let lan = dhcp_of("lan");
        assert_eq!(
            lan.ra.as_deref(),
            Some("server"),
            "admin LAN RA is owned by lan::ipv6_set, not the outbound gate"
        );
        assert_eq!(lan.dhcpv6.as_deref(), Some("server"));
        // The rest of rewrite_dhcp still applies to the admin LAN.
        assert_eq!((lan.start, lan.limit), (2, 198));
        assert_eq!(lan.force, Some(true));
        let guest = dhcp_of("guest");
        assert_eq!(guest.force, Some(true));
        assert_eq!(
            guest.ra.as_deref(),
            Some("disabled"),
            "non-admin profiles are still gated on the outbound"
        );
        assert_eq!(guest.dhcpv6.as_deref(), Some("disabled"));
    }

    fn profile_with_tag(tag: Option<u16>) -> Profile<ProfileIdOpt> {
        Profile {
            id: ProfileIdOpt {
                fullname: Some("Third".into()),
                interface: None,
                vlan_tag: tag,
            },
            gateway_ip: Ipv4Addr::new(192, 168, 102, 1),
            outbound: "wan".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        }
    }

    #[tokio::test]
    async fn create_rejects_admin_tag_on_flat_bridge() {
        // Without VLAN filtering, Admin's VLAN has no bridge-vlan section;
        // its tag is still taken.
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        let network = std::fs::read_to_string(dir.path().join("network"))
            .unwrap()
            .replace(
                "config bridge-vlan\n\toption device 'br-lan'\n\toption vlan '99'\n\n",
                "",
            )
            .replace(
                "\toption device 'br-lan.99'\n",
                "\toption device 'br-lan'\n",
            );
        assert!(
            !network.contains("vlan '99'"),
            "fixture must drop Admin's bridge-vlan"
        );
        std::fs::write(dir.path().join("network"), network).unwrap();
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();

        let err = create_config(
            ctx.clone(),
            &mut cfgs,
            &profile_with_tag(Some(99)),
            Some("third".into()),
        )
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::DuplicateVlanTag);
    }

    #[tokio::test]
    async fn create_rejects_reserved_tags_and_accepts_the_last_usable_one() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();

        for tag in [0, 4095, u16::MAX] {
            let err = create_config(
                ctx.clone(),
                &mut cfgs,
                &profile_with_tag(Some(tag)),
                Some("third".into()),
            )
            .unwrap_err();
            assert_eq!(err.kind, ErrorKind::ReservedVlanTag, "tag {tag}");
        }
        let id = create_config(
            ctx.clone(),
            &mut cfgs,
            &profile_with_tag(Some(4094)),
            Some("third".into()),
        )
        .unwrap();
        assert_eq!(id.vlan_tag, 4094);
    }

    #[tokio::test]
    async fn create_tags_trunk_ports_into_the_new_vlan() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        // eth0 is a trunk (tagged everywhere), eth1 an ordinary Admin port.
        let network = std::fs::read_to_string(dir.path().join("network"))
            .unwrap()
            .replace(
                "\toption vlan '99'\n",
                "\toption vlan '99'\n\tlist ports 'eth0:t'\n\tlist ports 'eth1:u*'\n",
            )
            .replace(
                "\toption vlan '101'\n",
                "\toption vlan '101'\n\tlist ports 'eth0:t'\n",
            );
        std::fs::write(dir.path().join("network"), network).unwrap();
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();

        let third = Profile {
            id: ProfileIdOpt {
                fullname: Some("Third".into()),
                interface: None,
                vlan_tag: None,
            },
            gateway_ip: Ipv4Addr::new(192, 168, 102, 1),
            outbound: "wan".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };
        let third_id = create_config(ctx.clone(), &mut cfgs, &third, Some("third".into())).unwrap();

        let mut members = None;
        for section in &cfgs["network"].sections {
            if let Ok(vlan) = section.get::<NetworkBridgeVlan>() {
                if vlan.vlan == third_id.vlan_tag {
                    members = Some(
                        vlan.ports
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>(),
                    );
                }
            }
        }
        assert_eq!(members.unwrap(), vec!["eth0:t".to_string()]);
    }

    #[tokio::test]
    async fn create_tags_a_trunk_untagged_in_a_vlan_of_no_profile() {
        // VLAN 4000 belongs to no profile. eth0 sends it untagged and is still
        // a trunk, so the new profile's VLAN reaches it tagged.
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        let mut network = std::fs::read_to_string(dir.path().join("network"))
            .unwrap()
            .replace(
                "\toption vlan '99'\n",
                "\toption vlan '99'\n\tlist ports 'eth0:t'\n\tlist ports 'eth1:u*'\n",
            )
            .replace(
                "\toption vlan '101'\n",
                "\toption vlan '101'\n\tlist ports 'eth0:t'\n",
            );
        network.push_str(
            "\nconfig bridge-vlan\n\toption device 'br-lan'\n\toption vlan '4000'\n\tlist ports 'eth0:u*'\n",
        );
        std::fs::write(dir.path().join("network"), network).unwrap();
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();

        let third_id = create_config(
            ctx.clone(),
            &mut cfgs,
            &profile_with_tag(None),
            Some("third".into()),
        )
        .unwrap();

        let members = cfgs["network"]
            .sections
            .iter()
            .filter_map(|s| s.get::<NetworkBridgeVlan>().ok())
            .find(|v| v.vlan == third_id.vlan_tag)
            .map(|v| v.ports.iter().map(ToString::to_string).collect::<Vec<_>>());
        assert_eq!(members.unwrap(), vec!["eth0:t".to_string()]);
    }

    #[tokio::test]
    async fn lan_access_all_reaches_new_profiles_but_not_unmanaged_zones() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();

        cfgs["network"]
            .append(
                &NetworkInterface {
                    device: "br-lan.20".into(),
                    proto: InterfaceProto::STATIC,
                    ipaddr: Some(Ipv4Addr::new(192, 168, 20, 1).into()),
                    ..Default::default()
                },
                Some("office"),
            )
            .unwrap();
        cfgs["firewall"]
            .append(
                &FirewallZone {
                    name: "office".into(),
                    network: vec!["office".into()],
                    ..Default::default()
                },
                None,
            )
            .unwrap();

        let guest_all = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wan".into(),
            lan_access: LanAccess::All,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };
        set_config(ctx.clone(), &mut cfgs, &guest_all).unwrap();

        let third = Profile {
            id: ProfileIdOpt {
                fullname: Some("Third".into()),
                interface: None,
                vlan_tag: None,
            },
            gateway_ip: Ipv4Addr::new(192, 168, 102, 1),
            outbound: "wan".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };
        let third_id = create_config(ctx.clone(), &mut cfgs, &third, Some("third".into())).unwrap();

        let got = get_config(
            ctx.clone(),
            &cfgs,
            ProfileIdOpt {
                fullname: None,
                interface: Some("guest".into()),
                vlan_tag: None,
            },
        )
        .unwrap();
        assert!(got.access_to_new_profiles);
        assert!(
            matches!(got.lan_access, LanAccess::All),
            "an All profile must still read as All after another profile is created"
        );

        let third_zone = find_zone_for_interface(&cfgs["firewall"], &third_id.interface);
        let mut guest_reaches_third = false;
        cfgs["firewall"]
            .each::<FirewallForwarding, Error>(|_, FirewallForwarding { src, dest }| {
                if src == "vlan_guest" {
                    assert_ne!(dest, "office");
                    if dest == third_zone {
                        guest_reaches_third = true;
                    }
                }
            })
            .unwrap();
        assert!(guest_reaches_third);
    }

    #[tokio::test]
    async fn same_profile_ignores_stale_access_to_new_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();

        let guest_isolated = Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: "wan".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };
        set_config(ctx.clone(), &mut cfgs, &guest_isolated).unwrap();
        for section in &mut cfgs["startwrt"].sections {
            if let Some(mut stored) = section.get_typed::<UciProfile>().unwrap() {
                if stored.interface == "guest" {
                    stored.access_to_new_profiles = true;
                    section.set(&stored).unwrap();
                }
            }
        }

        let third = Profile {
            id: ProfileIdOpt {
                fullname: Some("Third".into()),
                interface: None,
                vlan_tag: None,
            },
            gateway_ip: Ipv4Addr::new(192, 168, 102, 1),
            outbound: "wan".into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        };
        let third_id = create_config(ctx.clone(), &mut cfgs, &third, Some("third".into())).unwrap();

        let got = get_config(
            ctx.clone(),
            &cfgs,
            ProfileIdOpt {
                fullname: None,
                interface: Some("guest".into()),
                vlan_tag: None,
            },
        )
        .unwrap();
        assert!(!got.access_to_new_profiles);
        assert!(
            matches!(got.lan_access, LanAccess::SameProfile),
            "a Same profile stays isolated after another profile is created"
        );

        let third_zone = find_zone_for_interface(&cfgs["firewall"], &third_id.interface);
        cfgs["firewall"]
            .each::<FirewallForwarding, Error>(|_, FirewallForwarding { src, dest }| {
                assert!(
                    !(src == "vlan_guest" && dest == third_zone),
                    "isolated profile must not reach the new profile"
                );
            })
            .unwrap();
    }

    fn stored_profile(cfgs: &Configs, interface: &str) -> UciProfile {
        let mut found = None;
        cfgs["startwrt"]
            .each::<UciProfile, Error>(|_, profile| {
                if profile.interface == interface {
                    found = Some(profile);
                }
            })
            .unwrap();
        found.unwrap()
    }

    fn forwardings(cfgs: &Configs) -> Vec<(String, String)> {
        let mut found = Vec::new();
        cfgs["firewall"]
            .each::<FirewallForwarding, Error>(|_, FirewallForwarding { src, dest }| {
                found.push((src, dest));
            })
            .unwrap();
        found
    }

    fn third_profile() -> Profile<ProfileIdOpt> {
        Profile {
            id: ProfileIdOpt {
                fullname: Some("Third".into()),
                interface: None,
                vlan_tag: None,
            },
            gateway_ip: Ipv4Addr::new(192, 168, 102, 1),
            ..guest_profile(LanAccess::SameProfile)
        }
    }

    #[tokio::test]
    async fn full_whitelist_with_new_profiles_reads_back_as_whitelist() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();

        let mut guest = guest_profile(LanAccess::OtherProfiles(BTreeSet::from([ProfileIdOpt {
            fullname: None,
            interface: Some("lan".into()),
            vlan_tag: None,
        }])));
        guest.access_to_new_profiles = true;
        set_config(ctx.clone(), &mut cfgs, &guest).unwrap();

        let stored = stored_profile(&cfgs, "guest");
        assert_eq!(stored.lan_access, Some(LanAccessMode::Whitelist));
        assert_eq!(stored.lan_access_list, vec!["lan".to_string()]);
        let got = get_config(ctx.clone(), &cfgs, guest.id.clone()).unwrap();
        assert!(matches!(got.lan_access, LanAccess::OtherProfiles(_)));
        assert!(got.access_to_new_profiles);
    }

    #[tokio::test]
    async fn empty_whitelist_with_new_profiles_gains_the_next_profile() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();

        let mut guest = guest_profile(LanAccess::OtherProfiles(BTreeSet::new()));
        guest.access_to_new_profiles = true;
        set_config(ctx.clone(), &mut cfgs, &guest).unwrap();
        let got = get_config(ctx.clone(), &cfgs, guest.id.clone()).unwrap();
        assert!(matches!(&got.lan_access, LanAccess::OtherProfiles(ids) if ids.is_empty()));
        assert!(got.access_to_new_profiles);

        let third_id = create_config(
            ctx.clone(),
            &mut cfgs,
            &third_profile(),
            Some("third".into()),
        )
        .unwrap();

        let got = get_config(ctx.clone(), &cfgs, guest.id.clone()).unwrap();
        assert!(
            matches!(&got.lan_access, LanAccess::OtherProfiles(ids) if ids.len() == 1 && ids.contains(&third_id))
        );
        let third_zone = find_zone_for_interface(&cfgs["firewall"], &third_id.interface);
        assert!(forwardings(&cfgs).contains(&("vlan_guest".to_string(), third_zone)));
    }

    #[tokio::test]
    async fn deleting_a_whitelisted_profile_prunes_the_whitelist() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();

        let third_id = create_config(
            ctx.clone(),
            &mut cfgs,
            &third_profile(),
            Some("third".into()),
        )
        .unwrap();
        let third = ProfileIdOpt::from(third_id);
        let guest = guest_profile(LanAccess::OtherProfiles(BTreeSet::from([third.clone()])));
        set_config(ctx.clone(), &mut cfgs, &guest).unwrap();
        delete_config(ctx.clone(), &mut cfgs, &third).unwrap();

        let stored = stored_profile(&cfgs, "guest");
        assert!(stored.lan_access_list.is_empty());
        assert_eq!(stored.lan_access, Some(LanAccessMode::SameProfile));
        let got = get_config(ctx.clone(), &cfgs, guest.id.clone()).unwrap();
        assert!(matches!(got.lan_access, LanAccess::SameProfile));
    }

    #[tokio::test]
    async fn deleting_a_whitelisted_profile_keeps_an_empty_whitelist_with_new_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();

        let third_id = create_config(
            ctx.clone(),
            &mut cfgs,
            &third_profile(),
            Some("third".into()),
        )
        .unwrap();
        let third = ProfileIdOpt::from(third_id);
        let mut guest = guest_profile(LanAccess::OtherProfiles(BTreeSet::from([third.clone()])));
        guest.access_to_new_profiles = true;
        set_config(ctx.clone(), &mut cfgs, &guest).unwrap();
        delete_config(ctx.clone(), &mut cfgs, &third).unwrap();

        let got = get_config(ctx.clone(), &cfgs, guest.id.clone()).unwrap();
        assert!(matches!(&got.lan_access, LanAccess::OtherProfiles(ids) if ids.is_empty()));
        assert!(got.access_to_new_profiles);
    }

    #[tokio::test]
    async fn migration_stores_the_inferred_mode_without_touching_the_firewall() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, &["startwrt", "firewall"])
            .await
            .unwrap();
        cfgs["firewall"]
            .append(
                &FirewallForwarding {
                    src: "lan".into(),
                    dest: "vlan_guest".into(),
                },
                None,
            )
            .unwrap();
        let before = forwardings(&cfgs);

        assert!(migrate_lan_access_mode(ctx.clone(), &mut cfgs).unwrap());

        assert_eq!(forwardings(&cfgs), before);
        let admin = stored_profile(&cfgs, "lan");
        assert_eq!(admin.lan_access, Some(LanAccessMode::All));
        assert!(admin.access_to_new_profiles);
        let guest = stored_profile(&cfgs, "guest");
        assert_eq!(guest.lan_access, Some(LanAccessMode::SameProfile));
        assert!(!guest.access_to_new_profiles);
        assert!(!migrate_lan_access_mode(ctx.clone(), &mut cfgs).unwrap());
    }

    #[test]
    fn lan_access_mode_round_trips_its_stored_strings() {
        for (mode, stored) in [
            (LanAccessMode::All, "all"),
            (LanAccessMode::SameProfile, "same_profile"),
            (LanAccessMode::Whitelist, "whitelist"),
        ] {
            assert_eq!(mode.to_string(), stored);
            assert_eq!(stored.parse::<LanAccessMode>().unwrap(), mode);
        }
        let unknown = "bogus".parse::<LanAccessMode>().unwrap();
        assert_eq!(unknown, LanAccessMode::Unknown("bogus".into()));
        assert_eq!(unknown.to_string(), "bogus");
    }

    // === Interface id allocation ===

    #[tokio::test]
    async fn whitelist_of_every_profile_keeps_new_profiles_out() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();

        let mut guest = guest_profile(LanAccess::OtherProfiles(BTreeSet::from([ProfileIdOpt {
            fullname: None,
            interface: Some("lan".into()),
            vlan_tag: None,
        }])));
        guest.access_to_new_profiles = false;
        set_config(ctx.clone(), &mut cfgs, &guest).unwrap();
        let got = get_config(ctx.clone(), &cfgs, guest.id.clone()).unwrap();
        assert!(matches!(got.lan_access, LanAccess::OtherProfiles(_)));
        assert!(!got.access_to_new_profiles);

        let third = Profile {
            id: ProfileIdOpt {
                fullname: Some("Third".into()),
                interface: None,
                vlan_tag: None,
            },
            gateway_ip: Ipv4Addr::new(192, 168, 102, 1),
            ..guest_profile(LanAccess::SameProfile)
        };
        let third_id = create_config(ctx.clone(), &mut cfgs, &third, Some("third".into())).unwrap();
        let third_zone = find_zone_for_interface(&cfgs["firewall"], &third_id.interface);
        cfgs["firewall"]
            .each::<FirewallForwarding, Error>(|_, FirewallForwarding { src, dest }| {
                assert!(!(src == "vlan_guest" && dest == third_zone));
            })
            .unwrap();
    }

    #[tokio::test]
    async fn sole_profile_with_access_to_new_profiles_reaches_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();
        delete_config(
            ctx.clone(),
            &mut cfgs,
            &ProfileIdOpt {
                fullname: None,
                interface: Some("guest".into()),
                vlan_tag: None,
            },
        )
        .unwrap();
        let admin = ProfileIdOpt {
            fullname: None,
            interface: Some("lan".into()),
            vlan_tag: None,
        };
        let got = get_config(ctx.clone(), &cfgs, admin.clone()).unwrap();
        assert!(matches!(got.lan_access, LanAccess::All));
        assert!(got.access_to_new_profiles);

        let second = Profile {
            id: ProfileIdOpt {
                fullname: Some("Second".into()),
                interface: None,
                vlan_tag: None,
            },
            gateway_ip: Ipv4Addr::new(192, 168, 102, 1),
            ..guest_profile(LanAccess::SameProfile)
        };
        let second_id =
            create_config(ctx.clone(), &mut cfgs, &second, Some("second".into())).unwrap();
        let second_zone = find_zone_for_interface(&cfgs["firewall"], &second_id.interface);
        let admin_zone = find_zone_for_interface(&cfgs["firewall"], "lan");
        let mut admin_reaches_second = false;
        cfgs["firewall"]
            .each::<FirewallForwarding, Error>(|_, FirewallForwarding { src, dest }| {
                if src == admin_zone && dest == second_zone {
                    admin_reaches_second = true;
                }
            })
            .unwrap();
        assert!(admin_reaches_second);
    }

    #[tokio::test]
    async fn test_allocate_is_random_and_well_formed() {
        let ctx = TestContext(PathBuf::from(".")); // non-effectful: no `ip link` calls
        let taken = BTreeSet::new();
        let name = allocate_interface_name(&ctx, &taken).await.unwrap();
        // INTERFACE_NAME_LIMIT lowercase letters, valid UCI section name.
        assert_eq!(name.len(), INTERFACE_NAME_LIMIT);
        assert!(name.chars().all(|c| c.is_ascii_lowercase()));
    }

    #[tokio::test]
    async fn test_allocate_avoids_taken_names() {
        let ctx = TestContext(PathBuf::from("."));
        // A random draw could collide with a reserved id (e.g. another profile's
        // id, or `lan`/`wan`); the allocator must retry until it finds a free one.
        let taken = BTreeSet::from(["wan".to_string(), "lan".to_string()]);
        let name = allocate_interface_name(&ctx, &taken).await.unwrap();
        assert!(!taken.contains(&name));
    }

    #[tokio::test]
    async fn test_reserved_interface_names_collects_network_and_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        let reserved = reserved_interface_names(&cfgs);
        // From network interface sections and startwrt profiles.
        assert!(reserved.contains("lan"));
        assert!(reserved.contains("guest"));
    }

    fn guest_via(outbound: &str, dns_override: Vec<dns::DnsServer>) -> Profile<ProfileIdOpt> {
        Profile {
            id: ProfileIdOpt {
                fullname: Some("Guest".into()),
                interface: Some("guest".into()),
                vlan_tag: Some(101),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 101, 1),
            outbound: outbound.into(),
            lan_access: LanAccess::SameProfile,
            wan_access: WanAccess::All,
            dns_override,
            dns_source: String::new(),
            access_to_new_profiles: false,
            owns_lan: false,
        }
    }

    fn append(dir: &std::path::Path, config: &str, text: &str) {
        let mut contents = std::fs::read_to_string(dir.join(config)).unwrap();
        contents.push_str(text);
        std::fs::write(dir.join(config), contents).unwrap();
    }

    fn plain(address: &str) -> dns::DnsServer {
        dns::DnsServer {
            address: address.into(),
            ssl: false,
        }
    }

    fn guest_dnsmasq_servers(cfgs: &Configs) -> Option<Vec<String>> {
        cfgs["dhcp"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("dns_guest"))
            .map(|s| s.get::<ProfileDnsmasq>().unwrap().server)
    }

    fn guest_redirected(cfgs: &Configs) -> bool {
        cfgs["firewall"].sections.iter().any(|s| {
            s.get::<FirewallRedirect>()
                .is_ok_and(|r| r.name == "DNS-Override-Guest")
        })
    }

    fn guest_group(cfgs: &Configs) -> Option<dns::SmartDnsGroup> {
        dns::collect_smartdns_groups(cfgs)
            .into_iter()
            .find(|g| g.name == "profile_guest")
    }

    #[tokio::test]
    async fn test_vpn_profile_without_any_dns_uses_fallback_through_tunnel() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs_with_ipv6_vpn(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();
        set_config(ctx.clone(), &mut cfgs, &guest_via("wg_v4", Vec::new())).unwrap();

        assert!(guest_redirected(&cfgs));
        let servers = guest_dnsmasq_servers(&cfgs).expect("per-profile dnsmasq");
        assert!(servers.contains(&format!("127.0.0.1#{}", dns::smartdns_port_for_vlan(101))));
        let group = guest_group(&cfgs).expect("profile SmartDNS group");
        assert_eq!(group.interface.as_deref(), Some("wg_v4"));
        assert_eq!(group.servers, dns::fallback_dns_servers());
        let guest = get_config(ctx, &cfgs, guest_via("wg_v4", Vec::new()).id).unwrap();
        assert_eq!(guest.dns_source, "fallback");
    }

    #[tokio::test]
    async fn test_vpn_profile_uses_vpn_dns_through_interface() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs_with_ipv6_vpn(dir.path());
        let network = std::fs::read_to_string(dir.path().join("network")).unwrap();
        std::fs::write(
            dir.path().join("network"),
            network.replace(
                "\tlist addresses '10.3.0.2/32'\n",
                "\tlist addresses '10.3.0.2/32'\n\tlist dns '10.3.0.1'\n",
            ),
        )
        .unwrap();

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();
        set_config(ctx.clone(), &mut cfgs, &guest_via("wg_v4", Vec::new())).unwrap();

        let servers = guest_dnsmasq_servers(&cfgs).expect("per-profile dnsmasq");
        assert!(servers.contains(&"10.3.0.1@wg_v4".to_string()));
        assert!(guest_redirected(&cfgs));
        assert!(guest_group(&cfgs).is_none());
        let guest = get_config(ctx, &cfgs, guest_via("wg_v4", Vec::new()).id).unwrap();
        assert_eq!(guest.dns_source, "vpn");
    }

    #[tokio::test]
    async fn test_vpn_profile_custom_dns_resolves_through_tunnel() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs_with_ipv6_vpn(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();
        let profile = guest_via("wg_v4", vec![plain("1.1.1.1")]);
        set_config(ctx.clone(), &mut cfgs, &profile).unwrap();

        let servers = guest_dnsmasq_servers(&cfgs).expect("per-profile dnsmasq");
        assert!(servers.contains(&format!("127.0.0.1#{}", dns::smartdns_port_for_vlan(101))));
        let group = guest_group(&cfgs).expect("profile SmartDNS group");
        assert_eq!(group.interface.as_deref(), Some("wg_v4"));
        assert_eq!(group.servers, vec![plain("1.1.1.1")]);
    }

    #[tokio::test]
    async fn test_wan_profile_custom_dns_is_not_bound() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs_with_ipv6_vpn(dir.path());

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();
        set_config(ctx, &mut cfgs, &guest_via("wan", vec![plain("1.1.1.1")])).unwrap();

        assert_eq!(guest_group(&cfgs).expect("profile group").interface, None);
    }

    #[tokio::test]
    async fn test_heal_dns_forwarding_repairs_saved_vpn_system_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs_with_ipv6_vpn(dir.path());
        append(
            dir.path(),
            "startwrt",
            "\nconfig system_dns system_dns\n\tlist servers '{\"address\":\"9.9.9.9\",\"ssl\":true}'\n",
        );

        {
            let arena = Arena::new();
            let mut cfgs = parse_all(
                ctx.uci_root(),
                &arena,
                &["startwrt", "network", "firewall", "dhcp"],
            )
            .await
            .unwrap();
            set_config(ctx.clone(), &mut cfgs, &guest_via("wg_v4", Vec::new())).unwrap();
            cfgs["dhcp"]
                .sections
                .retain(|s| s.name().as_deref() != Some("dns_guest"));
            for section in &mut cfgs["dhcp"].sections {
                section.lines.retain(|line| {
                    !matches!(line, Line::List { list, item, .. }
                        if list.as_str() == "notinterface" && item.as_str() == "guest")
                });
            }
            assert!(guest_redirected(&cfgs));
            assert!(guest_dnsmasq_servers(&cfgs).is_none());
            dump_all(ctx.uci_root(), cfgs).await.unwrap();
        }

        heal_dns_forwarding(ctx.clone()).await.unwrap();
        let arena = Arena::new();
        let cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();
        assert!(guest_redirected(&cfgs));
        assert!(guest_dnsmasq_servers(&cfgs)
            .expect("startup installs the tunnel-bound system fallback")
            .contains(&"127.0.0.1#5401".to_string()));
        assert_eq!(
            guest_group(&cfgs).unwrap().interface.as_deref(),
            Some("wg_v4")
        );

        let modified = ["dhcp", "firewall", "network", "startwrt"].map(|name| {
            std::fs::metadata(dir.path().join(name))
                .unwrap()
                .modified()
                .unwrap()
        });
        heal_dns_forwarding(ctx).await.unwrap();
        assert_eq!(
            modified,
            ["dhcp", "firewall", "network", "startwrt"].map(|name| {
                std::fs::metadata(dir.path().join(name))
                    .unwrap()
                    .modified()
                    .unwrap()
            })
        );
    }

    #[tokio::test]
    async fn test_heal_dns_forwarding_ignores_reordered_sections() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs_with_ipv6_vpn(dir.path());
        append(
            dir.path(),
            "startwrt",
            "\nconfig system_dns system_dns\n\tlist servers '{\"address\":\"9.9.9.9\",\"ssl\":true}'\n",
        );
        {
            let arena = Arena::new();
            let mut cfgs = parse_all(
                ctx.uci_root(),
                &arena,
                &["startwrt", "network", "firewall", "dhcp"],
            )
            .await
            .unwrap();
            set_config(ctx.clone(), &mut cfgs, &guest_via("wg_v4", Vec::new())).unwrap();
            dump_all(ctx.uci_root(), cfgs).await.unwrap();
        }
        heal_dns_forwarding(ctx.clone()).await.unwrap();
        append(
            dir.path(),
            "firewall",
            "\nconfig rule 'startwrt_remote_443_ipv4_10'\n\toption src 'wan'\n\toption dest_port '443'\n\toption target 'ACCEPT'\n",
        );

        let snapshot = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
        let before = ["dhcp", "firewall"].map(snapshot);
        heal_dns_forwarding(ctx).await.unwrap();
        assert_eq!(before, ["dhcp", "firewall"].map(snapshot));
    }

    #[tokio::test]
    async fn test_vpn_profile_without_vpn_dns_uses_system_dns_through_tunnel() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs_with_ipv6_vpn(dir.path());
        append(
            dir.path(),
            "startwrt",
            "\nconfig system_dns system_dns\n\tlist servers '{\"address\":\"9.9.9.9\",\"ssl\":true}'\n",
        );

        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();
        set_config(ctx.clone(), &mut cfgs, &guest_via("wg_v4", Vec::new())).unwrap();

        // The redirect is installed, so the instance must have an upstream.
        assert!(guest_redirected(&cfgs));
        let servers = guest_dnsmasq_servers(&cfgs).expect("per-profile dnsmasq");
        assert!(servers.contains(&format!("127.0.0.1#{}", dns::smartdns_port_for_vlan(101))));
        assert!(!servers.contains(&format!("127.0.0.1#{}", dns::SMARTDNS_SYSTEM_PORT)));
        let group = guest_group(&cfgs).expect("profile SmartDNS group");
        assert_eq!(group.interface.as_deref(), Some("wg_v4"));
        assert_eq!(
            group.servers,
            vec![dns::DnsServer {
                address: "9.9.9.9".into(),
                ssl: true
            }]
        );
        let guest = get_config(ctx, &cfgs, guest_via("wg_v4", Vec::new()).id).unwrap();
        assert_eq!(guest.dns_source, "system");
    }

    const LUCI_IOT_ZONE: &str = "
config zone
\toption name 'iot'
\tlist network 'iot'
\toption input 'REJECT'
\toption output 'ACCEPT'
\toption forward 'REJECT'
";

    const LUCI_IOT_RULE: &str = "
config rule
\toption name 'Allow-NAS-to-printer'
\toption src 'lan'
\toption dest 'iot'
\toption dest_ip '192.168.30.20'
\toption target 'ACCEPT'
";

    const LUCI_IOT_FORWARDING: &str = "
config forwarding
\toption src 'lan'
\toption dest 'iot'
";

    fn admin_profile(wan_access: WanAccess) -> Profile<ProfileIdOpt> {
        Profile {
            id: ProfileIdOpt {
                fullname: Some("Admin".into()),
                interface: Some("lan".into()),
                vlan_tag: Some(99),
            },
            gateway_ip: Ipv4Addr::new(192, 168, 1, 1),
            owns_lan: true,
            ..guest_profile_with_wan(LanAccess::SameProfile, wan_access)
        }
    }

    fn whitelisted_guest(destinations: &[&str]) -> Profile<ProfileIdOpt> {
        guest_profile_with_wan(
            LanAccess::SameProfile,
            WanAccess::Whitelist(destinations.iter().map(|d| d.to_string()).collect()),
        )
    }

    fn rule_names(cfgs: &Configs) -> Vec<Option<String>> {
        cfgs["firewall"]
            .sections
            .iter()
            .filter(|s| s.ty() == FirewallRule::TY)
            .map(|s| s.name().map(|n| n.into_owned()))
            .collect()
    }

    fn named_section<'c, 'a>(cfgs: &'c mut Configs<'a>, name: &str) -> &'c mut Section<'a> {
        cfgs["firewall"]
            .sections
            .iter_mut()
            .find(|s| s.name().as_deref() == Some(name))
            .unwrap_or_else(|| panic!("missing firewall section {name}"))
    }

    #[derive(Debug, TypedSection, Default)]
    #[uci(ty = "rule")]
    struct RuleLog {
        log: Option<String>,
    }

    #[tokio::test]
    async fn readdressing_the_admin_profile_moves_the_router_lan_record() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        append(
            dir.path(),
            "dhcp",
            "\nconfig domain 'startwrt_router_lan'\n\toption name 'router.lan'\n\toption ip '192.168.1.1'\n",
        );
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        let moved = Profile {
            gateway_ip: Ipv4Addr::new(192, 168, 7, 1),
            ..admin_profile(WanAccess::None)
        };
        set_config(ctx.clone(), &mut cfgs, &moved).unwrap();

        let dhcp = cfgs["dhcp"].dump_str();
        assert!(dhcp.contains("option ip '192.168.7.1'"), "{dhcp}");
        assert!(!dhcp.contains("option ip '192.168.1.1'"), "{dhcp}");
    }

    #[tokio::test]
    async fn profile_save_keeps_sections_added_in_luci() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        append(
            dir.path(),
            "firewall",
            &format!("{LUCI_IOT_ZONE}{LUCI_IOT_RULE}{LUCI_IOT_FORWARDING}"),
        );
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        set_config(ctx.clone(), &mut cfgs, &admin_profile(WanAccess::None)).unwrap();
        set_config(ctx.clone(), &mut cfgs, &whitelisted_guest(&["1.1.1.1/32"])).unwrap();

        let firewall = cfgs["firewall"].dump_str();
        assert!(firewall.contains(LUCI_IOT_RULE), "{firewall}");
        assert!(firewall.contains(LUCI_IOT_FORWARDING), "{firewall}");
        let forwardings = forwardings(&cfgs);
        assert!(!forwardings.contains(&("lan".into(), "wan".into())));
        assert!(forwardings.contains(&("vlan_guest".into(), "wan".into())));
    }

    #[tokio::test]
    async fn profile_save_updates_its_own_sections_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();
        let two = whitelisted_guest(&["1.1.1.1/32", "8.8.8.8/32"]);
        set_config(ctx.clone(), &mut cfgs, &two).unwrap();
        cfgs["firewall"]
            .append(
                &FirewallRule {
                    name: "Allow-Guest-Printer".into(),
                    src: "vlan_guest".into(),
                    dest: Some("lan".into()),
                    dest_ip: Some("192.168.1.20".into()),
                    target: FirewallTarget::ACCEPT,
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        named_section(&mut cfgs, "profile_guest_wan_reject")
            .set(&RuleLog {
                log: Some("1".into()),
            })
            .unwrap();

        let before = cfgs["firewall"].dump_str();
        set_config(ctx.clone(), &mut cfgs, &two).unwrap();
        assert_eq!(cfgs["firewall"].dump_str(), before);

        set_config(
            ctx.clone(),
            &mut cfgs,
            &whitelisted_guest(&["1.1.1.1/32", "8.8.8.8/32", "9.9.9.9/32"]),
        )
        .unwrap();
        let names = rule_names(&cfgs);
        assert_eq!(
            names[names.len() - 5..],
            [
                Some("profile_guest_wan_allow_0".into()),
                Some("profile_guest_wan_allow_1".into()),
                Some("profile_guest_wan_allow_2".into()),
                Some("profile_guest_wan_reject".into()),
                None,
            ]
        );
        let reject = named_section(&mut cfgs, "profile_guest_wan_reject");
        assert_eq!(reject.get::<RuleLog>().unwrap().log.as_deref(), Some("1"));
        assert_eq!(
            reject.get::<FirewallRule>().unwrap().target,
            FirewallTarget::REJECT
        );
    }

    #[tokio::test]
    async fn profile_save_restores_the_order_of_its_rules() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();
        let profile = whitelisted_guest(&["1.1.1.1/32"]);
        set_config(ctx.clone(), &mut cfgs, &profile).unwrap();
        let sections = &mut cfgs["firewall"].sections;
        let reject = sections
            .iter()
            .position(|s| s.name().as_deref() == Some("profile_guest_wan_reject"))
            .unwrap();
        let reject = sections.remove(reject);
        let allow = sections
            .iter()
            .position(|s| s.name().as_deref() == Some("profile_guest_wan_allow_0"))
            .unwrap();
        sections.insert(allow, reject);

        set_config(ctx.clone(), &mut cfgs, &profile).unwrap();
        let names = rule_names(&cfgs);
        assert_eq!(
            names[names.len() - 2..],
            [
                Some("profile_guest_wan_allow_0".into()),
                Some("profile_guest_wan_reject".into()),
            ]
        );
    }

    const LEGACY_FIREWALL: &str = "\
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

config zone
\toption name 'vlan_guest'
\tlist network 'guest'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config rule
\toption name 'Allow-DHCP-DNS-Admin'
\toption src 'lan'
\toption dest_port '53 67 68'
\tlist proto 'tcp'
\tlist proto 'udp'
\tlist proto 'icmp'
\toption target 'ACCEPT'

config forwarding
\toption src 'lan'
\toption dest 'wan'

config forwarding
\toption src 'lan'
\toption dest 'vlan_guest'

config forwarding
\toption src 'vlan_guest'
\toption dest 'wan'

config forwarding
\toption src 'vlan_guest'
\toption dest 'vpn_wg_old'

config rule
\toption name 'Allow-DHCP-DNS-Guest'
\toption src 'vlan_guest'
\toption dest_port '53 67 68'
\tlist proto 'tcp'
\tlist proto 'udp'
\tlist proto 'icmp'
\toption target 'ACCEPT'

config redirect
\toption name 'DNS-Override-Guest'
\toption src 'vlan_guest'
\tlist proto 'tcp'
\tlist proto 'udp'
\toption src_dport '53'
\toption dest_ip '192.168.101.1'
\toption dest_port '53'
\toption target 'DNAT'

config rule
\toption name 'WAN-WL-Guest-1.1.1.1/32'
\toption src 'vlan_guest'
\toption dest 'wan'
\toption dest_ip '1.1.1.1/32'
\tlist proto 'all'
\toption target 'ACCEPT'

config rule
\toption name 'WAN-WL-Guest-8.8.8.8/32'
\toption src 'vlan_guest'
\toption dest 'wan'
\toption dest_ip '8.8.8.8/32'
\tlist proto 'all'
\toption target 'ACCEPT'

config rule
\toption name 'WAN-WL-Guest-reject'
\toption src 'vlan_guest'
\toption dest 'wan'
\tlist proto 'all'
\toption target 'REJECT'

config rule 'sched_guest'
\toption name 'WAN-Schedule-guest'
\toption src 'vlan_guest'
\toption dest 'wan'
\toption target 'REJECT'
";

    fn section_names(cfgs: &Configs) -> Vec<Option<String>> {
        cfgs["firewall"]
            .sections
            .iter()
            .map(|s| s.name().map(|n| n.into_owned()))
            .collect()
    }

    #[tokio::test]
    async fn migration_names_the_sections_profiles_generated() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        std::fs::write(
            dir.path().join("firewall"),
            format!("{LEGACY_FIREWALL}{LUCI_IOT_ZONE}{LUCI_IOT_RULE}{LUCI_IOT_FORWARDING}"),
        )
        .unwrap();
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();

        assert!(name_profile_firewall_sections(&mut cfgs).unwrap());
        let named = |name: &str| Some(name.to_string());
        assert_eq!(
            section_names(&cfgs),
            [
                None,
                None,
                None,
                named("profile_lan_dhcp_dns"),
                named("profile_lan_wan"),
                named("profile_lan_to_vlan_guest"),
                named("profile_guest_wan"),
                named("profile_guest_to_vpn_wg_old"),
                named("profile_guest_dhcp_dns"),
                named("profile_guest_dns_override"),
                named("profile_guest_wan_allow_0"),
                named("profile_guest_wan_allow_1"),
                named("profile_guest_wan_reject"),
                named("sched_guest"),
                None,
                None,
                None,
            ]
        );
        let migrated = cfgs["firewall"].dump_str();
        assert!(!name_profile_firewall_sections(&mut cfgs).unwrap());
        assert_eq!(cfgs["firewall"].dump_str(), migrated);

        set_config(
            ctx.clone(),
            &mut cfgs,
            &Profile {
                lan_access: LanAccess::All,
                ..admin_profile(WanAccess::All)
            },
        )
        .unwrap();
        assert_eq!(cfgs["firewall"].dump_str(), migrated);

        set_config(
            ctx.clone(),
            &mut cfgs,
            &guest_profile(LanAccess::SameProfile),
        )
        .unwrap();
        let firewall = cfgs["firewall"].dump_str();
        assert!(firewall.contains(LUCI_IOT_RULE), "{firewall}");
        assert!(firewall.contains(LUCI_IOT_FORWARDING), "{firewall}");
        let guest: Vec<_> = forwardings(&cfgs)
            .into_iter()
            .filter(|(src, _)| src == "vlan_guest")
            .collect();
        assert_eq!(guest, [("vlan_guest".to_string(), "wan".to_string())]);
        assert!(!rule_names(&cfgs)
            .iter()
            .flatten()
            .any(|name| name.starts_with("profile_guest_wan_")));
    }

    #[tokio::test]
    async fn migration_claims_only_forwardings_lan_access_covers() {
        let firewall = "\
config zone
\toption name 'lan'
\tlist network 'lan'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config zone
\toption name 'wan'
\tlist network 'wan'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config zone
\toption name 'vlan_guest'
\tlist network 'guest'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config zone
\toption name 'iot'
\tlist network 'iot'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config zone
\toption name 'cams'
\tlist network 'cams'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config forwarding
\toption src 'lan'
\toption dest 'wan'

config forwarding
\toption src 'lan'
\toption dest 'vlan_guest'

config forwarding
\toption src 'lan'
\toption dest 'iot'

config forwarding
\toption src 'lan'
\toption dest 'cams'

config forwarding
\toption src 'vlan_guest'
\toption dest 'lan'

config forwarding
\toption src 'vlan_guest'
\toption dest 'wan'
";
        let named = |name: &str| Some(name.to_string());
        for (lan_access, guest_access, expected) in [
            (
                "option lan_access 'all'",
                "option lan_access 'same_profile'",
                [
                    named("profile_lan_wan"),
                    named("profile_lan_to_vlan_guest"),
                    named("profile_lan_to_iot"),
                    None,
                    None,
                    named("profile_guest_wan"),
                ],
            ),
            (
                "option lan_access 'whitelist'\n\tlist lan_access_list 'guest'",
                "option lan_access 'whitelist'\n\tlist lan_access_list 'lan'",
                [
                    named("profile_lan_wan"),
                    named("profile_lan_to_vlan_guest"),
                    None,
                    None,
                    named("profile_guest_to_lan"),
                    named("profile_guest_wan"),
                ],
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            setup_configs(dir.path());
            std::fs::write(
                dir.path().join("startwrt"),
                format!(
                    "\
config profile lan
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '99'
\t{lan_access}

config profile guest
\toption fullname 'Guest'
\toption interface 'guest'
\toption vlan_tag '101'
\t{guest_access}
"
                ),
            )
            .unwrap();
            let network = std::fs::read_to_string(dir.path().join("network")).unwrap();
            std::fs::write(
                dir.path().join("network"),
                format!("{network}\nconfig interface 'iot'\n\toption proto 'static'\n"),
            )
            .unwrap();
            std::fs::write(dir.path().join("firewall"), firewall).unwrap();
            let arena = Arena::new();
            let mut cfgs = parse_all(dir.path(), &arena, &["startwrt", "network", "firewall"])
                .await
                .unwrap();

            name_profile_firewall_sections(&mut cfgs).unwrap();
            let names: Vec<_> = cfgs["firewall"]
                .sections
                .iter()
                .filter(|s| s.get::<FirewallForwarding>().is_ok())
                .map(|s| s.name().map(|n| n.into_owned()))
                .collect();
            assert_eq!(names, expected, "{lan_access} / {guest_access}");
        }
    }

    #[tokio::test]
    async fn shipped_wan_forwarding_belongs_to_the_admin_profile() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        std::fs::write(
            dir.path().join("firewall"),
            include_str!("../../firstboot_config/firewall"),
        )
        .unwrap();
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp"],
        )
        .await
        .unwrap();
        let admin_wan = |cfgs: &Configs| {
            forwardings(cfgs)
                .into_iter()
                .filter(|(src, dest)| src == "lan" && dest == "wan")
                .count()
        };

        set_config(ctx.clone(), &mut cfgs, &admin_profile(WanAccess::All)).unwrap();
        assert_eq!(admin_wan(&cfgs), 1);
        set_config(ctx.clone(), &mut cfgs, &admin_profile(WanAccess::None)).unwrap();
        assert_eq!(admin_wan(&cfgs), 0);
    }

    #[tokio::test]
    async fn lan_access_all_on_the_image_reaches_every_other_profile() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        setup_configs(dir.path());
        let shipped = include_str!("../../firstboot_config/network");
        let network = std::fs::read_to_string(dir.path().join("network")).unwrap();
        std::fs::write(
            dir.path().join("network"),
            format!(
                "{}\n{network}\nconfig interface 'wan'\n\toption device 'eth1'\n\toption proto 'static'\n\toption ipaddr '203.0.113.2/24'\n",
                &shipped[..shipped.find("config globals").unwrap()],
            ),
        )
        .unwrap();
        let arena = Arena::new();
        let mut cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["startwrt", "network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();
        let third = create_config(
            ctx.clone(),
            &mut cfgs,
            &third_profile(),
            Some("third".into()),
        )
        .unwrap();

        let profiles: BTreeSet<_> = list_config(ctx.clone(), &cfgs)
            .unwrap()
            .into_iter()
            .map(|id| id.interface)
            .collect();
        for section in &cfgs["network"].sections {
            let (Ok(iface), Some(name)) = (section.get::<NetworkInterface>(), section.name())
            else {
                continue;
            };
            let zone = find_zone_for_interface(&cfgs["firewall"], &name);
            if iface.proto == InterfaceProto::STATIC
                && zone != DEFAULT_WAN_ZONE
                && cfgs["firewall"]
                    .sections
                    .iter()
                    .any(|s| s.get::<FirewallZone>().is_ok_and(|z| z.name == zone))
            {
                assert!(profiles.contains(&*name), "{name} has a zone");
            }
        }

        set_config(
            ctx.clone(),
            &mut cfgs,
            &Profile {
                lan_access: LanAccess::All,
                ..admin_profile(WanAccess::All)
            },
        )
        .unwrap();
        let mut reached: Vec<_> = forwardings(&cfgs)
            .into_iter()
            .filter(|(src, _)| src == "lan")
            .map(|(_, dest)| dest)
            .collect();
        reached.sort();
        let mut expected = vec![
            "vlan_guest".to_string(),
            find_zone_for_interface(&cfgs["firewall"], &third.interface),
            DEFAULT_WAN_ZONE.to_string(),
        ];
        expected.sort();
        assert_eq!(reached, expected);
    }
}
