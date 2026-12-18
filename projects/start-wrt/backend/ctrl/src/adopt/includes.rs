//! fw4 includes a package install stages until adoption links them in.

use std::io;
use std::path::{Path, PathBuf};

use super::AdoptReport;
use crate::prelude::*;

/// Where the package installs them; fw4 never reads it.
pub const STAGED: &str = "/usr/share/startwrt/nftables.d";
pub const LIVE: &str = "/usr/share/nftables.d";

/// What each include does, by its path under `nftables.d`.
const EFFECTS: &[(&str, &str)] = &[
    (
        "table-pre/10-startwrt-dnat-mark.nft",
        "marks port-forwarded connections, so their replies leave through the WAN when a profile \
         routes through a VPN",
    ),
    (
        "table-pre/11-startwrt-inbound6-mark.nft",
        "marks IPv6 connections from outside the LAN, so their replies leave through the WAN when \
         a profile routes through a VPN",
    ),
    (
        "table-pre/12-startwrt-sni-divert.nft",
        "delivers traffic for hostnames StartWRT routes to StartWRT",
    ),
    (
        "table-pre/13-startwrt-dns-update-divert.nft",
        "sends DNS over TCP to the router, and DNS update requests, through StartWRT, which passes \
         queries on to dnsmasq; answers DNS a profile sends to another of the router's addresses \
         from that profile's own gateway",
    ),
    (
        "ruleset-pre/10-startwrt-lan-dhcp-guard.nft",
        "blocks other devices on the LAN from acting as DHCP servers, sending IPv6 router \
         advertisements, or making ARP claims for the addresses of inbound VPN clients still \
         inside a profile's subnet; a device can be allowed to advertise on its page",
    ),
    (
        "chain-pre/output_wan/10-startwrt-mdns-wan-drop.nft",
        "stops the router sending mDNS (local device discovery) out the WAN",
    ),
];

fn effect(include: &Path) -> String {
    EFFECTS
        .iter()
        .find(|(path, _)| Path::new(path) == include)
        .map(|(_, effect)| (*effect).to_string())
        .unwrap_or_else(|| format!("adds the firewall rules in {}", include.display()))
}

pub(super) struct Pending {
    links: Vec<(PathBuf, PathBuf)>,
    stale: Vec<(PathBuf, PathBuf)>,
}

impl Pending {
    /// Only StartWRT-owned links may be removed.
    pub(super) fn apply(self) -> Result<(), Error> {
        for (source, target) in self.links {
            if let Some(dir) = target.parent() {
                std::fs::create_dir_all(dir).with_kind(ErrorKind::Filesystem)?;
            }
            std::os::unix::fs::symlink(&source, &target).with_kind(ErrorKind::Filesystem)?;
        }
        for (target, source) in self.stale {
            if std::fs::read_link(&target).is_ok_and(|linked| linked == source) {
                std::fs::remove_file(&target).with_kind(ErrorKind::Filesystem)?;
            }
        }
        Ok(())
    }
}

pub(super) fn plan(staged: &Path, live: &Path, report: &mut AdoptReport) -> Result<Pending, Error> {
    let mut includes = Vec::new();
    let mut links = Vec::new();
    let mut stale = Vec::new();
    files(staged, Path::new(""), &mut includes)?;
    includes.sort_unstable();
    for include in includes {
        let source = staged.join(&include);
        let target = live.join(&include);
        if std::fs::read_link(&target).is_ok_and(|linked| linked == source) {
            continue;
        }
        match std::fs::symlink_metadata(&target) {
            Ok(_) => report.conflict(
                "firewall",
                format!("{} is already in use", target.display()),
                "an unoccupied path for the StartWRT firewall include",
                None,
            ),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                report.note("firewall", effect(&include));
                links.push((source, target));
            }
            Err(e) => return Err(e).with_kind(ErrorKind::Filesystem),
        }
    }
    stale_links(staged, live, &mut stale)?;
    report.reload.firewall = !links.is_empty() || !stale.is_empty();
    Ok(Pending { links, stale })
}

/// Regular files under `root`, relative to it.
fn files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), Error> {
    let entries = match std::fs::read_dir(root.join(dir)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_kind(ErrorKind::Filesystem),
    };
    for entry in entries {
        let entry = entry.with_kind(ErrorKind::Filesystem)?;
        let path = dir.join(entry.file_name());
        if entry.file_type().with_kind(ErrorKind::Filesystem)?.is_dir() {
            files(root, &path, out)?;
        } else {
            out.push(path);
        }
    }
    Ok(())
}

