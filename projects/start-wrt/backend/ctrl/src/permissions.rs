//! Device permissions, each bound to the Security Profile it was granted on.
//!
//! A permission option on a device's first DHCP host section names the
//! interface of that profile. A MAC address identifies a device only within one
//! profile: a device on another profile can present the same address. Every
//! consumer resolves the profile a request comes from and honors only a grant
//! naming it.

use std::collections::{BTreeSet, HashMap};
use std::net::Ipv4Addr;

use uciedit::openwrt::{DhcpHost, FirewallRedirect};
use uciedit::{parse_all, Arena, Config, Configs};

use crate::error::ErrorKind;
use crate::prelude::*;
use crate::profiles::Lookup;
use crate::reservations::{self, ProfileNetwork};
use crate::{CtrlContext, Error, ServerContext};

/// The value releases before profile binding stored for a granted permission.
const UNBOUND: &str = "1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Permission {
    AutoForward,
    DnsInjection,
    RouterAdvertisements,
}

impl Permission {
    const ALL: [Permission; 3] = [
        Permission::AutoForward,
        Permission::DnsInjection,
        Permission::RouterAdvertisements,
    ];

    /// The profile interface the host section grants the permission on.
    pub(crate) fn of(self, host: &DhcpHost) -> Option<&str> {
        match self {
            Permission::AutoForward => host._allow_pcp.as_deref(),
            Permission::DnsInjection => host._allow_dns_inject.as_deref(),
            Permission::RouterAdvertisements => host._allow_ra.as_deref(),
        }
    }

    fn slot(self, host: &mut DhcpHost) -> &mut Option<String> {
        match self {
            Permission::AutoForward => &mut host._allow_pcp,
            Permission::DnsInjection => &mut host._allow_dns_inject,
            Permission::RouterAdvertisements => &mut host._allow_ra,
        }
    }
}

/// Uppercase MAC → the profile interface the device holds the permission on.
/// Unreadable host sections grant nothing.
pub(crate) fn grants(dhcp: &Config<'_>, permission: Permission) -> HashMap<String, String> {
    let mut first: HashMap<String, Option<String>> = HashMap::new();
    for section in &dhcp.sections {
        let Ok(Some(host)) = section.get_typed::<DhcpHost>() else {
            continue;
        };
        first
            .entry(host.mac.to_uppercase())
            .or_insert_with(|| permission.of(&host).map(str::to_string));
    }
    first
        .into_iter()
        .filter_map(|(mac, profile)| Some((mac, profile?)))
        .collect()
}

/// What [`set`] changed.
pub(crate) enum Outcome {
    Unchanged,
    /// Granted on the profile with this name.
    Granted(String),
    Revoked,
}

/// Grants the permission on the profile the device is on, or revokes it.
pub(crate) async fn set<C: CtrlContext>(
    ctx: &C,
    mac: &str,
    permission: Permission,
    allow: bool,
) -> Result<Outcome, Error> {
    if !crate::published_ports::validate_mac(mac) {
        return Err(Error::new(
            eyre!("invalid mac: {mac}"),
            ErrorKind::InvalidValue,
        ));
    }
    let profile = if allow {
        Some(current_profile(ctx, &mac.to_uppercase(), permission).await?)
    } else {
        None
    };
    let want = profile.as_ref().map(|p| p.interface.clone());
    let written = crate::devices::upsert_dhcp_host(&ctx.uci_root(), mac, move |host, existed| {
        if !existed && want.is_none() {
            return false;
        }
        let slot = permission.slot(host);
        if *slot == want {
            return false;
        }
        *slot = want.clone();
        true
    })
    .await?;
    Ok(match (written, profile) {
        (false, _) => Outcome::Unchanged,
        (true, Some(profile)) => Outcome::Granted(profile.name),
        (true, None) => Outcome::Revoked,
    })
}

