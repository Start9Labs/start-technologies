//! The access point's variant of the DHCP guard, a bridge-family
//! nftables file the daemon writes into fw4's include directory. Nothing goes
//! under `/etc/nftables.d`, which sysupgrade restores over the image;
//! `/usr/share` is the image's, so the file is rewritten on first boot after
//! an upgrade.
//!
//! The variant matches the ingress port, which needs `kmod-nft-bridge`; the
//! image includes it.

use std::collections::BTreeSet;
use std::path::Path;

use crate::access_points::RaGrant;
use crate::prelude::*;

pub const GUARD_PATH: &str = "/usr/share/nftables.d/ruleset-pre/10-startwrt-lan-dhcp-guard.nft";
const SHIPPED_GUARD: &str =
    include_str!("../../nftables/ruleset-pre/10-startwrt-lan-dhcp-guard.nft");

/// The shipped guard with the uplink exempted from every chain: the main
/// router's replies and advertisements come in there, guarded already, and a
/// rogue server's from any other port.
pub fn ap_guard(uplink: &str) -> Result<String, Error> {
    if uplink.is_empty()
        || !uplink
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
    {
        return Err(Error::new(
            eyre!("not an interface name: {uplink:?}"),
            ErrorKind::InvalidValue,
        ));
    }
    let policy = "priority filter; policy accept;\n";
    if !SHIPPED_GUARD.contains("type filter hook forward priority filter; policy accept;\n") {
        return Err(Error::new(
            eyre!("the shipped DHCP guard has no forward hook"),
            ErrorKind::InvalidValue,
        ));
    }
    Ok(SHIPPED_GUARD.replace(
        policy,
        &format!("{policy}\t\tiifname \"{uplink}\" accept\n"),
    ))
}

async fn write_if_changed(path: &str, content: &str) -> Result<bool, Error> {
    if tokio::fs::read_to_string(path)
        .await
        .is_ok_and(|c| c == content)
    {
        return Ok(false);
    }
    if let Some(dir) = Path::new(path).parent() {
        tokio::fs::create_dir_all(dir).await.map_err(|e| {
            Error::new(eyre!("mkdir {}: {e}", dir.display()), ErrorKind::Filesystem)
        })?;
    }
    tokio::fs::write(path, content)
        .await
        .map_err(|e| Error::new(eyre!("write {path}: {e}"), ErrorKind::Filesystem))?;
    Ok(true)
}

/// The main router's router-advertisement grants as the access point last
/// applied them, one `<vlan> <mac>` per line. Kept across sysupgrade.
pub const AP_RA_ALLOW_PATH: &str = "/etc/startwrt/ap-ra-allow";

/// The list to keep at [`AP_RA_ALLOW_PATH`] and the guard's include.
fn ap_ra_allow(grants: &[RaGrant]) -> Result<(String, String), Error> {
    let mut set = BTreeSet::new();
    for g in grants {
        if !crate::published_ports::validate_mac(&g.mac) {
            return Err(Error::new(
                eyre!("not a MAC address: {:?}", g.mac),
                ErrorKind::InvalidValue,
            ));
        }
        set.insert((g.vlan, g.mac.to_ascii_lowercase()));
    }
    let list: String = set.iter().map(|(v, m)| format!("{v} {m}\n")).collect();
    Ok((list, crate::lan_guard::ra_allow_ruleset(&set)))
}

fn load_ap_ra_allow() -> Vec<RaGrant> {
    std::fs::read_to_string(AP_RA_ALLOW_PATH)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (vlan, mac) = l.split_once(' ')?;
            Some(RaGrant {
                vlan: vlan.parse().ok()?,
                mac: mac.to_string(),
            })
        })
        .filter(|g| crate::published_ports::validate_mac(&g.mac))
        .collect()
}

/// An access point's guard and its allow list as last applied. Returns
/// whether either changed, which calls for a firewall reload.
pub async fn sync_ap(uplink: &str) -> Result<bool, Error> {
    let guard = ap_guard(uplink)?;
    let (_, include) = ap_ra_allow(&load_ap_ra_allow())?;
    Ok(write_if_changed(GUARD_PATH, &guard).await?
        | write_if_changed(crate::lan_guard::RA_ALLOW_PATH, &include).await?)
}

/// Admits router advertisements from exactly these devices on an access
/// point. A bad MAC changes nothing. Returns whether the guard changed,
/// which calls for a firewall reload.
pub async fn set_ap_ra_allow(grants: &[RaGrant]) -> Result<bool, Error> {
    let (list, include) = ap_ra_allow(grants)?;
    write_if_changed(AP_RA_ALLOW_PATH, &list).await?;
    write_if_changed(crate::lan_guard::RA_ALLOW_PATH, &include).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ap_guard_exempts_the_uplink_ahead_of_every_chains_drops() {
        let g = ap_guard("eth1").unwrap();
        for chain in ["chain prerouting", "chain forward"] {
            let body = &g[g.find(chain).unwrap()..];
            let body = &body[..body.find("\t}").unwrap()];
            let accept = body.find("iifname \"eth1\" accept").unwrap();
            let drop = body.find("counter drop").unwrap();
            assert!(accept < drop, "{g}");
        }
        assert_eq!(
            g.matches("counter drop").count(),
            SHIPPED_GUARD.matches("counter drop").count()
        );
        assert!(ap_guard("").is_err());
        assert!(ap_guard("eth1\"; flush ruleset").is_err());
    }

    fn grant(vlan: u16, mac: &str) -> RaGrant {
        RaGrant {
            vlan,
            mac: mac.into(),
        }
    }

    #[test]
    fn ap_allow_list_admits_exactly_the_main_routers_grants() {
        let (list, include) = ap_ra_allow(&[
            grant(20, "AA:BB:CC:DD:EE:FF"),
            grant(1, "11:22:33:44:55:66"),
        ])
        .unwrap();
        assert_eq!(list, "1 11:22:33:44:55:66\n20 aa:bb:cc:dd:ee:ff\n");
        assert!(include.contains(
            "add element bridge startwrt_lan_guard ra_allow { 11:22:33:44:55:66, aa:bb:cc:dd:ee:ff }\n"
        ));
        assert!(include.contains(
            "add element bridge startwrt_lan_guard ra_allow_vid { 1 . 11:22:33:44:55:66, 20 . aa:bb:cc:dd:ee:ff }\n"
        ));
        let (list, include) = ap_ra_allow(&[]).unwrap();
        assert_eq!(list, "");
        assert!(include.contains("add set bridge startwrt_lan_guard ra_allow_vid"));
        assert!(!include.contains("add element"));
        assert!(ap_ra_allow(&[grant(1, "aa:bb:cc:dd:ee:ff }; flush ruleset")]).is_err());
    }
}
