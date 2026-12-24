//! What an access point writes to its own configs.
//!
//! An access point bridges its uplink, its Wi-Fi passwords and its access ports
//! onto the main router's profile VLANs and routes nothing. It holds no setting
//! of its own: the base layout is written at adoption, and every profile,
//! password, port assignment, the country, the admin login and the time zone
//! are the main router's last payload. An interface, VLAN or Wi-Fi network the payload did not name is
//! removed on apply.
//!
//! Serving is a state of its UCI, not of the running system: while dark, every
//! radio is disabled and every access port's device is disabled, so netifd and
//! hostapd bring nothing up at boot until the daemon decides to serve
//! (`liveness`). An access point in the role boots dark (`boot_dark`). The
//! recorded payload denotes successfully reloaded configuration. Its absence
//! requires a full apply even at the last recorded generation.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use uciedit::openwrt::{
    DeviceType, FirewallTarget, InterfaceProto, NetworkBridgeVlan, NetworkDevice, NetworkInterface,
    WifiDevice, WifiDynamicVlan, WifiInterface, WifiMode, WifiStation,
};
use uciedit::{dump_all, parse_all, Arena, Configs, TypedSection};

use crate::access_points::{
    self, AdminLogin, InterruptionCause, ProfileSpec, RouterRole, SyncSnapshot,
};
use crate::backhaul::{
    self, ensure_backhaul_interface, ensure_udp_rule, ensure_zone, remove_zone, BACKHAUL_INTERFACE,
    BACKHAUL_ZONE,
};
use crate::ethernet::{
    find_lan_bridge, is_wireless_port, DEFAULT_LAN_BRIDGE, DEFAULT_WAN6_INTERFACE,
    DEFAULT_WAN_INTERFACE,
};
use crate::lan::LAN_INTERFACE;
use crate::prelude::*;
use crate::profiles::DEFAULT_ADMIN_VLAN;
use crate::trunk::member;

/// Present while the main router's payload format is newer than this firmware
/// reads. Outside the sysupgrade keep list: new firmware starts without it.
const NEEDS_UPDATE_PATH: &str = "/etc/startwrt/needs-update";
/// Committed network settings and time zone, without the admin login.
const PAYLOAD_PATH: &str = "/etc/startwrt/ap-payload.json";
const CONFIGS: &[&str] = &["network", "firewall", "dhcp", "wireless"];

/// Serializes payload application, serving transitions, adoption and release.
pub(crate) static STATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static SERVING: AtomicBool = AtomicBool::new(false);

pub fn serving() -> bool {
    SERVING.load(Ordering::Relaxed)
}

/// The caller must hold STATE_LOCK through the write and service reload.
pub(crate) fn record_serving(serve: bool) {
    SERVING.store(serve, Ordering::Relaxed);
}

/// A port's netifd device; `enabled '0'` keeps its link down.
#[derive(Debug, TypedSection)]
#[uci(ty = "device")]
struct PortDevice {
    name: String,
    enabled: Option<bool>,
}

/// The main router's payload needs newer firmware than this.
pub fn needs_update() -> bool {
    std::path::Path::new(NEEDS_UPDATE_PATH).exists()
}

/// Records whether the main router's payload format is readable here; true when
/// it is.
pub fn check_format(main_format: u32) -> bool {
    let readable = main_format <= access_points::SYNC_FORMAT;
    if readable {
        let _ = std::fs::remove_file(NEEDS_UPDATE_PATH);
    } else if !needs_update() {
        let _ = std::fs::write(NEEDS_UPDATE_PATH, main_format.to_string());
        crate::activity::log(
            "access-point",
            "needs-update",
            false,
            &format!(
                "The main router sends configuration format {main_format}; this firmware reads up to {}. \
                 Update this access point from the main router.",
                access_points::SYNC_FORMAT
            ),
            None,
        );
    }
    readable
}

fn bridge_name(cfgs: &Configs) -> Result<String, Error> {
    Ok(find_lan_bridge(cfgs)?
        .map(|d| d.name)
        .unwrap_or_else(|| DEFAULT_LAN_BRIDGE.to_string()))
}

/// The device the stock `wan` interface sits on: the board's designated uplink.
pub fn uplink_from_wan(cfgs: &Configs) -> Option<String> {
    cfgs["network"]
        .sections
        .iter()
        .find(|s| s.name().as_deref() == Some(DEFAULT_WAN_INTERFACE))
        .and_then(|s| s.get::<NetworkInterface>().ok())
        .map(|i| i.device)
}

fn set_bridge_vlan(cfgs: &mut Configs, vlan: NetworkBridgeVlan) -> Result<(), Error> {
    for section in &mut cfgs["network"].sections {
        let Ok(existing) = section.get::<NetworkBridgeVlan>() else {
            continue;
        };
        if existing.device == vlan.device && existing.vlan == vlan.vlan {
            section.set(&vlan)?;
            return Ok(());
        }
    }
    cfgs["network"].append(&vlan, None)?;
    Ok(())
}

/// A bridge member with no address: hostapd and access ports join it, the
/// main router serves it.
fn set_memberless_interface(cfgs: &mut Configs, name: &str, device: String) -> Result<(), Error> {
    for section in &mut cfgs["network"].sections {
        if section.name().as_deref() != Some(name) {
            continue;
        }
        if section.ty() != "interface" {
            continue;
        }
        section.set(&NetworkInterface {
            device,
            proto: InterfaceProto::NONE,
            ..Default::default()
        })?;
        return Ok(());
    }
    cfgs["network"].append(
        &NetworkInterface {
            device,
            proto: InterfaceProto::NONE,
            ..Default::default()
        },
        Some(name),
    )?;
    Ok(())
}

/// The uplink in the bridge, the backhaul VLAN untagged on it, the Admin VLAN
/// tagged, no WAN, no addresses, no DHCP, no LAN or WAN zones. The backhaul
/// admits adoption and the tunnel; management reaches the access point
/// through the tunnel alone. The backhaul moves off any of the profile tags.
pub fn write_base_layout(
    cfgs: &mut Configs,
    uplink: &str,
    profile_tags: &BTreeSet<u16>,
) -> Result<(), Error> {
    let bridge = bridge_name(cfgs)?;
    let mut avoid = profile_tags.clone();
    avoid.insert(DEFAULT_ADMIN_VLAN);
    let previous = backhaul::recorded_vlan(cfgs, &bridge);
    let vlan = backhaul::choose_vlan(cfgs, &bridge, &avoid);
    if let Some(previous) = previous.filter(|p| *p != vlan) {
        cfgs["network"].sections.retain(|s| {
            !s.get::<NetworkBridgeVlan>()
                .is_ok_and(|v| v.device == bridge && v.vlan == previous)
        });
    }
    let mut found = false;
    for section in &mut cfgs["network"].sections {
        let Ok(mut dev) = section.get::<NetworkDevice>() else {
            continue;
        };
        if dev.ty != Some(DeviceType::BRIDGE) || dev.name != bridge {
            continue;
        }
        found = true;
        if !dev.ports.iter().any(|p| p == uplink) {
            dev.ports.push(uplink.to_string());
            section.set(&dev)?;
        }
    }
    if !found {
        cfgs["network"].append(
            &NetworkDevice {
                name: bridge.clone(),
                ty: Some(DeviceType::BRIDGE),
                ports: vec![uplink.to_string()],
                macaddr: None,
            },
            None,
        )?;
    }
    cfgs["network"].sections.retain(|s| {
        !(s.ty() == "interface"
            && matches!(
                s.name().as_deref(),
                Some(DEFAULT_WAN_INTERFACE) | Some(DEFAULT_WAN6_INTERFACE)
            ))
    });
    set_memberless_interface(
        cfgs,
        LAN_INTERFACE,
        format!("{bridge}.{DEFAULT_ADMIN_VLAN}"),
    )?;
    ensure_backhaul_interface(cfgs, &bridge, vlan)?;
    crate::mgmt_tunnel::rescope_ap_endpoint(cfgs, &backhaul::backhaul_device(&bridge, vlan))?;
    set_bridge_vlan(
        cfgs,
        NetworkBridgeVlan {
            device: bridge.clone(),
            vlan,
            ports: vec![member(uplink, false)],
        },
    )?;
    set_bridge_vlan(
        cfgs,
        NetworkBridgeVlan {
            device: bridge.clone(),
            vlan: DEFAULT_ADMIN_VLAN,
            ports: vec![member(uplink, true)],
        },
    )?;
    cfgs["dhcp"].sections.retain(|s| s.ty() != "dhcp");
    remove_zone(cfgs, "lan");
    remove_zone(cfgs, "wan");
    ensure_zone(
        cfgs,
        BACKHAUL_ZONE,
        FirewallTarget::REJECT,
        BACKHAUL_INTERFACE,
    )?;
    backhaul::ensure_icmpv6_rule(cfgs, BACKHAUL_ZONE)?;
    ensure_udp_rule(
        cfgs,
        backhaul::CANDIDATE_RULE_SECTION,
        backhaul::CANDIDATE_RULE,
        BACKHAUL_ZONE,
        crate::adoption::PORT,
    )?;
    Ok(())
}

