//! The access point's variant of the DHCP guard, a bridge-family
//! nftables file the daemon writes into fw4's include directory. Nothing goes
//! under `/etc/nftables.d`, which sysupgrade restores over the image;
//! `/usr/share` is the image's, so the file is rewritten on first boot after
//! an upgrade.
//!
//! The variant matches the ingress port, which needs `kmod-nft-bridge`; the
//! image includes it.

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

/// An access point's guard. Returns whether it changed, which calls for a
/// firewall reload.
pub async fn sync_ap(uplink: &str) -> Result<bool, Error> {
    write_if_changed(GUARD_PATH, &ap_guard(uplink)?).await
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
}
