//! Once enforced, a StartWRT save preserves a direct Admin assignment.
//! A tagged uplink or inbound VPN is not a direct assignment.
//! The cutover stays pending until a direct Admin path is live and fw4 enforces it.

mod live;

use std::collections::BTreeSet;
use std::future::Future;
use std::path::Path;

use uciedit::openwrt::{
    FirewallTarget, NetworkInterface, WifiDevice, WifiInterface, WifiStation, WifiVlan,
};
use uciedit::{Arena, Config, Configs, Section, TypedSection};

use crate::ethernet::{find_lan_bridge, is_wired_port, lan_bridge_vlans, port_vlans};
use crate::lan::LAN_INTERFACE;
use crate::prelude::*;
use crate::profiles::{admin_vlan, profile_vlans, restrict_router_access, upsert_named};
use crate::wan::WAN_INTERFACE;
use crate::ServerContext;

/// The configs every function here that takes [`Configs`] reads or writes.
pub(crate) const CONFIGS: &[&str] = &["firewall", "network", "startwrt", "wireless"];

const SECTION: &str = "router_access";

#[derive(TypedSection)]
#[uci(ty = "router_access")]
struct UciRouterAccess {
    #[uci(default_value = false)]
    awaits_admin: bool,
}

/// Whether Admin-only management still awaits activation.
pub(crate) fn awaits_admin(startwrt: &Config<'_>) -> bool {
    startwrt
        .sections
        .iter()
        .filter_map(|section| section.get::<UciRouterAccess>().ok())
        .any(|access| access.awaits_admin)
}

pub(crate) fn has_direct_admin(cfgs: &Configs) -> Result<bool, Error> {
    Ok(!admin_wifi(cfgs).is_empty() || admin_ports(cfgs)?.is_some())
}

/// Refuses a save that removes the last direct Admin assignment.
pub(crate) fn check(had_direct_admin: bool, cfgs: &Configs) -> Result<(), Error> {
    if !had_direct_admin || has_direct_admin(cfgs)? {
        return Ok(());
    }
    Err(Error::new(
        eyre!(
            "This would leave the Admin profile without a Wi-Fi password or Ethernet port, and \
             no device could manage the router. Give Admin another one first. A password counts \
             only while Wi-Fi is on."
        ),
        ErrorKind::AdminAccessRequired,
    ))
}

/// Limits management to Admin, or records that it awaits a direct assignment.
/// Whether anything changed.
pub(crate) fn restrict_or_await(cfgs: &mut Configs) -> Result<bool, Error> {
    if has_direct_admin(cfgs)? {
        let restricted = restrict_router_access(cfgs)?;
        return Ok(stop_awaiting(&mut cfgs["startwrt"]) || restricted.changed);
    }
    await_unless_assigned(cfgs)
}

/// Whether anything changed. Reads every config in [`CONFIGS`] but `firewall`.
pub(crate) fn await_unless_assigned(cfgs: &mut Configs) -> Result<bool, Error> {
    if has_direct_admin(cfgs)? {
        return Ok(false);
    }
    await_cutover(&mut cfgs["startwrt"])
}

/// Leaves the restriction to [`settle`]. Whether anything changed.
pub(crate) fn await_cutover(startwrt: &mut Config<'_>) -> Result<bool, Error> {
    if awaits_admin(startwrt) {
        return Ok(false);
    }
    upsert_named(startwrt, SECTION, &UciRouterAccess { awaits_admin: true })?;
    Ok(true)
}

fn stop_awaiting(startwrt: &mut Config<'_>) -> bool {
    let before = startwrt.sections.len();
    startwrt
        .sections
        .retain(|section| section.ty() != UciRouterAccess::TY);
    startwrt.sections.len() != before
}

pub(crate) async fn settle(uci_root: &Path, effectful: bool) {
    let now = if effectful {
        Some(crate::profiles::chrono_now().await)
    } else {
        None
    };
    let ready = |paths| async move {
        if effectful {
            live::has_direct_admin(paths).await
        } else {
            Ok(true)
        }
    };
    let reload = |inputs| async move {
        if effectful {
            live::reload_firewall(inputs).await?;
        }
        Ok(())
    };
    match enforce_once_assigned(uci_root, now, ready, reload).await {
        Ok(false) => (),
        Ok(true) => crate::activity::log(
            "system",
            "admin-only-management",
            true,
            "Only Admin devices can manage the router from now on",
            None,
        ),
        Err(e) => tracing::error!("Limiting management to Admin failed: {e}"),
    }
}

