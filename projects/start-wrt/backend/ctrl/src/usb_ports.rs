//! USB ports as Ethernet ports.
//!
//! A physical USB port becomes a LAN bridge port the first time an Ethernet-type
//! network device is plugged into it. The port is a veth named `usb_eth<N>`: one end
//! joins the LAN bridge like any Ethernet port and carries the port's profile, the
//! other joins `br-usb_eth<N>`, which the network devices of the USB device in that
//! physical port join. A hub's ports are physical ports of their own. The physical
//! port, its name, and its profile persist while nothing is plugged in.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
use uciedit::openwrt::{
    NetworkBridgeVlan, NetworkDevice, NetworkInterface, NetworkVlanPort, NetworkVlanPortTagging,
};
use uciedit::{dump_all, parse_all, Arena, Configs, TypedSection};

use crate::prelude::*;
use crate::profiles::ProfileIdOpt;
use crate::CtrlContext;

pub const PORT_PREFIX: &str = "usb_eth";

/// How often a held adapter is looked at again.
const RECHECK: Duration = Duration::from_secs(1);

/// A physical USB port recorded in `/etc/config/startwrt`, named for its LAN
/// bridge port.
#[derive(Debug, TypedSection)]
#[uci(ty = "usb_port")]
pub struct UciUsbPort {
    /// The USB 2 side's key, or either side's until the kernel links the two.
    pub path: String,
    /// The SuperSpeed side's key, once the kernel has linked the two.
    pub superspeed: Option<String>,
    /// The owner picked its profile for an adapter held off the network.
    pub chosen: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct UsbPortStatus {
    /// A network device is plugged into the port.
    pub present: bool,
    /// A network device in the port has link.
    pub active: bool,
}
rpc_toolkit::reflect_ts!(UsbPortStatus);

/// An adapter held off the network until the owner picks its profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct HeldUsbAdapter {
    /// The name the adapter gives itself.
    pub product: Option<String>,
    /// The recorded ports it may be plugged into.
    pub possible_ports: Vec<String>,
}
rpc_toolkit::reflect_ts!(HeldUsbAdapter);

/// A physical USB port, by the keys its USB 2 and SuperSpeed sides are recorded under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhysicalPort {
    /// The USB 2 side's key, else the SuperSpeed side's.
    path: String,
    superspeed: Option<String>,
    /// The adapter is on the SuperSpeed side.
    on_superspeed: bool,
    /// The kernel has linked the socket's two sides.
    linked: bool,
    /// Set while the socket's other side is unknown.
    unpaired: Option<UnpairedPort>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UnpairedPort {
    /// The hub port in sysfs.
    port: PathBuf,
    controller: String,
    /// The controller's root hub for the other side.
    other_root: Option<PathBuf>,
}

impl PhysicalPort {
    /// Whether a record is this port's. One with both sides goes by the side the adapter is on.
    fn is_recorded_as(&self, recorded: &UciUsbPort) -> bool {
        match &recorded.superspeed {
            None => recorded.path == self.path || Some(&recorded.path) == self.superspeed.as_ref(),
            Some(_) if self.on_superspeed => recorded.superspeed == self.superspeed,
            Some(_) => recorded.path == self.path,
        }
    }

    /// Whether the kernel links one side of a record with both to another port.
    fn contradicts(&self, recorded: &UciUsbPort) -> bool {
        self.linked
            && recorded.superspeed.is_some()
            && (recorded.path == self.path) != (recorded.superspeed == self.superspeed)
    }

    fn to_record(&self, chosen: Option<bool>) -> UciUsbPort {
        UciUsbPort {
            path: self.path.clone(),
            superspeed: self.superspeed.clone().filter(|_| self.linked),
            chosen,
        }
    }

    /// Whether a record may hold this socket's other side.
    fn may_be(&self, recorded: &UciUsbPort) -> bool {
        let Some(unpaired) = &self.unpaired else {
            return false;
        };
        if recorded.superspeed.is_some() {
            return false;
        }
        let Some(key) = recorded
            .path
            .strip_prefix(&unpaired.controller)
            .and_then(|rest| rest.strip_prefix(':'))
        else {
            return false;
        };
        let chain = match key.strip_prefix("ss:") {
            None if self.on_superspeed => key,
            Some(chain) if !self.on_superspeed => chain,
            _ => return false,
        };
        let other_root = unpaired.other_root.as_deref();
        // Only a hub shows a device on both sides of its socket.
        let taken = other_root
            .and_then(|root| device_at(root, chain))
            .is_some_and(|device| device.exists());
        !taken && may_share_socket(&unpaired.port, other_root, chain)
    }
}

/// Sysfs, rooted elsewhere in tests.
pub struct Sys {
    root: PathBuf,
}

impl Sys {
    pub fn host() -> Self {
        Self::at("/sys")
    }

    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn net(&self, ifname: &str) -> PathBuf {
        self.root.join("class/net").join(ifname)
    }

    fn exists(&self, ifname: &str) -> bool {
        self.net(ifname).exists()
    }

    fn interfaces(&self) -> Vec<String> {
        std::fs::read_dir(self.root.join("class/net"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().to_str().map(str::to_owned))
            .collect()
    }

    /// Whether a network device has joined a USB port's bridge.
    fn in_port(&self, ifname: &str) -> bool {
        self.master(ifname)
            .is_some_and(|m| m.starts_with(&bridge(PORT_PREFIX)))
    }

    fn master(&self, ifname: &str) -> Option<String> {
        std::fs::read_link(self.net(ifname).join("master"))
            .ok()?
            .file_name()?
            .to_str()
            .map(str::to_owned)
    }

    fn members(&self, bridge: &str) -> Vec<String> {
        std::fs::read_dir(self.net(bridge).join("brif"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().to_str().map(str::to_owned))
            .collect()
    }

    fn carrier(&self, ifname: &str) -> bool {
        read_trim(self.net(ifname).join("carrier")).as_deref() == Some("1")
    }

    /// The USB device a network device belongs to.
    fn usb_device(&self, ifname: &str) -> Option<PathBuf> {
        let interface = std::fs::canonicalize(self.net(ifname).join("device")).ok()?;
        let device = interface.parent()?;
        device
            .join("authorized")
            .exists()
            .then(|| device.to_owned())
    }

    /// The physical USB port an Ethernet-type network device is plugged into.
    pub fn physical_port(&self, ifname: &str) -> Option<PhysicalPort> {
        let net = self.net(ifname);
        if !is_ethernet(&net) {
            return None;
        }
        let device = std::fs::canonicalize(net.join("device")).ok()?;
        let devices = std::fs::canonicalize(self.root.join("devices")).ok()?;
        let parts: Vec<&str> = device
            .strip_prefix(&devices)
            .ok()?
            .iter()
            .map(|c| c.to_str())
            .collect::<Option<_>>()?;
        let hub = parts.iter().rposition(|p| is_root_hub(p))?;
        let chain: Vec<&str> = parts[hub + 1..]
            .iter()
            .copied()
            .take_while(|p| is_usb_device(p))
            .collect();
        if chain.is_empty() {
            return None;
        }
        let root_hub: PathBuf = devices.join(parts[..=hub].iter().collect::<PathBuf>());
        let usb_device = root_hub.join(chain.iter().collect::<PathBuf>());
        let port = port_node(&usb_device)?;
        let chain = port_chain(port.file_name()?.to_str()?)?;
        let on_superspeed = is_superspeed(&root_hub);
        let peer = linked_chain(&port);
        let linked = peer.is_some();
        let peer = peer.or_else(|| peer_chain(&port));
        let (usb2, superspeed) = if on_superspeed {
            (peer, Some(chain))
        } else {
            (Some(chain), peer)
        };
        let controller = parts[..hub]
            .iter()
            .copied()
            .filter(|p| !p.ends_with(".auto"))
            .collect::<Vec<_>>()
            .join("/");
        let unpaired = usb2.is_none() || superspeed.is_none();
        let unpaired = unpaired.then(|| UnpairedPort {
            port,
            controller: controller.clone(),
            other_root: other_root(&root_hub),
        });
        let superspeed = superspeed.map(|chain| format!("{controller}:ss:{chain}"));
        Some(PhysicalPort {
            path: usb2
                .map(|chain| format!("{controller}:{chain}"))
                .or_else(|| superspeed.clone())?,
            superspeed,
            on_superspeed,
            linked,
            unpaired,
        })
    }
}

/// The port chain of the hub port the kernel has linked to this one as its socket's other side.
fn linked_chain(port: &Path) -> Option<String> {
    let peer = std::fs::canonicalize(port.join("peer")).ok()?;
    port_chain(peer.file_name()?.to_str()?)
}

/// The port chain of the other side of a hub port's socket, linked yet or not.
///
/// The kernel pairs a hub port with the same-numbered port of the hub's twin, or, given
/// firmware location data, with whichever port shares the location.
fn peer_chain(port: &Path) -> Option<String> {
    if let Some(linked) = linked_chain(port) {
        return Some(linked);
    }
    let (hub, n) = port.file_name()?.to_str()?.rsplit_once("-port")?;
    if is_root_hub(hub) || location(port).is_some_and(|location| location != 0) {
        return None;
    }
    let upstream = port_node(port.parent()?.parent()?)?;
    Some(format!("{}.{n}", peer_chain(&upstream)?))
}

/// Whether an unpaired hub port may be in one socket with the port at `chain` under the other
/// root hub, which sysfs may lack. Firmware rules it out only when it places both.
fn may_share_socket(port: &Path, other_root: Option<&Path>, chain: &str) -> bool {
    let other = other_root
        .and_then(|root| device_at(root, chain))
        .and_then(|device| port_node(&device));
    if other.as_ref().is_some_and(|o| o.join("peer").exists()) {
        return false;
    }
    match (
        location(port).unwrap_or(0),
        other.as_deref().and_then(location),
    ) {
        (0, None | Some(0)) => same_number(port, other_root, chain).unwrap_or(false),
        (_, None | Some(0)) | (0, Some(_)) => true,
        (ours, Some(theirs)) => ours == theirs,
    }
}

/// Whether two ports firmware does not place have the same number on hubs that may be twins.
fn same_number(port: &Path, other_root: Option<&Path>, chain: &str) -> Option<bool> {
    let (hub, n) = port.file_name()?.to_str()?.rsplit_once("-port")?;
    Some(match chain.rsplit_once('.') {
        None => is_root_hub(hub) && chain == n,
        Some((_, m)) if m != n || is_root_hub(hub) => false,
        Some((upstream, _)) => {
            may_share_socket(&port_node(port.parent()?.parent()?)?, other_root, upstream)
        }
    })
}

/// Where firmware places a port, 0 when it does not say.
fn location(port: &Path) -> Option<u32> {
    let location = read_trim(port.join("location"))?;
    u32::from_str_radix(location.strip_prefix("0x")?, 16).ok()
}

fn is_superspeed(root_hub: &Path) -> bool {
    read_trim(root_hub.join("speed")).and_then(|s| s.parse::<u32>().ok()) >= Some(5000)
}

/// The root hub for the other side of a controller's sockets.
fn other_root(root_hub: &Path) -> Option<PathBuf> {
    let on_superspeed = is_superspeed(root_hub);
    std::fs::read_dir(root_hub.parent()?)
        .ok()?
        .flatten()
        .filter(|entry| entry.file_name().to_str().is_some_and(is_root_hub))
        .map(|entry| entry.path())
        .find(|root| is_superspeed(root) != on_superspeed)
}

/// Where sysfs puts a USB device in the port at `chain`, whether or not one is there.
fn device_at(root_hub: &Path, chain: &str) -> Option<PathBuf> {
    let bus = root_hub.file_name()?.to_str()?.strip_prefix("usb")?;
    let mut device = root_hub.to_owned();
    for (end, _) in chain.match_indices('.').chain([(chain.len(), "")]) {
        device.push(format!("{bus}-{}", &chain[..end]));
    }
    Some(device)
}

/// The hub port node a USB device sits in, present before the device's own `port` link.
fn port_node(usb_device: &Path) -> Option<PathBuf> {
    let name = usb_device.file_name()?.to_str()?;
    let n = name.rsplit(['.', '-']).next()?;
    let hub_dir = usb_device.parent()?;
    let hub = hub_dir.file_name()?.to_str()?;
    let node = match hub.strip_prefix("usb").filter(|_| is_root_hub(hub)) {
        Some(bus) => format!("{bus}-0:1.0/{hub}-port{n}"),
        None => format!("{hub}:1.0/{hub}-port{n}"),
    };
    std::fs::canonicalize(hub_dir.join(node)).ok()
}

fn read_trim(path: impl AsRef<Path>) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|s| {
        s.trim_matches(|c: char| c.is_whitespace() || c == '\0')
            .to_owned()
    })
}