/// The bridge's ports other than the uplink and the radios.
fn access_ports(cfgs: &Configs, uplink: &str) -> Result<Vec<String>, Error> {
    let bridge = bridge_name(cfgs)?;
    Ok(cfgs["network"]
        .sections
        .iter()
        .filter_map(|s| s.get::<NetworkDevice>().ok())
        .filter(|d| d.ty == Some(DeviceType::BRIDGE) && d.name == bridge)
        .flat_map(|d| d.ports)
        .filter(|p| p != uplink && !is_wireless_port(p))
        .collect())
}

fn set_port_enabled(cfgs: &mut Configs, port: &str, enabled: bool) -> Result<(), Error> {
    for section in &mut cfgs["network"].sections {
        let Ok(mut dev) = section.get::<PortDevice>() else {
            continue;
        };
        if dev.name != port || section.get::<NetworkDevice>().is_ok_and(|d| d.ty.is_some()) {
            continue;
        }
        if dev.enabled != Some(enabled) {
            dev.enabled = Some(enabled);
            section.set(&dev)?;
        }
        return Ok(());
    }
    if !enabled {
        cfgs["network"].append(
            &PortDevice {
                name: port.to_string(),
                enabled: Some(false),
            },
            None,
        )?;
    }
    Ok(())
}

/// Dark: every radio disabled and every access port's link down. Written at
/// adoption, at boot, on release, and whenever the access point stops serving.
pub fn write_dark(cfgs: &mut Configs, uplink: &str) -> Result<(), Error> {
    for port in access_ports(cfgs, uplink)? {
        set_port_enabled(cfgs, &port, false)?;
    }
    for section in &mut cfgs["wireless"].sections {
        let Some(mut device) = section.get_typed::<WifiDevice>()? else {
            continue;
        };
        if !device.disabled {
            device.disabled = true;
            section.set(&device)?;
        }
    }
    Ok(())
}

/// Dark, with the former main router's Wi-Fi credentials removed.
pub fn write_released(cfgs: &mut Configs, uplink: &str) -> Result<(), Error> {
    write_dark(cfgs, uplink)?;
    cfgs["wireless"]
        .sections
        .retain(|s| s.ty() != "wifi-station" && s.ty() != "wifi-vlan");
    for section in &mut cfgs["wireless"].sections {
        let Some(mut iface) = section.get_typed::<WifiInterface>()? else {
            continue;
        };
        if iface.mode == WifiMode::AP {
            iface.key = None;
            iface.dynamic_vlan = WifiDynamicVlan::REQUIRED;
            section.set(&iface)?;
        }
    }
    Ok(())
}

/// Every profile VLAN, every access port, every Wi-Fi password, from the
/// payload. A port or radio carries traffic only when `serve` is set;
/// otherwise the result is dark.
pub fn write_snapshot(
    cfgs: &mut Configs,
    snapshot: &SyncSnapshot,
    uplink: &str,
    serve: bool,
) -> Result<(), Error> {
    let tags: BTreeSet<u16> = snapshot.profiles.iter().map(|p| p.vlan_tag).collect();
    write_base_layout(cfgs, uplink, &tags)?;
    let bridge = bridge_name(cfgs)?;
    let backhaul = backhaul::recorded_vlan(cfgs, &bridge);
    for (port, tag) in &snapshot.ports {
        if port == uplink {
            return Err(Error::new(
                eyre!("the uplink port cannot be an access port: {port}"),
                ErrorKind::InvalidRequest,
            ));
        }
        if let Some(tag) = tag {
            if !tags.contains(tag) {
                return Err(Error::new(
                    eyre!("port {port} is on VLAN {tag}, which no profile carries"),
                    ErrorKind::InvalidRequest,
                ));
            }
        }
    }
    for section in &mut cfgs["network"].sections {
        let Ok(mut dev) = section.get::<NetworkDevice>() else {
            continue;
        };
        if dev.ty != Some(DeviceType::BRIDGE) || dev.name != bridge {
            continue;
        }
        let wireless: Vec<String> = dev
            .ports
            .iter()
            .filter(|p| is_wireless_port(p))
            .cloned()
            .collect();
        dev.ports = std::iter::once(uplink.to_string())
            .chain(snapshot.ports.keys().cloned())
            .chain(wireless)
            .collect();
        section.set(&dev)?;
    }
    cfgs["network"].sections.retain(|s| {
        !s.get::<NetworkBridgeVlan>().is_ok_and(|v| {
            v.device == bridge && Some(v.vlan) != backhaul && !tags.contains(&v.vlan)
        })
    });
    for profile in &snapshot.profiles {
        let mut ports = vec![member(uplink, true)];
        for (port, tag) in &snapshot.ports {
            if *tag == Some(profile.vlan_tag) {
                ports.push(member(port, false));
            }
        }
        set_bridge_vlan(
            cfgs,
            NetworkBridgeVlan {
                device: bridge.clone(),
                vlan: profile.vlan_tag,
                ports,
            },
        )?;
        set_memberless_interface(
            cfgs,
            &profile.interface,
            format!("{bridge}.{}", profile.vlan_tag),
        )?;
    }
    let kept: BTreeSet<&str> = snapshot
        .profiles
        .iter()
        .map(|p| p.interface.as_str())
        .chain([
            BACKHAUL_INTERFACE,
            crate::mgmt_tunnel::MAIN_INTERFACE,
            "loopback",
        ])
        .collect();
    cfgs["network"].sections.retain(|s| {
        if s.ty() != "interface" {
            return true;
        }
        let Some(name) = s.name() else { return true };
        kept.contains(&*name)
    });
    write_wireless(cfgs, snapshot, serve)?;
    if serve {
        for (port, tag) in &snapshot.ports {
            set_port_enabled(cfgs, port, tag.is_some())?;
        }
    } else {
        write_dark(cfgs, uplink)?;
    }
    Ok(())
}