/// The profile a grant binds to: see [`placement`].
async fn current_profile<C: CtrlContext>(
    ctx: &C,
    mac: &str,
    permission: Permission,
) -> Result<ProfileNetwork, Error> {
    let arena = Arena::new();
    let cfgs = parse_all(ctx.uci_root(), &arena, &["dhcp", "network", "startwrt"]).await?;
    let mut networks =
        reservations::profile_networks(&cfgs, &Lookup::parse(ServerContext::default(), &cfgs)?);
    let reserved = reservations::reservations_of(&cfgs["dhcp"], mac);
    let heard = if ctx.effectful() {
        crate::devices::heard_vlans(mac, &networks, &reserved).await
    } else {
        BTreeSet::new()
    };
    let profile = networks.swap_remove(placement(&networks, &heard, &reserved, mac)?);
    if permission == Permission::AutoForward
        && crate::profiles::without_wan_access(&cfgs["startwrt"]).contains(&profile.interface)
    {
        return Err(Error::new(
            eyre!(
                "{} has no WAN Access, so its devices cannot open port forwards",
                profile.name
            ),
            ErrorKind::InvalidValue,
        ));
    }
    Ok(profile)
}

/// The index of the one profile whose VLAN the bridge heard the device on, else
/// of the one profile holding its reservations. A device heard on several
/// profiles has no placement: a device on another profile can copy its MAC.
fn placement(
    networks: &[ProfileNetwork],
    heard: &BTreeSet<u16>,
    reserved: &[Ipv4Addr],
    mac: &str,
) -> Result<usize, Error> {
    let mut on = networks
        .iter()
        .enumerate()
        .filter(|(_, p)| heard.contains(&p.vlan))
        .map(|(at, _)| at);
    match (on.next(), on.next()) {
        (Some(at), None) => Ok(at),
        (Some(_), Some(_)) => Err(Error::new(
            eyre!(
                "{mac} has been on more than one Security Profile in the last few minutes: allow \
                 it once it is on only one"
            ),
            ErrorKind::InvalidValue,
        )),
        (None, _) => sole_profile(networks, reserved)
            .and_then(|only| networks.iter().position(|p| p.interface == only))
            .ok_or_else(|| {
                Error::new(
                    eyre!("{mac} is on no Security Profile: connect it to the network first"),
                    ErrorKind::InvalidValue,
                )
            }),
    }
}

/// The interface of the one profile holding every address.
fn sole_profile(networks: &[ProfileNetwork], addresses: &[Ipv4Addr]) -> Option<String> {
    let mut profiles = addresses
        .iter()
        .map(|ip| reservations::profile_of(networks, *ip).map(|p| &p.interface));
    let first = profiles.next()??;
    profiles.all(|p| p == Some(first)).then(|| first.clone())
}

/// Clears every grant naming the profile.
pub(crate) fn revoke_on(dhcp: &mut Config<'_>, interface: &str) -> Result<(), Error> {
    for section in &mut dhcp.sections {
        let Ok(Some(mut host)) = section.get_typed::<DhcpHost>() else {
            continue;
        };
        let mut edited = false;
        for permission in Permission::ALL {
            let slot = permission.slot(&mut host);
            if slot.as_deref() == Some(interface) {
                *slot = None;
                edited = true;
            }
        }
        if edited {
            section.set(&host)?;
        }
    }
    Ok(())
}

