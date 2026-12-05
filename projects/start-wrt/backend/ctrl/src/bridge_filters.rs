//! The access point's variant of the DHCP guard, a bridge-family
//! nftables file the daemon writes into fw4's include directory. Nothing goes
//! under `/etc/nftables.d`, which sysupgrade restores over the image;
//! `/usr/share` is the image's, so the file is rewritten on first boot after
//! an upgrade.
//!
//! The variant matches the ingress port, which needs `kmod-nft-bridge`; the
//! image includes it.

use std::collections::BTreeSet;

use crate::lan_guard::RaGrant;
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
    startos::util::io::write_file_atomic(path, content).await?;
    Ok(true)
}

fn ap_ra_allow(grants: &[RaGrant]) -> Result<String, Error> {
    let grants = grants
        .iter()
        .map(|grant| {
            RaGrant::new(grant.vlan, &grant.mac).ok_or_else(|| {
                Error::new(
                    eyre!("not a MAC address: {:?}", grant.mac),
                    ErrorKind::InvalidValue,
                )
            })
        })
        .collect::<Result<BTreeSet<_>, _>>()?;
    Ok(crate::lan_guard::ra_allow_ruleset(&grants))
}

/// A changed include requires a firewall reload.
pub async fn sync_ap(uplink: &str, grants: &[RaGrant]) -> Result<bool, Error> {
    let guard = ap_guard(uplink)?;
    let include = ap_ra_allow(grants)?;
    let guard_changed = write_if_changed(GUARD_PATH, &guard).await?;
    let grants_changed = write_if_changed(crate::lan_guard::RA_ALLOW_PATH, &include).await?;
    Ok(guard_changed || grants_changed)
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
        let include = ap_ra_allow(&[
            grant(20, "AA:BB:CC:DD:EE:FF"),
            grant(1, "11:22:33:44:55:66"),
        ])
        .unwrap();
        assert!(include.contains(
            "add element bridge startwrt_lan_guard ra_allow { 11:22:33:44:55:66, aa:bb:cc:dd:ee:ff }\n"
        ));
        assert!(include.contains(
            "add element bridge startwrt_lan_guard ra_allow_vid { 1 . 11:22:33:44:55:66, 20 . aa:bb:cc:dd:ee:ff }\n"
        ));
        let include = ap_ra_allow(&[]).unwrap();
        assert!(include.contains("add set bridge startwrt_lan_guard ra_allow_vid"));
        assert!(!include.contains("add element"));
        assert!(ap_ra_allow(&[grant(1, "aa:bb:cc:dd:ee:ff }; flush ruleset")]).is_err());
    }
}