fn write_wireless(cfgs: &mut Configs, snapshot: &SyncSnapshot, serve: bool) -> Result<(), Error> {
    let admin_vlan = ProfileSpec::admin_vlan(&snapshot.profiles);
    let admin_key = snapshot
        .passwords
        .iter()
        .find(|p| Some(p.vlan_tag) == admin_vlan)
        .map(|p| p.key.clone());
    let bands: BTreeMap<String, String> = cfgs["wireless"]
        .sections
        .iter()
        .filter_map(|s| Some((s.name()?.to_string(), s.get::<WifiDevice>().ok()?.band)))
        .collect();
    let mut ap_ifaces: Vec<(String, String)> = Vec::new();
    for section in &mut cfgs["wireless"].sections {
        let Some(mut iface) = section.get_typed::<WifiInterface>()? else {
            continue;
        };
        if iface.mode != WifiMode::AP {
            continue;
        }
        let name = section
            .name()
            .ok_or_else(|| {
                Error::new(
                    eyre!("unnamed wireless interface"),
                    ErrorKind::UnnamedWirelessInterface,
                )
            })?
            .to_string();
        ap_ifaces.push((name, iface.device.clone()));
        let band = bands.get(&iface.device).map(String::as_str).unwrap_or("");
        let five_ghz = band == "5g";
        iface.ssid = if snapshot.broadcast_separately && five_ghz {
            format!("{}-5G", snapshot.ssid)
        } else {
            snapshot.ssid.clone()
        };
        iface.encryption = "psk2".to_string();
        iface.key = admin_key.clone();
        iface.dynamic_vlan = if admin_key.is_some() {
            WifiDynamicVlan::ALLOWED
        } else {
            WifiDynamicVlan::REQUIRED
        };
        iface.hidden = snapshot.band(band).hidden;
        iface.maxassoc = None;
        section.set(&iface)?;
    }
    for section in &mut cfgs["wireless"].sections {
        let Some(mut device) = section.get_typed::<WifiDevice>()? else {
            continue;
        };
        let Some(name) = section.name().map(|n| n.to_string()) else {
            continue;
        };
        if !ap_ifaces.iter().any(|(_, dev)| *dev == name) {
            continue;
        }
        device.disabled = !(serve && snapshot.radio_on(&device.band));
        device.country = snapshot.country.clone();
        // Each radio picks the clearest channel it hears.
        device.channel = uciedit::openwrt::WifiChannel::Auto;
        device.acs_exclude_dfs = Some(true);
        section.set(&device)?;
    }
    cfgs["wireless"]
        .sections
        .retain(|s| s.ty() != "wifi-station" && s.ty() != "wifi-vlan");
    for password in &snapshot.passwords {
        let vid = (Some(password.vlan_tag) != admin_vlan).then_some(password.vlan_tag);
        for (iface, _) in &ap_ifaces {
            cfgs["wireless"].append(
                &WifiStation {
                    key: password.key.clone(),
                    vid,
                    iface: Some(iface.clone()),
                    label: Some(password.label.clone()),
                },
                None,
            )?;
        }
    }
    for profile in snapshot
        .profiles
        .iter()
        .filter(|p| Some(p.vlan_tag) != admin_vlan)
    {
        for (iface, _) in &ap_ifaces {
            crate::wifi::append_profile_vlan(
                &mut cfgs["wireless"],
                iface,
                &profile.interface,
                profile.vlan_tag,
            )?;
        }
    }
    Ok(())
}

/// Whether a payload needs applying; older generations are refused.
pub fn accept_generation(applied: u64, incoming: u64, needs_sync: bool) -> Result<bool, Error> {
    use std::cmp::Ordering::*;
    match incoming.cmp(&applied) {
        Less => Err(Error::new(
            eyre!("generation {incoming} is older than the applied {applied}"),
            ErrorKind::InvalidRequest,
        )),
        Equal => Ok(needs_sync),
        Greater => Ok(true),
    }
}

/// Acknowledges a payload after its configuration and service reload succeed.
#[instrument(skip_all)]
pub async fn apply_snapshot(snapshot: &SyncSnapshot) -> Result<(), Error> {
    let _guard = STATE_LOCK.lock().await;
    let role = access_points::load_role();
    if role.role != RouterRole::AccessPoint || role.main_key.is_none() {
        return Err(Error::new(
            eyre!("this router is not an adopted access point"),
            ErrorKind::Authorization,
        ));
    }
    let Some(uplink) = role.uplink else {
        return Err(Error::new(
            eyre!("this access point has no uplink on record"),
            ErrorKind::Uninitialized,
        ));
    };
    if !check_format(snapshot.format) {
        return Err(Error::new(
            eyre!(
                "configuration format {} needs newer firmware (this one reads up to {})",
                snapshot.format,
                access_points::SYNC_FORMAT
            ),
            ErrorKind::InvalidRequest,
        ));
    }
    if !accept_generation(role.generation, snapshot.generation, needs_sync())? {
        return Ok(());
    }
    write_admin_login(snapshot.login.as_ref()).await?;
    if let Some(zone) = &snapshot.zonename {
        apply_zonename(&STORE, zone, |zone| async move {
            crate::system::write_zonename(&zone).await
        })
        .await?;
    }
    commit_payload(&STORE, snapshot, &uplink, || async {
        crate::bridge_filters::sync_ap(&uplink, &snapshot.ra_grants).await?;
        reload_all().await
    })
    .await?;
    access_points::persist_generation(snapshot.generation).await?;
    crate::activity::log(
        "access-point",
        "apply",
        true,
        &format!("Applied configuration generation {}", snapshot.generation),
        None,
    );
    Ok(())
}

/// Whether two payloads write the same network and Wi-Fi configuration.
pub fn same_settings(a: &SyncSnapshot, b: &SyncSnapshot) -> bool {
    SyncSnapshot {
        generation: b.generation,
        login: b.login.clone(),
        zonename: b.zonename.clone(),
        ..a.clone()
    } == *b
}

const LOCKED_ROOT: &str = "!";

async fn write_admin_login(login: Option<&AdminLogin>) -> Result<(), Error> {
    apply_login(
        login,
        Path::new(crate::auth::SHADOW_PATH),
        Path::new(crate::ssh_keys::AUTHORIZED_KEYS),
    )
    .await
}

async fn apply_login(
    login: Option<&AdminLogin>,
    shadow: &Path,
    authorized_keys: &Path,
) -> Result<(), Error> {
    let (hash, lines) = if let Some(login) = login {
        let hash = login.root_hash.as_str();
        if hash.is_empty()
            || hash == "x"
            || hash.starts_with(['!', '*'])
            || hash.contains([':', '\n', '\r'])
            || login.ssh_keys.iter().any(|k| k.contains(['\n', '\r']))
        {
            return Err(Error::new(
                eyre!("the main router's admin login is malformed"),
                ErrorKind::InvalidRequest,
            ));
        }
        (hash, login.ssh_keys.as_slice())
    } else {
        (LOCKED_ROOT, &[][..])
    };
    if crate::auth::shadow_password_field(shadow, "root")?.as_deref() != Some(hash) {
        crate::auth::update_shadow_hash(shadow, "root", hash).await?;
    }
    let keys: String = lines.iter().map(|k| format!("{k}\n")).collect();
    let existing = match tokio::fs::read(authorized_keys).await {
        Ok(existing) => existing,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => {
            return Err(Error::new(
                eyre!("read authorized keys: {e}"),
                ErrorKind::Filesystem,
            ));
        }
    };
    if existing.as_slice() != keys.as_bytes() {
        access_points::persist_private(authorized_keys, keys.as_bytes()).await?;
    }
    Ok(())
}