struct AdminPaths {
    ethernet: Option<AdminPorts>,
    wifi: Vec<AdminAccessPoint>,
    admin_vlan: String,
}

impl AdminPaths {
    fn read(cfgs: &Configs, now: Option<(usize, u32)>) -> Result<Self, Error> {
        let wifi = match now {
            Some(now) if crate::wifi::blackout_at(&cfgs["startwrt"], now)? => Vec::new(),
            _ => admin_wifi(cfgs),
        };
        Ok(Self {
            ethernet: admin_ports(cfgs)?,
            wifi,
            admin_vlan: admin_vlan(&cfgs["startwrt"]).to_string(),
        })
    }

    fn is_empty(&self) -> bool {
        self.ethernet.is_none() && self.wifi.is_empty()
    }
}

async fn enforce_once_assigned<A, R>(
    uci_root: &Path,
    now: Option<(usize, u32)>,
    ready: impl Fn(AdminPaths) -> A,
    reload: impl Fn(Vec<(String, FirewallTarget)>) -> R,
) -> Result<bool, Error>
where
    A: Future<Output = Result<bool, Error>>,
    R: Future<Output = Result<(), Error>>,
{
    let mut retries = 4;
    loop {
        let bytes = uciedit::read_all(uci_root, CONFIGS).await?;
        let (frozen, access, paths) = {
            let arena = Arena::new();
            let mut cfgs = bytes.parse(&arena)?;
            if !awaits_admin(&cfgs["startwrt"]) {
                return Ok(false);
            }
            let paths = AdminPaths::read(&cfgs, now)?;
            if paths.is_empty() {
                return Ok(false);
            }
            let access = restrict_router_access(&mut cfgs)?;
            if !access.changed {
                stop_awaiting(&mut cfgs["startwrt"]);
            }
            (cfgs.freeze(), access, paths)
        };
        if !ready(paths).await? {
            return Ok(false);
        }
        if !access.changed {
            reload(access.non_admin_input).await?;
        }
        match uciedit::write_all(uci_root, frozen).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => retries -= 1,
            Err(e) => return Err(e.into()),
            Ok(()) if !access.changed => return Ok(true),
            Ok(()) => (),
        }
    }
}

struct AdminPorts {
    bridge: String,
    vlan: Option<u16>,
    ports: Vec<String>,
}

fn admin_ports(cfgs: &Configs) -> Result<Option<AdminPorts>, Error> {
    let Some(bridge) = find_lan_bridge(cfgs)? else {
        return Ok(None);
    };
    let device_of = |name: &str| {
        cfgs["network"]
            .sections
            .iter()
            .find(|s| s.ty() == NetworkInterface::TY && s.name().as_deref() == Some(name))
            .and_then(|s| s.option("device").map(|device| device.into_owned()))
    };
    let wan = device_of(WAN_INTERFACE);
    let ports = bridge
        .ports
        .into_iter()
        .filter(|port| is_wired_port(port) && wan.as_ref() != Some(port));
    let (vlan, ports): (_, Vec<_>) = if lan_bridge_vlans(cfgs)?.is_empty() {
        if device_of(LAN_INTERFACE).as_ref() != Some(&bridge.name) {
            return Ok(None);
        }
        (None, ports.collect())
    } else {
        let admin = admin_vlan(&cfgs["startwrt"]);
        let vlans = port_vlans(cfgs)?;
        let trunks = crate::trunk::trunk_ports(
            cfgs,
            &bridge.name,
            &profile_vlans(&ServerContext::default(), cfgs)?,
        )?;
        let ports = ports
            .filter(|port| vlans.get(port) == Some(&admin) && !trunks.contains(port))
            .collect();
        (Some(admin), ports)
    };
    Ok((!ports.is_empty()).then_some(AdminPorts {
        bridge: bridge.name,
        vlan,
        ports,
    }))
}

struct AdminAccessPoint {
    radio: String,
    section: Option<String>,
    keys: BTreeSet<String>,
}

struct WifiMembership {
    joins_lan: bool,
    requires_vlan: bool,
    key: Option<String>,
    vid: Option<String>,
}

