use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Duration;

use rpc_toolkit::{from_fn_async_local, HandlerExt, ParentHandler};
use serde::{Deserialize, Serialize};
use uciedit::openwrt::{
    DeviceType, InterfaceProto, NetworkBridgeVlan, NetworkDevice, NetworkInterface,
    NetworkVlanPort, NetworkVlanPortTagging,
};
use uciedit::{dump_all, parse_all, Arena, Config, Configs};

use crate::prelude::*;
use crate::profiles::{self, ProfileId, ProfileIdOpt};
use crate::utils::{DeserializeStdin, HandlerExtSerde};
use crate::wan::WAN6_DEVICE;
use crate::CtrlContext;

pub const DEFAULT_LAN_BRIDGE: &str = "br-lan";
pub(crate) const VLAN_IDS: std::ops::Range<u16> = 1..4095;

/// The VLAN a bridge's VLAN device names: 5 for `br-lan.5` on `br-lan`.
pub(crate) fn bridge_vlan(device: &str, bridge: &str) -> Option<u16> {
    device
        .strip_prefix(bridge)?
        .strip_prefix('.')?
        .parse()
        .ok()
        .filter(|vid| VLAN_IDS.contains(vid))
}

pub(crate) fn lan_vlan(network: &Config<'_>, bridge: &str) -> Option<u16> {
    let device = network
        .sections
        .iter()
        .find(|section| {
            section.ty() == NetworkInterface::TY
                && section.name().as_deref() == Some(crate::lan::LAN_INTERFACE)
        })?
        .option("device")?;
    bridge_vlan(&device, bridge)
}

/// Whether every port carries the LAN tagged: `lan` rides the Admin VLAN's
/// device on a bridge without VLAN filtering.
pub(crate) fn lan_tagged_on_ports(cfgs: &Configs, bridge: &str, admin: u16) -> bool {
    lan_vlan(&cfgs["network"], bridge) == Some(admin)
        && !cfgs["network"].sections.iter().any(|section| {
            section
                .get::<NetworkBridgeVlan>()
                .is_ok_and(|vlan| vlan.device == bridge)
        })
}

/// Find the LAN bridge device in the network config.
/// Prefers the device named `br-lan`; falls back to any bridge.
pub fn find_lan_bridge(cfgs: &Configs) -> Result<Option<NetworkDevice>, Error> {
    let mut found = None;
    cfgs["network"].try_each(|_, dev: NetworkDevice| {
        if dev.ty == Some(DeviceType::BRIDGE) && (found.is_none() || dev.name == DEFAULT_LAN_BRIDGE)
        {
            found = Some(dev);
        }
        Ok::<_, Error>(())
    })?;
    Ok(found)
}

pub const DEFAULT_WAN_INTERFACE: &str = "wan";
pub const DEFAULT_WAN6_INTERFACE: &str = "wan6";

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct Port<Id: Ord = ProfileId> {
    pub profile: Option<Id>,
    /// Tagged into every profile's VLAN for a managed switch behind it; has no profile of its own.
    #[serde(default)]
    pub trunk: bool,
}
rpc_toolkit::reflect_ts!(impl [Id: Ord] for Port<Id> where [Option<Id>: rpc_toolkit::ts::TS]);

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct Ethernet<Id: Ord = ProfileId> {
    pub wan_ipv6: bool,
    pub wan_port: Option<String>,
    pub ports: BTreeMap<String, Port<Id>>,
}
rpc_toolkit::reflect_ts!(impl [Id: Ord] for Ethernet<Id> where [BTreeMap<String, Port<Id>>: rpc_toolkit::ts::TS]);

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct EthernetInfo {
    #[serde(flatten)]
    pub ethernet: Ethernet,
    /// The USB ports among `ports`.
    pub usb_ports: BTreeMap<String, crate::usb_ports::UsbPortStatus>,
    /// USB adapters without a port or a network until `ethernet.assign-usb-adapter` picks
    /// their profile, by network device.
    pub held_usb_adapters: BTreeMap<String, crate::usb_ports::HeldUsbAdapter>,
}
rpc_toolkit::reflect_ts!(EthernetInfo);

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct RemoveUsbPortRequest {
    /// The port's name among `usb_ports`.
    pub port: String,
}
rpc_toolkit::reflect_ts!(RemoveUsbPortRequest);

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct AssignUsbAdapterRequest {
    /// The adapter's network device among `held_usb_adapters`.
    pub adapter: String,
    pub profile: ProfileIdOpt,
}
rpc_toolkit::reflect_ts!(AssignUsbAdapterRequest);

/// `ethernet.set` request: the desired port layout. With `preview`, nothing is
/// applied and the result lists the devices that keep settings for the profile
/// a reassigned port leaves.
#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct EthernetSetRequest {
    #[serde(flatten)]
    pub ethernet: Ethernet<ProfileIdOpt>,
    #[serde(default)]
    pub preview: bool,
}
rpc_toolkit::reflect_ts!(EthernetSetRequest);

#[derive(Debug, Clone, Serialize, Deserialize, Default, visit_rs::VisitFields)]
pub struct EthernetSetResult {
    /// Filled by a preview only.
    pub leaving_profile: Vec<crate::published_ports::DeviceLeavingProfile>,
}
rpc_toolkit::reflect_ts!(EthernetSetResult);

/// Names of ports whose profile (VLAN) assignment is changing: present in
/// `old_ports` but resolving to a different VLAN than `requested`. Newly added
/// ports (absent from `old_ports`) are excluded — they have no existing devices
/// to move off a subnet. A port becoming a trunk keeps every VLAN, so its
/// devices stay where the switch puts them.
fn changed_vlan_ports(
    requested: &BTreeMap<String, Port<ProfileIdOpt>>,
    old_ports: &HashMap<String, Option<u16>>,
    lookup: &profiles::Lookup,
) -> Result<HashSet<String>, Error> {
    let mut changed = HashSet::new();
    for (name, port) in requested {
        if port.trunk {
            continue;
        }
        let new_vlan = match &port.profile {
            Some(id) => Some(lookup.resolve(id)?.vlan_tag),
            None => None,
        };
        let old_vlan = old_ports.get(name).copied().flatten();
        if old_ports.contains_key(name) && old_vlan != new_vlan {
            changed.insert(name.clone());
        }
    }
    Ok(changed)
}

pub fn ethernet<C: CtrlContext + Clone>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "get",
            from_fn_async_local(info::<C>).with_display_serializable(),
        )
        .subcommand(
            "set",
            from_fn_async_local(set::<C>).with_display_serializable(),
        )
        .subcommand(
            "edit",
            from_fn_async_local(edit::<C>).with_display_serializable(),
        )
        .subcommand(
            "remove-usb-port",
            from_fn_async_local(remove_usb_port::<C>).no_display(),
        )
        .subcommand(
            "assign-usb-adapter",
            from_fn_async_local(assign_usb_adapter::<C>).no_display(),
        )
}

#[instrument(skip_all)]
pub async fn info<C: CtrlContext>(ctx: C) -> Result<EthernetInfo, Error> {
    let arena = Arena::new();
    let cfgs = parse_all(ctx.uci_root(), &arena, &["network", "startwrt", "firewall"]).await?;
    let sys = crate::usb_ports::Sys::host();
    Ok(EthernetInfo {
        ethernet: get_config(ctx, &cfgs)?,
        usb_ports: crate::usb_ports::statuses(&sys, &cfgs)?,
        held_usb_adapters: crate::usb_ports::held(&sys, &cfgs)?,
    })
}

#[instrument(skip_all)]
pub async fn remove_usb_port<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(req): DeserializeStdin<RemoveUsbPortRequest>,
) -> Result<(), Error> {
    let result = crate::usb_ports::remove(
        &crate::usb_ports::Sys::host(),
        &ctx.uci_root(),
        &req.port,
        ctx.effectful(),
    )
    .await;
    match &result {
        Ok(()) => crate::activity::log(
            "ethernet",
            "usb-port-removed",
            true,
            &format!("Removed {}", req.port),
            None,
        ),
        Err(e) => crate::activity::log(
            "ethernet",
            "usb-port-removed",
            false,
            &format!("Failed to remove {}", req.port),
            Some(&e.to_string()),
        ),
    }
    result
}

#[instrument(skip_all)]
pub async fn assign_usb_adapter<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(req): DeserializeStdin<AssignUsbAdapterRequest>,
) -> Result<(), Error> {
    let AssignUsbAdapterRequest { adapter, profile } = req;
    let sys = crate::usb_ports::Sys::host();
    match crate::usb_ports::assign(ctx, &sys, &adapter, &profile).await {
        Ok((port, profile)) => {
            crate::activity::log(
                "ethernet",
                "usb-adapter-assigned",
                true,
                &format!("Saved the {profile} profile for USB adapter {adapter}, as {port}"),
                None,
            );
            Ok(())
        }
        Err(e) => {
            crate::activity::log(
                "ethernet",
                "usb-adapter-assigned",
                false,
                &format!("Failed to save a profile for USB adapter {adapter}"),
                Some(&e.to_string()),
            );
            Err(e)
        }
    }
}

#[instrument(skip_all)]
pub async fn get<C: CtrlContext>(ctx: C) -> Result<Ethernet, Error> {
    let arena = Arena::new();
    let cfgs = parse_all(ctx.uci_root(), &arena, &["network", "startwrt", "firewall"]).await?;
    get_config(ctx, &cfgs)
}

fn lan_bridge_vlans(cfgs: &Configs) -> Result<Vec<NetworkBridgeVlan>, Error> {
    let bridge = find_lan_bridge(cfgs)?
        .map(|bridge| bridge.name)
        .unwrap_or_else(|| DEFAULT_LAN_BRIDGE.into());
    let mut vlans = Vec::new();
    cfgs["network"].try_each(|_, vlan: NetworkBridgeVlan| {
        if vlan.device == bridge {
            vlans.push(vlan);
        }
        Ok::<_, Error>(())
    })?;
    Ok(vlans)
}

pub(crate) fn is_wired_port(name: &str) -> bool {
    !name.starts_with("wlan") && !name.starts_with("phy")
}

/// Each LAN bridge port's untagged VLAN; a primary (PVID) entry wins.
pub(crate) fn port_vlans(cfgs: &Configs) -> Result<HashMap<String, u16>, Error> {
    let mut vlan_ports = HashMap::new();
    for vlan in lan_bridge_vlans(cfgs)? {
        for port in vlan.ports {
            match port.tagging {
                None | Some(NetworkVlanPortTagging::TAGGED) => (),
                Some(NetworkVlanPortTagging::UNTAGGED) => {
                    vlan_ports.entry(port.port).or_insert((vlan.vlan, false));
                }
                Some(NetworkVlanPortTagging::PRIMARY) => {
                    let entry = vlan_ports.entry(port.port).or_insert((vlan.vlan, true));
                    if !entry.1 {
                        entry.0 = vlan.vlan;
                    }
                }
            }
        }
    }
    Ok(vlan_ports
        .into_iter()
        .map(|(port, (vlan, _))| (port, vlan))
        .collect())
}