/// Wireless, cellular, and virtual devices are not ports.
fn is_ethernet(net: &Path) -> bool {
    read_trim(net.join("type")).as_deref() == Some("1")
        && !net.join("wireless").exists()
        && !net.join("phy80211").exists()
        && read_trim(net.join("uevent"))
            .is_some_and(|uevent| !uevent.lines().any(|l| l.starts_with("DEVTYPE=")))
}

fn is_root_hub(name: &str) -> bool {
    name.strip_prefix("usb")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// `<bus>-<port>[.<port>…]`
fn is_usb_device(name: &str) -> bool {
    name.split_once('-').is_some_and(|(bus, path)| {
        !bus.is_empty()
            && bus.bytes().all(|b| b.is_ascii_digit())
            && path
                .split('.')
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// The dotted port chain a sysfs port node names: `usb2-port1` is `1`, `2-1.3-port2` is `1.3.2`.
fn port_chain(port: &str) -> Option<String> {
    let (hub, n) = port.rsplit_once("-port")?;
    n.parse::<u32>().ok()?;
    if is_root_hub(hub) {
        Some(n.to_owned())
    } else {
        let (_, path) = hub.split_once('-')?;
        Some(format!("{path}.{n}"))
    }
}

/// The recorded ports, by name.
pub fn recorded(cfgs: &Configs) -> Result<BTreeMap<String, String>, Error> {
    Ok(recorded_in_order(cfgs)?
        .into_iter()
        .map(|(name, port)| (name, port.path))
        .collect())
}

/// The recorded ports by name, oldest first.
fn recorded_in_order(cfgs: &Configs) -> Result<Vec<(String, UciUsbPort)>, Error> {
    let mut ports = Vec::new();
    cfgs["startwrt"].try_each(|name, port: UciUsbPort| {
        if let Some(name) = name {
            ports.push((name.to_owned(), port));
        }
        Ok::<_, Error>(())
    })?;
    Ok(ports)
}

pub fn statuses(sys: &Sys, cfgs: &Configs) -> Result<BTreeMap<String, UsbPortStatus>, Error> {
    Ok(recorded(cfgs)?
        .into_keys()
        .filter_map(|name| {
            let uplink = uplink(&name);
            let devices: Vec<String> = sys
                .members(&bridge(&name))
                .into_iter()
                .filter(|m| *m != uplink)
                .collect();
            Some((
                name,
                UsbPortStatus {
                    present: !devices.is_empty(),
                    active: devices.iter().any(|m| sys.carrier(m)),
                },
            ))
        })
        .collect())
}

/// The adapters held off the network, by network device.
pub fn held(sys: &Sys, cfgs: &Configs) -> Result<BTreeMap<String, HeldUsbAdapter>, Error> {
    let netifd = netifd_names(cfgs)?;
    let mut held = BTreeMap::new();
    for ifname in sys.interfaces() {
        if netifd.contains(&ifname) || sys.in_port(&ifname) {
            continue;
        }
        let Some(port) = sys.physical_port(&ifname) else {
            continue;
        };
        let possible_ports = possible_ports(cfgs, &port)?;
        if !possible_ports.is_empty() {
            let product = sys
                .usb_device(&ifname)
                .and_then(|device| read_trim(device.join("product")))
                .filter(|product| !product.is_empty());
            held.insert(
                ifname,
                HeldUsbAdapter {
                    product,
                    possible_ports,
                },
            );
        }
    }
    Ok(held)
}

/// Whether any adapter is held; false when the configuration cannot be read.
pub async fn any_held(sys: &Sys, uci_root: &Path) -> bool {
    let arena = Arena::new();
    let Ok(cfgs) = parse_all(uci_root, &arena, &["network", "startwrt"]).await else {
        return false;
    };
    held(sys, &cfgs).is_ok_and(|held| !held.is_empty())
}

/// What a profile change takes down and up to make a port's clients lose link.
#[derive(Debug, PartialEq, Eq)]
pub enum LinkTarget {
    Interface(String),
    /// A USB adapter keeps link with its interface down.
    UsbDevice(PathBuf),
}

impl LinkTarget {
    pub async fn set_link(&self, up: bool) {
        match self {
            Self::Interface(ifname) => {
                let _ = ip(&["link", "set", ifname, if up { "up" } else { "down" }]).await;
            }
            Self::UsbDevice(device) => {
                let _ = std::fs::write(device.join("authorized"), if up { "1" } else { "0" });
            }
        }
    }
}

/// The devices in a USB port, or the port itself.
pub fn link_targets(sys: &Sys, port: &str) -> Vec<LinkTarget> {
    if !port.starts_with(PORT_PREFIX) || !sys.exists(&bridge(port)) {
        return vec![LinkTarget::Interface(port.to_owned())];
    }
    let uplink = uplink(port);
    let mut targets = Vec::new();
    for member in sys.members(&bridge(port)) {
        if member == uplink {
            continue;
        }
        let target = match sys.usb_device(&member) {
            Some(device) => LinkTarget::UsbDevice(device),
            None => LinkTarget::Interface(member),
        };
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
    targets
}

fn bridge(port: &str) -> String {
    format!("br-{port}")
}

fn uplink(port: &str) -> String {
    format!("{port}-up")
}

/// The port whose uplink this interface is.
fn uplink_port(ifname: &str) -> Option<&str> {
    ifname
        .strip_suffix("-up")
        .filter(|port| port.starts_with(PORT_PREFIX))
}

/// Device names netifd configures.
fn netifd_names(cfgs: &Configs) -> Result<BTreeSet<String>, Error> {
    let mut names = BTreeSet::new();
    cfgs["network"].try_each(|_, dev: NetworkDevice| {
        names.insert(dev.name);
        names.extend(dev.ports);
        Ok::<_, Error>(())
    })?;
    cfgs["network"].try_each(|_, iface: NetworkInterface| {
        names.insert(iface.device);
        Ok::<_, Error>(())
    })?;
    Ok(names)
}

#[derive(Debug, PartialEq, Eq)]
struct Registered {
    name: String,
    first_seen: bool,
    joined_bridge: bool,
    rekeyed: bool,
    /// Other ports recorded for the same physical port, now forgotten.
    merged: Vec<String>,
}

/// The ports with a profile other than Admin. A port in no VLAN is in Admin.
fn outside_admin(cfgs: &Configs) -> Result<BTreeSet<String>, Error> {
    let admin = crate::profiles::admin_vlan(&cfgs["startwrt"]);
    Ok(crate::ethernet::port_vlans(cfgs)?
        .into_iter()
        .filter(|(_, vlan)| *vlan != admin)
        .map(|(port, _)| port)
        .collect())
}

/// The port an adapter in this physical port takes: of several recorded for it, the latest
/// whose profile the owner picked, else the oldest. A port outside Admin, where a first-seen
/// one joins, was picked. A record the kernel's link contradicts serves when no other does.
fn find_recorded(
    cfgs: &Configs,
    recorded: Vec<(String, UciUsbPort)>,
    port: &PhysicalPort,
) -> Result<Option<(String, Vec<String>)>, Error> {
    let (mut same, others): (Vec<_>, Vec<_>) = recorded
        .into_iter()
        .partition(|(_, recorded)| port.is_recorded_as(recorded));
    if same.is_empty() {
        same = others;
        same.retain(|(_, recorded)| port.contradicts(recorded));
    }
    if same.is_empty() {
        return Ok(None);
    }
    let outside_admin = outside_admin(cfgs)?;
    let kept = same
        .iter()
        .rposition(|(name, recorded)| recorded.chosen == Some(true) || outside_admin.contains(name))
        .unwrap_or(0);
    let (name, _) = same.remove(kept);
    Ok(Some((
        name,
        same.into_iter().map(|(name, _)| name).collect(),
    )))
}

/// The recorded ports an adapter may be in, when none is known to be its own and one is
/// outside Admin.
fn possible_ports(cfgs: &Configs, port: &PhysicalPort) -> Result<Vec<String>, Error> {
    let recorded = recorded_in_order(cfgs)?;
    if recorded.iter().any(|(_, r)| port.is_recorded_as(r)) {
        return Ok(Vec::new());
    }
    let possible: Vec<String> = recorded
        .into_iter()
        .filter(|(_, r)| port.may_be(r))
        .map(|(name, _)| name)
        .collect();
    let outside_admin = outside_admin(cfgs)?;
    if possible.iter().any(|name| outside_admin.contains(name)) {
        Ok(possible)
    } else {
        Ok(Vec::new())
    }
}

/// Records both sides of the port's socket, returning whether that changed its record.
fn rekey(cfgs: &mut Configs, name: &str, port: &PhysicalPort) -> Result<bool, Error> {
    for section in &mut cfgs["startwrt"].sections {
        if section.name().as_deref() != Some(name) {
            continue;
        }
        if let Some(recorded) = section.get_typed::<UciUsbPort>()? {
            if recorded.path != port.path || recorded.superspeed != port.superspeed {
                section.set(&port.to_record(recorded.chosen))?;
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn lan_bridge(cfgs: &Configs) -> Result<NetworkDevice, Error> {
    crate::ethernet::find_lan_bridge(cfgs)?
        .ok_or_else(|| Error::new(eyre!("missing LAN bridge"), ErrorKind::MissingLanBridge))
}

/// Records a physical port under the lowest unused name.
fn record(cfgs: &mut Configs, lan: &NetworkDevice, port: &UciUsbPort) -> Result<String, Error> {
    let recorded = recorded(cfgs)?;
    let name = (0..)
        .map(|n| format!("{PORT_PREFIX}{n}"))
        .find(|n| !recorded.contains_key(n) && !lan.ports.contains(n))
        .unwrap_or_default();
    cfgs["startwrt"].append(port, Some(name.as_str()))?;
    Ok(name)
}

/// Puts a port on the LAN bridge, in `vlan` when the bridge has it. Returns whether it does.
fn join_config(
    cfgs: &mut Configs,
    lan: &NetworkDevice,
    name: &str,
    vlan: u16,
) -> Result<bool, Error> {
    let mut found = false;
    for section in &mut cfgs["network"].sections {
        if let Some(mut dev) = section.get_typed::<NetworkDevice>()? {
            if dev.name == lan.name {
                dev.ports.push(name.to_owned());
                section.set(&dev)?;
            }
        }
        if let Some(mut bridge_vlan) = section.get_typed::<NetworkBridgeVlan>()? {
            if bridge_vlan.device == lan.name && bridge_vlan.vlan == vlan {
                found = true;
                if !bridge_vlan.ports.iter().any(|p| p.port == name) {
                    bridge_vlan.ports.push(NetworkVlanPort {
                        port: name.to_owned(),
                        tagging: Some(NetworkVlanPortTagging::PRIMARY),
                    });
                    section.set(&bridge_vlan)?;
                }
            }
        }
    }
    Ok(found)
}

/// Records the physical port and puts its port on the LAN bridge, in the Admin
/// profile while VLAN filtering is on. `None` holds the adapter off the network: it may
/// be in a recorded port with another profile.
fn register_config(cfgs: &mut Configs, port: &PhysicalPort) -> Result<Option<Registered>, Error> {
    let lan = lan_bridge(cfgs)?;
    if !possible_ports(cfgs, port)?.is_empty() {
        return Ok(None);
    }
    let recorded = recorded_in_order(cfgs)?;
    // A side dropped from its record would start in Admin.
    let contradicted = recorded.iter().any(|(_, r)| port.contradicts(r));
    let existing = find_recorded(cfgs, recorded, port)?;
    let first_seen = existing.is_none();
    let mut rekeyed = false;
    let mut merged = Vec::new();
    let name = match existing {
        Some((name, others)) => {
            if port.linked && !contradicted {
                for other in &others {
                    remove_config(cfgs, other)?;
                }
                merged = others;
                rekeyed = rekey(cfgs, &name, port)?;
            }
            name
        }
        None => record(cfgs, &lan, &port.to_record(None))?,
    };
    let joined_bridge = !lan.ports.contains(&name);
    if joined_bridge {
        let admin = crate::profiles::admin_vlan(&cfgs["startwrt"]);
        join_config(cfgs, &lan, &name, admin)?;
    }
    Ok(Some(Registered {
        name,
        first_seen,
        joined_bridge,
        rekeyed,
        merged,
    }))
}

async fn register(uci_root: &Path, port: &PhysicalPort) -> Result<Option<Registered>, Error> {
    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(uci_root, &arena, &["network", "startwrt"]).await?;
        let Some(registered) = register_config(&mut cfgs, port)? else {
            return Ok(None);
        };
        if !registered.first_seen
            && !registered.joined_bridge
            && !registered.rekeyed
            && registered.merged.is_empty()
        {
            return Ok(Some(registered));
        }
        match dump_all(uci_root, cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => retries -= 1,
            Err(e) => return Err(e.into()),
            Ok(()) => return Ok(Some(registered)),
        }
    }
}

/// Records a held adapter's physical port in a profile the owner picked. Returns the names of
/// the port and the profile.
pub async fn assign<C: CtrlContext>(
    ctx: C,
    sys: &Sys,
    adapter: &str,
    profile: &ProfileIdOpt,
) -> Result<(String, String), Error> {
    let uci_root = ctx.uci_root();
    let mut retries = 4;
    let (name, fullname) = loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(&uci_root, &arena, &["network", "startwrt"]).await?;
        let profile = crate::profiles::Lookup::parse(ctx.clone(), &cfgs)?
            .resolve(profile)?
            .clone();
        let is_held = held(sys, &cfgs)?.contains_key(adapter);
        let port = sys
            .physical_port(adapter)
            .filter(|_| is_held)
            .ok_or_else(|| {
                Error::new(
                    eyre!("{adapter} is not waiting for a profile"),
                    ErrorKind::NotFound,
                )
            })?
            .to_record(Some(true));
        let lan = lan_bridge(&cfgs)?;
        let name = record(&mut cfgs, &lan, &port)?;
        let joined = join_config(&mut cfgs, &lan, &name, profile.vlan_tag)?;
        if !joined && profile.vlan_tag != crate::profiles::admin_vlan(&cfgs["startwrt"]) {
            return Err(Error::new(
                eyre!("{} has no VLAN on {}", profile.fullname, lan.name),
                ErrorKind::InvalidValue,
            ));
        }
        match dump_all(&uci_root, cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => retries -= 1,
            Err(e) => return Err(e.into()),
            Ok(()) => break (name, profile.fullname),
        }
    };
    if ctx.effectful() {
        wait_for_adapter(sys, adapter, &name).await?;
    }
    Ok((name, fullname))
}

/// Waits for the daemon's watcher to connect an adapter whose port is recorded.
async fn wait_for_adapter(sys: &Sys, adapter: &str, port: &str) -> Result<(), Error> {
    let bridge = bridge(port);
    let connected = async {
        while sys.exists(adapter) && sys.master(adapter).as_deref() != Some(bridge.as_str()) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(RECHECK * 10, connected)
        .await
        .map_err(|_| {
            Error::new(
                eyre!("The profile is saved, but {adapter} has not connected. Unplug it and plug it in again."),
                ErrorKind::Network,
            )
        })
}

/// Takes the port off the LAN bridge and forgets its physical port.
fn remove_config(cfgs: &mut Configs, port: &str) -> Result<(), Error> {
    if !recorded(cfgs)?.contains_key(port) {
        return Err(Error::new(
            eyre!("No such USB port: {port}"),
            ErrorKind::NotFound,
        ));
    }
    for section in &mut cfgs["network"].sections {
        if let Some(mut dev) = section.get_typed::<NetworkDevice>()? {
            if dev.ports.iter().any(|p| p == port) {
                dev.ports.retain(|p| p != port);
                section.set(&dev)?;
            }
        }
        if let Some(mut vlan) = section.get_typed::<NetworkBridgeVlan>()? {
            if vlan.ports.iter().any(|p| p.port == port) {
                vlan.ports.retain(|p| p.port != port);
                section.set(&vlan)?;
            }
        }
    }
    cfgs["startwrt"].sections.retain(|section| {
        section.name().as_deref() != Some(port) || section.get::<UciUsbPort>().is_err()
    });
    Ok(())
}

/// Removes a port with no network device plugged into it.
pub async fn remove(sys: &Sys, uci_root: &Path, port: &str, effectful: bool) -> Result<(), Error> {
    let uplink = uplink(port);
    if sys.members(&bridge(port)).iter().any(|m| *m != uplink) {
        return Err(Error::new(
            eyre!("Unplug the network device from {port} before removing it"),
            ErrorKind::InvalidValue,
        ));
    }
    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(uci_root, &arena, &["network", "startwrt"]).await?;
        if let Some((adapter, _)) = held(sys, &cfgs)?
            .into_iter()
            .find(|(_, held)| held.possible_ports.iter().any(|p| p == port))
        {
            return Err(Error::new(
                eyre!("Choose a profile for {adapter} before removing {port}, which it may be plugged into"),
                ErrorKind::InvalidValue,
            ));
        }
        remove_config(&mut cfgs, port)?;
        match dump_all(uci_root, cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => retries -= 1,
            Err(e) => return Err(e.into()),
            Ok(()) => break,
        }
    }
    if effectful {
        delete_links(sys, port).await?;
    }
    Ok(())
}

async fn delete_links(sys: &Sys, port: &str) -> Result<(), Error> {
    for ifname in [port, bridge(port).as_str()] {
        if sys.exists(ifname) {
            ip(&["link", "del", ifname]).await?;
        }
    }
    Ok(())
}

async fn command(program: &str, args: &[&str]) -> Result<(), Error> {
    let status = crate::run_quiet_async(tokio::process::Command::new(program).args(args)).await?;
    if status.success() {
        Ok(())
    } else {
        Err(Error::new(
            eyre!("{program} {} failed: {status}", args.join(" ")),
            ErrorKind::Network,
        ))
    }
}

async fn ip(args: &[&str]) -> Result<(), Error> {
    command("ip", args).await
}

/// Bridge members and bridges carry no addresses of their own.
fn disable_ipv6(ifname: &str) {
    let _ = std::fs::write(
        format!("/proc/sys/net/ipv6/conf/{ifname}/disable_ipv6"),
        "1",
    );
}

/// Creates the port's veth and bridge when missing and brings up all but the
/// LAN bridge side.
async fn ensure_links(sys: &Sys, port: &str) -> Result<(), Error> {
    let bridge = bridge(port);
    let uplink = uplink(port);
    if !sys.exists(&bridge) {
        ip(&[
            "link",
            "add",
            bridge.as_str(),
            "type",
            "bridge",
            "mcast_snooping",
            "0",
        ])
        .await?;
    }
    disable_ipv6(&bridge);
    if !sys.exists(port) {
        ip(&[
            "link",
            "add",
            port,
            "type",
            "veth",
            "peer",
            "name",
            uplink.as_str(),
        ])
        .await?;
    }
    disable_ipv6(port);
    disable_ipv6(&uplink);
    if sys.master(&uplink).as_deref() != Some(bridge.as_str()) {
        ip(&["link", "set", uplink.as_str(), "master", bridge.as_str()]).await?;
    }
    for ifname in [uplink.as_str(), bridge.as_str()] {
        ip(&["link", "set", ifname, "up"]).await?;
    }
    Ok(())
}

/// Joins the port to the LAN bridge in its configured VLAN; it comes up only
/// once that VLAN is set.
async fn join_lan(uci_root: &Path, port: &str) -> Result<(), Error> {
    let vlan = {
        let arena = Arena::new();
        let cfgs = parse_all(uci_root, &arena, &["network"]).await?;
        crate::ethernet::port_vlans(&cfgs)?.get(port).copied()
    };
    ip(&["link", "set", port, "down"]).await?;
    ip(&[
        "link",
        "set",
        port,
        "master",
        crate::ethernet::DEFAULT_LAN_BRIDGE,
    ])
    .await?;
    if let Some(vlan) = vlan {
        let vid = vlan.to_string();
        command(
            "bridge",
            &[
                "vlan",
                "add",
                "dev",
                port,
                "vid",
                vid.as_str(),
                "pvid",
                "untagged",
            ],
        )
        .await?;
        if vlan != 1 {
            let _ = command("bridge", &["vlan", "del", "dev", port, "vid", "1"]).await;
        }
    }
    ip(&["link", "set", port, "up"]).await
}

/// The adapters held off the network, each with the last failure met rechecking it.
type Held = BTreeMap<String, String>;

/// Handles a network device that appeared, changed, or is held.
async fn follow(sys: &Sys, uci_root: &Path, held: &mut Held, ifname: &str) {
    match handle(sys, uci_root, ifname, held.contains_key(ifname)).await {
        Ok(true) => {
            if held.insert(ifname.to_owned(), String::new()).is_none() {
                crate::activity::log(
                    "ethernet",
                    "usb-adapter-held",
                    false,
                    &format!("USB adapter {ifname} has no network until you choose its Security Profile on the Ethernet page"),
                    None,
                );
            }
        }
        Ok(false) => {
            held.remove(ifname);
        }
        Err(e) => {
            let e = e.to_string();
            if held.get(ifname) != Some(&e) {
                tracing::warn!("usb-ports: {ifname}: {e}");
            }
            if let Some(last) = held.get_mut(ifname) {
                *last = e;
            }
        }
    }
}

/// Returns whether the device is an adapter to hold off the network.
async fn handle(sys: &Sys, uci_root: &Path, ifname: &str, was_held: bool) -> Result<bool, Error> {
    if let Some(port) = uplink_port(ifname) {
        // netifd takes a veth's peer for its parent and resets the peer, IPv6
        // last, when it claims the veth.
        disable_ipv6(ifname);
        if sys.master(ifname).as_deref() != Some(bridge(port).as_str()) {
            let arena = Arena::new();
            let cfgs = parse_all(uci_root, &arena, &["startwrt"]).await?;
            if recorded(&cfgs)?.contains_key(port) {
                ensure_links(sys, port).await?;
            }
        }
        return Ok(false);
    }
    if sys.in_port(ifname) {
        return Ok(false);
    }
    let Some(physical) = sys.physical_port(ifname) else {
        if let Some(device) = sys
            .usb_device(ifname)
            .filter(|_| is_ethernet(&sys.net(ifname)))
        {
            tracing::warn!(
                "usb-ports: {ifname}: no physical port for {}",
                device.display()
            );
        }
        return Ok(false);
    };
    {
        let arena = Arena::new();
        let cfgs = parse_all(uci_root, &arena, &["network"]).await?;
        if netifd_names(&cfgs)?.contains(ifname) {
            tracing::warn!("usb-ports: {ifname} has a name netifd configures; leaving it alone");
            return Ok(false);
        }
    }
    let Some(registered) = register(uci_root, &physical).await? else {
        return Ok(true);
    };
    let port = registered.name.as_str();
    for merged in &registered.merged {
        if let Err(e) = delete_links(sys, merged).await {
            tracing::warn!("usb-ports: {merged}: {e}");
        }
        crate::activity::log(
            "ethernet",
            "usb-port-removed",
            true,
            &format!("Merged {merged} into {port}, which is the same USB port"),
            None,
        );
    }
    if !registered.merged.is_empty() {
        // netifd would give a later port of the same name this one's VLAN.
        crate::ethernet::reload_bridge_ports().await;
    }
    ensure_links(sys, port).await?;
    if sys.master(port).as_deref() != Some(crate::ethernet::DEFAULT_LAN_BRIDGE) {
        join_lan(uci_root, port).await?;
    }
    disable_ipv6(ifname);
    let port_bridge = bridge(port);
    ip(&["link", "set", ifname, "master", port_bridge.as_str()]).await?;
    ip(&["link", "set", ifname, "up"]).await?;
    // Packet steering otherwise reaches a hot-plugged interface at the next network reload.
    if let Err(e) = command("/etc/init.d/packet_steering", &["reload"]).await {
        tracing::warn!("usb-ports: {ifname}: {e}");
    }
    if registered.first_seen {
        crate::activity::log(
            "ethernet",
            "usb-port-added",
            true,
            &format!("Added {port} when a network device was plugged into its USB port"),
            None,
        );
    } else if was_held && physical.unpaired.is_none() {
        crate::activity::log(
            "ethernet",
            "usb-adapter-joined",
            true,
            &format!("Connected USB adapter {ifname} to {port}, the USB port it is plugged into"),
            None,
        );
    }
    Ok(false)
}

async fn coldplug(sys: &Sys, uci_root: &Path, held: &mut Held) {
    let ports = async {
        let arena = Arena::new();
        let cfgs = parse_all(uci_root, &arena, &["startwrt"]).await?;
        recorded(&cfgs)
    }
    .await;
    match ports {
        Ok(ports) => {
            for port in ports.keys() {
                if let Err(e) = ensure_links(sys, port).await {
                    tracing::warn!("usb-ports: {port}: {e}");
                }
            }
        }
        Err(e) => tracing::warn!("usb-ports: reading recorded ports: {e}"),
    }
    for ifname in sys.interfaces() {
        follow(sys, uci_root, held, &ifname).await;
    }
}

/// The interface a `ip -o monitor link` line reports as added or changed.
fn new_link(line: &str) -> Option<&str> {
    if line.starts_with("Deleted") {
        return None;
    }
    let (_, rest) = line.split_once(": ")?;
    let (name, _) = rest.split_once(": ")?;
    name.split('@').next().filter(|n| !n.is_empty())
}

/// Follows link events for the daemon's lifetime.
pub async fn run() {
    let sys = Sys::host();
    let uci_root = Path::new("/etc/config");
    let mut held = Held::new();
    // The kernel pairs a socket's two sides without a link event.
    let mut recheck = tokio::time::interval(RECHECK);
    recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut backoff = 5u64;
    loop {
        let mut child = match tokio::process::Command::new("ip")
            .args(["-o", "monitor", "link"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
        {
            Ok(child) => child,
            Err(e) => {
                tracing::error!("usb-ports: failed to spawn ip monitor: {e}");
                tokio::time::sleep(Duration::from_secs(backoff)).await;
                backoff = (backoff * 2).min(60);
                continue;
            }
        };
        let Some(stdout) = child.stdout.take() else {
            continue;
        };
        let mut lines = BufReader::new(stdout).lines();
        coldplug(&sys, uci_root, &mut held).await;
        backoff = 5;
        loop {
            tokio::select! {
                line = lines.next_line() => {
                    let Ok(Some(line)) = line else { break };
                    if let Some(ifname) = new_link(&line) {
                        follow(&sys, uci_root, &mut held, ifname).await;
                    }
                }
                _ = recheck.tick(), if !held.is_empty() => {
                    for ifname in held.keys().cloned().collect::<Vec<_>>() {
                        follow(&sys, uci_root, &mut held, &ifname).await;
                    }
                }
            }
        }
        tracing::warn!("usb-ports: ip monitor exited; respawning in {backoff}s");
        tokio::time::sleep(Duration::from_secs(backoff)).await;
        backoff = (backoff * 2).min(60);
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    const DWC3: &str = "devices/platform/soc/d4282bc8.usb3/c0a00000.dwc3";
    const KEY: &str = "platform/soc/d4282bc8.usb3/c0a00000.dwc3";

    struct Fixture {
        dir: tempfile::TempDir,
    }

    impl Fixture {
        /// An xHCI controller with a USB 2 and a USB 3 root hub, one port each, peered.
        fn new() -> Self {
            let fx = Fixture {
                dir: tempfile::tempdir().unwrap(),
            };
            let host = fx.path(&format!("{DWC3}/xhci-hcd.0.auto"));
            for (bus, speed) in [("2", "480"), ("3", "5000")] {
                let hub = host.join(format!("usb{bus}"));
                std::fs::create_dir_all(hub.join(format!("{bus}-0:1.0/usb{bus}-port1"))).unwrap();
                std::fs::write(hub.join("speed"), speed).unwrap();
            }
            fx.peer(
                &host.join("usb2/2-0:1.0/usb2-port1"),
                &host.join("usb3/3-0:1.0/usb3-port1"),
            );
            std::fs::create_dir_all(fx.path("class/net")).unwrap();
            fx
        }

        fn path(&self, rel: &str) -> PathBuf {
            self.dir.path().join("sys").join(rel)
        }

        fn sys(&self) -> Sys {
            Sys::at(self.dir.path().join("sys"))
        }

        fn host(&self) -> PathBuf {
            self.path(&format!("{DWC3}/xhci-hcd.0.auto"))
        }

        fn peer(&self, a: &Path, b: &Path) {
            symlink(b, a.join("peer")).unwrap();
            symlink(a, b.join("peer")).unwrap();
        }

        fn port(&self, bus: &str, hub: &str, port: u32) -> PathBuf {
            self.device_dir(bus, hub)
                .join(format!("{bus}-{hub}:1.0/{bus}-{hub}-port{port}"))
        }

        /// A hub on both buses whose ports the kernel pairs by firmware location, as
        /// `(USB 2 port, SuperSpeed port)`.
        fn located_hub(&self, devpath: &str, ports: u32, pairs: &[(u32, u32)]) {
            self.device("2", devpath, ports);
            self.device("3", devpath, ports);
            for (i, (usb2, usb3)) in pairs.iter().enumerate() {
                let (usb2, usb3) = (
                    self.port("2", devpath, *usb2),
                    self.port("3", devpath, *usb3),
                );
                self.peer(&usb2, &usb3);
                for port in [usb2, usb3] {
                    std::fs::write(port.join("location"), format!("0x8000001{i}\n")).unwrap();
                }
            }
        }

        /// One half of a hub, its ports where firmware places them, 0 for nowhere.
        fn half(&self, bus: &str, devpath: &str, locations: &[u32]) {
            self.device(bus, devpath, locations.len() as u32);
            for (n, location) in (1..).zip(locations) {
                let node = self.port(bus, devpath, n).join("location");
                std::fs::write(node, format!("{location:#010x}\n")).unwrap();
            }
        }

        fn key(&self, ifname: &str) -> Option<String> {
            self.sys().physical_port(ifname).map(|port| port.path)
        }

        /// A USB device in a port, with `ports` downstream ports if it is a hub.
        fn device(&self, bus: &str, devpath: &str, ports: u32) -> PathBuf {
            let parent = devpath.rsplit_once('.').map(|(parent, _)| parent);
            let hub = self.host().join(format!("usb{bus}"));
            let dir = match parent {
                None => hub.join(format!("{bus}-{devpath}")),
                Some(parent) => self
                    .device_dir(bus, parent)
                    .join(format!("{bus}-{devpath}")),
            };
            std::fs::create_dir_all(&dir).unwrap();
            for p in 1..=ports {
                std::fs::create_dir_all(
                    dir.join(format!("{bus}-{devpath}:1.0/{bus}-{devpath}-port{p}")),
                )
                .unwrap();
            }
            dir
        }

        fn device_dir(&self, bus: &str, devpath: &str) -> PathBuf {
            let hub = self.host().join(format!("usb{bus}"));
            let mut dir = hub;
            let mut prefix = String::new();
            for part in devpath.split('.') {
                if !prefix.is_empty() {
                    prefix.push('.');
                }
                prefix.push_str(part);
                dir = dir.join(format!("{bus}-{prefix}"));
            }
            dir
        }

        /// A hub on both buses with peered ports.
        fn hub(&self, devpath: &str, ports: u32) {
            self.device("2", devpath, ports);
            self.device("3", devpath, ports);
            for p in 1..=ports {
                self.peer(&self.port("2", devpath, p), &self.port("3", devpath, p));
            }
        }

        fn netdev(&self, ifname: &str, device: &Path, uevent: &str) {
            let iface = device.join(format!(
                "{}:1.0",
                device.file_name().unwrap().to_str().unwrap()
            ));
            std::fs::create_dir_all(&iface).unwrap();
            let net = self.path("class/net").join(ifname);
            std::fs::create_dir_all(&net).unwrap();
            std::fs::write(net.join("type"), "1").unwrap();
            std::fs::write(net.join("uevent"), uevent).unwrap();
            symlink(&iface, net.join("device")).unwrap();
        }
    }

    #[test]
    fn each_socket_is_its_own_port() {
        let fx = Fixture::new();
        fx.netdev("eth2", &fx.device("3", "1", 0), "");
        assert_eq!(fx.key("eth2").as_deref(), Some(format!("{KEY}:1").as_str()));

        let fx = Fixture::new();
        fx.hub("1", 4);
        fx.hub("1.2", 4);
        fx.netdev(
            "eth2",
            &fx.device("3", "1.4", 0),
            "INTERFACE=eth2\nIFINDEX=7\n",
        );
        fx.netdev("eth3", &fx.device("3", "1.2.1", 0), "");
        fx.netdev("eth4", &fx.device("2", "1.2.4", 0), "");
        for (ifname, chain) in [("eth2", "1.4"), ("eth3", "1.2.1"), ("eth4", "1.2.4")] {
            assert_eq!(
                fx.key(ifname).as_deref(),
                Some(format!("{KEY}:{chain}").as_str()),
                "{ifname}"
            );
        }
    }

    #[test]
    fn usb2_and_usb3_adapters_in_one_port_match() {
        let fx = Fixture::new();
        fx.hub("1", 4);
        fx.netdev("eth2", &fx.device("3", "1.3", 0), "");
        fx.netdev("eth3", &fx.device("2", "1.3", 0), "");
        let [usb3, usb2] = ["eth2", "eth3"].map(|ifname| fx.sys().physical_port(ifname).unwrap());
        assert_eq!(
            (usb3.path, usb3.superspeed, usb3.linked),
            (usb2.path, usb2.superspeed, usb2.linked)
        );
    }

    #[test]
    fn usb3_side_enumerating_first_keeps_the_port() {
        let fx = Fixture::new();
        fx.device("3", "1", 4);
        fx.netdev("eth2", &fx.device("3", "1.1", 0), "");
        assert_eq!(
            fx.key("eth2").as_deref(),
            Some(format!("{KEY}:1.1").as_str())
        );

        let fx = Fixture::new();
        fx.hub("1", 4);
        fx.device("3", "1.2", 4);
        fx.netdev("eth3", &fx.device("3", "1.2.3", 0), "");
        assert_eq!(
            fx.key("eth3").as_deref(),
            Some(format!("{KEY}:1.2.3").as_str())
        );
    }

    #[test]
    fn unpaired_usb3_ports_are_their_own() {
        let fx = Fixture::new();
        for port in ["usb2/2-0:1.0/usb2-port1", "usb3/3-0:1.0/usb3-port1"] {
            std::fs::remove_file(fx.host().join(port).join("peer")).unwrap();
        }
        fx.netdev("eth2", &fx.device("3", "1", 0), "");
        assert_eq!(
            fx.key("eth2").as_deref(),
            Some(format!("{KEY}:ss:1").as_str())
        );

        let fx = Fixture::new();
        let hub = fx.device("3", "1", 4);
        std::fs::write(hub.join("3-1:1.0/3-1-port1/location"), "0x80000001\n").unwrap();
        fx.netdev("eth2", &fx.device("3", "1.1", 0), "");
        assert_eq!(
            fx.key("eth2").as_deref(),
            Some(format!("{KEY}:ss:1.1").as_str())
        );
    }

    #[test]
    fn other_devices_are_not_ports() {
        let fx = Fixture::new();
        fx.hub("1", 4);
        fx.netdev("wwan0", &fx.device("3", "1.1", 0), "DEVTYPE=wwan\n");
        fx.netdev("wlan1", &fx.device("3", "1.2", 0), "DEVTYPE=wlan\n");
        let raw = fx.device("3", "1.3", 0);
        fx.netdev("wwan1", &raw, "");
        std::fs::write(fx.path("class/net/wwan1/type"), "65534").unwrap();
        let soc = fx.path("devices/platform/soc/cac80000.ethernet");
        std::fs::create_dir_all(&soc).unwrap();
        let net = fx.path("class/net/eth0");
        std::fs::create_dir_all(&net).unwrap();
        std::fs::write(net.join("type"), "1").unwrap();
        std::fs::write(net.join("uevent"), "").unwrap();
        symlink(&soc, net.join("device")).unwrap();
        let virt = fx.path("class/net/usb_eth0");
        std::fs::create_dir_all(&virt).unwrap();
        std::fs::write(virt.join("type"), "1").unwrap();
        std::fs::write(virt.join("uevent"), "").unwrap();
        let sys = fx.sys();
        for ifname in ["wwan0", "wlan1", "wwan1", "eth0", "usb_eth0", "missing"] {
            assert_eq!(sys.physical_port(ifname), None, "{ifname}");
        }
    }

    #[test]
    fn port_chains() {
        assert_eq!(port_chain("usb2-port1").as_deref(), Some("1"));
        assert_eq!(port_chain("2-1-port4").as_deref(), Some("1.4"));
        assert_eq!(port_chain("2-1.3-port2").as_deref(), Some("1.3.2"));
        assert_eq!(port_chain("2-1:1.0"), None);
    }

    #[test]
    fn uplink_names() {
        assert_eq!(uplink_port("usb_eth0-up"), Some("usb_eth0"));
        assert_eq!(uplink_port(&uplink("usb_eth11")), Some("usb_eth11"));
        assert_eq!(uplink_port("usb_eth0"), None);
        assert_eq!(uplink_port("eth2-up"), None);
    }

    #[test]
    fn monitor_lines() {
        assert_eq!(
            new_link("7: eth2: <BROADCAST,MULTICAST> mtu 1500 qdisc noop state DOWN \\    link/ether 00:e0:4c:68:00:01 brd ff:ff:ff:ff:ff:ff"),
            Some("eth2")
        );
        assert_eq!(
            new_link("9: usb_eth0@usb_eth0-up: <BROADCAST,MULTICAST,M-DOWN> mtu 1500"),
            Some("usb_eth0")
        );
        assert_eq!(
            new_link("Deleted 7: eth2: <BROADCAST,MULTICAST> mtu 1500"),
            None
        );
        assert_eq!(new_link(""), None);
    }

    #[tokio::test]
    async fn removing_a_port_forgets_it() {
        let fx = Fixture::new();
        let dir = tempfile::tempdir().unwrap();
        configs(dir.path(), FILTERING, "");
        register(dir.path(), &keyed("c:1.4")).await.unwrap();
        register(dir.path(), &keyed("c:1.2")).await.unwrap();
        remove(&fx.sys(), dir.path(), "usb_eth0", false)
            .await
            .unwrap();
        let network = std::fs::read_to_string(dir.path().join("network")).unwrap();
        assert!(!network.contains("usb_eth0"), "{network}");
        assert_eq!(network.matches("usb_eth1").count(), 2, "{network}");
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["startwrt"]).await.unwrap();
        assert_eq!(
            recorded(&cfgs).unwrap(),
            BTreeMap::from([("usb_eth1".to_owned(), "c:1.2".to_owned())])
        );
        assert!(remove(&fx.sys(), dir.path(), "usb_eth0", false)
            .await
            .is_err());
        assert_eq!(
            register(dir.path(), &keyed("c:1.3")).await.unwrap().name,
            "usb_eth0"
        );
    }

    #[tokio::test]
    async fn a_port_with_a_device_plugged_in_stays() {
        let fx = Fixture::new();
        let brif = fx.path("class/net/br-usb_eth0/brif");
        std::fs::create_dir_all(&brif).unwrap();
        std::fs::write(brif.join("usb_eth0-up"), "").unwrap();
        std::fs::write(brif.join("eth5"), "").unwrap();
        let dir = tempfile::tempdir().unwrap();
        configs(dir.path(), FLAT, "");
        register(dir.path(), &keyed("c:1.4")).await.unwrap();
        let before = std::fs::read_to_string(dir.path().join("network")).unwrap();
        let err = remove(&fx.sys(), dir.path(), "usb_eth0", false)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Unplug"), "{err}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("network")).unwrap(),
            before
        );
    }

    fn configs(dir: &Path, network: &str, startwrt: &str) {
        std::fs::write(dir.join("network"), network).unwrap();
        std::fs::write(dir.join("startwrt"), startwrt).unwrap();
    }

    const FLAT: &str = "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'
";

    const FILTERING: &str = "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '1'
\tlist ports 'eth0:u*'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '20'
";

    /// A filtering LAN bridge with each port in its VLAN.
    fn network(ports: &[(&str, u16)]) -> String {
        let mut network =
            "config device\n\toption name 'br-lan'\n\toption type 'bridge'\n".to_owned();
        for (port, _) in ports {
            network += &format!("\tlist ports '{port}'\n");
        }
        for vlan in [1, 20, 30] {
            network += &format!(
                "\nconfig bridge-vlan\n\toption device 'br-lan'\n\toption vlan '{vlan}'\n"
            );
            for (port, _) in ports.iter().filter(|(_, v)| *v == vlan) {
                network += &format!("\tlist ports '{port}:u*'\n");
            }
        }
        network
    }

    fn usb_ports(ports: &[(&str, &str)]) -> String {
        ports
            .iter()
            .map(|(name, path)| format!("\nconfig usb_port '{name}'\n\toption path '{path}'\n"))
            .collect()
    }

    async fn recorded_at(dir: &Path) -> BTreeMap<String, String> {
        let arena = Arena::new();
        let cfgs = parse_all(dir, &arena, &["startwrt"]).await.unwrap();
        recorded(&cfgs).unwrap()
    }

    /// The recorded ports with both sides' keys, less the controller.
    async fn sides_at(dir: &Path) -> Vec<(String, String, Option<String>)> {
        let arena = Arena::new();
        let cfgs = parse_all(dir, &arena, &["startwrt"]).await.unwrap();
        let chain = |key: String| key.strip_prefix(&format!("{KEY}:")).unwrap().to_owned();
        recorded_in_order(&cfgs)
            .unwrap()
            .into_iter()
            .map(|(name, port)| (name, chain(port.path), port.superspeed.map(chain)))
            .collect()
    }

    fn sides(name: &str, usb2: &str, superspeed: &str) -> (String, String, Option<String>) {
        (
            name.to_owned(),
            usb2.to_owned(),
            Some(superspeed.to_owned()),
        )
    }

    /// Plugs an adapter into the socket at port 3 of a hub's USB 2 half and port 1 of its
    /// SuperSpeed half, which firmware places. `linked` is whether the hub's other half is up.
    fn adapter_in_placed_socket(bus: &str, linked: bool) -> Fixture {
        const SOCKET: u32 = 0x80000001;
        let fx = Fixture::new();
        let usb2 = [0x80000002, 0x80000003, SOCKET];
        let superspeed = [SOCKET, 0x80000002];
        if linked || bus == "2" {
            fx.half("2", "1", &usb2);
        }
        if linked || bus == "3" {
            fx.half("3", "1", &superspeed);
        }
        if linked {
            fx.peer(&fx.port("2", "1", 3), &fx.port("3", "1", 1));
        }
        let port = if bus == "2" { "1.3" } else { "1.1" };
        fx.netdev("eth2", &fx.device(bus, port, 0), "");
        fx
    }

    /// Registers the adapter in a socket firmware places, returning its port's name.
    async fn register_placed(dir: &Path, bus: &str, linked: bool) -> String {
        let fx = adapter_in_placed_socket(bus, linked);
        let port = fx.sys().physical_port("eth2").unwrap();
        assert_eq!(port.linked, linked);
        register(dir, &port).await.unwrap().name
    }

    /// A physical port with one side.
    fn keyed(path: &str) -> PhysicalPort {
        PhysicalPort {
            path: path.to_owned(),
            superspeed: None,
            on_superspeed: false,
            linked: false,
            unpaired: None,
        }
    }

    /// Registers an adapter that is not held.
    async fn register(uci_root: &Path, port: &PhysicalPort) -> Result<Registered, Error> {
        Ok(super::register(uci_root, port).await?.expect("held"))
    }

    #[derive(Clone)]
    struct TestContext(PathBuf);

    impl rpc_toolkit::Context for TestContext {
        fn runtime(&self) -> Option<std::sync::Arc<tokio::runtime::Runtime>> {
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

    const PROFILES: &str = "\
config profile 'lan'
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '1'

config profile 'guest'
\toption fullname 'Guest'
\toption interface 'guest'
\toption vlan_tag '20'
";

    fn named(fullname: &str) -> ProfileIdOpt {
        ProfileIdOpt {
            fullname: Some(fullname.to_owned()),
            interface: None,
            vlan_tag: None,
        }
    }

    /// A Guest port saved by the USB 2 side of a socket firmware places, and an adapter in
    /// a SuperSpeed port firmware places whose hub has no USB 2 half yet.
    fn unidentified_adapter(dir: &Path) -> Fixture {
        configs(
            dir,
            &network(&[("eth0", 1), ("usb_eth0", 20)]),
            &(PROFILES.to_owned() + &usb_ports(&[("usb_eth0", &format!("{KEY}:1.3"))])),
        );
        let fx = Fixture::new();
        fx.half("3", "1", &[0x80000001, 0x80000002]);
        fx.netdev("eth2", &fx.device("3", "1.1", 0), "");
        fx
    }

    async fn vlan_of(dir: &Path, port: &str) -> Option<u16> {
        let arena = Arena::new();
        let cfgs = parse_all(dir, &arena, &["network"]).await.unwrap();
        crate::ethernet::port_vlans(&cfgs)
            .unwrap()
            .get(port)
            .copied()
    }

    async fn held_at(sys: &Sys, dir: &Path) -> BTreeMap<String, HeldUsbAdapter> {
        let arena = Arena::new();
        let cfgs = parse_all(dir, &arena, &["network", "startwrt"])
            .await
            .unwrap();
        held(sys, &cfgs).unwrap()
    }

    #[tokio::test]
    async fn an_unidentified_adapter_is_held_until_the_kernel_pairs_its_socket() {
        for (peer, name, vlan) in [(3, "usb_eth0", 20), (4, "usb_eth1", 1)] {
            let dir = tempfile::tempdir().unwrap();
            let fx = unidentified_adapter(dir.path());
            let before = std::fs::read_to_string(dir.path().join("network")).unwrap();
            for was_held in [false, true] {
                assert!(handle(&fx.sys(), dir.path(), "eth2", was_held)
                    .await
                    .unwrap());
            }
            assert_eq!(
                std::fs::read_to_string(dir.path().join("network")).unwrap(),
                before
            );
            assert_eq!(recorded_at(dir.path()).await.len(), 1);
            assert_eq!(
                held_at(&fx.sys(), dir.path()).await["eth2"].possible_ports,
                ["usb_eth0"]
            );
            assert!(any_held(&fx.sys(), dir.path()).await);

            let mut usb2 = [0, 0, 0x80000003, 0x80000003];
            usb2[peer as usize - 1] = 0x80000001;
            fx.half("2", "1", &usb2);
            fx.peer(&fx.port("2", "1", peer), &fx.port("3", "1", 1));
            assert!(held_at(&fx.sys(), dir.path()).await.is_empty());
            assert!(!any_held(&fx.sys(), dir.path()).await);
            let port = fx.sys().physical_port("eth2").unwrap();
            let registered = register(dir.path(), &port).await.unwrap();
            assert_eq!(registered.name, name);
            assert_eq!(vlan_of(dir.path(), name).await, Some(vlan));
        }
    }

    #[tokio::test]
    async fn an_adapter_is_held_only_for_a_port_it_may_be_in() {
        const HERE: u32 = 0x80000001;
        const ELSEWHERE: u32 = 0x80000002;
        type Halves = &'static [(&'static str, &'static str, &'static [u32])];
        // The saved port's hub is away.
        const PLACED: Halves = &[("3", "1", &[HERE])];
        const USB2_PLACED: Halves = &[("2", "1", &[HERE])];
        // Firmware places the same socket at different numbers.
        const BOTH_PLACED: Halves = &[("3", "1", &[HERE]), ("2", "1", &[ELSEWHERE, HERE])];
        const ONE_PLACED: Halves = &[("3", "1", &[HERE]), ("2", "1", &[0])];
        const NONE_PLACED: Halves = &[("3", "1", &[0])];
        const HUB_IN_PLACED: Halves = &[("3", "1", &[HERE]), ("3", "1.1", &[0, 0])];
        for (bus, devpath, halves, saved, held) in [
            ("3", "1.1", PLACED, ":1.3", true),
            ("3", "1.1", PLACED, ":7", true),
            ("3", "1.1", PLACED, ":ss:1.2", false),
            ("3", "1.1", PLACED, "x:1.3", false),
            ("2", "1.1", USB2_PLACED, ":ss:1.3", true),
            ("2", "1.1", USB2_PLACED, ":1.2", false),
            ("3", "1.1", BOTH_PLACED, ":1.2", true),
            ("3", "1.1", BOTH_PLACED, ":1.1", false),
            ("3", "1.1", ONE_PLACED, ":1.1", true),
            ("3", "1.1", NONE_PLACED, ":1.3", false),
            ("3", "1.1.2", HUB_IN_PLACED, ":1.3.2", true),
            ("3", "1.1.2", HUB_IN_PLACED, ":1.3.1", false),
            ("3", "1.1.2", HUB_IN_PLACED, ":2", false),
        ] {
            let fx = Fixture::new();
            for (bus, devpath, locations) in halves {
                fx.half(bus, devpath, locations);
            }
            fx.netdev("eth2", &fx.device(bus, devpath, 0), "");
            let dir = tempfile::tempdir().unwrap();
            configs(
                dir.path(),
                &network(&[("eth0", 1), ("usb_eth0", 20)]),
                &usb_ports(&[("usb_eth0", &format!("{KEY}{saved}"))]),
            );
            let port = fx.sys().physical_port("eth2").unwrap();
            let registered = super::register(dir.path(), &port).await.unwrap();
            assert_eq!(
                registered.is_none(),
                held,
                "bus {bus} port {devpath}, {halves:x?}, saved {saved}"
            );
            assert!(registered.is_none_or(|r| r.first_seen));
        }
    }

    /// Gives a port another profile, as a save on the Ethernet page does.
    async fn move_to(dir: &Path, port: &str, vlan: u16) {
        let arena = Arena::new();
        let mut cfgs = parse_all(dir, &arena, &["network"]).await.unwrap();
        for section in &mut cfgs["network"].sections {
            let Some(mut bridge_vlan) = section.get_typed::<NetworkBridgeVlan>().unwrap() else {
                continue;
            };
            bridge_vlan.ports.retain(|p| p.port != port);
            if bridge_vlan.vlan == vlan {
                bridge_vlan.ports.push(NetworkVlanPort {
                    port: port.to_owned(),
                    tagging: Some(NetworkVlanPortTagging::PRIMARY),
                });
            }
            section.set(&bridge_vlan).unwrap();
        }
        dump_all(dir, cfgs).await.unwrap();
    }

    #[tokio::test]
    async fn an_adapter_is_held_only_when_a_port_it_may_be_in_is_outside_admin() {
        const NO_VLAN: u16 = 0;
        for (admin, vlans, chosen, held) in [
            (1, [1, 1], false, false),
            (1, [1, 1], true, false),
            (1, [20, 1], false, true),
            (1, [1, 20], false, true),
            (1, [1, 20], true, true),
            (1, [NO_VLAN, NO_VLAN], false, false),
            (1, [NO_VLAN, 20], false, true),
            (30, [30, 30], false, false),
            (30, [30, 1], false, true),
        ] {
            let context = format!("Admin {admin}, ports in {vlans:?}, chosen {chosen}");
            let dir = tempfile::tempdir().unwrap();
            let fx = unidentified_adapter(dir.path());
            let mark = if chosen { "\toption chosen '1'\n" } else { "" };
            configs(
                dir.path(),
                &network(&[
                    ("eth0", admin),
                    ("usb_eth0", vlans[0]),
                    ("usb_eth1", vlans[1]),
                ]),
                &(PROFILES.replace("vlan_tag '1'", &format!("vlan_tag '{admin}'"))
                    + &usb_ports(&[("usb_eth0", &format!("{KEY}:1.3"))])
                    + mark
                    + &usb_ports(&[("usb_eth1", &format!("{KEY}:1.4"))])),
            );
            let listed = held_at(&fx.sys(), dir.path()).await;
            assert_eq!(any_held(&fx.sys(), dir.path()).await, held, "{context}");
            let port = fx.sys().physical_port("eth2").unwrap();
            let registered = super::register(dir.path(), &port).await.unwrap();
            if held {
                assert_eq!(
                    listed["eth2"].possible_ports,
                    ["usb_eth0", "usb_eth1"],
                    "{context}"
                );
                assert_eq!(registered, None, "{context}");
            } else {
                assert!(listed.is_empty(), "{context}");
                let registered = registered.expect(&context);
                assert_eq!(registered.name, "usb_eth2", "{context}");
                assert!(registered.first_seen, "{context}");
                assert_eq!(
                    vlan_of(dir.path(), "usb_eth2").await,
                    Some(admin),
                    "{context}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_socket_linked_once_is_one_port_from_then_on() {
        for (first, late) in [("3", "3"), ("3", "2"), ("2", "3"), ("2", "2")] {
            let context = format!("first on bus {first}, late on bus {late}");
            let dir = tempfile::tempdir().unwrap();
            configs(dir.path(), &network(&[("eth0", 1)]), PROFILES);
            let mut names = Vec::new();
            for (bus, linked) in [(first, true), (late, false), (late, true)] {
                names.push(register_placed(dir.path(), bus, linked).await);
            }
            move_to(dir.path(), "usb_eth0", 20).await;
            names.push(register_placed(dir.path(), late, false).await);
            assert_eq!(names, ["usb_eth0"; 4], "{context}");
            assert_eq!(
                sides_at(dir.path()).await,
                [sides("usb_eth0", "1.3", "ss:1.1")],
                "{context}"
            );
            assert_eq!(vlan_of(dir.path(), "usb_eth0").await, Some(20), "{context}");
        }
    }

    #[tokio::test]
    async fn a_port_saved_by_one_side_gains_the_other_when_linked() {
        for saved in ["1.3", "ss:1.1"] {
            for bus in ["2", "3"] {
                let context = format!("saved {saved}, bus {bus}");
                let dir = tempfile::tempdir().unwrap();
                configs(
                    dir.path(),
                    &network(&[("eth0", 1), ("usb_eth0", 20)]),
                    &(PROFILES.to_owned() + &usb_ports(&[("usb_eth0", &format!("{KEY}:{saved}"))])),
                );
                for (bus, linked) in [(bus, true), ("2", false), ("3", false)] {
                    let name = register_placed(dir.path(), bus, linked).await;
                    assert_eq!(name, "usb_eth0", "{context}");
                }
                assert_eq!(
                    sides_at(dir.path()).await,
                    [sides("usb_eth0", "1.3", "ss:1.1")],
                    "{context}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_port_saved_by_both_sides_is_not_another_sockets() {
        let dir = tempfile::tempdir().unwrap();
        let fx = unidentified_adapter(dir.path());
        assert!(any_held(&fx.sys(), dir.path()).await);
        let startwrt = std::fs::read_to_string(dir.path().join("startwrt")).unwrap();
        std::fs::write(
            dir.path().join("startwrt"),
            startwrt + &format!("\toption superspeed '{KEY}:ss:1.2'\n"),
        )
        .unwrap();
        assert!(!any_held(&fx.sys(), dir.path()).await);
        let port = fx.sys().physical_port("eth2").unwrap();
        assert_eq!(register(dir.path(), &port).await.unwrap().name, "usb_eth1");
    }

    #[tokio::test]
    async fn a_saved_pair_outlasts_a_link_that_contradicts_it() {
        // The kernel links 1.3 with ss:1.1.
        for (saved, bus, name) in [
            // By the side the adapter is on.
            (&[("1.4", "ss:1.1")][..], "3", "usb_eth0"),
            (&[("1.3", "ss:1.2")], "2", "usb_eth0"),
            (&[("1.3", "ss:1.2"), ("1.4", "ss:1.1")], "3", "usb_eth1"),
            (&[("1.3", "ss:1.2"), ("1.4", "ss:1.1")], "2", "usb_eth0"),
            // By the link, its own side being in none.
            (&[("1.4", "ss:1.1")], "2", "usb_eth0"),
            (&[("1.3", "ss:1.2")], "3", "usb_eth0"),
        ] {
            let context = format!("{saved:?}, bus {bus}");
            let dir = tempfile::tempdir().unwrap();
            let startwrt: String = (0..)
                .zip(saved)
                .map(|(n, (usb2, superspeed))| {
                    usb_ports(&[(&format!("usb_eth{n}"), &format!("{KEY}:{usb2}"))])
                        + &format!("\toption superspeed '{KEY}:{superspeed}'\n")
                })
                .collect();
            configs(
                dir.path(),
                &network(&[("eth0", 1), ("usb_eth0", 20), ("usb_eth1", 30)][..=saved.len()]),
                &startwrt,
            );
            assert_eq!(
                register_placed(dir.path(), bus, true).await,
                name,
                "{context}"
            );
            assert_eq!(
                std::fs::read_to_string(dir.path().join("startwrt")).unwrap(),
                startwrt,
                "{context}"
            );
        }
    }

    #[tokio::test]
    async fn a_contradicted_pair_keeps_other_ports_from_merging() {
        let dir = tempfile::tempdir().unwrap();
        configs(
            dir.path(),
            &network(&[("eth0", 1), ("usb_eth0", 20), ("usb_eth1", 1)]),
            &(usb_ports(&[("usb_eth0", &format!("{KEY}:1.4"))])
                + &format!("\toption superspeed '{KEY}:ss:1.1'\n")
                + &usb_ports(&[("usb_eth1", &format!("{KEY}:1.3"))])),
        );
        for (bus, linked, name) in [
            ("3", true, "usb_eth0"),
            ("2", true, "usb_eth1"),
            ("3", false, "usb_eth0"),
            ("2", false, "usb_eth1"),
        ] {
            assert_eq!(
                register_placed(dir.path(), bus, linked).await,
                name,
                "bus {bus}, linked {linked}"
            );
            assert_eq!(recorded_at(dir.path()).await.len(), 2);
        }
    }

    #[tokio::test]
    async fn an_adapter_is_not_held_on_a_flat_bridge() {
        let dir = tempfile::tempdir().unwrap();
        let fx = unidentified_adapter(dir.path());
        std::fs::write(
            dir.path().join("network"),
            FLAT.to_owned() + "\tlist ports 'usb_eth0'\n",
        )
        .unwrap();
        assert!(!any_held(&fx.sys(), dir.path()).await);
        let port = fx.sys().physical_port("eth2").unwrap();
        assert_eq!(register(dir.path(), &port).await.unwrap().name, "usb_eth1");
        let network = std::fs::read_to_string(dir.path().join("network")).unwrap();
        assert!(!network.contains("bridge-vlan"), "{network}");
    }

    #[tokio::test]
    async fn a_held_adapter_is_released_when_the_last_port_it_may_be_in_joins_admin() {
        let dir = tempfile::tempdir().unwrap();
        let fx = unidentified_adapter(dir.path());
        configs(
            dir.path(),
            &network(&[("eth0", 1), ("usb_eth0", 20), ("usb_eth1", 30)]),
            &(PROFILES.to_owned()
                + &usb_ports(&[
                    ("usb_eth0", &format!("{KEY}:1.3")),
                    ("usb_eth1", &format!("{KEY}:1.4")),
                ])),
        );
        assert!(handle(&fx.sys(), dir.path(), "eth2", false).await.unwrap());
        move_to(dir.path(), "usb_eth1", 1).await;
        assert!(handle(&fx.sys(), dir.path(), "eth2", true).await.unwrap());
        assert!(remove(&fx.sys(), dir.path(), "usb_eth1", false)
            .await
            .is_err());

        move_to(dir.path(), "usb_eth0", 1).await;
        assert!(held_at(&fx.sys(), dir.path()).await.is_empty());
        let err = assign(
            TestContext(dir.path().to_owned()),
            &fx.sys(),
            "eth2",
            &named("Guest"),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("not waiting"), "{err}");
        let port = fx.sys().physical_port("eth2").unwrap();
        assert_eq!(register(dir.path(), &port).await.unwrap().name, "usb_eth2");
        assert_eq!(vlan_of(dir.path(), "usb_eth2").await, Some(1));
        let startwrt = std::fs::read_to_string(dir.path().join("startwrt")).unwrap();
        assert!(!startwrt.contains("chosen"), "{startwrt}");
        remove(&fx.sys(), dir.path(), "usb_eth1", false)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn one_sockets_two_admin_ports_become_the_one_the_owner_moved() {
        for (chosen, moved, kept, vlan) in [
            (false, None, "usb_eth0", 1),
            (false, Some("usb_eth0"), "usb_eth0", 20),
            (false, Some("usb_eth1"), "usb_eth1", 20),
            (true, None, "usb_eth0", 1),
            (true, Some("usb_eth1"), "usb_eth1", 20),
        ] {
            let context = format!("chosen {chosen}, moved {moved:?}");
            let fx = Fixture::new();
            let (usb2, superspeed) = (
                fx.host().join("usb2/2-0:1.0/usb2-port1"),
                fx.host().join("usb3/3-0:1.0/usb3-port1"),
            );
            for port in [&usb2, &superspeed] {
                std::fs::remove_file(port.join("peer")).unwrap();
            }
            fx.netdev("eth2", &fx.device("3", "1", 0), "");
            let dir = tempfile::tempdir().unwrap();
            let mark = if chosen { "\toption chosen '1'\n" } else { "" };
            configs(
                dir.path(),
                &network(&[("eth0", 1), ("usb_eth0", 1)]),
                &(PROFILES.to_owned() + &usb_ports(&[("usb_eth0", &format!("{KEY}:1"))]) + mark),
            );
            let port = fx.sys().physical_port("eth2").unwrap();
            let registered = register(dir.path(), &port).await.unwrap();
            assert_eq!(registered.name, "usb_eth1", "{context}");
            if let Some(moved) = moved {
                move_to(dir.path(), moved, 20).await;
            }

            fx.peer(&usb2, &superspeed);
            let port = fx.sys().physical_port("eth2").unwrap();
            let registered = register(dir.path(), &port).await.unwrap();
            assert_eq!(registered.name, kept, "{context}");
            assert_eq!(registered.merged.len(), 1, "{context}");
            assert_eq!(
                recorded_at(dir.path()).await,
                BTreeMap::from([(kept.to_owned(), format!("{KEY}:1"))]),
                "{context}"
            );
            assert_eq!(vlan_of(dir.path(), kept).await, Some(vlan), "{context}");
        }
    }

    #[tokio::test]
    async fn a_socket_paired_by_location_uses_the_admin_port_the_owner_moved() {
        for (moved, name) in [
            (None, "usb_eth0"),
            (Some("usb_eth0"), "usb_eth0"),
            (Some("usb_eth1"), "usb_eth1"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let fx = unidentified_adapter(dir.path());
            move_to(dir.path(), "usb_eth0", 1).await;
            let port = fx.sys().physical_port("eth2").unwrap();
            assert_eq!(register(dir.path(), &port).await.unwrap().name, "usb_eth1");
            if let Some(moved) = moved {
                move_to(dir.path(), moved, 20).await;
            }

            fx.half("2", "1", &[0, 0, 0x80000001]);
            fx.peer(&fx.port("2", "1", 3), &fx.port("3", "1", 1));
            let port = fx.sys().physical_port("eth2").unwrap();
            let registered = register(dir.path(), &port).await.unwrap();
            assert_eq!(registered.name, name, "{moved:?}");
            assert_eq!(
                sides_at(dir.path()).await,
                [sides(name, "1.3", "ss:1.1")],
                "{moved:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_port_paired_with_another_is_not_the_adapters() {
        let dir = tempfile::tempdir().unwrap();
        let fx = unidentified_adapter(dir.path());
        fx.half("2", "1", &[0, 0, 0x80000001]);
        fx.peer(&fx.port("2", "1", 3), &fx.port("3", "1", 2));
        assert!(held_at(&fx.sys(), dir.path()).await.is_empty());
        let port = fx.sys().physical_port("eth2").unwrap();
        assert_eq!(register(dir.path(), &port).await.unwrap().name, "usb_eth1");
    }

    #[tokio::test]
    async fn a_saved_port_in_use_is_not_the_adapters() {
        let dir = tempfile::tempdir().unwrap();
        let fx = unidentified_adapter(dir.path());
        fx.half("2", "1", &[0, 0, 0x80000001]);
        assert!(held_at(&fx.sys(), dir.path()).await.contains_key("eth2"));
        fx.device("2", "1.3", 0);
        assert!(held_at(&fx.sys(), dir.path()).await.is_empty());
        let port = fx.sys().physical_port("eth2").unwrap();
        assert_eq!(register(dir.path(), &port).await.unwrap().name, "usb_eth1");
    }

    #[tokio::test]
    async fn a_root_port_the_other_side_lacks_is_not_held() {
        let fx = Fixture::new();
        for n in [2, 3] {
            let node = fx.host().join(format!("usb2/2-0:1.0/usb2-port{n}"));
            std::fs::create_dir_all(&node).unwrap();
        }
        fx.netdev("eth2", &fx.device("2", "2", 0), "");
        for (saved, held) in [("ss:1", false), ("ss:1.2", false), ("ss:2", true)] {
            let dir = tempfile::tempdir().unwrap();
            configs(
                dir.path(),
                &network(&[("eth0", 1), ("usb_eth0", 20)]),
                &usb_ports(&[("usb_eth0", &format!("{KEY}:{saved}"))]),
            );
            let port = fx.sys().physical_port("eth2").unwrap();
            let registered = super::register(dir.path(), &port).await.unwrap();
            assert_eq!(registered.is_none(), held, "{saved}");
        }
    }

    #[tokio::test]
    async fn held_adapters_leave_out_the_ones_with_a_network() {
        let dir = tempfile::tempdir().unwrap();
        let fx = unidentified_adapter(dir.path());
        let adapter = fx.device("3", "1.1", 0);
        std::fs::write(adapter.join("authorized"), "1\n").unwrap();
        std::fs::write(adapter.join("product"), "USB 10/100/1000 LAN\n").unwrap();
        assert_eq!(
            held_at(&fx.sys(), dir.path()).await,
            BTreeMap::from([(
                "eth2".to_owned(),
                HeldUsbAdapter {
                    product: Some("USB 10/100/1000 LAN".to_owned()),
                    possible_ports: vec!["usb_eth0".to_owned()],
                }
            )])
        );

        let master = fx.path("class/net/eth2/master");
        symlink(fx.path("class/net/br-usb_eth0"), &master).unwrap();
        assert!(held_at(&fx.sys(), dir.path()).await.is_empty());
        std::fs::remove_file(master).unwrap();

        let network = std::fs::read_to_string(dir.path().join("network")).unwrap();
        std::fs::write(
            dir.path().join("network"),
            network + "\nconfig interface 'other'\n\toption device 'eth2'\n\toption proto 'dhcp'\n",
        )
        .unwrap();
        assert!(held_at(&fx.sys(), dir.path()).await.is_empty());
    }

    #[tokio::test]
    async fn the_owners_pick_places_a_held_adapter_for_good() {
        for (profile, vlan) in [("Guest", 20), ("Admin", 1)] {
            let dir = tempfile::tempdir().unwrap();
            let fx = unidentified_adapter(dir.path());
            let ctx = TestContext(dir.path().to_owned());
            assert_eq!(
                assign(ctx.clone(), &fx.sys(), "eth2", &named(profile))
                    .await
                    .unwrap(),
                ("usb_eth1".to_owned(), profile.to_owned())
            );
            assert_eq!(vlan_of(dir.path(), "usb_eth1").await, Some(vlan));
            assert!(held_at(&fx.sys(), dir.path()).await.is_empty());
            let err = assign(ctx, &fx.sys(), "eth2", &named(profile))
                .await
                .unwrap_err();
            assert!(err.to_string().contains("not waiting"), "{err}");

            let port = fx.sys().physical_port("eth2").unwrap();
            assert_eq!(register(dir.path(), &port).await.unwrap().name, "usb_eth1");

            // The socket turns out to be the saved Guest port's.
            fx.half("2", "1", &[0, 0, 0x80000001]);
            fx.peer(&fx.port("2", "1", 3), &fx.port("3", "1", 1));
            let port = fx.sys().physical_port("eth2").unwrap();
            assert_eq!(register(dir.path(), &port).await.unwrap().name, "usb_eth1");
            assert_eq!(vlan_of(dir.path(), "usb_eth1").await, Some(vlan));
            assert_eq!(
                sides_at(dir.path()).await,
                [sides("usb_eth1", "1.3", "ss:1.1")]
            );
        }
    }

    #[tokio::test]
    async fn a_merge_keeps_the_admin_port_the_owner_picked() {
        let dir = tempfile::tempdir().unwrap();
        configs(
            dir.path(),
            &network(&[("eth0", 1), ("usb_eth0", 20), ("usb_eth1", 1)]),
            &(usb_ports(&[
                ("usb_eth0", &format!("{KEY}:1.1")),
                ("usb_eth1", &format!("{KEY}:ss:1.1")),
            ]) + "\toption chosen '1'\n"),
        );
        let fx = adapter_in_first_socket("3", &["2", "3"]);
        let port = fx.sys().physical_port("eth2").unwrap();
        let registered = register(dir.path(), &port).await.unwrap();
        assert_eq!(registered.name, "usb_eth1");
        assert_eq!(registered.merged, ["usb_eth0"]);
        assert_eq!(vlan_of(dir.path(), "usb_eth1").await, Some(1));
        let startwrt = std::fs::read_to_string(dir.path().join("startwrt")).unwrap();
        assert!(startwrt.contains("option chosen '1'"), "{startwrt}");
    }

    #[tokio::test]
    async fn an_assignment_that_cannot_be_kept_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let fx = unidentified_adapter(dir.path());
        let startwrt = std::fs::read_to_string(dir.path().join("startwrt")).unwrap()
            + "\nconfig profile 'iot'\n\toption fullname 'IoT'\n\toption interface 'iot'\n\toption vlan_tag '40'\n";
        std::fs::write(dir.path().join("startwrt"), &startwrt).unwrap();
        let network = std::fs::read_to_string(dir.path().join("network")).unwrap();
        for (adapter, profile, message) in [
            ("eth2", "Gone", "missing profile"),
            ("eth9", "Guest", "not waiting"),
            ("eth2", "IoT", "no VLAN"),
        ] {
            let ctx = TestContext(dir.path().to_owned());
            let err = assign(ctx, &fx.sys(), adapter, &named(profile))
                .await
                .unwrap_err();
            assert!(err.to_string().contains(message), "{err}");
        }
        assert_eq!(
            std::fs::read_to_string(dir.path().join("startwrt")).unwrap(),
            startwrt
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("network")).unwrap(),
            network
        );
    }

    #[tokio::test]
    async fn a_port_a_held_adapter_may_be_in_stays() {
        let dir = tempfile::tempdir().unwrap();
        let fx = unidentified_adapter(dir.path());
        let err = remove(&fx.sys(), dir.path(), "usb_eth0", false)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("Choose a profile for eth2"),
            "{err}"
        );
        assert!(recorded_at(dir.path()).await.contains_key("usb_eth0"));

        assign(
            TestContext(dir.path().to_owned()),
            &fx.sys(),
            "eth2",
            &named("Guest"),
        )
        .await
        .unwrap();
        remove(&fx.sys(), dir.path(), "usb_eth0", false)
            .await
            .unwrap();
    }

    /// Plugs an adapter into the socket behind port 1 of a hub in port 1, on the given
    /// bus, with the given halves of the hub enumerated.
    fn adapter_in_first_socket(bus: &str, halves: &[&str]) -> Fixture {
        let fx = Fixture::new();
        match halves {
            [half] => drop(fx.device(half, "1", 4)),
            _ => fx.hub("1", 4),
        }
        assert_eq!(fx.key("eth2"), None);
        fx.netdev("eth2", &fx.device(bus, "1.1", 0), "");
        fx
    }

    #[tokio::test]
    async fn a_port_saved_by_its_superspeed_chain_keeps_its_profile() {
        for (bus, halves, rekeyed) in [
            ("3", ["2", "3"].as_slice(), true),
            ("3", ["3"].as_slice(), false),
            ("2", ["2", "3"].as_slice(), true),
            ("2", ["2"].as_slice(), false),
        ] {
            let context = format!("bus {bus}, halves {halves:?}");
            let dir = tempfile::tempdir().unwrap();
            let network = network(&[("eth0", 1), ("usb_eth0", 20)]);
            let saved = format!("{KEY}:ss:1.1");
            configs(dir.path(), &network, &usb_ports(&[("usb_eth0", &saved)]));
            let fx = adapter_in_first_socket(bus, halves);
            let port = fx.sys().physical_port("eth2").unwrap();
            assert_eq!(
                register(dir.path(), &port).await.unwrap(),
                Registered {
                    name: "usb_eth0".into(),
                    first_seen: false,
                    joined_bridge: false,
                    rekeyed,
                    merged: vec![],
                },
                "{context}"
            );
            assert_eq!(
                std::fs::read_to_string(dir.path().join("network")).unwrap(),
                network,
                "{context}"
            );
            let recorded = if rekeyed {
                sides("usb_eth0", "1.1", "ss:1.1")
            } else {
                ("usb_eth0".to_owned(), "ss:1.1".to_owned(), None)
            };
            assert_eq!(sides_at(dir.path()).await, [recorded], "{context}");

            for (bus, halves) in [("2", ["2"]), ("3", ["3"])] {
                let port = adapter_in_first_socket(bus, &halves)
                    .sys()
                    .physical_port("eth2")
                    .unwrap();
                let again = register(dir.path(), &port).await.unwrap();
                assert_eq!(again.name, "usb_eth0", "{context}, then bus {bus}");
                assert!(!again.first_seen, "{context}, then bus {bus}");
            }
        }
    }

    #[tokio::test]
    async fn another_socket_does_not_take_a_saved_superspeed_port() {
        let dir = tempfile::tempdir().unwrap();
        configs(
            dir.path(),
            &network(&[("eth0", 1), ("usb_eth0", 20)]),
            &usb_ports(&[("usb_eth0", &format!("{KEY}:ss:1.2"))]),
        );
        let fx = adapter_in_first_socket("3", &["3"]);
        let port = fx.sys().physical_port("eth2").unwrap();
        let registered = register(dir.path(), &port).await.unwrap();
        assert_eq!(registered.name, "usb_eth1");
        assert!(registered.first_seen);
        // A side the kernel has not linked is not saved.
        assert_eq!(
            sides_at(dir.path()).await,
            [("usb_eth0", "ss:1.2"), ("usb_eth1", "1.1")].map(|(name, path)| (
                name.to_owned(),
                path.to_owned(),
                None
            ))
        );
    }

    #[tokio::test]
    async fn a_socket_recorded_twice_keeps_the_record_the_user_chose() {
        let normal = format!("{KEY}:1.1");
        let ss = format!("{KEY}:ss:1.1");
        for (records, vlans, kept) in [
            (
                [("usb_eth0", &normal), ("usb_eth1", &ss)],
                [("usb_eth0", 20), ("usb_eth1", 1)],
                ("usb_eth0", 20),
            ),
            (
                [("usb_eth0", &ss), ("usb_eth1", &normal)],
                [("usb_eth0", 20), ("usb_eth1", 1)],
                ("usb_eth0", 20),
            ),
            (
                [("usb_eth0", &normal), ("usb_eth1", &ss)],
                [("usb_eth0", 20), ("usb_eth1", 30)],
                ("usb_eth1", 30),
            ),
            (
                [("usb_eth0", &ss), ("usb_eth1", &normal)],
                [("usb_eth0", 20), ("usb_eth1", 30)],
                ("usb_eth1", 30),
            ),
            (
                [("usb_eth0", &ss), ("usb_eth1", &normal)],
                [("usb_eth0", 1), ("usb_eth1", 1)],
                ("usb_eth0", 1),
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let records = records.map(|(name, path)| (name, path.as_str()));
            configs(
                dir.path(),
                &network(&[[("eth0", 1)].as_slice(), vlans.as_slice()].concat()),
                &usb_ports(&records),
            );
            let dropped = if kept.0 == "usb_eth0" {
                "usb_eth1"
            } else {
                "usb_eth0"
            };
            let fx = adapter_in_first_socket("3", &["2", "3"]);
            let port = fx.sys().physical_port("eth2").unwrap();
            let registered = register(dir.path(), &port).await.unwrap();
            assert_eq!(registered.name, kept.0, "{records:?} {vlans:?}");
            assert_eq!(registered.merged, [dropped], "{records:?} {vlans:?}");
            assert!(!registered.first_seen);
            assert_eq!(
                recorded_at(dir.path()).await,
                BTreeMap::from([(kept.0.to_owned(), normal.clone())]),
                "{records:?} {vlans:?}"
            );
            let arena = Arena::new();
            let cfgs = parse_all(dir.path(), &arena, &["network"]).await.unwrap();
            let network = std::fs::read_to_string(dir.path().join("network")).unwrap();
            assert!(!network.contains(dropped), "{network}");
            assert_eq!(
                crate::ethernet::port_vlans(&cfgs).unwrap().get(kept.0),
                Some(&kept.1)
            );
        }
    }

    #[tokio::test]
    async fn ports_paired_by_location_match_by_their_link_alone() {
        let fx = Fixture::new();
        fx.located_hub("1", 4, &[(3, 1), (1, 3)]);
        let saved = usb_ports(&[("usb_eth0", &format!("{KEY}:ss:1.1"))]);
        for (bus, devpath, name) in [
            ("3", "1.1", "usb_eth0"),
            ("2", "1.3", "usb_eth0"),
            ("2", "1.1", "usb_eth1"),
            ("3", "1.3", "usb_eth1"),
        ] {
            let ifname = format!("eth{bus}{devpath}");
            fx.netdev(&ifname, &fx.device(bus, devpath, 0), "");
            let dir = tempfile::tempdir().unwrap();
            configs(
                dir.path(),
                &network(&[("eth0", 1), ("usb_eth0", 20)]),
                &saved,
            );
            let port = fx.sys().physical_port(&ifname).unwrap();
            let registered = register(dir.path(), &port).await.unwrap();
            assert_eq!(registered.name, name, "bus {bus} port {devpath}");
            let superspeed = sides_at(dir.path()).await.pop().unwrap().2;
            let linked = if name == "usb_eth0" {
                "ss:1.1"
            } else {
                "ss:1.3"
            };
            assert_eq!(superspeed.as_deref(), Some(linked));
        }
    }

    #[tokio::test]
    async fn two_ports_wait_for_the_link_to_become_one() {
        let dir = tempfile::tempdir().unwrap();
        configs(
            dir.path(),
            &network(&[("eth0", 1), ("usb_eth0", 20), ("usb_eth1", 1)]),
            &usb_ports(&[
                ("usb_eth0", &format!("{KEY}:1.3")),
                ("usb_eth1", &format!("{KEY}:ss:1.1")),
            ]),
        );
        for (linked, name, count) in [
            (false, "usb_eth1", 2),
            (true, "usb_eth0", 1),
            (false, "usb_eth0", 1),
        ] {
            assert_eq!(register_placed(dir.path(), "3", linked).await, name);
            assert_eq!(recorded_at(dir.path()).await.len(), count);
        }
        assert_eq!(vlan_of(dir.path(), "usb_eth0").await, Some(20));
    }

    #[tokio::test]
    async fn a_root_port_paired_with_a_later_hub_keeps_its_port() {
        let fx = Fixture::new();
        let root = fx.host().join("usb3/3-0:1.0/usb3-port1");
        for port in [&root, &fx.host().join("usb2/2-0:1.0/usb2-port1")] {
            std::fs::remove_file(port.join("peer")).unwrap();
        }
        std::fs::write(root.join("location"), "0x80000003\n").unwrap();
        fx.netdev("eth2", &fx.device("3", "1", 0), "");
        let dir = tempfile::tempdir().unwrap();
        configs(dir.path(), &network(&[("eth0", 1)]), "");
        let first = register(dir.path(), &fx.sys().physical_port("eth2").unwrap())
            .await
            .unwrap();
        assert!(first.first_seen);

        fx.device("2", "1", 4);
        fx.peer(&fx.port("2", "1", 3), &root);
        assert_eq!(fx.key("eth2"), Some(format!("{KEY}:1.3")));
        let again = register(dir.path(), &fx.sys().physical_port("eth2").unwrap())
            .await
            .unwrap();
        assert_eq!(again.name, first.name);
        assert!(!again.first_seen);
        assert_eq!(
            sides_at(dir.path()).await,
            [sides(&first.name, "1.3", "ss:1")]
        );

        std::fs::remove_file(root.join("peer")).unwrap();
        assert_eq!(fx.key("eth2"), Some(format!("{KEY}:ss:1")));
        let again = register(dir.path(), &fx.sys().physical_port("eth2").unwrap())
            .await
            .unwrap();
        assert_eq!(again.name, first.name);
    }

    #[tokio::test]
    async fn first_sight_records_the_port_in_admin() {
        let dir = tempfile::tempdir().unwrap();
        configs(dir.path(), FILTERING, "");
        let reg = register(dir.path(), &keyed("c:1.4")).await.unwrap();
        assert_eq!(
            reg,
            Registered {
                name: "usb_eth0".into(),
                first_seen: true,
                joined_bridge: true,
                rekeyed: false,
                merged: vec![],
            }
        );
        let network = std::fs::read_to_string(dir.path().join("network")).unwrap();
        assert!(network.contains("list ports 'usb_eth0'\n"), "{network}");
        assert!(network.contains("list ports 'usb_eth0:u*'\n"), "{network}");
        assert_eq!(network.matches("usb_eth0").count(), 2, "{network}");
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["startwrt"]).await.unwrap();
        assert_eq!(
            recorded(&cfgs).unwrap(),
            BTreeMap::from([("usb_eth0".to_owned(), "c:1.4".to_owned())])
        );

        let again = register(dir.path(), &keyed("c:1.4")).await.unwrap();
        assert_eq!(
            again,
            Registered {
                name: "usb_eth0".into(),
                first_seen: false,
                joined_bridge: false,
                rekeyed: false,
                merged: vec![],
            }
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("network")).unwrap(),
            network
        );
    }

    #[tokio::test]
    async fn first_sight_joins_a_tagged_admin_vlan() {
        let dir = tempfile::tempdir().unwrap();
        configs(
            dir.path(),
            &FILTERING.replace("option vlan '1'", "option vlan '10'"),
            "config profile 'lan'\n\toption fullname 'Admin'\n\toption interface 'lan'\n\toption vlan_tag '10'\n",
        );
        register(dir.path(), &keyed("c:1.4")).await.unwrap();
        let network = std::fs::read_to_string(dir.path().join("network")).unwrap();
        let admin = network
            .split("config ")
            .find(|s| s.contains("option vlan '10'"))
            .unwrap();
        assert!(admin.contains("list ports 'usb_eth0:u*'"), "{network}");
        let other = network
            .split("config ")
            .find(|s| s.contains("option vlan '20'"))
            .unwrap();
        assert!(!other.contains("usb_eth0"), "{network}");
    }

    #[tokio::test]
    async fn a_flat_bridge_gets_no_vlan_entry() {
        let dir = tempfile::tempdir().unwrap();
        configs(dir.path(), FLAT, "");
        register(dir.path(), &keyed("c:1")).await.unwrap();
        let network = std::fs::read_to_string(dir.path().join("network")).unwrap();
        assert!(network.contains("list ports 'usb_eth0'\n"), "{network}");
        assert!(!network.contains("bridge-vlan"), "{network}");
    }

    #[tokio::test]
    async fn names_skip_recorded_and_bridged_ports() {
        let dir = tempfile::tempdir().unwrap();
        configs(
            dir.path(),
            &FLAT.replace(
                "\tlist ports 'eth0'\n",
                "\tlist ports 'eth0'\n\tlist ports 'usb_eth1'\n",
            ),
            "config usb_port 'usb_eth0'\n\toption path 'c:1.1'\n",
        );
        let reg = register(dir.path(), &keyed("c:1.3")).await.unwrap();
        assert_eq!(reg.name, "usb_eth2");
        let reg = register(dir.path(), &keyed("c:1.1")).await.unwrap();
        assert_eq!(reg.name, "usb_eth0");
        assert!(!reg.first_seen);
        assert!(reg.joined_bridge);
    }

    #[tokio::test]
    async fn netifd_names_cover_bridges_ports_and_interfaces() {
        let dir = tempfile::tempdir().unwrap();
        let network = "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'
\tlist ports 'eth2'

config interface 'wan'
\toption device 'eth1'
\toption proto 'dhcp'
";
        configs(dir.path(), network, "");
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network"]).await.unwrap();
        let names = netifd_names(&cfgs).unwrap();
        for name in ["br-lan", "eth0", "eth1", "eth2"] {
            assert!(names.contains(name), "{name}");
        }
        assert!(!names.contains("eth5"));
    }

    #[tokio::test]
    async fn statuses_report_link_below_each_port() {
        let fx = Fixture::new();
        for (ifname, master, carrier) in [
            ("usb_eth0-up", "br-usb_eth0", "1"),
            ("eth5", "br-usb_eth0", "1"),
            ("usb_eth1-up", "br-usb_eth1", "1"),
            ("eth6", "br-usb_eth1", "0"),
        ] {
            let net = fx.path("class/net").join(ifname);
            std::fs::create_dir_all(&net).unwrap();
            std::fs::write(net.join("carrier"), carrier).unwrap();
            let brif = fx.path("class/net").join(master).join("brif");
            std::fs::create_dir_all(&brif).unwrap();
            std::fs::write(brif.join(ifname), "").unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        configs(
            dir.path(),
            FLAT,
            "config usb_port 'usb_eth0'\n\toption path 'c:1.1'\n\nconfig usb_port 'usb_eth1'\n\toption path 'c:1.2'\n\nconfig usb_port 'usb_eth2'\n\toption path 'c:1.3'\n",
        );
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["startwrt"]).await.unwrap();
        let statuses = statuses(&fx.sys(), &cfgs).unwrap();
        let summary: Vec<(&str, bool, bool)> = statuses
            .iter()
            .map(|(name, s)| (name.as_str(), s.present, s.active))
            .collect();
        assert_eq!(
            summary,
            [
                ("usb_eth0", true, true),
                ("usb_eth1", true, false),
                ("usb_eth2", false, false)
            ]
        );
        let interface = |name: &str| vec![LinkTarget::Interface(name.to_owned())];
        assert_eq!(link_targets(&fx.sys(), "usb_eth1"), interface("eth6"));
        assert_eq!(link_targets(&fx.sys(), "usb_eth2"), interface("usb_eth2"));
        assert_eq!(link_targets(&fx.sys(), "eth0"), interface("eth0"));

        let adapter = fx.device("3", "1", 0);
        std::fs::write(adapter.join("authorized"), "1").unwrap();
        fx.netdev("eth7", &adapter, "");
        std::fs::write(fx.path("class/net/br-usb_eth1/brif/eth7"), "").unwrap();
        let targets = link_targets(&fx.sys(), "usb_eth1");
        assert_eq!(targets.len(), 2);
        assert!(targets.contains(&LinkTarget::Interface("eth6".to_owned())));
        assert!(targets.contains(&LinkTarget::UsbDevice(
            std::fs::canonicalize(&adapter).unwrap()
        )));
    }
}