/// Binds each permission saved before permissions named a profile, on the
/// device's first host section: to the one profile holding the device's
/// reservations and the destinations of its published ports, else to Admin.
/// Automatic forwards are not evidence.
/// `cfgs` must contain "dhcp", "firewall", "network" and "startwrt". Returns
/// whether it changed any.
pub(crate) fn bind_unbound(cfgs: &mut Configs) -> Result<bool, Error> {
    let networks =
        reservations::profile_networks(cfgs, &Lookup::parse(ServerContext::default(), cfgs)?);
    let mut addresses = reservations::reservations_by_mac(&cfgs["dhcp"]);
    for section in &cfgs["firewall"].sections {
        let Ok(Some(redirect)) = section.get_typed::<FirewallRedirect>() else {
            continue;
        };
        let dest = redirect.dest_ip.as_deref().and_then(|ip| ip.parse().ok());
        if let (Some(mac), Some(dest)) = (redirect._pp_mac.as_ref(), dest) {
            addresses.entry(mac.to_uppercase()).or_default().push(dest);
        }
    }

    let mut owed: HashMap<String, Vec<Permission>> = HashMap::new();
    for section in &mut cfgs["dhcp"].sections {
        let Ok(Some(mut host)) = section.get_typed::<DhcpHost>() else {
            continue;
        };
        let mac = host.mac.to_uppercase();
        let mut edited = false;
        for permission in Permission::ALL {
            let slot = permission.slot(&mut host);
            if slot.as_deref() == Some(UNBOUND) {
                *slot = None;
                edited = true;
                let owed = owed.entry(mac.clone()).or_default();
                if !owed.contains(&permission) {
                    owed.push(permission);
                }
            }
        }
        if edited {
            section.set(&host)?;
        }
    }
    let changed = !owed.is_empty();
    for section in &mut cfgs["dhcp"].sections {
        let Ok(Some(mut host)) = section.get_typed::<DhcpHost>() else {
            continue;
        };
        let Some(permissions) = owed.remove(&host.mac.to_uppercase()) else {
            continue;
        };
        let profile = addresses
            .get(&host.mac.to_uppercase())
            .and_then(|ips| sole_profile(&networks, ips))
            .unwrap_or_else(|| crate::lan::LAN_INTERFACE.to_string());
        let mut edited = false;
        for permission in permissions {
            let slot = permission.slot(&mut host);
            if slot.is_none() {
                *slot = Some(profile.clone());
                edited = true;
            }
        }
        if edited {
            section.set(&host)?;
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NETWORK: &str = "
config interface 'lan'
\toption device 'br-lan'
\toption proto 'static'
\toption ipaddr '192.168.1.1'
\toption netmask '255.255.255.0'

config interface 'guest'
\toption device 'br-lan.20'
\toption proto 'static'
\toption ipaddr '192.168.20.1'
\toption netmask '255.255.255.0'

config interface 'iot'
\toption device 'br-lan.30'
\toption proto 'static'
\toption ipaddr '192.168.30.1'
\toption netmask '255.255.255.0'
";

    const STARTWRT: &str = "
config profile 'lan'
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '1'

config profile 'guest'
\toption fullname 'Guest'
\toption interface 'guest'
\toption vlan_tag '20'

config profile 'iot'
\toption fullname 'IoT'
\toption interface 'iot'
\toption vlan_tag '30'
";

    fn root(dhcp: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("dhcp"), dhcp).unwrap();
        std::fs::write(dir.path().join("network"), NETWORK).unwrap();
        std::fs::write(dir.path().join("startwrt"), STARTWRT).unwrap();
        dir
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

    #[tokio::test]
    async fn unbound_grants_bind_to_the_reserved_profile_else_admin() {
        let dir = root(
            "
config host 'phone'
\toption mac 'aa:bb:cc:dd:ee:01'
\toption ip '192.168.20.5'
\toption _allow_pcp '1'
\toption _allow_ra '1'

config host 'server'
\toption mac 'AA:BB:CC:DD:EE:02'
\toption _allow_pcp '1'
\toption _allow_dns_inject '1'

config host 'roamer'
\toption mac 'AA:BB:CC:DD:EE:03'
\toption ip '192.168.20.6'
\toption _allow_dns_inject '1'

config host 'roamer_2'
\toption mac 'AA:BB:CC:DD:EE:03'
\toption ip '192.168.30.6'
\toption _allow_dns_inject '1'

config host 'bound'
\toption mac 'AA:BB:CC:DD:EE:04'
\toption _allow_pcp 'iot'

config host 'tablet'
\toption mac 'AA:BB:CC:DD:EE:05'
\toption _allow_ra '1'

config host 'camera'
\toption mac 'AA:BB:CC:DD:EE:06'
\toption name 'camera'

config host 'camera_2'
\toption mac 'AA:BB:CC:DD:EE:06'
\toption _allow_ra '1'
",
        );
        std::fs::write(
            dir.path().join("firewall"),
            "
config redirect 'apf_aabbccddee02_8080_tcp'
\toption name 'Automatic'
\toption src 'wan'
\toption dest 'vlan_iot'
\toption target 'DNAT'
\tlist proto 'tcp'
\toption dest_ip '192.168.30.7'
\toption _apf_label 'PCP'
\toption _apf_mac 'aa:bb:cc:dd:ee:02'

config redirect 'pp_camera'
\toption name 'Camera'
\toption src 'wan'
\toption dest 'vlan_guest'
\toption target 'DNAT'
\tlist proto 'tcp'
\toption dest_ip '192.168.20.9'
\toption _pp_mac 'AA:BB:CC:DD:EE:06'
",
        )
        .unwrap();
        let arena = Arena::new();
        let mut cfgs = parse_all(
            dir.path(),
            &arena,
            &["dhcp", "firewall", "network", "startwrt"],
        )
        .await
        .unwrap();
        assert!(bind_unbound(&mut cfgs).unwrap());
        let pcp = grants(&cfgs["dhcp"], Permission::AutoForward);
        let dns = grants(&cfgs["dhcp"], Permission::DnsInjection);
        let ra = grants(&cfgs["dhcp"], Permission::RouterAdvertisements);
        assert_eq!(pcp["AA:BB:CC:DD:EE:01"], "guest");
        assert_eq!(ra["AA:BB:CC:DD:EE:01"], "guest");
        // An automatic forward places nothing.
        assert_eq!(pcp["AA:BB:CC:DD:EE:02"], "lan");
        assert_eq!(dns["AA:BB:CC:DD:EE:02"], "lan");
        // Reserved on two profiles.
        assert_eq!(dns["AA:BB:CC:DD:EE:03"], "lan");
        assert_eq!(pcp["AA:BB:CC:DD:EE:04"], "iot");
        assert_eq!(ra["AA:BB:CC:DD:EE:05"], "lan");
        // Granted on a later section, bound on the first, placed by its
        // published port.
        assert_eq!(ra["AA:BB:CC:DD:EE:06"], "guest");
        let unbound = cfgs["dhcp"]
            .sections
            .iter()
            .filter_map(|s| s.get::<DhcpHost>().ok())
            .flat_map(|h| {
                Permission::ALL
                    .into_iter()
                    .filter_map(move |p| p.of(&h).map(str::to_string))
            })
            .any(|v| v == UNBOUND);
        assert!(!unbound);
        assert!(!bind_unbound(&mut cfgs).unwrap());
    }

    #[tokio::test]
    async fn a_grant_names_the_profile_and_one_profile_only() {
        let dir = root(
            "
config host 'phone'
\toption mac 'AA:BB:CC:DD:EE:01'
\toption ip '192.168.20.5'
",
        );
        let ctx = TestContext(dir.path().to_path_buf());
        let mac = "aa:bb:cc:dd:ee:01";
        assert!(matches!(
            set(&ctx, mac, Permission::AutoForward, true).await.unwrap(),
            Outcome::Granted(name) if name == "Guest"
        ));
        assert!(matches!(
            set(&ctx, mac, Permission::AutoForward, true).await.unwrap(),
            Outcome::Unchanged
        ));
        let read = |dir: &std::path::Path| {
            let dhcp = std::fs::read_to_string(dir.join("dhcp")).unwrap();
            dhcp.contains("option _allow_pcp 'guest'")
        };
        assert!(read(dir.path()));
        assert!(matches!(
            set(&ctx, mac, Permission::AutoForward, false)
                .await
                .unwrap(),
            Outcome::Revoked
        ));
        assert!(!std::fs::read_to_string(dir.path().join("dhcp"))
            .unwrap()
            .contains("_allow_pcp"));
    }

    #[tokio::test]
    async fn a_grant_needs_a_profile_to_bind_to() {
        let dir = root(
            "
config host 'roamer'
\toption mac 'AA:BB:CC:DD:EE:03'
\toption ip '192.168.20.6'

config host 'roamer_2'
\toption mac 'AA:BB:CC:DD:EE:03'
\toption ip '192.168.30.6'
",
        );
        let ctx = TestContext(dir.path().to_path_buf());
        for mac in ["AA:BB:CC:DD:EE:03", "AA:BB:CC:DD:EE:09"] {
            assert!(set(&ctx, mac, Permission::DnsInjection, true)
                .await
                .is_err());
        }
        assert!(!std::fs::read_to_string(dir.path().join("dhcp"))
            .unwrap()
            .contains("_allow_dns_inject"));
    }

    #[tokio::test]
    async fn a_device_heard_on_two_profiles_has_no_placement() {
        let dir = root("");
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["dhcp", "network", "startwrt"])
            .await
            .unwrap();
        let networks = reservations::profile_networks(
            &cfgs,
            &Lookup::parse(ServerContext::default(), &cfgs).unwrap(),
        );
        let name = |at: usize| networks[at].interface.clone();
        let mac = "AA:BB:CC:DD:EE:01";
        let guest_ip: Ipv4Addr = "192.168.20.5".parse().unwrap();
        let heard = |vlans: &[u16]| vlans.iter().copied().collect::<BTreeSet<u16>>();
        // The bridge outranks a reservation elsewhere.
        assert_eq!(
            name(placement(&networks, &heard(&[30]), &[guest_ip], mac).unwrap()),
            "iot"
        );
        // VLANs that are no profile's are ignored.
        assert_eq!(
            name(placement(&networks, &heard(&[30, 4000]), &[], mac).unwrap()),
            "iot"
        );
        assert!(placement(&networks, &heard(&[1, 20]), &[guest_ip], mac).is_err());
        assert_eq!(
            name(placement(&networks, &heard(&[]), &[guest_ip], mac).unwrap()),
            "guest"
        );
        assert!(placement(&networks, &heard(&[]), &[], mac).is_err());
    }

    #[tokio::test]
    async fn an_untagged_device_is_on_the_bare_bridge_profile() {
        let dir = root("");
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["dhcp", "network", "startwrt"])
            .await
            .unwrap();
        let networks = reservations::profile_networks(
            &cfgs,
            &Lookup::parse(ServerContext::default(), &cfgs).unwrap(),
        );
        let mac = "AA:BB:CC:DD:EE:01";
        let fdb = crate::devices::parse_bridge_fdb("aa:bb:cc:dd:ee:01 dev eth0 master br-lan\n");
        let heard = fdb[mac].vlans_on(&networks);
        let at = placement(&networks, &heard, &[], mac).unwrap();
        assert_eq!(networks[at].interface, "lan");
    }

    #[tokio::test]
    async fn automatic_forwarding_needs_wan_access() {
        let dir = root(
            "
config host 'sensor'
\toption mac 'AA:BB:CC:DD:EE:07'
\toption ip '192.168.30.8'
",
        );
        std::fs::write(
            dir.path().join("startwrt"),
            STARTWRT.replace(
                "\toption vlan_tag '30'",
                "\toption vlan_tag '30'\n\toption wan_access 'none'",
            ),
        )
        .unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        let mac = "AA:BB:CC:DD:EE:07";
        assert!(set(&ctx, mac, Permission::AutoForward, true).await.is_err());
        assert!(matches!(
            set(&ctx, mac, Permission::DnsInjection, true).await.unwrap(),
            Outcome::Granted(name) if name == "IoT"
        ));
        assert!(!std::fs::read_to_string(dir.path().join("dhcp"))
            .unwrap()
            .contains("_allow_pcp"));
    }
}