fn get_config(ctx: impl CtrlContext, cfgs: &Configs) -> Result<Ethernet, Error> {
    let lookup = profiles::Lookup::parse(ctx.clone(), cfgs)?;
    let found_bridge = find_lan_bridge(cfgs)?
        .ok_or_else(|| Error::new(eyre!("missing LAN bridge"), ErrorKind::MissingLanBridge))?;

    let mut wan_ipv6 = false;
    let mut wan_port = None;
    let profile_vlans = lookup.list().iter().map(|p| p.vlan_tag).collect();
    let trunks = crate::trunk::trunk_ports(cfgs, &found_bridge.name, &profile_vlans)?;
    let all_ports: HashSet<String> = found_bridge
        .ports
        .into_iter()
        .filter(|p| is_wired_port(p))
        .collect();
    let vlan_ports = port_vlans(cfgs)?;
    for section in &cfgs["network"].sections {
        if let Some(iface) = section.get_typed::<NetworkInterface>()? {
            if section.name().as_deref() == Some(DEFAULT_WAN_INTERFACE) {
                wan_port = Some(iface.device.clone());
            }
        }
    }
    let mut ports: BTreeMap<String, Port> = all_ports
        .iter()
        .map(|name| {
            let trunk = trunks.contains(name);
            (
                name.clone(),
                Port {
                    profile: vlan_ports
                        .get(name)
                        .filter(|_| !trunk)
                        .and_then(|tag| lookup.from_vlan(*tag))
                        .cloned(),
                    trunk,
                },
            )
        })
        .collect();
    if let Some(ref wp) = wan_port {
        ports.entry(wp.clone()).or_insert(Port {
            profile: None,
            trunk: false,
        });
    }
    for section in &cfgs["network"].sections {
        if section.name().as_deref() == Some(DEFAULT_WAN6_INTERFACE) {
            if let Some(iface) = section.get_typed::<NetworkInterface>()? {
                if iface.proto == InterfaceProto::DHCPV6 {
                    wan_ipv6 = true;
                }
            }
            break;
        }
    }
    Ok(Ethernet {
        wan_ipv6,
        wan_port,
        ports,
    })
}

/// Outlasts NetworkManager's carrier-loss debounce: 6 s, or 10 s after it changes the MTU.
const PORT_BOUNCE_DOWN_SECS: u64 = 10;

#[instrument(skip_all)]
pub async fn set<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(req): DeserializeStdin<EthernetSetRequest>,
) -> Result<EthernetSetResult, Error> {
    let EthernetSetRequest { ethernet, preview } = req;

    // Snapshot current port→profile mapping so we can detect changes after write.
    let old = if ctx.effectful() {
        get(ctx.clone()).await.ok()
    } else {
        None
    };
    let old_trunks: HashSet<String> = old
        .iter()
        .flat_map(|e| e.ports.iter().filter(|(_, p)| p.trunk))
        .map(|(name, _)| name.clone())
        .collect();
    let old_ports = old
        .map(|e| {
            e.ports
                .into_iter()
                .map(|(name, port)| (name, port.profile.map(|p| p.vlan_tag)))
                .collect::<HashMap<String, Option<u16>>>()
        })
        .unwrap_or_default();

    let mut leaving_profile = Vec::new();
    let changed_ports: HashSet<String> = if ctx.effectful() {
        let arena = Arena::new();
        let cfgs = parse_all(
            ctx.uci_root(),
            &arena,
            &["network", "startwrt", "firewall", "dhcp"],
        )
        .await?;
        let lookup = profiles::Lookup::parse(ctx.clone(), &cfgs)?;
        let changed_ports = changed_vlan_ports(&ethernet.ports, &old_ports, &lookup)?;
        if preview {
            let new_vlans = ethernet
                .ports
                .iter()
                .filter_map(|(name, port)| Some((name, port.profile.as_ref()?)))
                .map(|(name, id)| Ok((name.clone(), lookup.resolve(id)?.vlan_tag)))
                .collect::<Result<HashMap<String, u16>, Error>>()?;
            // The bridge FDB places each device on its port, and behind a
            // trunk, in the VLAN the switch tagged it with.
            let leaving: HashMap<String, String> = crate::devices::get_bridge_fdb()
                .await
                .into_iter()
                .filter(|(_, entry)| changed_ports.contains(&entry.port))
                .filter_map(|(mac, entry)| {
                    let vlan = match old_ports.get(&entry.port).copied().flatten() {
                        Some(vlan) => vlan,
                        None if old_trunks.contains(&entry.port) => entry.vlan?,
                        None => return None,
                    };
                    if new_vlans.get(&entry.port) == Some(&vlan) {
                        return None;
                    }
                    Some((mac, lookup.from_vlan(vlan)?.fullname.clone()))
                })
                .collect();
            let names = crate::port_control::device_display_names(&cfgs["dhcp"])?;
            leaving_profile =
                crate::published_ports::devices_leaving_profile(&cfgs, &lookup, &leaving, &names);
        }
        changed_ports
    } else {
        HashSet::new()
    };

    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs =
            parse_all(ctx.uci_root(), &arena, &["network", "startwrt", "firewall"]).await?;
        let lookup = profiles::Lookup::parse(ctx.clone(), &cfgs)?;
        let ethernet = Ethernet::<ProfileId> {
            wan_ipv6: ethernet.wan_ipv6,
            wan_port: ethernet.wan_port.clone(),
            ports: ethernet
                .ports
                .iter()
                .map(|(k, v)| {
                    Ok((
                        k.clone(),
                        Port {
                            profile: match &v.profile {
                                Some(id) => Some(lookup.resolve(id)?.clone()),
                                None => None,
                            },
                            trunk: v.trunk,
                        },
                    ))
                })
                .collect::<Result<_, Error>>()?,
        };
        if let Err(err) = set_config(&ctx, &mut cfgs, &ethernet, &lookup) {
            crate::activity::log(
                "ethernet",
                "updated",
                false,
                "Failed to update Ethernet port assignments",
                Some(&err.to_string()),
            );
            return Err(err);
        }
        if preview {
            return Ok(EthernetSetResult { leaving_profile });
        }
        match dump_all(ctx.uci_root(), cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => {
                crate::activity::log(
                    "ethernet",
                    "updated",
                    false,
                    "Failed to update Ethernet port assignments",
                    Some(&err.to_string()),
                );
                return Err(err.into());
            }
            Ok(()) => {
                let changed: Vec<&str> = ethernet
                    .ports
                    .keys()
                    .filter(|name| changed_ports.contains(name.as_str()))
                    .map(|s| s.as_str())
                    .collect();
                let summary = if changed.is_empty() {
                    "Updated Ethernet port assignments".to_string()
                } else {
                    format!(
                        "Updated Ethernet port assignments (changed: {})",
                        changed.join(", ")
                    )
                };
                crate::activity::log("ethernet", "updated", true, &summary, None);

                if ctx.effectful() {
                    // Spawn the reload sequence so the response returns
                    // before the network disruption begins.  This endpoint
                    // differs from the typical inline pattern (lan, wan,
                    // profiles) because set_config rewrites every
                    // bridge-vlan section on br-lan: netifd then tears
                    // down and rebuilds the entire bridge VLAN filter
                    // table.  During that window wlan0's Admin VLAN
                    // membership briefly disappears and packets between
                    // WiFi clients and br-lan are dropped — including
                    // this RPC's response if we blocked here.
                    tokio::spawn(async move {
                        reload_bridge_ports().await;
                        bounce_changed_ports(&old_ports, &ethernet).await;
                    });
                }
                return Ok(EthernetSetResult::default());
            }
        }
    }
}

/// Applies rewritten LAN bridge ports and VLANs. Returns whether netifd reloaded.
pub(crate) async fn reload_bridge_ports() -> bool {
    // `network reload` is sufficient and correct: netifd
    // reprograms an existing bridge member's VLAN/PVID live
    // via RTM_SETLINK/RTM_DELLINK netlink (no teardown, no
    // reboot).  odhcpd re-binds automatically (it has a
    // `network` procd reload trigger); dnsmasq needs nothing
    // because moving eth0 between VLANs doesn't recreate the
    // per-profile sub-interfaces it's bound to.
    //
    // `firewall reload` (NOT `restart`): a port-VLAN move
    // doesn't change any zone↔interface binding, so the fw4
    // ruleset is still valid and only needs an incremental
    // refresh.  `firewall restart` flushes the whole table
    // and rebuilds from zero — under the default `input
    // REJECT` policy that opens a window where management
    // traffic is dropped, which (racing netifd's bridge
    // work) intermittently locked out all access until a
    // manual reboot.
    //
    // `wifi reload` AFTER the network reload: the AP netdevs
    // are attached to br-lan at runtime by hostapd, not by
    // netifd, and they never appear in the `network` bridge
    // config — so `network reload` rebuilds the bridge VLAN
    // table without them and they lose their VLAN membership.
    // Re-running `wifi` re-attaches them so they pick up
    // their PVID once the VLANs exist again (this mirrors
    // `lan::restart_network_services` and `profiles`).  It
    // doesn't flush the firewall or cycle br-lan/ethernet, so
    // it can't re-trigger the lockout above; WiFi clients
    // just briefly reassociate.  Run sequentially so it
    // doesn't race the network reload.
    let reloaded =
        crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/network").arg("reload"))
            .await
            .is_ok_and(|status| status.success());
    let _ =
        crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/firewall").arg("reload"))
            .await;
    if let Err(e) = crate::wifi::reload_wifi("/etc/config", crate::wifi::WifiReload::Restart).await
    {
        tracing::warn!("WiFi restart failed: {e}");
    }
    reloaded
}

/// Bounce (link down/up) any ports whose VLAN assignment changed, so that
/// connected clients detect carrier loss and re-run DHCP on the new subnet.
async fn bounce_changed_ports(old_ports: &HashMap<String, Option<u16>>, new_ethernet: &Ethernet) {
    let mut to_bounce = Vec::new();
    for (name, new_port) in &new_ethernet.ports {
        let new_vlan = new_port.profile.as_ref().map(|p| p.vlan_tag);
        let old_vlan = old_ports.get(name).copied().flatten();
        // Only bounce if the port existed before and its VLAN actually changed.
        // Skip the WAN port — it's not a bridge member — and a trunk, whose
        // devices sit behind a switch that keeps their link up.
        if old_ports.contains_key(name)
            && old_vlan != new_vlan
            && !new_port.trunk
            && new_ethernet.wan_port.as_ref() != Some(name)
        {
            to_bounce.push(name.clone());
        }
    }
    bounce_ports(&to_bounce).await;
}

/// Includes tagged memberships and flat bridges; excludes the configured WAN port.
pub(crate) fn ports_for_interfaces(
    cfgs: &Configs,
    interfaces: &[String],
) -> Result<Vec<String>, Error> {
    let Some(bridge) = find_lan_bridge(cfgs)? else {
        return Ok(Vec::new());
    };
    let mut devices = HashSet::new();
    let mut wan = None;
    cfgs["network"].try_each(|name, iface: NetworkInterface| {
        if name.is_some_and(|name| interfaces.iter().any(|i| i == name)) {
            devices.insert(iface.device.clone());
        }
        if name == Some(DEFAULT_WAN_INTERFACE) {
            wan = Some(iface.device);
        }
        Ok::<_, Error>(())
    })?;
    let mut ports = BTreeSet::new();
    if devices.contains(&bridge.name) {
        ports.extend(bridge.ports);
    }
    let tags: HashSet<_> = devices
        .iter()
        .filter_map(|device| bridge_vlan(device, &bridge.name))
        .collect();
    for vlan in lan_bridge_vlans(cfgs)? {
        if tags.contains(&vlan.vlan) {
            ports.extend(vlan.ports.into_iter().map(|port| port.port));
        }
    }
    Ok(ports
        .into_iter()
        .filter(|port| is_wired_port(port) && wan.as_ref() != Some(port))
        .collect())
}