async fn lock_blank_root(shadow: &Path) -> Result<(), Error> {
    if crate::auth::shadow_password_field(shadow, "root")?.as_deref() == Some("") {
        crate::auth::update_shadow_hash(shadow, "root", LOCKED_ROOT).await?;
    }
    Ok(())
}

/// Where an access point keeps its configs and the payload it applied last.
struct Store<'p> {
    config: &'p str,
    payload: &'p str,
}

const STORE: Store<'static> = Store {
    config: "/etc/config",
    payload: PAYLOAD_PATH,
};

fn load_payload(store: &Store) -> Option<SyncSnapshot> {
    std::fs::read_to_string(store.payload)
        .ok()
        .and_then(|c| serde_json::from_str(&c).ok())
}

/// Invalidates the time-zone checkpoint before changing the running zone.
async fn apply_zonename<F, R>(store: &Store<'_>, zone: &str, write: F) -> Result<(), Error>
where
    F: FnOnce(String) -> R,
    R: std::future::Future<Output = Result<(), Error>>,
{
    if let Some(mut recorded) = load_payload(store) {
        if recorded.zonename.as_deref() == Some(zone) {
            return Ok(());
        }
        if recorded.zonename.take().is_some() {
            recorded.login = None;
            access_points::persist_json(store.payload, &recorded).await?;
        }
    }
    write(zone.to_owned()).await
}

/// No committed payload grants no router-advertisement exemptions.
pub(crate) async fn sync_committed_bridge_filters(uplink: &str) -> Result<bool, Error> {
    let grants = load_payload(&STORE).map_or_else(Vec::new, |payload| payload.ra_grants);
    crate::bridge_filters::sync_ap(uplink, &grants).await
}

/// Requires a full apply, including at the last recorded generation.
pub(crate) fn needs_sync() -> bool {
    load_payload(&STORE).is_none()
}

/// A mutation invalidates the cached payload until its reload succeeds.
/// The caller must hold STATE_LOCK.
async fn commit_payload<R>(
    store: &Store<'_>,
    snapshot: &SyncSnapshot,
    uplink: &str,
    reload: impl FnOnce() -> R,
) -> Result<(), Error>
where
    R: std::future::Future<Output = Result<(), Error>>,
{
    if let Some(last) = load_payload(store).filter(|last| same_settings(last, snapshot)) {
        if last.zonename == snapshot.zonename && last.login.is_none() {
            return Ok(());
        }
    } else {
        invalidate_payload(store).await?;
        rewrite(store.config, |cfgs| {
            write_snapshot(cfgs, snapshot, uplink, serving())
        })
        .await?;
        reload().await?;
    }
    let committed = SyncSnapshot {
        login: None,
        ..snapshot.clone()
    };
    access_points::persist_json(store.payload, &committed).await
}

async fn invalidate_payload(store: &Store<'_>) -> Result<(), Error> {
    match tokio::fs::remove_file(store.payload).await {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(Error::new(
            eyre!("invalidate payload: {e}"),
            ErrorKind::Filesystem,
        )),
        _ => Ok(()),
    }
}

/// Drops the former main router's login and cached policy. Requires STATE_LOCK.
pub(crate) async fn forget_main_settings() -> Result<(), Error> {
    write_admin_login(None).await?;
    invalidate_payload(&STORE).await
}

/// Writes the serving state and publishes it once its reload succeeds. The
/// reload runs even when the configs already match. The caller must hold
/// STATE_LOCK.
async fn commit_serving<R>(
    store: &Store<'_>,
    uplink: &str,
    serve: bool,
    reload: impl FnOnce() -> R,
) -> Result<(), Error>
where
    R: std::future::Future<Output = Result<(), Error>>,
{
    let payload = load_payload(store);
    if serve && payload.is_none() {
        return Err(Error::new(
            eyre!("an access point needs an applied payload before serving"),
            ErrorKind::Uninitialized,
        ));
    }
    rewrite(store.config, |cfgs| match (&payload, serve) {
        (Some(p), true) => write_snapshot(cfgs, p, uplink, true),
        _ => write_dark(cfgs, uplink),
    })
    .await?;
    reload().await?;
    record_serving(serve);
    Ok(())
}

/// Reads, edits and writes `configs`, retrying when another writer got there
/// first. Returns whether anything changed.
async fn rewrite(
    root: &str,
    edit: impl for<'a> Fn(&mut Configs<'a>) -> Result<(), Error>,
) -> Result<bool, Error> {
    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(root, &arena, CONFIGS).await?;
        let before = render(&cfgs);
        edit(&mut cfgs)?;
        if render(&cfgs) == before {
            return Ok(false);
        }
        match dump_all(root, cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => retries -= 1,
            Err(e) => return Err(e.into()),
            Ok(()) => return Ok(true),
        }
    }
}