/// Links under `dir` into `staged` whose target is gone.
fn stale_links(staged: &Path, dir: &Path, out: &mut Vec<(PathBuf, PathBuf)>) -> Result<(), Error> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_kind(ErrorKind::Filesystem),
    };
    for entry in entries {
        let entry = entry.with_kind(ErrorKind::Filesystem)?;
        let path = entry.path();
        let kind = entry.file_type().with_kind(ErrorKind::Filesystem)?;
        if kind.is_dir() {
            stale_links(staged, &path, out)?;
        } else if kind.is_symlink() {
            let source = std::fs::read_link(&path).with_kind(ErrorKind::Filesystem)?;
            if source.starts_with(staged) && !source.exists() {
                out.push((path, source));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }

    #[test]
    fn adoption_links_every_staged_include_once() {
        let tmp = tempfile::tempdir().unwrap();
        let staged = tmp.path().join("startwrt/nftables.d");
        let live = tmp.path().join("nftables.d");
        let includes = [
            "table-pre/10-startwrt-dnat-mark.nft",
            "chain-pre/output_wan/10-startwrt-mdns-wan-drop.nft",
            "ruleset-pre/10-startwrt-lan-dhcp-guard.nft",
            "table-pre/13-startwrt-dns-update-divert.nft",
        ];
        for include in includes {
            write(&staged, include);
        }
        write(&live, "table-pre/user.nft");

        let mut preview = AdoptReport::default();
        let pending = plan(&staged, &live, &mut preview).unwrap();
        assert_eq!(preview.changes.len(), includes.len());
        assert!(preview.changes.iter().any(|change| {
            change.file == "firewall"
                && change.what.contains("ARP claims")
                && change.what.contains("inbound VPN clients")
        }));
        assert!(preview.changes.iter().any(|change| {
            change.file == "firewall" && change.what.contains("another of the router's addresses")
        }));
        assert!(preview.reload.firewall);
        assert!(std::fs::read_link(live.join("table-pre/10-startwrt-dnat-mark.nft")).is_err());

        pending.apply().unwrap();
        for include in includes {
            assert_eq!(
                std::fs::read_link(live.join(include)).unwrap(),
                staged.join(include)
            );
        }
        assert!(live.join("table-pre/user.nft").is_file());

        let mut again = AdoptReport::default();
        plan(&staged, &live, &mut again).unwrap().apply().unwrap();
        assert!(again.changes.is_empty());
        assert!(!again.reload.firewall);
    }

    #[test]
    fn a_user_include_blocks_adoption() {
        let tmp = tempfile::tempdir().unwrap();
        let staged = tmp.path().join("startwrt/nftables.d");
        let live = tmp.path().join("nftables.d");
        let include = "table-pre/10-startwrt-dnat-mark.nft";
        write(&staged, include);
        write(&live, include);

        let mut report = AdoptReport::default();
        plan(&staged, &live, &mut report).unwrap();

        assert!(report.blockers().next().is_some());
        assert!(std::fs::symlink_metadata(live.join(include))
            .unwrap()
            .is_file());
    }

    #[test]
    fn a_removed_include_is_unlinked() {
        let tmp = tempfile::tempdir().unwrap();
        let staged = tmp.path().join("startwrt/nftables.d");
        let live = tmp.path().join("nftables.d");
        write(&staged, "table-pre/10-startwrt-dnat-mark.nft");
        plan(&staged, &live, &mut AdoptReport::default())
            .unwrap()
            .apply()
            .unwrap();
        std::fs::remove_file(staged.join("table-pre/10-startwrt-dnat-mark.nft")).unwrap();

        let mut report = AdoptReport::default();
        plan(&staged, &live, &mut report).unwrap().apply().unwrap();
        assert!(report.reload.firewall);
        assert!(
            std::fs::symlink_metadata(live.join("table-pre/10-startwrt-dnat-mark.nft")).is_err()
        );
    }

    #[test]
    fn no_staging_directory_changes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let mut report = AdoptReport::default();
        plan(
            &tmp.path().join("absent"),
            &tmp.path().join("nftables.d"),
            &mut report,
        )
        .unwrap()
        .apply()
        .unwrap();
        assert!(report.changes.is_empty());
        assert!(!tmp.path().join("nftables.d").exists());
    }

    /// Every include the package stages says what it does.
    #[test]
    fn every_shipped_include_is_described() {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../nftables");
        let mut shipped = Vec::new();
        files(&source, Path::new(""), &mut shipped).unwrap();
        shipped.sort();
        let mut described: Vec<PathBuf> = EFFECTS.iter().map(|(p, _)| PathBuf::from(p)).collect();
        described.sort();
        assert_eq!(shipped, described);
    }
}