/// Takes the links down long enough for clients to notice, then up again.
pub(crate) async fn bounce_ports(ports: &[String]) {
    let sys = crate::usb_ports::Sys::host();
    let targets: Vec<crate::usb_ports::LinkTarget> = ports
        .iter()
        .flat_map(|port| crate::usb_ports::link_targets(&sys, port))
        .collect();
    if targets.is_empty() {
        return;
    }
    for target in &targets {
        target.set_link(false).await;
    }
    // IEEE 802.3 break_link_timer: hold down for ≥1.5 s
    tokio::time::sleep(Duration::from_secs(PORT_BOUNCE_DOWN_SECS)).await;
    for target in &targets {
        target.set_link(true).await;
    }
}

fn set_config(
    _ctx: &impl CtrlContext,
    cfgs: &mut Configs,
    ethernet: &Ethernet,
    lookup: &profiles::Lookup,
) -> Result<(), Error> {
    let mut bridge = match find_lan_bridge(cfgs)? {
        Some(br) => br,
        None => NetworkDevice {
            name: DEFAULT_LAN_BRIDGE.into(),
            ty: Some(DeviceType::BRIDGE),
            ports: Vec::new(),
            macaddr: None,
        },
    };
    // Save non-ethernet ports (WiFi, etc.) that the bridge already has
    let non_ethernet_ports: Vec<String> = bridge
        .ports
        .iter()
        .filter(|p| p.starts_with("wlan") || p.starts_with("phy"))
        .cloned()
        .collect();

    let usb_ports = crate::usb_ports::recorded(cfgs)?;
    if let Some(wan) = ethernet
        .wan_port
        .as_ref()
        .filter(|wan| usb_ports.contains_key(*wan))
    {
        return Err(Error::new(
            eyre!("A USB port cannot be the WAN port: {wan}"),
            ErrorKind::InvalidValue,
        ));
    }
    let current_vlans = port_vlans(cfgs)?;
    let mut layout = ethernet.ports.clone();
    // A layout read before a USB port was removed still has it.
    layout.retain(|name, _| {
        !name.starts_with(crate::usb_ports::PORT_PREFIX) || bridge.ports.contains(name)
    });
    // A layout read before a USB port appeared omits it.
    for name in bridge.ports.iter().filter(|p| usb_ports.contains_key(*p)) {
        layout.entry(name.clone()).or_insert_with(|| Port {
            profile: current_vlans
                .get(name)
                .and_then(|vlan| lookup.from_vlan(*vlan))
                .cloned(),
            // A recorded USB port is never a trunk.
            trunk: false,
        });
    }

    bridge.ports.clear();
    for (port_name, port) in &layout {
        if port.trunk && port.profile.is_some() {
            return Err(Error::new(
                eyre!("trunk port cannot have profile: {port_name}"),
                ErrorKind::InvalidTrunkPort,
            ));
        }
        if port.trunk && usb_ports.contains_key(port_name) {
            return Err(Error::new(
                eyre!("A USB port cannot be a trunk: {port_name}"),
                ErrorKind::InvalidTrunkPort,
            ));
        }
        if Some(port_name) == ethernet.wan_port.as_ref() {
            if port.profile.is_some() {
                return Err(Error::new(
                    eyre!("WAN port cannot have profile: {port_name}"),
                    ErrorKind::WanPortWithProfile,
                ));
            }
            if port.trunk {
                return Err(Error::new(
                    eyre!("WAN port cannot be a trunk: {port_name}"),
                    ErrorKind::InvalidTrunkPort,
                ));
            }
        } else {
            bridge.ports.push(port_name.clone());
        }
    }

    // Re-add non-ethernet ports (WiFi, etc.)
    bridge.ports.extend(non_ethernet_ports.iter().cloned());

    let mut pending_bridge = true;
    let mut pending_ipv4 = ethernet.wan_port.is_some();
    let mut pending_ipv6 = ethernet.wan_ipv6 && ethernet.wan_port.is_some();

    let admin = profiles::admin_vlan(&cfgs["startwrt"]);
    let lan_tagged = lan_tagged_on_ports(cfgs, &bridge.name, admin);
    let profile_vlans = lookup
        .list()
        .iter()
        .map(|profile| profile.vlan_tag)
        .collect();
    let old_trunks = crate::trunk::trunk_ports(cfgs, &bridge.name, &profile_vlans)?;
    let inherited_admin = lan_bridge_vlans(cfgs)?
        .into_iter()
        .filter(|vlan| vlan.vlan == admin)
        .flat_map(|vlan| vlan.ports)
        .filter(|port| {
            port.tagging == Some(NetworkVlanPortTagging::TAGGED) && !old_trunks.contains(&port.port)
        })
        .map(|port| port.port)
        .collect::<HashSet<_>>();
    cfgs["network"].sections.retain(|section| {
        !section
            .get::<NetworkBridgeVlan>()
            .is_ok_and(|vlan| vlan.device == bridge.name)
    });

    // Update WAN interfaces, if they exist
    for section in &mut cfgs["network"].sections {
        if let Some(dev) = section.get_typed::<NetworkDevice>()? {
            if dev.ty == Some(DeviceType::BRIDGE) && dev.name == bridge.name {
                if dev.ports != bridge.ports {
                    section.set(&bridge)?;
                }
                pending_bridge = false;
            }
        }
        if let Some(mut iface) = section.get_typed::<NetworkInterface>()? {
            if section.name().as_deref() == Some(DEFAULT_WAN_INTERFACE) {
                pending_ipv4 = false;
                if let Some(wan_port) = &ethernet.wan_port {
                    iface.device = wan_port.clone();
                    section.set(&iface)?;
                }
            }
            if iface.proto == InterfaceProto::DHCPV6
                && section.name().as_deref() == Some(DEFAULT_WAN6_INTERFACE)
            {
                pending_ipv6 = false;
                if ethernet.wan_port.is_some() && ethernet.wan_ipv6 && iface.device != WAN6_DEVICE {
                    iface.device = WAN6_DEVICE.to_string();
                    section.set(&iface)?;
                }
            }
        }
    }

    // Remove WAN interfaces that are no longer needed
    cfgs["network"].sections.retain(|section| {
        if let Ok(iface) = section.get::<NetworkInterface>() {
            if section.name().as_deref() == Some(DEFAULT_WAN_INTERFACE)
                && ethernet.wan_port.is_none()
            {
                return false;
            }
            if iface.proto == InterfaceProto::DHCPV6
                && section.name().as_deref() == Some(DEFAULT_WAN6_INTERFACE)
                && (ethernet.wan_port.is_none() || !ethernet.wan_ipv6)
            {
                return false;
            }
        }
        true
    });

    // Add WAN interfaces if still needed
    if let Some(wan_port) = &ethernet.wan_port {
        if pending_ipv4 {
            cfgs["network"].append(
                &NetworkInterface {
                    device: wan_port.clone(),
                    proto: InterfaceProto::DHCP,
                    ..Default::default()
                },
                Some(DEFAULT_WAN_INTERFACE),
            )?;
        }
        if pending_ipv6 {
            cfgs["network"].append(
                &NetworkInterface {
                    device: WAN6_DEVICE.to_string(),
                    proto: InterfaceProto::DHCPV6,
                    ..Default::default()
                },
                Some(DEFAULT_WAN6_INTERFACE),
            )?;
        }
    }

    if pending_bridge {
        cfgs["network"].append(&bridge, None)?;
    }

    let has_trunk = layout.values().any(|p| p.trunk);
    let lan_on_admin_vlan = lan_vlan(&cfgs["network"], &bridge.name) == Some(admin);
    let has_other_profile = lookup.list().iter().any(|p| p.vlan_tag != admin);
    let leaves_ports_unassigned = layout.values().all(|p| p.profile.is_none() && !p.trunk);
    if lan_tagged && !has_other_profile && leaves_ports_unassigned {
        return Ok(());
    }
    // Keep the Admin bridge-vlan while the gateway uses it.
    let needs_vlan_filtering = has_trunk || lan_on_admin_vlan || has_other_profile;
    if has_trunk {
        profiles::attach_lan_to_vlan(cfgs, &bridge.name, admin)?;
    }

    for profile in lookup.list() {
        let mut ports = Vec::new();
        for (port_name, port) in &layout {
            if Some(port_name) == ethernet.wan_port.as_ref() {
                continue;
            }
            if port.trunk {
                ports.push(crate::trunk::member(port_name, true));
                continue;
            }
            let assigned = port.profile.as_ref() == Some(profile);
            let default_to_admin =
                needs_vlan_filtering && port.profile.is_none() && profile.vlan_tag == admin;
            if assigned {
                ports.push(crate::trunk::member(port_name, false));
            } else if default_to_admin {
                let tagged =
                    (lan_tagged && is_wired_port(port_name)) || inherited_admin.contains(port_name);
                ports.push(crate::trunk::member(port_name, tagged));
            }
        }

        // Non-ethernet bridge ports (WiFi, etc.) need a VLAN assignment when
        // filtering is active, otherwise `network reload` ejects them from the
        // bridge.  Place them in the Admin VLAN, matching the behavior of
        // ensure_vlan_filtering() and profiles::create_config().
        if profile.vlan_tag == admin && needs_vlan_filtering {
            for port_name in &non_ethernet_ports {
                ports.push(NetworkVlanPort {
                    port: port_name.clone(),
                    tagging: Some(NetworkVlanPortTagging::PRIMARY),
                });
            }
        }

        let vlan = profile.vlan_tag;
        // A flat bridge, with `lan` on the bridge itself, gets no Admin
        // section: any section would turn on filtering for its ports alone.
        // Once filtering is on, that section is what keeps the Admin VLAN on
        // the bridge: it carries the router's own LAN device and the Admin
        // SSID, whose AP ports hostapd attaches at runtime and which never
        // appear in `ethernet.ports`.
        if vlan == admin && !needs_vlan_filtering {
            continue;
        }
        cfgs["network"].append(
            &NetworkBridgeVlan {
                device: bridge.name.clone(),
                vlan,
                ports,
            },
            None,
        )?;
    }
    let delegated = layout
        .into_iter()
        .filter_map(|(name, port)| port.trunk.then_some(name))
        .collect();
    crate::trunk::store(&mut cfgs["startwrt"], &bridge.name, delegated)
}

/// Convenience for tests: run set_config through configs already in memory.
#[cfg(test)]
fn set_from_config(
    ctx: &impl CtrlContext,
    cfgs: &mut Configs,
    ethernet: &Ethernet,
) -> Result<(), Error> {
    let lookup = profiles::Lookup::parse(ctx.clone(), cfgs)?;
    set_config(ctx, cfgs, ethernet, &lookup)
}