fn keys_on_admin(
    ap: WifiMembership,
    mut vlans: impl Iterator<Item = WifiMembership>,
    stations: impl Iterator<Item = WifiMembership>,
    admin: &str,
) -> BTreeSet<String> {
    let untagged = ap.joins_lan && !ap.requires_vlan;
    let tagged = vlans.any(|s| s.joins_lan && s.vid.as_deref() == Some(admin));
    ap.key
        .filter(|_| untagged)
        .into_iter()
        .chain(stations.filter_map(|s| {
            let joins_admin = match s.vid.as_deref() {
                None => untagged,
                Some(vid) => tagged && vid == admin,
            };
            s.key.filter(|_| joins_admin)
        }))
        .collect()
}

fn admin_wifi(cfgs: &Configs) -> Vec<AdminAccessPoint> {
    let wireless = &cfgs["wireless"].sections;
    let admin = admin_vlan(&cfgs["startwrt"]).to_string();
    let enabled = |section: &Section<'_>| {
        section
            .option("disabled")
            .and_then(|v| uciedit::uci_bool(&v))
            != Some(true)
    };
    let radios: BTreeSet<_> = wireless
        .iter()
        .filter(|s| s.ty() == WifiDevice::TY && enabled(s))
        .filter_map(|s| s.name())
        .collect();
    wireless
        .iter()
        .filter(|s| {
            s.ty() == WifiInterface::TY
                && enabled(s)
                && s.option("mode").is_none_or(|mode| mode == "ap")
        })
        .filter_map(|ap| {
            let radio = ap.option("device").filter(|d| radios.contains(d))?;
            let name = ap.name();
            let selects_ap = |section: &Section<'_>| {
                let aps = section.words("iface");
                aps.is_empty()
                    || aps
                        .iter()
                        .any(|iface| Some(iface.as_str()) == name.as_deref())
            };
            let memberships = |kind: &'static str| {
                wireless
                    .iter()
                    .filter(move |s| s.ty() == kind && selects_ap(s))
                    .map(config_membership)
            };
            let keys = keys_on_admin(
                config_membership(ap),
                memberships(WifiVlan::TY),
                memberships(WifiStation::TY),
                &admin,
            );
            (!keys.is_empty()).then(|| AdminAccessPoint {
                radio: radio.into_owned(),
                section: name.map(|name| name.into_owned()),
                keys,
            })
        })
        .collect()
}