fn render(cfgs: &Configs) -> String {
    CONFIGS
        .iter()
        .flat_map(|c| cfgs[*c].sections.iter())
        .flat_map(|s| s.lines.iter().map(|l| l.to_string()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Publishes the serving state after its UCI and service reload succeed.
/// Serving requires an adopted role and an applied payload.
pub(crate) async fn set_serving(
    main_key: &str,
    serve: bool,
    cause: InterruptionCause,
) -> Result<(), Error> {
    let _guard = STATE_LOCK.lock().await;
    let role = access_points::load_role();
    if role.main_key.as_deref() != Some(main_key) || !role.is_adopted() {
        return Err(Error::new(
            eyre!("access point adoption changed before its serving transition"),
            ErrorKind::Uninitialized,
        ));
    }
    let Some(uplink) = role.uplink else {
        return Err(Error::new(
            eyre!("this access point has no uplink on record"),
            ErrorKind::Uninitialized,
        ));
    };
    let was_serving = serving();
    if serve {
        sync_committed_bridge_filters(&uplink).await?;
    } else if let Err(e) = lock_blank_root(Path::new(crate::auth::SHADOW_PATH)).await {
        tracing::error!("lock blank access point password: {e}");
    }
    commit_serving(&STORE, &uplink, serve, reload_all).await?;
    if was_serving != serve {
        crate::liveness::record_serving_transition(serve, cause);
    }
    Ok(())
}

/// Writes an access point's UCI dark before netifd starts, whatever it was
/// serving when it went down. A router outside the role is left alone.
pub async fn boot_dark(root: &str) -> Result<(), Error> {
    let role = access_points::load_role();
    if role.role != RouterRole::AccessPoint {
        return Ok(());
    }
    let Some(uplink) = role.uplink else {
        return Ok(());
    };
    let login = lock_blank_root(Path::new(crate::auth::SHADOW_PATH)).await;
    rewrite(root, |cfgs| write_dark(cfgs, &uplink)).await?;
    login
}

/// Released: dark, with the former main router's credentials and payload gone.
/// The caller must hold STATE_LOCK until it clears the adopted role.
pub(crate) async fn release(uplink: &str) -> Result<(), Error> {
    forget_main_settings().await?;
    rewrite("/etc/config", |cfgs| write_released(cfgs, uplink)).await?;
    reload_all().await?;
    record_serving(false);
    crate::liveness::clear_outages();
    Ok(())
}

/// Network before Wi-Fi: hostapd attaches its interfaces to the bridge after
/// netifd has rebuilt the VLAN table.
pub async fn reload_all() -> Result<(), Error> {
    let commands: &[(&str, &[&str])] = &[
        ("/etc/init.d/network", &["reload"]),
        ("/etc/init.d/firewall", &["reload"]),
        ("/etc/init.d/dnsmasq", &["reload"]),
        ("wifi", &[]),
    ];
    let mut first_error = None;
    for (program, args) in commands {
        if let Err(e) = crate::run_quiet_checked(
            tokio::process::Command::new(program).args(*args),
            ErrorKind::Network,
        )
        .await
        {
            first_error.get_or_insert(e);
        }
    }
    first_error.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access_points::PasswordSpec;

    const NETWORK: &str = "\
config device\n\toption name 'br-lan'\n\toption type 'bridge'\n\tlist ports 'eth0'\n\n\
config interface 'lan'\n\toption device 'br-lan'\n\toption proto 'static'\n\toption ipaddr '192.168.0.1'\n\toption netmask '255.255.255.0'\n\n\
config interface 'wan'\n\toption device 'eth1'\n\toption proto 'dhcp'\n\n\
config interface 'wan6'\n\toption device 'eth1'\n\toption proto 'dhcpv6'\n";
    const WIRELESS: &str = "\
config wifi-device 'radio0'\n\toption type 'mac80211'\n\toption band '2g'\n\toption channel '1'\n\toption htmode 'HE20'\n\toption disabled '1'\n\n\
config wifi-iface 'default_radio0'\n\toption device 'radio0'\n\toption network 'lan'\n\toption mode 'ap'\n\toption ssid 'StartWRT'\n\toption encryption 'none'\n";
    const FIREWALL: &str = "\
config zone\n\toption name 'lan'\n\toption input 'ACCEPT'\n\toption output 'ACCEPT'\n\toption forward 'ACCEPT'\n\tlist network 'lan'\n\n\
config zone\n\toption name 'wan'\n\toption input 'REJECT'\n\toption output 'ACCEPT'\n\toption forward 'REJECT'\n\tlist network 'wan'\n\tlist network 'wan6'\n\n\
config forwarding\n\toption src 'lan'\n\toption dest 'wan'\n";
    const DHCP: &str = "\
config dhcp 'lan'\n\toption interface 'lan'\n\toption start '100'\n\toption limit '150'\n\toption leasetime '12h'\n";

    async fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (f, c) in [
            ("network", NETWORK),
            ("wireless", WIRELESS),
            ("firewall", FIREWALL),
            ("dhcp", DHCP),
        ] {
            tokio::fs::write(dir.path().join(f), c).await.unwrap();
        }
        dir
    }

    fn snapshot() -> SyncSnapshot {
        SyncSnapshot {
            generation: 3,
            format: crate::access_points::SYNC_FORMAT,
            ssid: "Home".into(),
            broadcast_separately: false,
            country: Some("US".into()),
            profiles: vec![
                ProfileSpec {
                    fullname: "Admin".into(),
                    interface: "lan".into(),
                    vlan_tag: 1,
                },
                ProfileSpec {
                    fullname: "guest".into(),
                    interface: "yyiph".into(),
                    vlan_tag: 101,
                },
            ],
            passwords: vec![
                PasswordSpec {
                    label: "Default".into(),
                    key: "adminpassword".into(),
                    vlan_tag: 1,
                },
                PasswordSpec {
                    label: "Guest".into(),
                    key: "guestpassword".into(),
                    vlan_tag: 101,
                },
            ],
            ports: BTreeMap::from([("eth0".to_string(), Some(101))]),
            bands: BTreeMap::from([(
                "2g".to_string(),
                crate::access_points::BandPolicy {
                    enabled: true,
                    hidden: false,
                },
            )]),
            blackout: false,
            ra_grants: Vec::new(),
            login: None,
            zonename: None,
        }
    }

    fn login() -> AdminLogin {
        AdminLogin {
            root_hash: "$6$salt$hash".into(),
            ssh_keys: vec!["ssh-ed25519 AAAA admin".into()],
        }
    }

    #[tokio::test]
    async fn the_main_routers_login_replaces_roots_and_the_keys() {
        let dir = tempfile::TempDir::new().unwrap();
        let shadow = dir.path().join("shadow");
        let keys = dir.path().join("dropbear/authorized_keys");
        std::fs::write(&shadow, "root:!:0:0:99999:7:::\ndaemon:*:0:0:99999:7:::\n").unwrap();
        apply_login(Some(&login()), &shadow, &keys).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&shadow).unwrap(),
            "root:$6$salt$hash:0:0:99999:7:::\ndaemon:*:0:0:99999:7:::\n"
        );
        assert_eq!(
            std::fs::read_to_string(&keys).unwrap(),
            "ssh-ed25519 AAAA admin\n"
        );
        apply_login(
            Some(&AdminLogin {
                ssh_keys: Vec::new(),
                ..login()
            }),
            &shadow,
            &keys,
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read_to_string(&keys).unwrap(), "");
    }

    #[tokio::test]
    async fn clearing_login_discards_the_former_main_routers_credentials() {
        let dir = tempfile::TempDir::new().unwrap();
        let shadow = dir.path().join("shadow");
        let keys = dir.path().join("authorized_keys");
        std::fs::write(&shadow, "root::0:0:99999:7:::\n").unwrap();
        apply_login(Some(&login()), &shadow, &keys).await.unwrap();
        apply_login(None, &shadow, &keys).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&shadow).unwrap(),
            "root:!:0:0:99999:7:::\n"
        );
        assert_eq!(std::fs::read_to_string(&keys).unwrap(), "");
    }

    #[tokio::test]
    async fn a_blank_or_malformed_login_is_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        let shadow = dir.path().join("shadow");
        let keys = dir.path().join("authorized_keys");
        std::fs::write(&shadow, "root:!:0:0:99999:7:::\n").unwrap();
        for root_hash in ["", "!", "*", "$6$a:b", "$6$a\nroot::"] {
            let bad = AdminLogin {
                root_hash: root_hash.into(),
                ..login()
            };
            assert!(
                apply_login(Some(&bad), &shadow, &keys).await.is_err(),
                "{root_hash:?}"
            );
        }
        let bad = AdminLogin {
            ssh_keys: vec!["ssh-ed25519 AAAA\nssh-rsa BBBB".into()],
            ..login()
        };
        assert!(apply_login(Some(&bad), &shadow, &keys).await.is_err());
        assert_eq!(
            std::fs::read_to_string(&shadow).unwrap(),
            "root:!:0:0:99999:7:::\n"
        );
        assert!(!keys.exists());
    }

    #[tokio::test]
    async fn a_blank_root_is_locked_and_a_set_one_kept() {
        let dir = tempfile::TempDir::new().unwrap();
        let shadow = dir.path().join("shadow");
        std::fs::write(&shadow, "root::0:0:99999:7:::\n").unwrap();
        lock_blank_root(&shadow).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&shadow).unwrap(),
            "root:!:0:0:99999:7:::\n"
        );
        std::fs::write(&shadow, "root:$6$s$h:0:0:99999:7:::\n").unwrap();
        lock_blank_root(&shadow).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&shadow).unwrap(),
            "root:$6$s$h:0:0:99999:7:::\n"
        );
    }

    #[test]
    fn a_login_or_time_zone_change_leaves_the_network_settings_alone() {
        let a = snapshot();
        let b = SyncSnapshot {
            generation: a.generation + 1,
            login: Some(login()),
            zonename: Some("Europe/Berlin".into()),
            ..a.clone()
        };
        assert!(same_settings(&a, &b));
    }

    fn dump(cfgs: &Configs, name: &str) -> String {
        cfgs[name]
            .sections
            .iter()
            .flat_map(|s| s.lines.iter().map(|l| l.to_string()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[tokio::test]
    async fn base_layout_bridges_the_uplink_and_drops_wan_and_dhcp() {
        let dir = fixture().await;
        let arena = Arena::new();
        let mut cfgs = parse_all(
            dir.path(),
            &arena,
            &["network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();
        write_base_layout(&mut cfgs, "eth1", &BTreeSet::new()).unwrap();
        write_base_layout(&mut cfgs, "eth1", &BTreeSet::new()).unwrap();
        let net = dump(&cfgs, "network");
        assert!(net.contains("list ports 'eth1'"), "{net}");
        assert!(
            !net.contains("interface wan") && !net.contains("interface 'wan'"),
            "{net}"
        );
        assert!(!net.contains("ipaddr"), "{net}");
        assert_eq!(net.matches("option vlan '4094'").count(), 1, "{net}");
        assert!(net.contains("list ports 'eth1:u*'"), "{net}");
        assert!(net.contains("list ports 'eth1:t'"), "{net}");
        assert!(dump(&cfgs, "dhcp").is_empty());
        let fw = dump(&cfgs, "firewall");
        assert!(
            !fw.contains("name 'lan'") && !fw.contains("name 'wan'"),
            "{fw}"
        );
        assert!(fw.contains("name 'backhaul'"), "{fw}");
        assert!(fw.contains("dest_port '8719'"), "{fw}");
        assert!(!fw.contains("dest_port '22'"), "{fw}");
    }

    #[tokio::test]
    async fn snapshot_writes_profile_vlans_ports_and_wifi() {
        let dir = fixture().await;
        let arena = Arena::new();
        let mut cfgs = parse_all(
            dir.path(),
            &arena,
            &["network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();
        write_snapshot(&mut cfgs, &snapshot(), "eth1", true).unwrap();
        let net = dump(&cfgs, "network");
        assert!(net.contains("option vlan '101'"), "{net}");
        assert!(net.contains("list ports 'eth0:u*'"), "{net}");
        assert!(
            net.contains("interface yyiph") || net.contains("interface 'yyiph'"),
            "{net}"
        );
        assert!(net.contains("option device 'br-lan.101'"), "{net}");
        assert!(
            net.contains("interface backhaul") || net.contains("interface 'backhaul'"),
            "{net}"
        );
        let wl = dump(&cfgs, "wireless");
        assert!(wl.contains("option ssid 'Home'"), "{wl}");
        assert!(wl.contains("option key 'adminpassword'"), "{wl}");
        assert!(wl.contains("option dynamic_vlan '1'"), "{wl}");
        assert!(wl.contains("option disabled '0'"), "{wl}");
        assert!(wl.contains("option country 'US'"), "{wl}");
        assert!(wl.contains("option channel 'auto'"), "{wl}");
        assert!(wl.contains("option vid '101'"), "{wl}");
        assert!(wl.contains("option key 'guestpassword'"), "{wl}");
        assert_eq!(wl.matches("config wifi-vlan").count(), 1, "{wl}");
        assert_eq!(wl.matches("config wifi-station").count(), 2, "{wl}");
    }

    #[tokio::test]
    async fn vlan_one_is_not_admin_when_the_main_lan_uses_another_vlan() {
        use uciedit::openwrt::WifiVlan;

        let dir = fixture().await;
        let arena = Arena::new();
        let mut cfgs = parsed(&dir, &arena).await;
        let mut snapshot = snapshot();
        snapshot.profiles[0].vlan_tag = 10;
        snapshot.profiles[1].vlan_tag = 1;
        snapshot.passwords[0].vlan_tag = 10;
        snapshot.passwords[1].vlan_tag = 1;
        snapshot.ports.insert("eth0".into(), Some(1));
        write_snapshot(&mut cfgs, &snapshot, "eth1", true).unwrap();

        assert_eq!(
            backhaul::interface_device(&cfgs, LAN_INTERFACE).as_deref(),
            Some("br-lan.10")
        );
        let wireless = &cfgs["wireless"].sections;
        let iface = wireless
            .iter()
            .find_map(|s| s.get::<WifiInterface>().ok())
            .unwrap();
        assert_eq!(iface.key.as_deref(), Some("adminpassword"));
        let guest = wireless
            .iter()
            .filter_map(|s| s.get::<WifiStation>().ok())
            .find(|station| station.label.as_deref() == Some("Guest"))
            .unwrap();
        assert_eq!(guest.vid, Some(1));
        let vlan = wireless
            .iter()
            .find_map(|s| s.get::<WifiVlan>().ok())
            .unwrap();
        assert_eq!((vlan.vid, vlan.network.as_str()), (1, "yyiph"));
    }

    #[test]
    fn generations_only_move_forward() {
        assert!(accept_generation(3, 4, false).unwrap());
        assert!(!accept_generation(3, 3, false).unwrap());
        assert!(accept_generation(3, 3, true).unwrap());
        assert!(accept_generation(3, 2, false).is_err());
        assert!(accept_generation(3, 2, true).is_err());
    }

    #[tokio::test]
    async fn snapshot_refuses_an_access_port_on_an_unknown_vlan() {
        let dir = fixture().await;
        let arena = Arena::new();
        let mut cfgs = parse_all(
            dir.path(),
            &arena,
            &["network", "firewall", "dhcp", "wireless"],
        )
        .await
        .unwrap();
        let mut s = snapshot();
        s.ports.insert("eth0".into(), Some(7));
        assert!(write_snapshot(&mut cfgs, &s, "eth1", true).is_err());
        let mut s = snapshot();
        s.ports.insert("eth1".into(), None);
        assert!(write_snapshot(&mut cfgs, &s, "eth1", true).is_err());
    }

    async fn parsed<'a>(dir: &tempfile::TempDir, arena: &'a Arena) -> Configs<'a> {
        parse_all(dir.path(), arena, CONFIGS).await.unwrap()
    }

    /// netifd brings a device up unless it says `enabled '0'`.
    fn port_up(cfgs: &Configs, port: &str) -> bool {
        cfgs["network"]
            .sections
            .iter()
            .filter(|s| s.get::<NetworkDevice>().is_ok_and(|d| d.ty.is_none()))
            .filter_map(|s| s.get::<PortDevice>().ok())
            .find(|d| d.name == port)
            .and_then(|d| d.enabled)
            != Some(false)
    }

    fn radio_disabled(cfgs: &Configs) -> Vec<bool> {
        cfgs["wireless"]
            .sections
            .iter()
            .filter_map(|s| s.get_typed::<WifiDevice>().ok().flatten())
            .map(|d| d.disabled)
            .collect()
    }

    #[tokio::test]
    async fn a_payload_written_dark_serves_nothing_until_served() {
        let dir = fixture().await;
        let arena = Arena::new();
        let mut cfgs = parsed(&dir, &arena).await;
        write_snapshot(&mut cfgs, &snapshot(), "eth1", false).unwrap();
        assert_eq!(radio_disabled(&cfgs), vec![true]);
        assert!(!port_up(&cfgs, "eth0"));
        assert!(port_up(&cfgs, "eth1"), "the uplink stays up");
        let wl = dump(&cfgs, "wireless");
        assert!(wl.contains("option key 'guestpassword'"), "{wl}");

        write_snapshot(&mut cfgs, &snapshot(), "eth1", true).unwrap();
        assert_eq!(radio_disabled(&cfgs), vec![false]);
        assert!(port_up(&cfgs, "eth0"));

        write_dark(&mut cfgs, "eth1").unwrap();
        assert_eq!(radio_disabled(&cfgs), vec![true]);
        assert!(!port_up(&cfgs, "eth0"));
    }

    #[tokio::test]
    async fn an_unassigned_access_port_stays_down_while_serving() {
        let dir = fixture().await;
        let arena = Arena::new();
        let mut cfgs = parsed(&dir, &arena).await;
        let mut s = snapshot();
        s.ports.insert("eth2".into(), None);
        write_snapshot(&mut cfgs, &s, "eth1", true).unwrap();
        assert!(port_up(&cfgs, "eth0"));
        assert!(!port_up(&cfgs, "eth2"));
    }

    #[tokio::test]
    async fn adoption_leaves_the_factory_wifi_off_and_keyless() {
        let dir = fixture().await;
        tokio::fs::write(
            dir.path().join("wireless"),
            "config wifi-device 'radio0'\n\toption type 'mac80211'\n\toption band '2g'\n\toption channel '1'\n\toption disabled '0'\n\n\
             config wifi-iface 'default_radio0'\n\toption device 'radio0'\n\toption network 'lan'\n\toption mode 'ap'\n\toption ssid 'StartWRT'\n\toption encryption 'psk2'\n\toption key 'stickerpassword'\n",
        )
        .await
        .unwrap();
        let arena = Arena::new();
        let mut cfgs = parsed(&dir, &arena).await;
        write_base_layout(&mut cfgs, "eth1", &BTreeSet::new()).unwrap();
        write_released(&mut cfgs, "eth1").unwrap();
        assert_eq!(radio_disabled(&cfgs), vec![true]);
        assert!(!port_up(&cfgs, "eth0"));
        let wl = dump(&cfgs, "wireless");
        assert!(!wl.contains("stickerpassword"), "{wl}");
    }

    #[tokio::test]
    async fn release_clears_wifi_credentials_and_disables_clients() {
        let dir = fixture().await;
        let arena = Arena::new();
        let mut cfgs = parsed(&dir, &arena).await;
        write_snapshot(&mut cfgs, &snapshot(), "eth1", true).unwrap();
        write_released(&mut cfgs, "eth1").unwrap();
        let wl = dump(&cfgs, "wireless");
        assert!(!wl.contains("password"), "{wl}");
        assert!(
            !wl.contains("wifi-station") && !wl.contains("wifi-vlan"),
            "{wl}"
        );
        assert_eq!(radio_disabled(&cfgs), vec![true]);
        assert!(!port_up(&cfgs, "eth0"));
    }

    #[tokio::test]
    async fn the_main_routers_wifi_policy_reaches_each_band() {
        let dir = fixture().await;
        let arena = Arena::new();
        let mut cfgs = parsed(&dir, &arena).await;
        let mut s = snapshot();
        s.bands.get_mut("2g").unwrap().hidden = true;
        write_snapshot(&mut cfgs, &s, "eth1", true).unwrap();
        let wl = dump(&cfgs, "wireless");
        assert!(wl.contains("option hidden '1'"), "{wl}");
        assert!(wl.contains("option acs_exclude_dfs '1'"), "{wl}");
        assert_eq!(radio_disabled(&cfgs), vec![false]);

        s.bands.get_mut("2g").unwrap().enabled = false;
        write_snapshot(&mut cfgs, &s, "eth1", true).unwrap();
        assert_eq!(
            radio_disabled(&cfgs),
            vec![true],
            "Wi-Fi off on the main router"
        );

        let mut s = snapshot();
        s.blackout = true;
        write_snapshot(&mut cfgs, &s, "eth1", true).unwrap();
        assert_eq!(
            radio_disabled(&cfgs),
            vec![true],
            "inside a blackout window"
        );
        assert!(port_up(&cfgs, "eth0"), "ports are not Wi-Fi");

        let mut s = snapshot();
        s.bands.clear();
        write_snapshot(&mut cfgs, &s, "eth1", true).unwrap();
        assert_eq!(
            radio_disabled(&cfgs),
            vec![true],
            "a band the main router lacks"
        );
    }

    #[test]
    fn a_new_generation_of_the_same_settings_is_the_same() {
        let a = snapshot();
        let mut b = snapshot();
        b.generation = 9;
        assert!(same_settings(&a, &b));
        b.passwords.pop();
        assert!(!same_settings(&a, &b));
    }

    /// Serializes the tests that publish the process-wide serving state.
    static SERVING_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn store(dir: &tempfile::TempDir) -> (String, String) {
        (
            dir.path().to_str().unwrap().to_string(),
            dir.path()
                .join("ap-payload.json")
                .to_str()
                .unwrap()
                .to_string(),
        )
    }

    fn failed() -> Error {
        Error::new(eyre!("wifi: exit status: 1"), ErrorKind::Network)
    }

    #[tokio::test]
    async fn a_payload_whose_reload_fails_is_not_recorded() {
        let _serving = SERVING_TESTS.lock().await;
        let dir = fixture().await;
        let (config, payload) = store(&dir);
        let store = Store {
            config: &config,
            payload: &payload,
        };
        let reloads = std::sync::atomic::AtomicUsize::new(0);
        let reload_ok = || async {
            reloads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        };
        let err = commit_payload(&store, &snapshot(), "eth1", || async { Err(failed()) }).await;
        assert!(err.is_err());
        assert!(
            load_payload(&store).is_none(),
            "nothing recorded on failure"
        );

        commit_payload(&store, &snapshot(), "eth1", reload_ok)
            .await
            .unwrap();
        assert_eq!(
            reloads.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "retried"
        );
        assert_eq!(load_payload(&store), Some(snapshot()));

        let mut next = snapshot();
        next.generation += 1;
        commit_payload(&store, &next, "eth1", reload_ok)
            .await
            .unwrap();
        assert_eq!(
            reloads.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "matching settings reload nothing"
        );
    }

    #[tokio::test]
    async fn the_checkpoint_contains_no_login_and_a_zone_change_does_not_reload_wifi() {
        let _serving = SERVING_TESTS.lock().await;
        let dir = fixture().await;
        let (config, payload) = store(&dir);
        let store = Store {
            config: &config,
            payload: &payload,
        };
        let mut first = snapshot();
        first.login = Some(login());
        commit_payload(&store, &first, "eth1", || async { Ok(()) })
            .await
            .unwrap();
        assert!(load_payload(&store).unwrap().login.is_none());
        first.zonename = Some("UTC".into());
        commit_payload(&store, &first, "eth1", || async { Err(failed()) })
            .await
            .unwrap();
        let recorded = load_payload(&store).unwrap();
        assert_eq!(recorded.zonename.as_deref(), Some("UTC"));
        assert!(recorded.login.is_none());
    }

    #[tokio::test]
    async fn reverting_a_partially_applied_timezone_reapplies_the_old_zone() {
        let dir = fixture().await;
        let (config, payload) = store(&dir);
        let store = Store {
            config: &config,
            payload: &payload,
        };
        let mut first = snapshot();
        first.zonename = Some("UTC".into());
        access_points::persist_json(store.payload, &first)
            .await
            .unwrap();
        assert!(
            apply_zonename(&store, "Europe/Berlin", |_| async { Err(failed()) })
                .await
                .is_err()
        );
        assert!(load_payload(&store).unwrap().zonename.is_none());
        let restored = AtomicBool::new(false);
        apply_zonename(&store, "UTC", |zone| {
            let restored = &restored;
            async move {
                assert_eq!(zone, "UTC");
                restored.store(true, Ordering::Relaxed);
                Ok(())
            }
        })
        .await
        .unwrap();
        assert!(restored.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn reverting_settings_after_a_failed_apply_rewrites_the_partial_configuration() {
        let _serving = SERVING_TESTS.lock().await;
        let _state = STATE_LOCK.lock().await;
        let dir = fixture().await;
        let (config, payload) = store(&dir);
        let store = Store {
            config: &config,
            payload: &payload,
        };
        record_serving(false);
        let original = snapshot();
        commit_payload(&store, &original, "eth1", || async { Ok(()) })
            .await
            .unwrap();
        commit_serving(&store, "eth1", true, || async { Ok(()) })
            .await
            .unwrap();

        let mut failed_update = original.clone();
        failed_update.generation += 1;
        failed_update.ports.insert("eth0".into(), Some(1));
        assert!(
            commit_payload(&store, &failed_update, "eth1", || async { Err(failed()) })
                .await
                .is_err()
        );
        assert!(load_payload(&store).is_none());

        let mut reverted = original;
        reverted.generation += 2;
        let reloaded = std::sync::atomic::AtomicBool::new(false);
        commit_payload(&store, &reverted, "eth1", || async {
            reloaded.store(true, Ordering::SeqCst);
            Ok(())
        })
        .await
        .unwrap();
        assert!(reloaded.load(Ordering::SeqCst));
        assert_eq!(load_payload(&store), Some(reverted));
        let arena = Arena::new();
        let cfgs = parsed(&dir, &arena).await;
        let guest = cfgs["network"]
            .sections
            .iter()
            .find_map(|s| s.get::<NetworkBridgeVlan>().ok().filter(|v| v.vlan == 101))
            .unwrap();
        assert_eq!(
            guest
                .ports
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["eth1:t", "eth0:u*"]
        );
        record_serving(false);
    }

    #[tokio::test]
    async fn a_partial_resume_is_darkened_when_contact_is_lost() {
        use crate::liveness::{ApGate, ApReading, RESUME_AFTER, TICK};

        let _serving = SERVING_TESTS.lock().await;
        let _state = STATE_LOCK.lock().await;
        let dir = fixture().await;
        let (config, payload) = store(&dir);
        let store = Store {
            config: &config,
            payload: &payload,
        };
        record_serving(false);
        commit_payload(&store, &snapshot(), "eth1", || async { Ok(()) })
            .await
            .unwrap();
        let now = std::time::Instant::now();
        let mut gate = ApGate::default();
        let live = ApReading {
            live: true,
            announced: 3,
            applied: 3,
            ..Default::default()
        };
        gate.step(&live, now);
        assert_eq!(gate.step(&live, now + RESUME_AFTER), Some(true));
        assert!(
            commit_serving(&store, "eth1", true, || async { Err(failed()) })
                .await
                .is_err()
        );
        gate.revert();
        assert!(!serving());
        let arena = Arena::new();
        let cfgs = parsed(&dir, &arena).await;
        assert_eq!(radio_disabled(&cfgs), vec![false]);
        assert!(port_up(&cfgs, "eth0"));

        let lost = ApReading {
            applied: 3,
            ..Default::default()
        };
        let serve = gate
            .step(&lost, now + RESUME_AFTER + TICK)
            .expect("partial resume needs a darkening");
        assert!(!serve);
        commit_serving(&store, "eth1", serve, || async { Ok(()) })
            .await
            .unwrap();
        let arena = Arena::new();
        let cfgs = parsed(&dir, &arena).await;
        assert_eq!(radio_disabled(&cfgs), vec![true]);
        assert!(!port_up(&cfgs, "eth0"));
    }

    #[tokio::test]
    async fn a_darkening_whose_reload_fails_is_retried_and_not_published() {
        let _serving = SERVING_TESTS.lock().await;
        let dir = fixture().await;
        let (config, payload) = store(&dir);
        let store = Store {
            config: &config,
            payload: &payload,
        };
        commit_payload(&store, &snapshot(), "eth1", || async { Ok(()) })
            .await
            .unwrap();
        commit_serving(&store, "eth1", true, || async { Ok(()) })
            .await
            .unwrap();
        assert!(serving());

        let err = commit_serving(&store, "eth1", false, || async { Err(failed()) }).await;
        assert!(err.is_err());
        assert!(serving(), "still serving at runtime");

        let reloads = std::sync::atomic::AtomicUsize::new(0);
        commit_serving(&store, "eth1", false, || async {
            reloads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(
            reloads.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "reloaded though the configs were already dark"
        );
        assert!(!serving());
    }

    #[tokio::test]
    async fn serving_needs_an_applied_payload() {
        let dir = fixture().await;
        let (config, payload) = store(&dir);
        let store = Store {
            config: &config,
            payload: &payload,
        };
        assert!(commit_serving(&store, "eth1", true, || async { Ok(()) })
            .await
            .is_err());
    }

    #[tokio::test]
    async fn a_darkening_waits_for_a_payload_mid_reload_and_wins() {
        let _serving = SERVING_TESTS.lock().await;
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let dir = fixture().await;
                let (config, payload) = store(&dir);
                commit_payload(
                    &Store {
                        config: &config,
                        payload: &payload,
                    },
                    &snapshot(),
                    "eth1",
                    || async { Ok(()) },
                )
                .await
                .unwrap();
                record_serving(true);
                let (release, held) = tokio::sync::oneshot::channel::<()>();
                let (started, reloading) = tokio::sync::oneshot::channel::<()>();
                let (c1, p1) = (config.clone(), payload.clone());
                let apply = tokio::task::spawn_local(async move {
                    let _guard = STATE_LOCK.lock().await;
                    let mut next = snapshot();
                    next.generation += 1;
                    next.passwords.pop();
                    commit_payload(
                        &Store {
                            config: &c1,
                            payload: &p1,
                        },
                        &next,
                        "eth1",
                        || async {
                            let _ = started.send(());
                            let _ = held.await;
                            Ok(())
                        },
                    )
                    .await
                });
                reloading.await.unwrap();
                let (c2, p2) = (config.clone(), payload.clone());
                let darken = tokio::task::spawn_local(async move {
                    let _guard = STATE_LOCK.lock().await;
                    commit_serving(
                        &Store {
                            config: &c2,
                            payload: &p2,
                        },
                        "eth1",
                        false,
                        || async { Ok(()) },
                    )
                    .await
                });
                tokio::task::yield_now().await;
                assert!(!darken.is_finished(), "a darkening waits for the apply");
                release.send(()).unwrap();
                apply.await.unwrap().unwrap();
                darken.await.unwrap().unwrap();
                assert!(!serving());
                let arena = Arena::new();
                let cfgs = parse_all(&config, &arena, CONFIGS).await.unwrap();
                assert_eq!(radio_disabled(&cfgs), vec![true]);
                assert!(!port_up(&cfgs, "eth0"));
            })
            .await;
    }
}