#[instrument(skip_all)]
pub async fn edit<C: CtrlContext + Clone>(ctx: C) -> Result<(), Error> {
    let current_ethernet = get(ctx.clone()).await?;
    let current_ethernet = Ethernet {
        wan_ipv6: current_ethernet.wan_ipv6,
        wan_port: current_ethernet.wan_port,
        ports: current_ethernet
            .ports
            .into_iter()
            .map(|(k, v)| {
                (
                    k,
                    Port {
                        profile: v.profile.map(Into::into),
                        trunk: v.trunk,
                    },
                )
            })
            .collect(),
    };
    let modified_ethernet = crate::utils::edit_in_editor(&current_ethernet)?;
    set(
        ctx,
        DeserializeStdin(EthernetSetRequest {
            ethernet: modified_ethernet,
            preview: false,
        }),
    )
    .await
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use rpc_toolkit::Context;
    use tokio::runtime::Runtime;
    use uciedit::{parse_all, Arena};

    use super::*;

    #[tokio::test]
    async fn renumbered_interfaces_select_wired_memberships_without_the_wan() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("network"),
            "\
config device
    option name 'br-lan'
    option type 'bridge'
    list ports 'eth0'
    list ports 'eth1'
    list ports 'eth2'
    list ports 'eth3'
    list ports 'wlan0'

config interface 'lan'
    option device 'br-lan'

config interface 'guest'
    option device 'br-lan.3'

config interface 'wan'
    option device 'eth2'

config bridge-vlan
    option device 'br-lan'
    option vlan '1'
    list ports 'eth0:u*'
    list ports 'eth1:t'
    list ports 'eth2:t'

config bridge-vlan
    option device 'br-lan'
    option vlan '3'
    list ports 'eth1:u*'

config bridge-vlan
    option device 'br-other'
    option vlan '1'
    list ports 'eth9:u*'
",
        )
        .unwrap();
        let arena = Arena::new();
        let mut flat = parse_all(dir.path(), &arena, &["network"]).await.unwrap();
        flat["network"]
            .sections
            .retain(|section| section.ty() != "bridge-vlan");
        assert_eq!(
            ports_for_interfaces(&flat, &["lan".into()]).unwrap(),
            ["eth0", "eth1", "eth3"]
        );
        let mut cfgs = parse_all(dir.path(), &arena, &["network"]).await.unwrap();
        for section in &mut cfgs["network"].sections {
            if section.name().as_deref() == Some("lan") {
                let mut iface = section.get::<NetworkInterface>().unwrap();
                iface.device = "br-lan.1".into();
                section.set(&iface).unwrap();
            }
        }
        assert_eq!(
            ports_for_interfaces(&cfgs, &["lan".into()]).unwrap(),
            ["eth0", "eth1"]
        );
        assert_eq!(
            ports_for_interfaces(&cfgs, &["guest".into()]).unwrap(),
            ["eth1"]
        );
        assert!(!port_vlans(&cfgs).unwrap().contains_key("eth9"));
    }

    async fn set(
        ctx: TestContext,
        e: DeserializeStdin<Ethernet<ProfileIdOpt>>,
    ) -> Result<(), Error> {
        super::set(
            ctx,
            DeserializeStdin(super::EthernetSetRequest {
                ethernet: e.0,
                preview: false,
            }),
        )
        .await
        .map(|_| ())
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

    /// Two profiles: Admin (lan, vlan 1) and Guest (guest, vlan 3).
    /// Bridge with two ports: eth0, eth1. No WAN.
    fn setup_basic(dir: &std::path::Path) {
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
\toption vlan_tag '3'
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
\tlist ports 'eth1'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '1'
\tlist ports 'eth0:u*'
\tlist ports 'eth1:u*'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '3'

config interface 'lan'
\toption device 'br-lan.1'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption netmask '255.255.255.0'

config interface 'guest'
\toption device 'br-lan.3'
\toption proto 'static'
\toption ipaddr '192.168.3.1'
\toption netmask '255.255.255.0'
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
\toption name 'vlan_guest'
\tlist network 'guest'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'
",
        )
        .unwrap();
    }

    /// Adds a WAN interface on eth2 (third port) with optional IPv6.
    fn setup_with_wan(dir: &std::path::Path, ipv6: bool) {
        setup_basic(dir);
        // Rewrite network to include eth2 + WAN
        std::fs::write(
            dir.join("network"),
            format!(
                "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'
\tlist ports 'eth1'
\tlist ports 'eth2'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '1'
\tlist ports 'eth0:u*'
\tlist ports 'eth1:u*'

config interface 'lan'
\toption device 'br-lan.1'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption netmask '255.255.255.0'

config interface 'guest'
\toption device 'br-lan.3'
\toption proto 'static'
\toption ipaddr '192.168.3.1'
\toption netmask '255.255.255.0'

config interface 'wan'
\toption device 'eth2'
\toption proto 'dhcp'
{wan6}",
                wan6 = if ipv6 {
                    "\nconfig interface 'wan6'\n\toption device 'eth2'\n\toption proto 'dhcpv6'\n"
                } else {
                    ""
                }
            ),
        )
        .unwrap();
    }

    // ── get tests ──────────────────────────────────────────────

    #[tokio::test]
    async fn get_returns_all_bridge_ports() {
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        let result = get(ctx).await.unwrap();
        assert_eq!(result.ports.len(), 2);
        assert!(result.ports.contains_key("eth0"));
        assert!(result.ports.contains_key("eth1"));
    }

    #[tokio::test]
    async fn get_resolves_profile_from_vlan() {
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        let result = get(ctx).await.unwrap();
        // Both ports are untagged+primary on VLAN 1 → Admin profile
        let eth0_profile = result.ports["eth0"].profile.as_ref().unwrap();
        assert_eq!(eth0_profile.interface, "lan");
        assert_eq!(eth0_profile.vlan_tag, 1);
    }

    #[tokio::test]
    async fn get_no_wan_when_no_wan_interface() {
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        let result = get(ctx).await.unwrap();
        assert!(result.wan_port.is_none());
        assert!(!result.wan_ipv6);
    }

    #[tokio::test]
    async fn get_detects_wan_port() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_wan(dir.path(), false);
        let ctx = TestContext(dir.path().to_path_buf());

        let result = get(ctx).await.unwrap();
        assert_eq!(result.wan_port.as_deref(), Some("eth2"));
        assert!(!result.wan_ipv6);
    }

    #[tokio::test]
    async fn get_detects_wan_ipv6() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_wan(dir.path(), true);
        let ctx = TestContext(dir.path().to_path_buf());

        let result = get(ctx).await.unwrap();
        assert_eq!(result.wan_port.as_deref(), Some("eth2"));
        assert!(result.wan_ipv6);
    }

    #[tokio::test]
    async fn get_detects_wan_ipv6_with_at_wan_alias() {
        // Real firstboot config uses `@wan` device alias, not the raw port name.
        // This must still be detected as wan_ipv6 = true.
        let dir = tempfile::tempdir().unwrap();
        setup_with_wan(dir.path(), false);
        // Rewrite with @wan alias instead of the direct device name
        let network = std::fs::read_to_string(dir.path().join("network")).unwrap();
        std::fs::write(
            dir.path().join("network"),
            format!(
                "{network}\nconfig interface 'wan6'\n\toption device '@wan'\n\toption proto 'dhcpv6'\n"
            ),
        )
        .unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        let result = get(ctx).await.unwrap();
        assert!(
            result.wan_ipv6,
            "wan_ipv6 should be true even with @wan device alias"
        );
    }

    #[tokio::test]
    async fn get_errors_when_no_bridge() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("network"), "").unwrap();
        std::fs::write(dir.path().join("startwrt"), "").unwrap();
        std::fs::write(dir.path().join("firewall"), "").unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        let err = get(ctx).await.unwrap_err();
        assert!(
            err.to_string().contains("bridge"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn get_port_with_no_vlan_assignment_has_none_profile() {
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        // Rewrite network: eth1 has no VLAN assignment (not in any bridge-vlan)
        std::fs::write(
            dir.path().join("network"),
            "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'
\tlist ports 'eth1'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '1'
\tlist ports 'eth0:u*'

config interface 'lan'
\toption device 'br-lan.1'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption netmask '255.255.255.0'
",
        )
        .unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        let result = get(ctx).await.unwrap();
        assert!(result.ports["eth0"].profile.is_some());
        assert!(result.ports["eth1"].profile.is_none());
    }

    #[tokio::test]
    async fn get_filters_wifi_interfaces() {
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        // Add wlan0 to bridge ports
        std::fs::write(
            dir.path().join("network"),
            "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'
\tlist ports 'eth1'
\tlist ports 'wlan0'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '1'
\tlist ports 'eth0:u*'
\tlist ports 'eth1:u*'

config interface 'lan'
\toption device 'br-lan.1'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption netmask '255.255.255.0'
",
        )
        .unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        let result = get(ctx).await.unwrap();
        assert!(result.ports.contains_key("eth0"));
        assert!(result.ports.contains_key("eth1"));
        assert!(
            !result.ports.contains_key("wlan0"),
            "WiFi interfaces should be filtered from ethernet ports"
        );
    }

    #[tokio::test]
    async fn get_detects_wan_port_not_in_bridge() {
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        // WAN on eth1, which is NOT in the bridge
        std::fs::write(
            dir.path().join("network"),
            "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '1'
\tlist ports 'eth0:u*'

config interface 'lan'
\toption device 'br-lan.1'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption netmask '255.255.255.0'

config interface 'wan'
\toption device 'eth1'
\toption proto 'dhcp'
",
        )
        .unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        let result = get(ctx).await.unwrap();
        assert_eq!(
            result.wan_port.as_deref(),
            Some("eth1"),
            "WAN port should be detected even when not in bridge"
        );
        assert!(
            result.ports.contains_key("eth1"),
            "WAN port should appear in ports map"
        );
    }

    // ── set tests ──────────────────────────────────────────────

    #[tokio::test]
    async fn set_round_trip_preserves_state() {
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        let original = get(ctx.clone()).await.unwrap();
        set(
            ctx.clone(),
            DeserializeStdin(Ethernet {
                wan_ipv6: original.wan_ipv6,
                wan_port: original.wan_port.clone(),
                ports: original
                    .ports
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            Port {
                                profile: v.profile.as_ref().map(|p| ProfileIdOpt {
                                    fullname: Some(p.fullname.clone()),
                                    interface: Some(p.interface.clone()),
                                    vlan_tag: Some(p.vlan_tag),
                                }),
                                trunk: v.trunk,
                            },
                        )
                    })
                    .collect(),
            }),
        )
        .await
        .unwrap();

        let after = get(ctx).await.unwrap();
        assert_eq!(original.wan_ipv6, after.wan_ipv6);
        assert_eq!(original.wan_port, after.wan_port);
        assert_eq!(original.ports.len(), after.ports.len());
        for (name, port) in &original.ports {
            assert_eq!(
                port.profile.as_ref().map(|p| &p.interface),
                after.ports[name].profile.as_ref().map(|p| &p.interface),
                "port {name} profile mismatch"
            );
        }
    }

    #[tokio::test]
    async fn set_assigns_port_to_guest_profile() {
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        // Assign eth1 to Guest
        set(
            ctx.clone(),
            DeserializeStdin(Ethernet {
                wan_ipv6: false,
                wan_port: None,
                ports: BTreeMap::from([
                    (
                        "eth0".into(),
                        Port {
                            profile: Some(ProfileIdOpt {
                                fullname: None,
                                interface: Some("lan".into()),
                                vlan_tag: None,
                            }),
                            trunk: false,
                        },
                    ),
                    (
                        "eth1".into(),
                        Port {
                            profile: Some(ProfileIdOpt {
                                fullname: None,
                                interface: Some("guest".into()),
                                vlan_tag: None,
                            }),
                            trunk: false,
                        },
                    ),
                ]),
            }),
        )
        .await
        .unwrap();

        let after = get(ctx).await.unwrap();
        assert_eq!(
            after.ports["eth1"].profile.as_ref().unwrap().interface,
            "guest"
        );
        assert_eq!(
            after.ports["eth0"].profile.as_ref().unwrap().interface,
            "lan"
        );
    }

    #[tokio::test]
    async fn set_designates_wan_port() {
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        // Make eth1 the WAN port (no profile allowed)
        set(
            ctx.clone(),
            DeserializeStdin(Ethernet {
                wan_ipv6: false,
                wan_port: Some("eth1".into()),
                ports: BTreeMap::from([
                    (
                        "eth0".into(),
                        Port {
                            profile: Some(ProfileIdOpt {
                                fullname: None,
                                interface: Some("lan".into()),
                                vlan_tag: None,
                            }),
                            trunk: false,
                        },
                    ),
                    (
                        "eth1".into(),
                        Port {
                            profile: None,
                            trunk: false,
                        },
                    ),
                ]),
            }),
        )
        .await
        .unwrap();

        let after = get(ctx).await.unwrap();
        assert_eq!(after.wan_port.as_deref(), Some("eth1"));
        assert!(!after.wan_ipv6);
        assert!(
            after.ports.contains_key("eth1"),
            "WAN port should appear in ports map"
        );
    }

    #[tokio::test]
    async fn set_enables_wan_ipv6() {
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        set(
            ctx.clone(),
            DeserializeStdin(Ethernet {
                wan_ipv6: true,
                wan_port: Some("eth1".into()),
                ports: BTreeMap::from([
                    (
                        "eth0".into(),
                        Port {
                            profile: Some(ProfileIdOpt {
                                fullname: None,
                                interface: Some("lan".into()),
                                vlan_tag: None,
                            }),
                            trunk: false,
                        },
                    ),
                    (
                        "eth1".into(),
                        Port {
                            profile: None,
                            trunk: false,
                        },
                    ),
                ]),
            }),
        )
        .await
        .unwrap();

        let after = get(ctx).await.unwrap();
        assert_eq!(after.wan_port.as_deref(), Some("eth1"));
        assert!(after.wan_ipv6);
    }

    #[tokio::test]
    async fn set_removes_wan_when_unset() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_wan(dir.path(), true);
        let ctx = TestContext(dir.path().to_path_buf());

        // Verify WAN exists first
        let before = get(ctx.clone()).await.unwrap();
        assert!(before.wan_port.is_some());

        // Remove WAN
        set(
            ctx.clone(),
            DeserializeStdin(Ethernet {
                wan_ipv6: false,
                wan_port: None,
                ports: BTreeMap::from([
                    (
                        "eth0".into(),
                        Port {
                            profile: Some(ProfileIdOpt {
                                fullname: None,
                                interface: Some("lan".into()),
                                vlan_tag: None,
                            }),
                            trunk: false,
                        },
                    ),
                    (
                        "eth1".into(),
                        Port {
                            profile: None,
                            trunk: false,
                        },
                    ),
                    (
                        "eth2".into(),
                        Port {
                            profile: None,
                            trunk: false,
                        },
                    ),
                ]),
            }),
        )
        .await
        .unwrap();

        let after = get(ctx).await.unwrap();
        assert!(after.wan_port.is_none());
        assert!(!after.wan_ipv6);
    }

    #[tokio::test]
    async fn set_errors_wan_port_with_profile() {
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        let err = set(
            ctx,
            DeserializeStdin(Ethernet {
                wan_ipv6: false,
                wan_port: Some("eth1".into()),
                ports: BTreeMap::from([
                    (
                        "eth0".into(),
                        Port {
                            profile: None,
                            trunk: false,
                        },
                    ),
                    (
                        "eth1".into(),
                        Port {
                            profile: Some(ProfileIdOpt {
                                fullname: None,
                                interface: Some("guest".into()),
                                vlan_tag: None,
                            }),
                            trunk: false,
                        },
                    ),
                ]),
            }),
        )
        .await
        .unwrap_err();

        assert!(
            err.to_string().contains("eth1") || err.to_string().contains("WAN"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn set_moves_wan_to_different_port() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_wan(dir.path(), false);
        let ctx = TestContext(dir.path().to_path_buf());

        let before = get(ctx.clone()).await.unwrap();
        assert_eq!(before.wan_port.as_deref(), Some("eth2"));

        // Move WAN from eth2 to eth0
        set(
            ctx.clone(),
            DeserializeStdin(Ethernet {
                wan_ipv6: false,
                wan_port: Some("eth0".into()),
                ports: BTreeMap::from([
                    (
                        "eth0".into(),
                        Port {
                            profile: None,
                            trunk: false,
                        },
                    ),
                    (
                        "eth1".into(),
                        Port {
                            profile: Some(ProfileIdOpt {
                                fullname: None,
                                interface: Some("lan".into()),
                                vlan_tag: None,
                            }),
                            trunk: false,
                        },
                    ),
                    (
                        "eth2".into(),
                        Port {
                            profile: Some(ProfileIdOpt {
                                fullname: None,
                                interface: Some("guest".into()),
                                vlan_tag: None,
                            }),
                            trunk: false,
                        },
                    ),
                ]),
            }),
        )
        .await
        .unwrap();

        // Verify WAN moved to eth0 in UCI config
        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["network", "startwrt", "firewall"])
            .await
            .unwrap();
        for section in &cfgs["network"].sections {
            if let Some(iface) = section.get_typed::<NetworkInterface>().unwrap() {
                if section.name().as_deref() == Some("wan") && iface.proto == InterfaceProto::DHCP {
                    assert_eq!(iface.device, "eth0", "WAN should now point to eth0");
                }
            }
            // eth2 should be back in the bridge (no longer WAN)
            if let Some(dev) = section.get_typed::<NetworkDevice>().unwrap() {
                if dev.name == "br-lan" {
                    assert!(
                        dev.ports.contains(&"eth2".to_string()),
                        "eth2 should be back in bridge after WAN moved away"
                    );
                    assert!(
                        !dev.ports.contains(&"eth0".to_string()),
                        "eth0 (new WAN) should not be in bridge"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn set_wan_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_wan(dir.path(), true);
        let ctx = TestContext(dir.path().to_path_buf());

        let before = get(ctx.clone()).await.unwrap();
        assert_eq!(before.wan_port.as_deref(), Some("eth2"));
        assert!(before.wan_ipv6);

        // Round-trip: set with the same values
        set(
            ctx.clone(),
            DeserializeStdin(Ethernet {
                wan_ipv6: true,
                wan_port: Some("eth2".into()),
                ports: before
                    .ports
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            Port {
                                profile: v.profile.as_ref().map(|p| ProfileIdOpt {
                                    fullname: Some(p.fullname.clone()),
                                    interface: Some(p.interface.clone()),
                                    vlan_tag: Some(p.vlan_tag),
                                }),
                                trunk: v.trunk,
                            },
                        )
                    })
                    .collect(),
            }),
        )
        .await
        .unwrap();

        let after = get(ctx.clone()).await.unwrap();
        assert_eq!(
            after.wan_port.as_deref(),
            Some("eth2"),
            "WAN port should be preserved after round-trip"
        );
        assert!(
            after.wan_ipv6,
            "WAN IPv6 should be preserved after round-trip"
        );
        assert!(
            after.ports.contains_key("eth2"),
            "WAN port should appear in ports map"
        );

        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["network"])
            .await
            .unwrap();
        let wan6 = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some(DEFAULT_WAN6_INTERFACE))
            .and_then(|s| s.get_typed::<NetworkInterface>().unwrap())
            .expect("wan6 should survive the round-trip");
        assert_eq!(
            wan6.device, WAN6_DEVICE,
            "wan6 should follow the wan interface"
        );
    }

    #[tokio::test]
    async fn set_unassigned_ports_default_to_admin_when_vlan_filtering() {
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        // Assign eth0 to Guest, leave eth1 unassigned (None)
        set(
            ctx.clone(),
            DeserializeStdin(Ethernet {
                wan_ipv6: false,
                wan_port: None,
                ports: BTreeMap::from([
                    (
                        "eth0".into(),
                        Port {
                            profile: Some(ProfileIdOpt {
                                fullname: None,
                                interface: Some("guest".into()),
                                vlan_tag: None,
                            }),
                            trunk: false,
                        },
                    ),
                    (
                        "eth1".into(),
                        Port {
                            profile: None,
                            trunk: false,
                        },
                    ),
                ]),
            }),
        )
        .await
        .unwrap();

        let after = get(ctx).await.unwrap();
        assert_eq!(
            after.ports["eth0"].profile.as_ref().unwrap().interface,
            "guest"
        );
        // Unassigned port should default to Admin (vlan 1) since other profiles have non-1 vlans
        assert_eq!(
            after.ports["eth1"].profile.as_ref().unwrap().interface,
            "lan",
            "unassigned port should default to admin profile"
        );
    }

    /// Admin on VLAN 10 of br-lan, as adoption keeps a tagged stock LAN, with
    /// a Wi-Fi port on the bridge.
    fn setup_tagged_admin(dir: &std::path::Path) {
        setup_basic(dir);
        let rewrite = |name: &str, edits: &[(&str, &str)]| {
            let path = dir.join(name);
            let mut text = std::fs::read_to_string(&path).unwrap();
            for (from, to) in edits {
                assert!(text.contains(from), "{name}: {from}");
                text = text.replacen(from, to, 1);
            }
            std::fs::write(path, text).unwrap();
        };
        rewrite(
            "startwrt",
            &[("option vlan_tag '1'\n", "option vlan_tag '10'\n")],
        );
        rewrite(
            "network",
            &[
                (
                    "\tlist ports 'eth1'\n",
                    "\tlist ports 'eth1'\n\tlist ports 'wlan0'\n",
                ),
                ("option vlan '1'\n", "option vlan '10'\n"),
                ("'br-lan.1'", "'br-lan.10'"),
            ],
        );
    }

    async fn bridge_vlan_members(dir: &std::path::Path) -> BTreeMap<u16, Vec<String>> {
        let arena = Arena::new();
        let cfgs = parse_all(dir, &arena, &["network"]).await.unwrap();
        let mut members = BTreeMap::new();
        cfgs["network"]
            .try_each(|_, vlan: NetworkBridgeVlan| {
                assert!(vlan
                    .ports
                    .iter()
                    .all(|p| p.tagging == Some(NetworkVlanPortTagging::PRIMARY)));
                members.insert(
                    vlan.vlan,
                    vlan.ports.into_iter().map(|p| p.port).collect::<Vec<_>>(),
                );
                Ok::<_, Error>(())
            })
            .unwrap();
        members
    }

    #[tokio::test]
    async fn set_keeps_unassigned_and_wifi_ports_on_a_tagged_admin_vlan() {
        let dir = tempfile::tempdir().unwrap();
        setup_tagged_admin(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        set(
            ctx.clone(),
            DeserializeStdin(Ethernet {
                wan_ipv6: false,
                wan_port: None,
                ports: BTreeMap::from([
                    (
                        "eth0".into(),
                        Port {
                            profile: Some(ProfileIdOpt {
                                fullname: None,
                                interface: Some("guest".into()),
                                vlan_tag: None,
                            }),
                            trunk: false,
                        },
                    ),
                    (
                        "eth1".into(),
                        Port {
                            profile: None,
                            trunk: false,
                        },
                    ),
                ]),
            }),
        )
        .await
        .unwrap();

        let network = std::fs::read_to_string(dir.path().join("network")).unwrap();
        assert!(network.contains("option device 'br-lan.10'"), "{network}");
        assert_eq!(
            bridge_vlan_members(dir.path()).await,
            BTreeMap::from([
                (3, vec!["eth0".to_owned()]),
                (10, vec!["eth1".to_owned(), "wlan0".to_owned()]),
            ])
        );
        let after = get(ctx).await.unwrap();
        assert_eq!(
            after.ports["eth1"].profile.as_ref().unwrap().interface,
            "lan"
        );
    }

    #[tokio::test]
    async fn an_unassigned_port_save_keeps_stock_admin_filtering_and_lan_device() {
        for (device, bridge_vlan, expected) in [
            (
                "br-lan.010",
                "config bridge-vlan\n\toption device 'br-lan'\n\toption vlan '10'\n\tlist ports 'eth1:u*'\n",
                BTreeMap::from([(10, vec!["eth1".to_owned()])]),
            ),
            ("br-lan.10", "", BTreeMap::new()),
        ] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("startwrt"),
                "config profile 'lan'\n\toption fullname 'Admin'\n\toption interface 'lan'\n\toption vlan_tag '10'\n",
            )
            .unwrap();
            std::fs::write(
                dir.path().join("network"),
                format!(
                    "config device\n\toption name 'br-lan'\n\toption type 'bridge'\n\tlist ports 'eth1'\n\n\
                     config interface 'lan'\n\toption device '{device}'\n\toption proto 'static'\n\toption ipaddr '192.168.1.1/24'\n\n{bridge_vlan}"
                ),
            )
            .unwrap();

            set(
                TestContext(dir.path().to_path_buf()),
                DeserializeStdin(Ethernet {
                    wan_ipv6: false,
                    wan_port: None,
                    ports: BTreeMap::from([(
                        "eth1".into(),
                        Port {
                            profile: None,
                            trunk: false,
                        },
                    )]),
                }),
            )
            .await
            .unwrap();

            let network = std::fs::read_to_string(dir.path().join("network")).unwrap();
            assert!(
                network.contains(&format!("option device '{device}'")),
                "{network}"
            );
            assert_eq!(bridge_vlan_members(dir.path()).await, expected);
        }
    }

    #[tokio::test]
    async fn the_first_filter_keeps_a_tagged_lan_tagged_on_unassigned_ports() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("startwrt"),
            "config profile 'lan'\n\toption fullname 'Admin'\n\toption interface 'lan'\n\toption vlan_tag '10'\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("network"),
            "config device\n\toption name 'br-lan'\n\toption type 'bridge'\n\tlist ports 'eth0'\n\tlist ports 'eth1'\n\n\
             config interface 'lan'\n\toption device 'br-lan.10'\n\toption proto 'static'\n\toption ipaddr '192.168.1.1/24'\n",
        )
        .unwrap();

        let ctx = TestContext(dir.path().to_path_buf());
        let requested = Ethernet {
            wan_ipv6: false,
            wan_port: None,
            ports: BTreeMap::from([
                (
                    "eth0".into(),
                    Port {
                        profile: None,
                        trunk: false,
                    },
                ),
                (
                    "eth1".into(),
                    Port {
                        profile: None,
                        trunk: true,
                    },
                ),
            ]),
        };
        for _ in 0..2 {
            set(ctx.clone(), DeserializeStdin(requested.clone()))
                .await
                .unwrap();
            let current = get(ctx.clone()).await.unwrap();
            assert!(!current.ports["eth0"].trunk);
            assert!(current.ports["eth1"].trunk);
            assert_eq!(lan_device(&ctx).await, "br-lan.10");
            assert_eq!(
                vlan_members(&ctx).await[&10],
                ["eth0:t".to_owned(), "eth1:t".to_owned()]
            );
        }
    }

    #[tokio::test]
    async fn choosing_admin_on_a_flat_bridge_keeps_it_flat() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("startwrt"),
            "config profile 'lan'\n\toption fullname 'Admin'\n\toption interface 'lan'\n\toption vlan_tag '1'\n",
        )
        .unwrap();
        let network = "config device\n\toption name 'br-lan'\n\toption type 'bridge'\n\tlist ports 'eth0'\n\tlist ports 'eth1'\n\tlist ports 'wlan0'\n\n\
                       config interface 'lan'\n\toption device 'br-lan'\n\toption proto 'static'\n\toption ipaddr '192.168.1.1/24'\n";
        std::fs::write(dir.path().join("network"), network).unwrap();

        set(
            TestContext(dir.path().to_path_buf()),
            DeserializeStdin(Ethernet {
                wan_ipv6: false,
                wan_port: None,
                ports: BTreeMap::from([
                    (
                        "eth0".into(),
                        Port {
                            profile: Some(ProfileIdOpt {
                                fullname: None,
                                interface: Some("lan".into()),
                                vlan_tag: None,
                            }),
                            trunk: false,
                        },
                    ),
                    (
                        "eth1".into(),
                        Port {
                            profile: None,
                            trunk: false,
                        },
                    ),
                ]),
            }),
        )
        .await
        .unwrap();

        let after = std::fs::read_to_string(dir.path().join("network")).unwrap();
        assert!(!after.contains("bridge-vlan"), "{after}");
        assert!(after.contains("option device 'br-lan'\n"), "{after}");
    }

    #[tokio::test]
    async fn set_keeps_admin_vlan_when_last_admin_port_reassigned() {
        // Regression for the Admin-VLAN-drop bug: on real hardware the AP
        // netdevs are attached to br-lan at runtime by hostapd and are NOT
        // listed in the `network` bridge `ports`.  Here the bridge has a
        // single ethernet member (eth0) and no wireless ports in config.
        // Moving eth0 (the only Admin port) to Guest leaves Admin with zero
        // ports — the buggy `if ports.is_empty() && vlan == 1` skip then
        // deleted the VLAN-1 bridge-vlan section entirely, taking down the
        // gateway (br-lan.1) and the default-network WiFi SSID.
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path()); // startwrt: lan(vlan 1) + guest(vlan 3); firewall
                                 // Single-port bridge, no wireless in config (mirrors real hardware).
        std::fs::write(
            dir.path().join("network"),
            "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '1'
\tlist ports 'eth0:u*'

config interface 'lan'
\toption device 'br-lan.1'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption netmask '255.255.255.0'

config interface 'guest'
\toption device 'br-lan.3'
\toption proto 'static'
\toption ipaddr '192.168.3.1'
\toption netmask '255.255.255.0'
",
        )
        .unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        // Move eth0 (the only Admin port) to Guest.
        set(
            ctx.clone(),
            DeserializeStdin(Ethernet {
                wan_ipv6: false,
                wan_port: None,
                ports: BTreeMap::from([(
                    "eth0".into(),
                    Port {
                        profile: Some(ProfileIdOpt {
                            fullname: None,
                            interface: Some("guest".into()),
                            vlan_tag: None,
                        }),
                        trunk: false,
                    },
                )]),
            }),
        )
        .await
        .unwrap();

        // The Admin VLAN (1) section must still exist so br-lan.1 and the
        // default-network SSID keep their bridge VLAN, even though it now has
        // no member ports.
        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["network", "startwrt", "firewall"])
            .await
            .unwrap();
        let mut vlans: Vec<u16> = Vec::new();
        for section in &cfgs["network"].sections {
            if let Some(v) = section.get_typed::<NetworkBridgeVlan>().unwrap() {
                if v.device == "br-lan" {
                    vlans.push(v.vlan);
                }
            }
        }
        assert!(
            vlans.contains(&1),
            "Admin VLAN 1 must survive even with no assigned ports (got vlans: {vlans:?})"
        );
        assert!(
            vlans.contains(&101) || vlans.contains(&3),
            "Guest VLAN should be present too (got vlans: {vlans:?})"
        );
    }

    // ── set_config unit tests (in-memory, no disk I/O) ─────────

    #[tokio::test]
    async fn set_config_removes_old_bridge_vlans() {
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, &["network", "startwrt", "firewall"])
            .await
            .unwrap();

        // Count bridge-vlan sections before
        let before_count = cfgs["network"]
            .sections
            .iter()
            .filter(|s| s.get::<NetworkBridgeVlan>().is_ok())
            .count();
        assert!(before_count > 0, "fixture should have bridge-vlans");

        let ethernet = Ethernet {
            wan_ipv6: false,
            wan_port: None,
            ports: BTreeMap::from([
                (
                    "eth0".into(),
                    Port {
                        profile: None,
                        trunk: false,
                    },
                ),
                (
                    "eth1".into(),
                    Port {
                        profile: None,
                        trunk: false,
                    },
                ),
            ]),
        };
        set_from_config(&ctx, &mut cfgs, &ethernet).unwrap();

        // All old bridge-vlans should be replaced
        let after_vlans: Vec<_> = cfgs["network"]
            .sections
            .iter()
            .filter_map(|s| s.get::<NetworkBridgeVlan>().ok())
            .collect();

        // With no port assignments and vlan_tag 1 for admin (only profile in play
        // when no ports assigned to non-admin), the admin vlan=1 with empty ports
        // is skipped, but guest vlan=3 should still be created (even with empty ports)
        for vlan in &after_vlans {
            assert_eq!(vlan.device, "br-lan");
        }
    }

    #[tokio::test]
    async fn set_config_creates_wan_interfaces() {
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, &["network", "startwrt", "firewall"])
            .await
            .unwrap();

        let ethernet = Ethernet {
            wan_ipv6: true,
            wan_port: Some("eth1".into()),
            ports: BTreeMap::from([
                (
                    "eth0".into(),
                    Port {
                        profile: None,
                        trunk: false,
                    },
                ),
                (
                    "eth1".into(),
                    Port {
                        profile: None,
                        trunk: false,
                    },
                ),
            ]),
        };
        set_from_config(&ctx, &mut cfgs, &ethernet).unwrap();

        // Should have wan (DHCP) and wan6 (DHCPv6) interfaces
        let mut found_wan = false;
        let mut found_wan6 = false;
        for section in &cfgs["network"].sections {
            if let Some(iface) = section.get_typed::<NetworkInterface>().unwrap() {
                if section.name().as_deref() == Some("wan") && iface.proto == InterfaceProto::DHCP {
                    assert_eq!(iface.device, "eth1");
                    found_wan = true;
                }
                if section.name().as_deref() == Some("wan6")
                    && iface.proto == InterfaceProto::DHCPV6
                {
                    assert_eq!(iface.device, WAN6_DEVICE);
                    found_wan6 = true;
                }
            }
        }
        assert!(found_wan, "WAN interface should be created");
        assert!(found_wan6, "WAN6 interface should be created");
    }

    #[tokio::test]
    async fn set_config_excludes_wan_port_from_bridge() {
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, &["network", "startwrt", "firewall"])
            .await
            .unwrap();

        let ethernet = Ethernet {
            wan_ipv6: false,
            wan_port: Some("eth1".into()),
            ports: BTreeMap::from([
                (
                    "eth0".into(),
                    Port {
                        profile: None,
                        trunk: false,
                    },
                ),
                (
                    "eth1".into(),
                    Port {
                        profile: None,
                        trunk: false,
                    },
                ),
            ]),
        };
        set_from_config(&ctx, &mut cfgs, &ethernet).unwrap();

        // Bridge should only contain eth0 (eth1 is WAN)
        for section in &cfgs["network"].sections {
            if let Some(dev) = section.get_typed::<NetworkDevice>().unwrap() {
                if dev.name == "br-lan" {
                    assert!(
                        dev.ports.contains(&"eth0".to_string()),
                        "eth0 should be in bridge"
                    );
                    assert!(
                        !dev.ports.contains(&"eth1".to_string()),
                        "WAN port eth1 should NOT be in bridge"
                    );
                }
            }
        }
    }

    // ── find_lan_bridge tests ──────────────────────────────────

    #[tokio::test]
    async fn set_preserves_wifi_bridge_ports() {
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        // Add wlan0 to bridge ports
        std::fs::write(
            dir.path().join("network"),
            "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'
\tlist ports 'eth1'
\tlist ports 'wlan0'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '1'
\tlist ports 'eth0:u*'
\tlist ports 'eth1:u*'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '3'

config interface 'lan'
\toption device 'br-lan.1'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption netmask '255.255.255.0'

config interface 'guest'
\toption device 'br-lan.3'
\toption proto 'static'
\toption ipaddr '192.168.3.1'
\toption netmask '255.255.255.0'
",
        )
        .unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        // Change eth0 to Guest profile — wlan0 should be preserved
        set(
            ctx.clone(),
            DeserializeStdin(Ethernet {
                wan_ipv6: false,
                wan_port: None,
                ports: BTreeMap::from([
                    (
                        "eth0".into(),
                        Port {
                            profile: Some(ProfileIdOpt {
                                fullname: None,
                                interface: Some("guest".into()),
                                vlan_tag: None,
                            }),
                            trunk: false,
                        },
                    ),
                    (
                        "eth1".into(),
                        Port {
                            profile: Some(ProfileIdOpt {
                                fullname: None,
                                interface: Some("lan".into()),
                                vlan_tag: None,
                            }),
                            trunk: false,
                        },
                    ),
                ]),
            }),
        )
        .await
        .unwrap();

        // Verify wlan0 is still in the bridge
        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["network", "startwrt", "firewall"])
            .await
            .unwrap();
        for section in &cfgs["network"].sections {
            if let Some(dev) = section.get_typed::<NetworkDevice>().unwrap() {
                if dev.name == "br-lan" {
                    assert!(
                        dev.ports.contains(&"wlan0".to_string()),
                        "wlan0 should be preserved in bridge after ethernet.set, got: {:?}",
                        dev.ports
                    );
                    assert!(dev.ports.contains(&"eth0".to_string()));
                    assert!(dev.ports.contains(&"eth1".to_string()));
                    return;
                }
            }
        }
        panic!("br-lan bridge device not found");
    }

    /// `setup_basic` plus a recorded USB port in the Guest profile.
    fn setup_usb(dir: &std::path::Path) {
        setup_basic(dir);
        let network = std::fs::read_to_string(dir.join("network")).unwrap();
        let network = network
            .replacen(
                "\tlist ports 'eth1'\n",
                "\tlist ports 'eth1'\n\tlist ports 'usb_eth0'\n",
                1,
            )
            .replace(
                "\toption vlan '3'\n",
                "\toption vlan '3'\n\tlist ports 'usb_eth0:u*'\n",
            );
        std::fs::write(dir.join("network"), network).unwrap();
        let mut startwrt = std::fs::read_to_string(dir.join("startwrt")).unwrap();
        startwrt.push_str("\nconfig usb_port 'usb_eth0'\n\toption path 'c:1.4'\n");
        std::fs::write(dir.join("startwrt"), startwrt).unwrap();
    }

    fn admin_port() -> Port<ProfileIdOpt> {
        Port {
            profile: Some(ProfileIdOpt {
                fullname: None,
                interface: Some("lan".into()),
                vlan_tag: None,
            }),
            trunk: false,
        }
    }

    #[tokio::test]
    async fn info_lists_usb_ports() {
        let dir = tempfile::tempdir().unwrap();
        setup_usb(dir.path());
        let info = info(TestContext(dir.path().to_path_buf())).await.unwrap();
        assert_eq!(
            info.ethernet.ports["usb_eth0"]
                .profile
                .as_ref()
                .map(|p| p.interface.as_str()),
            Some("guest")
        );
        assert_eq!(info.usb_ports.len(), 1);
        assert!(!info.usb_ports["usb_eth0"].active);
    }

    #[tokio::test]
    async fn set_keeps_usb_ports_the_request_omits() {
        let dir = tempfile::tempdir().unwrap();
        setup_usb(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());
        set(
            ctx.clone(),
            DeserializeStdin(Ethernet {
                wan_ipv6: false,
                wan_port: None,
                ports: BTreeMap::from([
                    ("eth0".into(), admin_port()),
                    ("eth1".into(), admin_port()),
                ]),
            }),
        )
        .await
        .unwrap();
        let after = get(ctx).await.unwrap();
        assert_eq!(
            after.ports["usb_eth0"]
                .profile
                .as_ref()
                .map(|p| p.interface.as_str()),
            Some("guest")
        );
        assert_eq!(
            after.ports["eth1"]
                .profile
                .as_ref()
                .map(|p| p.interface.as_str()),
            Some("lan")
        );
    }

    #[tokio::test]
    async fn set_leaves_out_a_usb_port_removed_since_the_request_was_read() {
        let dir = tempfile::tempdir().unwrap();
        setup_usb(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());
        let stale = get(ctx.clone()).await.unwrap();
        assert!(stale.ports.contains_key("usb_eth0"));
        let sys = crate::usb_ports::Sys::at(dir.path().join("sys"));
        crate::usb_ports::remove(&sys, dir.path(), "usb_eth0", false)
            .await
            .unwrap();

        set(
            ctx.clone(),
            DeserializeStdin(Ethernet {
                wan_ipv6: false,
                wan_port: None,
                ports: stale
                    .ports
                    .into_iter()
                    .map(|(name, port)| {
                        let port = Port {
                            profile: port.profile.map(Into::into),
                            trunk: port.trunk,
                        };
                        (name, port)
                    })
                    .collect(),
            }),
        )
        .await
        .unwrap();
        let after = get(ctx).await.unwrap();
        assert_eq!(after.ports.keys().collect::<Vec<_>>(), ["eth0", "eth1"]);
        let network = std::fs::read_to_string(dir.path().join("network")).unwrap();
        assert!(!network.contains("usb_eth0"), "{network}");
    }

    #[tokio::test]
    async fn set_refuses_a_usb_port_as_wan() {
        let dir = tempfile::tempdir().unwrap();
        setup_usb(dir.path());
        let before = std::fs::read_to_string(dir.path().join("network")).unwrap();
        let err = set(
            TestContext(dir.path().to_path_buf()),
            DeserializeStdin(Ethernet {
                wan_ipv6: false,
                wan_port: Some("usb_eth0".into()),
                ports: BTreeMap::from([
                    ("eth0".into(), admin_port()),
                    ("eth1".into(), admin_port()),
                    (
                        "usb_eth0".into(),
                        Port {
                            profile: None,
                            trunk: false,
                        },
                    ),
                ]),
            }),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("USB port"), "{err}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("network")).unwrap(),
            before
        );
    }

    #[tokio::test]
    async fn set_refuses_a_usb_port_as_trunk() {
        let dir = tempfile::tempdir().unwrap();
        setup_usb(dir.path());
        let before = std::fs::read_to_string(dir.path().join("network")).unwrap();
        let err = set(
            TestContext(dir.path().to_path_buf()),
            DeserializeStdin(Ethernet {
                wan_ipv6: false,
                wan_port: None,
                ports: BTreeMap::from([
                    ("eth0".into(), admin_port()),
                    ("eth1".into(), admin_port()),
                    (
                        "usb_eth0".into(),
                        Port {
                            profile: None,
                            trunk: true,
                        },
                    ),
                ]),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidTrunkPort);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("network")).unwrap(),
            before
        );
    }

    #[tokio::test]
    async fn preview_refuses_what_set_refuses_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        setup_usb(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());
        let before = std::fs::read_to_string(dir.path().join("network")).unwrap();
        let preview = |eth1, usb_eth0, wan_port: Option<&str>| {
            super::set(
                ctx.clone(),
                DeserializeStdin(super::EthernetSetRequest {
                    ethernet: Ethernet {
                        wan_ipv6: false,
                        wan_port: wan_port.map(Into::into),
                        ports: BTreeMap::from([
                            ("eth0".into(), admin_port()),
                            ("eth1".into(), eth1),
                            ("usb_eth0".into(), usb_eth0),
                        ]),
                    },
                    preview: true,
                }),
            )
        };
        let trunk = |profile| Port {
            profile,
            trunk: true,
        };
        let plain = || Port {
            profile: None,
            trunk: false,
        };

        let err = preview(trunk(admin_port().profile), plain(), None)
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidTrunkPort);
        let err = preview(admin_port(), trunk(None), None).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidTrunkPort);
        let err = preview(admin_port(), plain(), Some("eth1"))
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::WanPortWithProfile);

        let result = preview(trunk(None), plain(), None).await.unwrap();
        assert!(result.leaving_profile.is_empty());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("network")).unwrap(),
            before
        );
    }

    #[tokio::test]
    async fn find_lan_bridge_prefers_br_lan() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("network"),
            "\
config device
\toption name 'br-other'
\toption type 'bridge'
\tlist ports 'eth0'