fn config_membership(section: &Section<'_>) -> WifiMembership {
    WifiMembership {
        joins_lan: section.words("network").iter().any(|n| n == LAN_INTERFACE),
        requires_vlan: section.option("dynamic_vlan").as_deref() == Some("2"),
        key: section.option("key").map(|s| s.into_owned()),
        vid: section.option("vid").map(|s| s.into_owned()),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use rpc_toolkit::Context;
    use serde_json::json;
    use startos::net::web_server::TcpMetadata;
    use uciedit::openwrt::{FirewallTarget, FirewallZone};
    use uciedit::parse_all;

    use super::*;
    use crate::utils::DeserializeStdin;
    use crate::CtrlContext;

    #[derive(Clone)]
    struct TestContext(PathBuf);

    impl Context for TestContext {}

    impl CtrlContext for TestContext {
        fn uci_root(&self) -> PathBuf {
            self.0.clone()
        }

        fn effectful(&self) -> bool {
            false
        }
    }

    const STARTWRT: &str = "\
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
";

    const FIREWALL: &str = "\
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

config zone
\toption name 'wan'
\tlist network 'wan'
\toption input 'REJECT'
\toption output 'ACCEPT'
\toption forward 'REJECT'
";

    fn network(admin_ports: &str, guest_ports: &str) -> String {
        format!(
            "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'
\tlist ports 'eth2'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '1'
{admin_ports}
config bridge-vlan
\toption device 'br-lan'
\toption vlan '101'
{guest_ports}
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
\toption device 'eth1'
\toption proto 'dhcp'
"
        )
    }

    fn wireless(disabled: bool, ap: &str, stations: &str) -> String {
        format!(
            "\
config wifi-device 'radio0'
\toption type 'mac80211'
\toption band '2g'
\toption channel '1'
\toption disabled '{}'

config wifi-iface 'default_radio0'
\toption device 'radio0'
\toption network 'lan'
\toption mode 'ap'
\toption ssid 'TestNet'
\toption encryption 'psk2'
{ap}
{stations}",
            u8::from(disabled)
        )
    }

    const ADMIN_KEY: &str = "\toption key 'adminpass1'\n\toption dynamic_vlan '1'\n";
    const NO_ADMIN_KEY: &str = "\toption dynamic_vlan '2'\n";
    const GUEST_ONLY: &str = "\tlist ports 'eth0:u*'\n\tlist ports 'eth2:u*'\n";

    struct Router(tempfile::TempDir);

    impl Router {
        fn new(network: &str, wireless: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            for (name, text) in [
                ("startwrt", STARTWRT),
                ("firewall", FIREWALL),
                ("dhcp", ""),
                ("network", network),
                ("wireless", wireless),
            ] {
                std::fs::write(dir.path().join(name), text).unwrap();
            }
            Self(dir)
        }

        /// One whose only way in is a Guest port.
        async fn upgraded_without_admin() -> Self {
            let router = Self::new(&network("", GUEST_ONLY), &wireless(false, NO_ADMIN_KEY, ""));
            let arena = Arena::new();
            let mut cfgs = parse_all(router.0.path(), &arena, CONFIGS).await.unwrap();
            assert!(restrict_or_await(&mut cfgs).unwrap());
            assert!(!restrict_or_await(&mut cfgs).unwrap(), "replayed");
            uciedit::dump_all(router.0.path(), cfgs).await.unwrap();
            router
        }

        fn ctx(&self) -> TestContext {
            TestContext(self.0.path().to_path_buf())
        }

        fn append(&self, config: &str, text: &str) {
            let path = self.0.path().join(config);
            let current = std::fs::read_to_string(&path).unwrap();
            std::fs::write(path, format!("{current}\n{text}")).unwrap();
        }

        async fn direct(&self) -> bool {
            let arena = Arena::new();
            let cfgs = parse_all(self.0.path(), &arena, CONFIGS).await.unwrap();
            has_direct_admin(&cfgs).unwrap()
        }

        /// The Guest zone's input policy, and whether the listener serves Guest.
        async fn guest_access(&self) -> (FirewallTarget, bool) {
            let arena = Arena::new();
            let cfgs = parse_all(self.0.path(), &arena, CONFIGS).await.unwrap();
            let input = cfgs["firewall"]
                .sections
                .iter()
                .filter_map(|s| s.get::<FirewallZone>().ok())
                .find(|zone| zone.name == "vlan_guest")
                .unwrap()
                .input;
            let peer = TcpMetadata {
                peer_addr: "192.168.101.50:55000".parse().unwrap(),
                local_addr: "192.168.101.1:443".parse().unwrap(),
            };
            let served = crate::management_access::admits(&self.ctx(), Some(peer)).await;
            (input, served)
        }

        async fn set_ports(&self, eth0: serde_json::Value) -> Result<(), Error> {
            let request = json!({
                "wan_ipv6": false,
                "wan_port": "eth1",
                "ports": {
                    "eth0": eth0,
                    "eth1": { "profile": null },
                    "eth2": { "profile": { "interface": "guest" } },
                },
            });
            let set = |preview: bool| {
                let mut request = request.clone();
                request["preview"] = preview.into();
                let request = serde_json::from_value(request).unwrap();
                crate::ethernet::set(self.ctx(), DeserializeStdin(request))
            };
            let previewed = set(true).await.map(drop);
            let saved = set(false).await.map(drop);
            assert_eq!(
                previewed.err().map(|e| e.kind),
                saved.as_ref().err().map(|e| e.kind)
            );
            saved
        }

        async fn set_wifi(&self, enabled: bool, passwords: serde_json::Value) -> Result<(), Error> {
            let request = json!({
                "ssid": "TestNet",
                "broadcastSeparately": false,
                "country": null,
                "radios": { "default_radio0": {
                    "band": "2g", "channel": "1", "enabled": enabled, "broadcast": enabled,
                } },
                "passwords": passwords,
            });
            let set = |preview: bool| {
                let mut request = request.clone();
                request["preview"] = preview.into();
                let request = serde_json::from_value(request).unwrap();
                crate::wifi::set(self.ctx(), DeserializeStdin(request))
            };
            let previewed = set(true).await.map(drop);
            let saved = set(false).await.map(drop);
            assert_eq!(
                previewed.err().map(|e| e.kind),
                saved.as_ref().err().map(|e| e.kind)
            );
            saved
        }
    }

    fn guest_port() -> serde_json::Value {
        json!({ "profile": { "interface": "guest" } })
    }

    fn admin_password() -> serde_json::Value {
        json!([{ "label": "Admin", "profile": null, "password": "adminpass1" }])
    }

    fn guest_password() -> serde_json::Value {
        json!([{ "label": "Guest", "profile": { "interface": "guest" }, "password": "guestpass1" }])
    }

    fn assert_refused(result: Result<(), Error>) {
        assert_eq!(result.unwrap_err().kind, ErrorKind::AdminAccessRequired);
    }

    #[tokio::test]
    async fn only_an_untagged_port_or_usable_password_is_a_direct_assignment() {
        let no_wifi = "";
        let flat = network("", "").replace("br-lan.1'", "br-lan'");
        let flat = flat
            .split("\n\n")
            .filter(|section| !section.contains("config bridge-vlan"))
            .collect::<Vec<_>>()
            .join("\n\n");
        let vlan = "config wifi-vlan\n\toption name 'lan'\n\toption network 'lan'\n\toption vid '1'\n\toption iface 'default_radio0'\n";
        let station = |vid: &str| {
            format!("config wifi-station\n\toption key 'stationpass'\n\toption iface 'default_radio0'\n{vid}\n")
        };
        let tagged = station("\toption vid '1'\n");
        for (case, network, wireless, expected) in [
            (
                "untagged port",
                network("\tlist ports 'eth0:u*'\n", ""),
                no_wifi.into(),
                true,
            ),
            (
                "tagged port",
                network("\tlist ports 'eth0:t'\n", "\tlist ports 'eth0:t'\n"),
                no_wifi.into(),
                false,
            ),
            (
                "WAN port",
                network("\tlist ports 'eth1:u*'\n", ""),
                no_wifi.into(),
                false,
            ),
            ("bridge without VLANs", flat.clone(), no_wifi.into(), true),
            (
                "bridge without VLANs, LAN tagged",
                flat.replace("br-lan'\n\toption proto", "br-lan.5'\n\toption proto"),
                no_wifi.into(),
                false,
            ),
            (
                "password",
                network("", ""),
                wireless(false, ADMIN_KEY, ""),
                true,
            ),
            (
                "password, Wi-Fi off",
                network("", ""),
                wireless(true, ADMIN_KEY, ""),
                false,
            ),
            (
                "password, access point off",
                network("", ""),
                wireless(false, &format!("{ADMIN_KEY}\toption disabled '1'\n"), ""),
                false,
            ),
            (
                "station without a VLAN",
                network("", ""),
                wireless(false, "\toption dynamic_vlan '1'\n", &station("")),
                true,
            ),
            (
                "station on Admin's VLAN",
                network("", ""),
                wireless(false, NO_ADMIN_KEY, &format!("{vlan}\n{tagged}")),
                true,
            ),
            (
                "station on another VLAN",
                network("", ""),
                wireless(false, NO_ADMIN_KEY, &station("\toption vid '101'\n")),
                false,
            ),
        ] {
            let router = Router::new(&network, &wireless);
            router.append(
                "startwrt",
                "config vpn_server\n\toption interface 'wg_lan'\n\toption profile_interface 'lan'\n",
            );
            assert_eq!(router.direct().await, expected, "{case}");
        }
    }

    #[tokio::test]
    async fn the_last_admin_port_stays() {
        let ports = network("\tlist ports 'eth0:u*'\n", "\tlist ports 'eth2:u*'\n");
        for wireless in [
            wireless(false, NO_ADMIN_KEY, ""),
            wireless(true, ADMIN_KEY, ""),
        ] {
            let router = Router::new(&ports, &wireless);
            let before = std::fs::read(router.0.path().join("network")).unwrap();
            assert_refused(router.set_ports(guest_port()).await);
            assert_refused(
                router
                    .set_ports(json!({ "profile": null, "trunk": true }))
                    .await,
            );
            let after = std::fs::read(router.0.path().join("network")).unwrap();
            assert_eq!(before, after);
        }
        let router = Router::new(&ports, &wireless(false, ADMIN_KEY, ""));
        router.set_ports(guest_port()).await.unwrap();
        assert!(router.direct().await);
    }

    #[tokio::test]
    async fn the_last_admin_password_stays() {
        let router = Router::new(&network("", GUEST_ONLY), &wireless(false, ADMIN_KEY, ""));
        assert_refused(router.set_wifi(true, guest_password()).await);
        assert_refused(router.set_wifi(false, admin_password()).await);
        router.set_wifi(true, admin_password()).await.unwrap();

        let router = Router::new(
            &network("\tlist ports 'eth0:u*'\n", ""),
            &wireless(false, ADMIN_KEY, ""),
        );
        router.set_wifi(false, guest_password()).await.unwrap();
    }

    #[tokio::test]
    async fn the_last_admin_usb_port_stays() {
        let ports = network("\tlist ports 'usb_eth0:u*'\n", GUEST_ONLY).replace(
            "\tlist ports 'eth2'\n",
            "\tlist ports 'eth2'\n\tlist ports 'usb_eth0'\n",
        );
        let router = Router::new(&ports, "");
        router.append(
            "startwrt",
            "config usb_port 'usb_eth0'\n\toption path '1-1'\n",
        );
        let sys = crate::usb_ports::Sys::host();
        assert_refused(crate::usb_ports::remove(&sys, router.0.path(), "usb_eth0", false).await);
    }

    #[tokio::test]
    async fn an_upgrade_enforces_at_once_only_with_a_direct_assignment() {
        let router = Router::new(&network("\tlist ports 'eth0:u*'\n", ""), "");
        let arena = Arena::new();
        let mut cfgs = parse_all(router.0.path(), &arena, CONFIGS).await.unwrap();
        assert!(restrict_or_await(&mut cfgs).unwrap());
        uciedit::dump_all(router.0.path(), cfgs).await.unwrap();
        assert_eq!(router.guest_access().await, (FirewallTarget::REJECT, false));

        let router = Router::upgraded_without_admin().await;
        assert_eq!(router.guest_access().await, (FirewallTarget::ACCEPT, true));
    }

    #[tokio::test]
    async fn the_first_admin_port_or_password_starts_enforcement() {
        let router = Router::upgraded_without_admin().await;
        router.set_ports(guest_port()).await.unwrap();
        router.set_wifi(true, guest_password()).await.unwrap();
        settle(router.0.path(), false).await;
        assert_eq!(router.guest_access().await, (FirewallTarget::ACCEPT, true));

        router
            .set_ports(json!({ "profile": { "interface": "lan" } }))
            .await
            .unwrap();
        assert_eq!(router.guest_access().await, (FirewallTarget::REJECT, false));
        assert_refused(router.set_ports(guest_port()).await);

        let router = Router::upgraded_without_admin().await;
        router.set_wifi(true, admin_password()).await.unwrap();
        assert_eq!(router.guest_access().await, (FirewallTarget::REJECT, false));
    }

    #[tokio::test]
    async fn a_blackout_defers_cutover_with_only_an_admin_password() {
        let router = Router::upgraded_without_admin().await;
        std::fs::write(
            router.0.path().join("wireless"),
            wireless(false, ADMIN_KEY, ""),
        )
        .unwrap();
        router.append(
            "startwrt",
            "config wifi_blackout 'blackout'\n\tlist windows '01:00|02:00|1'\n",
        );

        let during = enforce_once_assigned(
            router.0.path(),
            Some((1, 75)),
            |_| async { panic!("Wi-Fi alone must defer readiness during a blackout") },
            |_| async { panic!("a blackout must defer the firewall reload") },
        )
        .await
        .unwrap();
        assert!(!during);
        assert_eq!(router.guest_access().await, (FirewallTarget::ACCEPT, true));

        let after = enforce_once_assigned(
            router.0.path(),
            Some((1, 120)),
            |_| async { Ok(true) },
            |_| async { Ok(()) },
        )
        .await
        .unwrap();
        assert!(after);
        assert_eq!(router.guest_access().await, (FirewallTarget::REJECT, false));
    }

    #[tokio::test]
    async fn an_admin_port_completes_cutover_during_a_blackout() {
        let router = Router::upgraded_without_admin().await;
        std::fs::write(
            router.0.path().join("network"),
            network("\tlist ports 'eth0:u*'\n", "\tlist ports 'eth2:u*'\n"),
        )
        .unwrap();
        router.append(
            "startwrt",
            "config wifi_blackout 'blackout'\n\tlist windows '01:00|02:00|1'\n",
        );
        let during = enforce_once_assigned(
            router.0.path(),
            Some((1, 75)),
            |paths| async move { Ok(paths.ethernet.is_some() && paths.wifi.is_empty()) },
            |_| async { Ok(()) },
        )
        .await
        .unwrap();
        assert!(during);
        assert_eq!(router.guest_access().await, (FirewallTarget::REJECT, false));
    }

    #[tokio::test]
    async fn a_saved_port_without_a_live_admin_path_leaves_the_firewall_open() {
        let router = Router::upgraded_without_admin().await;
        std::fs::write(
            router.0.path().join("network"),
            network("\tlist ports 'eth0:u*'\n", "\tlist ports 'eth2:u*'\n"),
        )
        .unwrap();

        let done = enforce_once_assigned(
            router.0.path(),
            None,
            |paths| async move {
                assert!(paths.ethernet.is_some());
                Ok(false)
            },
            |_| async { panic!("a saved assignment must not trigger a firewall reload") },
        )
        .await
        .unwrap();
        assert!(!done);
        assert_eq!(router.guest_access().await, (FirewallTarget::ACCEPT, true));
    }

    #[tokio::test]
    async fn an_unapplied_firewall_leaves_activation_pending() {
        let router = Router::upgraded_without_admin().await;
        std::fs::write(
            router.0.path().join("wireless"),
            wireless(false, ADMIN_KEY, ""),
        )
        .unwrap();

        let result = enforce_once_assigned(
            router.0.path(),
            None,
            |_| async { Ok(true) },
            |inputs| {
                let router = &router;
                async move {
                    assert_eq!(router.guest_access().await, (FirewallTarget::REJECT, true));
                    live::verify_zone_inputs(
                        json!({"nftables": [{"rule": {
                            "chain": "input_vlan_guest",
                            "expr": [{"jump": {"target": "accept_from_vlan_guest"}}],
                        }}]}),
                        &inputs,
                    )
                }
            },
        )
        .await;
        assert_eq!(result.unwrap_err().kind, ErrorKind::Network);
        assert_eq!(router.guest_access().await, (FirewallTarget::REJECT, true));

        assert!(enforce_once_assigned(
            router.0.path(),
            None,
            |_| async { Ok(true) },
            |inputs| async move {
                live::verify_zone_inputs(
                    json!({"nftables": [{"rule": {
                        "chain": "input_vlan_guest",
                        "expr": [{"jump": {"target": "reject_from_vlan_guest"}}],
                    }}]}),
                    &inputs,
                )
            },
        )
        .await
        .unwrap());
        assert_eq!(router.guest_access().await, (FirewallTarget::REJECT, false));
    }

    #[tokio::test]
    async fn a_profile_created_before_enforcement_manages_the_router_until_then() {
        let router = Router::upgraded_without_admin().await;
        let profile = json!({
            "fullname": "Lab",
            "gateway_ip": "192.168.102.1",
            "outbound": "wan",
            "lan_access": "SAME_PROFILE",
            "wan_access": "ALL",
            "dns_override": [],
            "access_to_new_profiles": false,
            "owns_lan": false,
        });
        let profile = serde_json::from_value(profile).unwrap();
        let created = crate::profiles::create(router.ctx(), DeserializeStdin(profile))
            .await
            .unwrap();
        let input = || async {
            let arena = Arena::new();
            let cfgs = parse_all(router.0.path(), &arena, &["firewall"])
                .await
                .unwrap();
            let zones = cfgs["firewall"].sections.iter();
            zones
                .filter_map(|s| s.get::<FirewallZone>().ok())
                .find(|zone| zone.network.contains(&created.interface))
                .unwrap()
                .input
        };
        assert_eq!(input().await, FirewallTarget::ACCEPT);
        router.set_wifi(true, admin_password()).await.unwrap();
        assert_eq!(input().await, FirewallTarget::REJECT);
    }

    #[tokio::test]
    async fn adopting_a_tagged_lan_awaits_a_direct_assignment() {
        for (device, expected) in [("br-lan", false), ("br-lan.10", true)] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("network"),
                format!(
                    "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'

config interface 'lan'
\toption device '{device}'
\toption proto 'static'
"
                ),
            )
            .unwrap();
            crate::profiles::bootstrap_admin_profile(dir.path())
                .await
                .unwrap();
            let arena = Arena::new();
            let cfgs = parse_all(dir.path(), &arena, &["startwrt"]).await.unwrap();
            assert_eq!(awaits_admin(&cfgs["startwrt"]), expected, "{device}");
            assert!(!dir.path().join("wireless").exists());
        }
    }
}
