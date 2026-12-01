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

use crate::prelude::*;

pub const GUARD_PATH: &str = "/usr/share/nftables.d/ruleset-pre/10-startwrt-lan-dhcp-guard.nft";
const SHIPPED_GUARD: &str =
    include_str!("../../nftables/ruleset-pre/10-startwrt-lan-dhcp-guard.nft");

/// The shipped guard with the uplink exempted: the main router's replies and
/// advertisements come in there, a rogue server's from any other port.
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
    let hook = "type filter hook forward priority filter; policy accept;\n";
    let Some(at) = SHIPPED_GUARD.find(hook) else {
        return Err(Error::new(
            eyre!("the shipped DHCP guard has no forward hook"),
            ErrorKind::InvalidValue,
        ));
    };
    let split = at + hook.len();
    Ok(format!(
        "{}\t\tiifname \"{uplink}\" accept\n{}",
        &SHIPPED_GUARD[..split],
        &SHIPPED_GUARD[split..]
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

/// The main router's router-advertisement allow list as the access point last
/// applied it, one MAC per line. Kept across sysupgrade.
pub const AP_RA_ALLOW_PATH: &str = "/etc/startwrt/ap-ra-allow";

/// The list to keep at [`AP_RA_ALLOW_PATH`] and the guard's include.
fn ap_ra_allow(macs: &[String]) -> Result<(String, String), Error> {
    let mut set = BTreeSet::new();
    for mac in macs {
        if !crate::published_ports::validate_mac(mac) {
            return Err(Error::new(
                eyre!("not a MAC address: {mac:?}"),
                ErrorKind::InvalidValue,
            ));
        }
        set.insert(mac.to_ascii_lowercase());
    }
    let list: String = set.iter().map(|m| format!("{m}\n")).collect();
    Ok((list, crate::lan_guard::ra_allow_ruleset(&set)))
}

fn load_ap_ra_allow() -> Vec<String> {
    std::fs::read_to_string(AP_RA_ALLOW_PATH)
        .unwrap_or_default()
        .lines()
        .filter(|l| crate::published_ports::validate_mac(l))
        .map(str::to_string)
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
pub async fn set_ap_ra_allow(macs: &[String]) -> Result<bool, Error> {
    let (list, include) = ap_ra_allow(macs)?;
    write_if_changed(AP_RA_ALLOW_PATH, &list).await?;
    write_if_changed(crate::lan_guard::RA_ALLOW_PATH, &include).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ap_guard_exempts_the_uplink_ahead_of_the_drops() {
        let g = ap_guard("eth1").unwrap();
        let accept = g.find("iifname \"eth1\" accept").unwrap();
        let drop = g.find("counter drop").unwrap();
        assert!(accept < drop, "{g}");
        assert_eq!(g.matches("counter drop").count(), 3);
        assert!(ap_guard("").is_err());
        assert!(ap_guard("eth1\"; flush ruleset").is_err());
    }

    #[test]
    fn ap_allow_list_admits_exactly_the_main_routers_devices() {
        let (list, include) =
            ap_ra_allow(&["AA:BB:CC:DD:EE:FF".into(), "11:22:33:44:55:66".into()]).unwrap();
        assert_eq!(list, "11:22:33:44:55:66\naa:bb:cc:dd:ee:ff\n");
        assert!(include.ends_with(
            "add element bridge startwrt_lan_guard ra_allow { 11:22:33:44:55:66, aa:bb:cc:dd:ee:ff }\n"
        ));
        let (list, include) = ap_ra_allow(&[]).unwrap();
        assert_eq!(list, "");
        assert!(include.contains("add set bridge startwrt_lan_guard ra_allow"));
        assert!(!include.contains("add element"));
        assert!(ap_ra_allow(&["aa:bb:cc:dd:ee:ff }; flush ruleset".into()]).is_err());
    }
}
