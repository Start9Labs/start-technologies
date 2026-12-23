//! Classifies the networks behind the router's route devices.

use std::net::IpAddr;

use serde::Deserialize;
use uciedit::openwrt::NetworkInterface;
use uciedit::{Arena, Configs};

use crate::profiles::{Lookup, UciProfile};
use crate::reservations::{profile_networks, ProfileNetwork};
use crate::vpn_server::UciVpnServer;
use crate::wan::WAN_INTERFACE;
use crate::{CtrlContext, Error, ServerContext};

pub(crate) enum Network<'a> {
    Router,
    Profile(&'a ProfileNetwork),
    Vpn(&'a ProfileNetwork),
    Wan,
    Unknown,
}

impl Network<'_> {
    fn label(self) -> Option<String> {
        match self {
            Self::Router => Some("this router".into()),
            Self::Profile(profile) => Some(format!("{} profile", profile.name)),
            Self::Vpn(profile) => Some(format!("{} profile, VPN", profile.name)),
            Self::Wan => Some("WAN".into()),
            Self::Unknown => None,
        }
    }
}

pub(crate) struct PeerNetworks {
    pub(crate) profiles: Vec<ProfileNetwork>,
    pub(crate) has_profile_config: bool,
    pub(crate) awaits_admin: bool,
    vpn_servers: Vec<UciVpnServer>,
    wan_device: Option<String>,
}

impl PeerNetworks {
    pub(crate) async fn read(ctx: &impl CtrlContext) -> Result<Self, Error> {
        let bytes = uciedit::read_all(ctx.uci_root(), &["network", "startwrt"]).await?;
        let arena = Arena::new();
        Self::parse(ctx.clone(), &bytes.parse(&arena)?)
    }

    fn parse(ctx: impl CtrlContext, cfgs: &Configs) -> Result<Self, Error> {
        let lookup = Lookup::parse(ctx, cfgs)?;
        let sections = &cfgs["startwrt"].sections;
        let has_profile_config = sections.iter().any(|s| s.ty() == UciProfile::TY);
        let vpn_servers = sections
            .iter()
            .filter_map(|s| s.get::<UciVpnServer>().ok())
            .collect();
        let wan_device = cfgs["network"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some(WAN_INTERFACE))
            .and_then(|s| s.get::<NetworkInterface>().ok())
            .map(|iface| iface.device);
        Ok(Self {
            profiles: profile_networks(cfgs, &lookup),
            has_profile_config,
            awaits_admin: crate::admin_access::awaits_admin(&cfgs["startwrt"]),
            vpn_servers,
            wan_device,
        })
    }

    pub(crate) fn behind(&self, device: &str) -> Network<'_> {
        if device == "lo" {
            return Network::Router;
        }
        if let Some(profile) = self.profiles.iter().find(|p| p.device == device) {
            return Network::Profile(profile);
        }
        // netifd names a WireGuard device after its interface section.
        if let Some(server) = self.vpn_servers.iter().find(|s| s.interface == device) {
            return self
                .profiles
                .iter()
                .find(|p| p.interface == server.profile_interface)
                .map_or(Network::Unknown, Network::Vpn);
        }
        if device.strip_prefix("pppoe-") == Some(WAN_INTERFACE)
            || self.wan_device.as_deref() == Some(device)
        {
            return Network::Wan;
        }
        Network::Unknown
    }
}

/// `192.168.0.23 (Admin profile)`, or the bare address when its network is
/// unknown.
pub async fn describe(ip: IpAddr) -> String {
    let ip = ip.to_canonical();
    match network_of(ip).await {
        Some(network) => format!("{ip} ({network})"),
        None => ip.to_string(),
    }
}

async fn network_of(ip: IpAddr) -> Option<String> {
    let device = route_device(ip).await?;
    let networks = PeerNetworks::read(&ServerContext::default()).await.ok()?;
    networks.behind(&device).label()
}

/// The interface the router answers the address through.
pub(crate) async fn route_device(ip: IpAddr) -> Option<String> {
    let output = tokio::process::Command::new("ip")
        .args(["-j", "route", "get", &ip.to_string()])
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_route_device(&output.stdout)
}

fn parse_route_device(json: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct Route {
        dev: String,
    }
    serde_json::from_slice::<Vec<Route>>(json)
        .ok()?
        .into_iter()
        .next()
        .map(|route| route.dev)
}

#[cfg(test)]
mod tests {
    use uciedit::parse_all;

    use super::*;

    const NETWORK: &str = "\
config interface 'lan'
\toption device 'br-lan'
\toption proto 'static'
\toption ipaddr '192.168.0.1'
\toption netmask '255.255.255.0'

config interface 'iot'
\toption device 'br-lan.20'
\toption proto 'static'
\toption ipaddr '192.168.20.1'
\toption netmask '255.255.255.0'

config interface 'wg_lan'
\toption proto 'wireguard'

config interface 'wan'
\toption device 'eth0'
\toption proto 'dhcp'
";

    const STARTWRT: &str = "\
config profile
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '1'

config profile
\toption fullname 'IoT'
\toption interface 'iot'
\toption vlan_tag '20'

config vpn_server
\toption interface 'wg_lan'
\toption profile_interface 'lan'
\toption label 'Home'
\toption listen_port '51820'
\toption endpoint 'vpn.example.com'
";

    #[tokio::test]
    async fn names_the_network_behind_each_device() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("network"), NETWORK).unwrap();
        std::fs::write(dir.path().join("startwrt"), STARTWRT).unwrap();
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        let networks = PeerNetworks::parse(ServerContext::default(), &cfgs).unwrap();
        for (device, label) in [
            ("br-lan", Some("Admin profile")),
            ("br-lan.20", Some("IoT profile")),
            ("wg_lan", Some("Admin profile, VPN")),
            ("eth0", Some("WAN")),
            ("pppoe-wan", Some("WAN")),
            ("lo", Some("this router")),
            ("wg_out", None),
        ] {
            assert_eq!(
                networks.behind(device).label().as_deref(),
                label,
                "{device}"
            );
        }
    }

    #[test]
    fn reads_the_device_from_a_route_lookup() {
        let json = br#"[{"dst":"192.168.20.7","dev":"br-lan.20","prefsrc":"192.168.20.1","flags":[],"uid":0,"cache":[]}]"#;
        assert_eq!(parse_route_device(json).as_deref(), Some("br-lan.20"));
        assert_eq!(parse_route_device(b"[]"), None);
        assert_eq!(parse_route_device(b"not json"), None);
    }
}