config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth1'
",
        )
        .unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["network"])
            .await
            .unwrap();
        let bridge = find_lan_bridge(&cfgs).unwrap().unwrap();
        assert_eq!(bridge.name, "br-lan");
    }

    #[tokio::test]
    async fn find_lan_bridge_falls_back_to_any_bridge() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("network"),
            "\
config device
\toption name 'br-custom'
\toption type 'bridge'
\tlist ports 'eth0'
",
        )
        .unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["network"])
            .await
            .unwrap();
        let bridge = find_lan_bridge(&cfgs).unwrap().unwrap();
        assert_eq!(bridge.name, "br-custom");
    }

    #[tokio::test]
    async fn find_lan_bridge_returns_none_when_no_bridge() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("network"), "").unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["network"])
            .await
            .unwrap();
        assert!(find_lan_bridge(&cfgs).unwrap().is_none());
    }

    // ── trunk ports ────────────────────────────────────────────

    fn guest() -> ProfileIdOpt {
        ProfileIdOpt {
            fullname: None,
            interface: Some("guest".into()),
            vlan_tag: None,
        }
    }

    /// `vlan -> "port:tagging"` members of every br-lan VLAN on disk.
    async fn vlan_members(ctx: &TestContext) -> BTreeMap<u16, Vec<String>> {
        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["network"])
            .await
            .unwrap();
        let mut out = BTreeMap::new();
        for section in &cfgs["network"].sections {
            if let Some(v) = section.get_typed::<NetworkBridgeVlan>().unwrap() {
                if v.device == "br-lan" {
                    out.insert(v.vlan, v.ports.iter().map(ToString::to_string).collect());
                }
            }
        }
        out
    }

    async fn lan_device(ctx: &TestContext) -> String {
        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["network"])
            .await
            .unwrap();
        let mut device = None;
        for section in &cfgs["network"].sections {
            if section.name().as_deref() == Some("lan") {
                device = Some(section.get::<NetworkInterface>().unwrap().device);
            }
        }
        device.unwrap()
    }

    #[tokio::test]
    async fn get_reports_trunk_port() {
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        std::fs::write(
            dir.path().join("network"),
            "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'
\tlist ports 'eth1'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '1'
\tlist ports 'eth0:t'
\tlist ports 'eth1:u*'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '3'
\tlist ports 'eth0:t'

config interface 'lan'
\toption device 'br-lan.1'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption netmask '255.255.255.0'

config interface 'guest'
\toption device 'br-lan.3'
\toption proto 'static'
\toption ipaddr '192.168.3.1'
\toption netmask '255.255.255.0'
",
        )
        .unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        let result = get(ctx).await.unwrap();
        assert!(result.ports["eth0"].trunk);
        assert!(result.ports["eth0"].profile.is_none());
        assert!(!result.ports["eth1"].trunk);
        assert_eq!(result.ports["eth1"].profile.as_ref().unwrap().vlan_tag, 1);
    }

    #[tokio::test]
    async fn get_reports_trunk_port_untagged_in_a_vlan_of_no_profile() {
        // VLAN 4000 belongs to no profile, so eth0's untagged membership there
        // says nothing about which profile it serves: it is still a trunk.
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        std::fs::write(
            dir.path().join("network"),
            "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'
\tlist ports 'eth1'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '1'
\tlist ports 'eth0:t'
\tlist ports 'eth1:u*'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '3'
\tlist ports 'eth0:t'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '4000'
\tlist ports 'eth0:u*'

config interface 'lan'
\toption device 'br-lan.1'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption netmask '255.255.255.0'

config interface 'guest'
\toption device 'br-lan.3'
\toption proto 'static'
\toption ipaddr '192.168.3.1'
\toption netmask '255.255.255.0'
",
        )
        .unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        let result = get(ctx).await.unwrap();
        assert!(result.ports["eth0"].trunk);
        assert!(result.ports["eth0"].profile.is_none());
        assert!(!result.ports["eth1"].trunk);
    }

    #[tokio::test]
    async fn get_reports_port_with_untagged_membership_as_not_trunk() {
        // Tagged in every VLAN but untagged in one: that port delivers one
        // profile's frames untagged, so it is that profile's port, not a trunk.
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        std::fs::write(
            dir.path().join("network"),
            "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'
\tlist ports 'eth1'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '1'
\tlist ports 'eth0:t'
\tlist ports 'eth1:u*'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '3'
\tlist ports 'eth0:u*'

config interface 'lan'
\toption device 'br-lan.1'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption netmask '255.255.255.0'

config interface 'guest'
\toption device 'br-lan.3'
\toption proto 'static'
\toption ipaddr '192.168.3.1'
\toption netmask '255.255.255.0'
",
        )
        .unwrap();
        let ctx = TestContext(dir.path().to_path_buf());

        let result = get(ctx).await.unwrap();
        assert!(!result.ports["eth0"].trunk);
        assert_eq!(result.ports["eth0"].profile.as_ref().unwrap().vlan_tag, 3);
    }

    #[tokio::test]
    async fn set_trunk_port_has_no_untagged_membership() {
        // Across a trunk being set and the other port moving between profiles,
        // every membership the trunk holds is tagged and it is in every VLAN.
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        let ethernet = |eth1: Option<ProfileIdOpt>| {
            DeserializeStdin(Ethernet {
                wan_ipv6: false,
                wan_port: None,
                ports: BTreeMap::from([
                    (
                        "eth0".into(),
                        Port {
                            profile: None,
                            trunk: true,
                        },
                    ),
                    (
                        "eth1".into(),
                        Port {
                            profile: eth1,
                            trunk: false,
                        },
                    ),
                ]),
            })
        };

        for eth1 in [Some(guest()), None, Some(guest())] {
            set(ctx.clone(), ethernet(eth1)).await.unwrap();
            let vlans = vlan_members(&ctx).await;
            assert_eq!(vlans.len(), 2, "both profiles keep a VLAN");
            for (vlan, members) in &vlans {
                let eth0: Vec<_> = members.iter().filter(|m| m.starts_with("eth0")).collect();
                assert_eq!(eth0, vec!["eth0:t"], "trunk membership in VLAN {vlan}");
            }
            assert!(get(ctx.clone()).await.unwrap().ports["eth0"].trunk);
        }
    }

    #[tokio::test]
    async fn set_trunk_port_joins_every_vlan_tagged() {
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        set(
            ctx.clone(),
            DeserializeStdin(Ethernet {
                wan_ipv6: false,
                wan_port: None,
                ports: BTreeMap::from([
                    (
                        "eth0".into(),
                        Port {
                            profile: None,
                            trunk: true,
                        },
                    ),
                    (
                        "eth1".into(),
                        Port {
                            profile: Some(guest()),
                            trunk: false,
                        },
                    ),
                ]),
            }),
        )
        .await
        .unwrap();

        let vlans = vlan_members(&ctx).await;
        assert_eq!(vlans[&1], vec!["eth0:t".to_string()]);
        assert_eq!(vlans[&3], vec!["eth0:t".to_string(), "eth1:u*".into()]);

        let after = get(ctx.clone()).await.unwrap();
        assert!(after.ports["eth0"].trunk);
        assert!(after.ports["eth0"].profile.is_none());
        assert_eq!(after.ports["eth1"].profile.as_ref().unwrap().vlan_tag, 3);

        // Back to a plain Admin port: no tagged membership survives.
        set(
            ctx.clone(),
            DeserializeStdin(Ethernet {
                wan_ipv6: false,
                wan_port: None,
                ports: BTreeMap::from([
                    (
                        "eth0".into(),
                        Port {
                            profile: None,
                            trunk: false,
                        },
                    ),
                    (
                        "eth1".into(),
                        Port {
                            profile: Some(guest()),
                            trunk: false,
                        },
                    ),
                ]),
            }),
        )
        .await
        .unwrap();
        let vlans = vlan_members(&ctx).await;
        assert_eq!(vlans[&1], vec!["eth0:u*".to_string()]);
        assert_eq!(vlans[&3], vec!["eth1:u*".to_string()]);
        assert!(!get(ctx).await.unwrap().ports["eth0"].trunk);
    }

    #[tokio::test]
    async fn set_trunk_lifecycle_preserves_admin_vlan() {
        let dir = tempfile::tempdir().unwrap();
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
        std::fs::write(
            dir.path().join("network"),
            "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'
\tlist ports 'eth1'

config interface 'lan'
\toption device 'br-lan'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption netmask '255.255.255.0'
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
",
        )
        .unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        let mut layout = Ethernet {
            wan_ipv6: false,
            wan_port: None,
            ports: BTreeMap::from([
                (
                    "eth0".into(),
                    Port {
                        profile: None,
                        trunk: true,
                    },
                ),
                (
                    "eth1".into(),
                    Port {
                        profile: None,
                        trunk: false,
                    },
                ),
            ]),
        };

        set(ctx.clone(), DeserializeStdin(layout.clone()))
            .await
            .unwrap();
        let vlans = vlan_members(&ctx).await;
        assert_eq!(vlans[&1], vec!["eth0:t".to_string(), "eth1:u*".into()]);
        assert_eq!(lan_device(&ctx).await, "br-lan.1");
        let after = get(ctx.clone()).await.unwrap();
        assert!(after.ports["eth0"].trunk);
        assert_eq!(after.ports["eth1"].profile.as_ref().unwrap().vlan_tag, 1);

        layout.ports.get_mut("eth0").unwrap().trunk = false;
        set(ctx.clone(), DeserializeStdin(layout.clone()))
            .await
            .unwrap();
        assert_eq!(lan_device(&ctx).await, "br-lan.1");
        assert_eq!(
            vlan_members(&ctx).await[&1],
            vec!["eth0:u*".to_string(), "eth1:u*".into()]
        );
        let after = get(ctx.clone()).await.unwrap();
        for port in after.ports.values() {
            assert!(!port.trunk);
            assert_eq!(port.profile.as_ref().unwrap().vlan_tag, 1);
        }

        layout.ports.get_mut("eth0").unwrap().trunk = true;
        layout.wan_port = Some("eth1".into());
        set(ctx.clone(), DeserializeStdin(layout.clone()))
            .await
            .unwrap();

        layout.ports.get_mut("eth0").unwrap().trunk = false;
        layout.wan_port = Some("eth0".into());
        set(ctx.clone(), DeserializeStdin(layout)).await.unwrap();
        assert_eq!(lan_device(&ctx).await, "br-lan.1");
        assert_eq!(vlan_members(&ctx).await[&1], vec!["eth1:u*".to_string()]);
        let after = get(ctx).await.unwrap();
        assert_eq!(after.wan_port.as_deref(), Some("eth0"));
        assert_eq!(after.ports["eth1"].profile.as_ref().unwrap().vlan_tag, 1);
    }

    #[tokio::test]
    async fn set_rejects_trunk_with_profile() {
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());

        let err = set(
            ctx,
            DeserializeStdin(Ethernet {
                wan_ipv6: false,
                wan_port: None,
                ports: BTreeMap::from([(
                    "eth0".into(),
                    Port {
                        profile: Some(guest()),
                        trunk: true,
                    },
                )]),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidTrunkPort);
    }

    #[tokio::test]
    async fn set_rejects_wan_trunk() {
        let dir = tempfile::tempdir().unwrap();
        setup_with_wan(dir.path(), false);
        let ctx = TestContext(dir.path().to_path_buf());

        let err = set(
            ctx,
            DeserializeStdin(Ethernet {
                wan_ipv6: false,
                wan_port: Some("eth2".into()),
                ports: BTreeMap::from([(
                    "eth2".into(),
                    Port {
                        profile: None,
                        trunk: true,
                    },
                )]),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidTrunkPort);
    }

    #[tokio::test]
    async fn changed_vlan_ports_skips_port_becoming_trunk() {
        let dir = tempfile::tempdir().unwrap();
        setup_basic(dir.path());
        let ctx = TestContext(dir.path().to_path_buf());
        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["network", "startwrt", "firewall"])
            .await
            .unwrap();
        let lookup = profiles::Lookup::parse(ctx.clone(), &cfgs).unwrap();
        let old = HashMap::from([("eth0".to_string(), Some(1)), ("eth1".to_string(), None)]);

        let requested = BTreeMap::from([
            (
                "eth0".to_string(),
                Port {
                    profile: None,
                    trunk: true,
                },
            ),
            (
                "eth1".to_string(),
                Port {
                    profile: Some(guest()),
                    trunk: false,
                },
            ),
        ]);
        let changed = changed_vlan_ports(&requested, &old, &lookup).unwrap();
        assert_eq!(changed, HashSet::from(["eth1".to_string()]));

        // Leaving the trunk for a profile is a move.
        let old = HashMap::from([("eth0".to_string(), None)]);
        let requested = BTreeMap::from([(
            "eth0".to_string(),
            Port {
                profile: Some(guest()),
                trunk: false,
            },
        )]);
        let changed = changed_vlan_ports(&requested, &old, &lookup).unwrap();
        assert_eq!(changed, HashSet::from(["eth0".to_string()]));
    }
}
