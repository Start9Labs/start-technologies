//! One-time upgrade migrations, run at boot before `network` starts.
//!
//! Live package installs run the migrations for their install mode before
//! the daemon reconciles, or after assertions in `adopt.apply`. The other
//! entries are recorded as applied without running.
//!
//! `/etc/startwrt/migrations` records how many entries of [`MIGRATIONS`] this
//! router's configuration has been through. sysupgrade, the setup wizard's
//! Update flash and config backups carry it with the rest of the configuration.

use std::path::{Path, PathBuf};

use openssl::pkey::PKey;
use openssl::x509::X509;
use startos::net::ssl::reissue_root_cert;
use startos::util::io::{delete_file, maybe_read_file_to_string};
use tokio::io::AsyncWriteExt;
use uciedit::openwrt::{Dhcp, DhcpHost, InterfaceProto, NetworkInterface, Odhcpd};
use uciedit::{dump_all, parse_all, Arena, TypedSection};

use crate::invoke::Invoke;
use crate::prelude::*;
use crate::wan::WAN_INTERFACE;
use crate::ServerContext;

const RECORD: &str = "etc/startwrt/migrations";
const DNS_LISTENER_INTERFACE: &str = "startwrt_dns";
/// odhcpd's `hostsdir`, read by no dnsmasq instance.
const ODHCPD_HOSTS_DIR: &str = "/tmp/odhcpd-hosts";
const LOCK: &str = "var/lock/startwrt-migrate.lock";

/// Ordered oldest first. Append only: a record counts entries of this list.
///
/// Each migration must leave correct a configuration it already migrated, or
/// one from any earlier release. The runner replays migrations after power
/// loss before the record advances, after a restored backup without a
/// record, and on a pre-runner install.
/// Published entries keep their indices; the record stores their count.
const MIGRATIONS: &[Migration] = &[
    Migration::RemoveEtcNftablesRules,
    Migration::StripUnreferencedWanZoneVpns,
    Migration::PppoeWanIpv6,
    Migration::StoreLanAccessMode,
    Migration::ExpandLogRetention,
    Migration::StoreLogsUnderVar,
    Migration::RemoveSessionsJson,
    Migration::ForceDhcpPools,
    Migration::RemoveServerCert,
    Migration::EnableFlowOffloading,
    Migration::ScopeReservedNames,
    Migration::ReissueRootCa,
    Migration::NameProfileFirewallSections,
    Migration::BindLuciToLoopback,
    Migration::DisableFlowOffloading,
    Migration::TurnOffRemoteAccess,
    Migration::SplitAutomaticForwardTransports,
    Migration::RankWanBehindProfiles,
    Migration::BindDevicePermissionsToProfiles,
    Migration::ConfigureDnsListenerAddress,
    Migration::StoreVpnClientMtus,
    Migration::RouteVpnChainsByParent,
    Migration::ScopeIpv6Names,
    Migration::AdminProfileOnLanVlan,
    Migration::RemoveOrphanedProfileRouting,
    Migration::RestoreFlowOffloading,
    Migration::ReservedTrunkReplay,
    Migration::AddTrunkBackhaul,
];

/// The first entry an access point bench build may have recorded as applied
/// without running it.
const REPLAY_FROM: usize = 18;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Migration {
    /// Earlier images staged their nft includes in `/etc/nftables.d`, which
    /// fw4 loads alongside the ones in `/usr/share/nftables.d`.
    RemoveEtcNftablesRules,
    /// VPN outbounds once lived directly in the wan zone.
    StripUnreferencedWanZoneVpns,
    /// Images without PPP saved PPPoE WANs with `ipv6` unset, which pppd reads
    /// as `auto` and answers with a second DHCPv6 client beside `wan6`.
    PppoeWanIpv6,
    /// Earlier releases kept a profile's LAN Access only as its forwardings.
    StoreLanAccessMode,
    /// Earlier images capped the persistent log at 512 KiB.
    ExpandLogRetention,
    /// Earlier images kept `/var` in RAM, the system log in `/etc/log` and
    /// the activity log in `/etc/startwrt`.
    StoreLogsUnderVar,
    RemoveSessionsJson,
    /// Earlier releases probed for another DHCP server before serving a pool.
    ForceDhcpPools,
    /// Earlier images served one certificate from `/etc/ssl`.
    RemoveServerCert,
    /// Earlier images passed every forwarded packet through the firewall.
    EnableFlowOffloading,
    /// Earlier releases served a reserved device's name to every profile.
    ScopeReservedNames,
    /// Earlier releases issued Root CAs whose authority key identifier lacks a
    /// key ID; iOS refuses to install them.
    ReissueRootCa,
    /// Earlier releases generated a profile's firewall sections without names.
    NameProfileFirewallSections,
    /// Earlier images served LuCI's uhttpd on every address.
    BindLuciToLoopback,
    /// Earlier releases offloaded established forwarded connections.
    DisableFlowOffloading,
    /// Earlier releases defaulted Remote Access to When behind NAT, stored as `default`.
    TurnOffRemoteAccess,
    SplitAutomaticForwardTransports,
    /// Earlier images left the WAN's routes at metric 0, tied with every profile's.
    RankWanBehindProfiles,
    /// Earlier releases granted a device's permissions on every profile.
    BindDevicePermissionsToProfiles,
    ConfigureDnsListenerAddress,
    /// Earlier releases stored only the MTU each outbound VPN's interface used.
    StoreVpnClientMtus,
    RouteVpnChainsByParent,
    /// Earlier images had odhcpd write its DHCPv6 names where every profile's
    /// dnsmasq instance reads them.
    ScopeIpv6Names,
    /// Earlier packages registered Admin on VLAN 1 on a differently tagged LAN.
    AdminProfileOnLanVlan,
    /// Earlier releases left most of a deleted profile's policy routing behind.
    RemoveOrphanedProfileRouting,
    RestoreFlowOffloading,
    /// Keeps the final repair reachable from earlier bench counts.
    ReservedTrunkReplay,
    /// Replays applicable prerequisites before reconciling saved trunks.
    AddTrunkBackhaul,
}

impl Migration {
    async fn apply(self, root: &Path) -> Result<(), Error> {
        match self {
            Migration::RemoveEtcNftablesRules => remove_etc_nftables_rules(root).await,
            Migration::StripUnreferencedWanZoneVpns => strip_unreferenced_wan_zone_vpns(root).await,
            Migration::PppoeWanIpv6 => pppoe_wan_ipv6(root).await,
            Migration::StoreLanAccessMode => store_lan_access_mode(root).await,
            Migration::ExpandLogRetention => expand_log_retention(root).await,
            Migration::StoreLogsUnderVar => store_logs_under_var(root).await,
            Migration::RemoveSessionsJson => remove_sessions_json(root).await,
            Migration::ForceDhcpPools => force_dhcp_pools(root).await,
            Migration::RemoveServerCert => remove_server_cert(root).await,
            Migration::EnableFlowOffloading | Migration::RestoreFlowOffloading => {
                enable_flow_offloading(root).await
            }
            Migration::ScopeReservedNames => scope_reserved_names(root).await,
            Migration::ReissueRootCa => reissue_root_ca(root).await,
            Migration::NameProfileFirewallSections => name_profile_firewall_sections(root).await,
            Migration::BindLuciToLoopback => bind_luci_to_loopback(root).await,
            Migration::DisableFlowOffloading => disable_flow_offloading(root).await,
            Migration::TurnOffRemoteAccess => turn_off_remote_access(root).await,
            Migration::SplitAutomaticForwardTransports => {
                crate::port_control::split_legacy_forwards_uci(&uci_root(root))
                    .await
                    .map(|_| ())
            }
            Migration::RankWanBehindProfiles => rank_wan_behind_profiles(root).await,
            Migration::BindDevicePermissionsToProfiles => {
                bind_device_permissions_to_profiles(root).await
            }
            Migration::ConfigureDnsListenerAddress => configure_dns_listener_address(root).await,
            Migration::StoreVpnClientMtus => store_vpn_client_mtus(root).await,
            Migration::RouteVpnChainsByParent => route_vpn_chains_by_parent(root).await,
            Migration::ScopeIpv6Names => scope_ipv6_names(root).await,
            Migration::AdminProfileOnLanVlan => admin_profile_on_lan_vlan(root).await,
            Migration::RemoveOrphanedProfileRouting => remove_orphaned_profile_routing(root).await,
            Migration::ReservedTrunkReplay => Ok(()),
            Migration::AddTrunkBackhaul => install_trunk_backhaul(root).await,
        }
    }

    fn applies_to(self, package: bool) -> bool {
        match self {
            Migration::AddTrunkBackhaul => true,
            Migration::AdminProfileOnLanVlan => package,
            Migration::ReservedTrunkReplay => false,
            Migration::RemoveEtcNftablesRules
            | Migration::StripUnreferencedWanZoneVpns
            | Migration::PppoeWanIpv6
            | Migration::StoreLanAccessMode
            | Migration::ExpandLogRetention
            | Migration::StoreLogsUnderVar
            | Migration::RemoveSessionsJson
            | Migration::ForceDhcpPools
            | Migration::RemoveServerCert
            | Migration::EnableFlowOffloading
            | Migration::ScopeReservedNames
            | Migration::ReissueRootCa
            | Migration::NameProfileFirewallSections
            | Migration::BindLuciToLoopback
            | Migration::DisableFlowOffloading
            | Migration::TurnOffRemoteAccess
            | Migration::SplitAutomaticForwardTransports
            | Migration::RankWanBehindProfiles
            | Migration::BindDevicePermissionsToProfiles
            | Migration::ConfigureDnsListenerAddress
            | Migration::StoreVpnClientMtus
            | Migration::RouteVpnChainsByParent
            | Migration::ScopeIpv6Names
            | Migration::RemoveOrphanedProfileRouting
            | Migration::RestoreFlowOffloading => !package,
        }
    }

    /// Completes "Updated settings to …".
    fn purpose(self) -> &'static str {
        match self {
            Migration::RemoveEtcNftablesRules => {
                "remove firewall rule files left by earlier versions"
            }
            Migration::StripUnreferencedWanZoneVpns => {
                "take unused VPN connections out of the WAN firewall zone"
            }
            Migration::PppoeWanIpv6 => "stop PPPoE connections from running a second IPv6 client",
            Migration::StoreLanAccessMode => "store each profile's LAN Access setting",
            Migration::ExpandLogRetention => "keep more system log history",
            Migration::StoreLogsUnderVar => "move the system and activity logs into /var",
            Migration::RemoveSessionsJson => "remove sign-in sessions saved by earlier versions",
            Migration::ForceDhcpPools => {
                "hand out addresses without first checking for another DHCP server"
            }
            Migration::RemoveServerCert => {
                "remove the single HTTPS certificate earlier versions used"
            }
            Migration::EnableFlowOffloading | Migration::RestoreFlowOffloading => {
                "speed up forwarding of established connections"
            }
            Migration::ScopeReservedNames => {
                "serve each reserved device's name only within its own profile"
            }
            Migration::ReissueRootCa => "reissue the Root CA in a form iOS can install",
            Migration::NameProfileFirewallSections => {
                "name each profile's firewall sections so saving a profile keeps changes made in LuCI"
            }
            Migration::BindLuciToLoopback => "serve LuCI only over HTTPS",
            Migration::DisableFlowOffloading => {
                "stop offloading established connections, which stalled traffic to Wi-Fi devices from other profiles"
            }
            Migration::TurnOffRemoteAccess => {
                "turn off Remote Access if it was still set to When behind NAT"
            }
            Migration::SplitAutomaticForwardTransports => "track automatic TCP and UDP mappings independently",
            Migration::RankWanBehindProfiles => {
                "keep devices able to reach the router when a profile shares the upstream network"
            }
            Migration::BindDevicePermissionsToProfiles => {
                "limit each device's permissions to the Security Profile they were granted on"
            }
            Migration::ConfigureDnsListenerAddress => "keep the DNS publishing listener local",
            Migration::StoreVpnClientMtus => {
                "size each outbound VPN's MTU to fit what it connects via"
            }
            Migration::RouteVpnChainsByParent => "route chained VPNs by their parent tunnel",
            Migration::ScopeIpv6Names => {
                "serve each device's IPv6 name only to profiles that can reach it"
            }
            Migration::AdminProfileOnLanVlan => "keep the Admin profile on the VLAN the LAN uses",
            Migration::RemoveOrphanedProfileRouting => {
                "remove routes left behind by deleted Security Profiles"
            }
            Migration::ReservedTrunkReplay => "preserve the migration record",
            Migration::AddTrunkBackhaul => {
                "let access points connect through ports delegated to a managed switch"
            }
        }
    }

    fn undone_by(self) -> Option<Migration> {
        match self {
            Migration::EnableFlowOffloading => Some(Migration::DisableFlowOffloading),
            Migration::DisableFlowOffloading => Some(Migration::RestoreFlowOffloading),
            _ => None,
        }
    }
}

/// Applies every migration the configuration under the filesystem root has
/// not been through, advancing the record after each one.
///
/// Without a record, a configuration that StartWRT has already run on starts
/// from the first migration and a fresh one is recorded as current. A failed
/// migration stops the run and stays pending for the next one. A run that
/// applies or fails a migration records it in the activity log.
/// Leaves a package install the user has not adopted untouched.
pub async fn run(root: &Path) -> Result<(), Error> {
    if crate::adopt::awaits_adoption(root).await? {
        return Ok(());
    }
    run_pending(root).await.map(drop)
}

/// The migrations applied. Concurrent runners take turns.
async fn run_pending(root: &Path) -> Result<usize, Error> {
    let _lock = startos::util::FileLock::new(root.join(LOCK), true).await?;
    let mut progress = Progress::default();
    let result = apply_pending(root, &mut progress).await;
    if let Some(summary) = progress.summary(result.is_ok()) {
        let error = result.as_ref().err().map(|e| e.to_string());
        crate::activity::log(
            "system",
            "migrate",
            result.is_ok(),
            &summary,
            error.as_deref(),
        );
    }
    result
        .map(|()| progress.applied.len())
        .map_err(|e| match progress.failed {
            Some(migration) => Error::new(
                eyre!("migration {migration:?} failed: {e}"),
                ErrorKind::Filesystem,
            ),
            None => e,
        })
}

#[derive(Default)]
struct Progress {
    applied: Vec<Migration>,
    failed: Option<Migration>,
}

impl Progress {
    fn summary(&self, succeeded: bool) -> Option<String> {
        let version = env!("CARGO_PKG_VERSION");
        let updated = purposes(&self.applied);
        match (succeeded, self.applied.is_empty(), self.failed) {
            (true, true, _) => None,
            (true, false, _) => Some(format!("Updated settings for v{version} to {updated}")),
            (false, true, Some(failed)) => Some(format!(
                "Couldn't update settings for v{version} to {}",
                failed.purpose()
            )),
            (false, true, None) => Some(format!("Couldn't update settings for v{version}")),
            (false, false, Some(failed)) => Some(format!(
                "Updated settings for v{version} to {updated}, but couldn't {}",
                failed.purpose()
            )),
            (false, false, None) => Some(format!(
                "Updated settings for v{version} to {updated}, but couldn't finish"
            )),
        }
    }
}

fn purposes(migrations: &[Migration]) -> String {
    let purposes: Vec<_> = migrations
        .iter()
        .filter(|m| !m.undone_by().is_some_and(|undo| migrations.contains(&undo)))
        .map(|m| m.purpose())
        .collect();
    match purposes.as_slice() {
        [] => String::new(),
        [one] => one.to_string(),
        [first, second] => format!("{first} and {second}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

async fn apply_pending(root: &Path, progress: &mut Progress) -> Result<(), Error> {
    let record = root.join(RECORD);
    let mut done = match read_record(&record).await? {
        Some(done) => done,
        None if has_run_startwrt(root).await => 0,
        None => {
            write_record(&record, MIGRATIONS.len()).await?;
            return Ok(());
        }
    };
    let package = crate::adopt::package_install_under(root);
    while let Some(&migration) = MIGRATIONS.get(done) {
        let runs = migration.applies_to(package);
        if runs {
            if let Err(e) = migration.apply(root).await {
                progress.failed = Some(migration);
                return Err(e);
            }
        }
        done += 1;
        write_record(&record, done).await?;
        if runs {
            progress.applied.push(migration);
        }
    }
    Ok(())
}

/// Brings a configuration being adopted up to date, returning the migrations
/// applied: those a kept record leaves pending. Without a record, every
/// migration is marked applied.
pub async fn on_adopt(root: &Path) -> Result<usize, Error> {
    let record = root.join(RECORD);
    if read_record(&record).await?.is_none() {
        write_record(&record, MIGRATIONS.len()).await?;
        return Ok(0);
    }
    // A migration's future holds parsed configuration, which is not `Send`.
    let root = root.to_owned();
    let runtime = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || runtime.block_on(run_pending(&root)))
        .await
        .map_err(|e| Error::new(eyre!("migrations did not finish: {e}"), ErrorKind::Unknown))?
}

/// Drops the record when a restored backup did not include one, so the next
/// boot migrates the restored configuration.
///
/// Takes the backup's `tar -t` listing.
pub async fn forget_unless_restored(root: &Path, archive_listing: &str) -> Result<(), Error> {
    if archive_listing
        .lines()
        .any(|entry| entry.trim_start_matches("./").trim_start_matches('/') == RECORD)
    {
        return Ok(());
    }
    match tokio::fs::remove_file(root.join(RECORD)).await {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// The root CA marks a configuration the daemon has started on.
///
/// Holds on an image, whose daemon creates the CA after this runner at boot;
/// a CA created earlier makes every fresh image replay every migration. A
/// package install's guest daemon creates it before adoption writes the record.
async fn has_run_startwrt(root: &Path) -> bool {
    tokio::fs::try_exists(under(root, &crate::ssl::ca_cert_path()))
        .await
        .unwrap_or(false)
}

fn under(root: &Path, path: &Path) -> PathBuf {
    root.join(path.strip_prefix("/").unwrap_or(path))
}

async fn read_record(record: &Path) -> Result<Option<usize>, Error> {
    match tokio::fs::read_to_string(record).await {
        Ok(text) => text.trim().parse().map(Some).map_err(|e| {
            Error::new(
                eyre!("{}: invalid migration record: {e}", record.display()),
                ErrorKind::Filesystem,
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

async fn write_record(record: &Path, applied: usize) -> Result<(), Error> {
    startos::util::io::write_file_atomic(record, format!("{applied}\n"))
        .await
        .map_err(Error::from)
}

fn uci_root(root: &Path) -> PathBuf {
    root.join("etc/config")
}

async fn remove_etc_nftables_rules(root: &Path) -> Result<(), Error> {
    for rule in [
        "10-startwrt-dnat-mark.nft",
        "11-startwrt-inbound6-mark.nft",
        "12-startwrt-sni-divert.nft",
        "13-startwrt-dns-update-divert.nft",
    ] {
        match tokio::fs::remove_file(root.join("etc/nftables.d").join(rule)).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

async fn remove_sessions_json(root: &Path) -> Result<(), Error> {
    match tokio::fs::remove_file(root.join("etc/startwrt/sessions.json")).await {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

async fn force_dhcp_pools(root: &Path) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root(root), &arena, &["dhcp"]).await?;
    let mut changed = false;
    for section in &mut cfgs["dhcp"].sections {
        let Ok(mut dhcp) = section.get::<Dhcp>() else {
            continue;
        };
        if dhcp.force != Some(true) {
            dhcp.force = Some(true);
            section.set(&dhcp)?;
            changed = true;
        }
    }
    if changed {
        dump_all(uci_root(root), cfgs).await?;
    }
    Ok(())
}

async fn scope_reserved_names(root: &Path) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root(root), &arena, &["dhcp"]).await?;
    let mut changed = false;
    for section in &mut cfgs["dhcp"].sections {
        let Ok(mut host) = section.get::<DhcpHost>() else {
            continue;
        };
        if host.dns.take().is_some() {
            section.set(&host)?;
            changed = true;
        }
    }
    if changed {
        dump_all(uci_root(root), cfgs).await?;
    }
    Ok(())
}

async fn remove_server_cert(root: &Path) -> Result<(), Error> {
    for path in [
        "etc/ssl/certs/startwrt-server.pem",
        "etc/ssl/private/startwrt-server.key",
    ] {
        match tokio::fs::remove_file(root.join(path)).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

/// An unreadable root stays as it is.
async fn reissue_root_ca(root: &Path) -> Result<(), Error> {
    let cert_path = under(root, &crate::ssl::ca_cert_path());
    let (Some(cert), Some(key)) = (
        maybe_read_file_to_string(&cert_path).await?,
        maybe_read_file_to_string(under(root, &crate::ssl::ca_key_path())).await?,
    ) else {
        return Ok(());
    };
    let (Ok(cert), Ok(key)) = (
        X509::from_pem(cert.as_bytes()),
        PKey::private_key_from_pem(key.as_bytes()),
    ) else {
        return Ok(());
    };
    let Some(reissued) = reissue_root_cert(&key, &cert)? else {
        return Ok(());
    };
    // Precedes the root's rewrite: a replay leaves a reissued root alone.
    for path in [crate::ssl::int_cert_path(), crate::ssl::int_key_path()] {
        delete_file(under(root, &path)).await?;
    }
    crate::ssl::write_pem(&cert_path, reissued.to_pem()?, 0o644).await
}

#[derive(Debug, TypedSection, Default)]
#[uci(ty = "uhttpd")]
struct Uhttpd {
    #[uci(default)]
    listen_http: Vec<String>,
}

/// A listen list other than the shipped one is a later choice and stays.
async fn bind_luci_to_loopback(root: &Path) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root(root), &arena, &["uhttpd"]).await?;
    let mut changed = false;
    for section in &mut cfgs["uhttpd"].sections {
        if let Some(mut uhttpd) = section.get_typed::<Uhttpd>()? {
            if uhttpd.listen_http == ["0.0.0.0:8080", "[::]:8080"] {
                uhttpd.listen_http = vec!["127.0.0.1:8080".to_string()];
                section.set(&uhttpd)?;
                changed = true;
            }
        }
    }
    if changed {
        dump_all(uci_root(root), cfgs).await?;
    }
    Ok(())
}

#[derive(Debug, TypedSection, Default)]
#[uci(ty = "defaults")]
struct FirewallDefaults {
    flow_offloading: Option<String>,
}

/// Legacy LuCI's "None" leaves no saved value to preserve.
async fn enable_flow_offloading(root: &Path) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root(root), &arena, &["firewall"]).await?;
    let mut changed = false;
    for section in &mut cfgs["firewall"].sections {
        if let Some(mut defaults) = section.get_typed::<FirewallDefaults>()? {
            if defaults.flow_offloading.is_none() {
                defaults.flow_offloading = Some("1".to_string());
                section.set(&defaults)?;
                changed = true;
            }
            break;
        }
    }
    if changed {
        dump_all(uci_root(root), cfgs).await?;
    }
    Ok(())
}

/// Clears `1`, the value an earlier release wrote. An owner's `1` reads the
/// same and is cleared too; any other value stays.
async fn disable_flow_offloading(root: &Path) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root(root), &arena, &["firewall"]).await?;
    let mut changed = false;
    for section in &mut cfgs["firewall"].sections {
        if let Some(mut defaults) = section.get_typed::<FirewallDefaults>()? {
            if defaults.flow_offloading.as_deref().map(str::trim) == Some("1") {
                defaults.flow_offloading = None;
                section.set(&defaults)?;
                changed = true;
            }
            break;
        }
    }
    if changed {
        dump_all(uci_root(root), cfgs).await?;
    }
    Ok(())
}

#[derive(Debug, TypedSection, Default)]
#[uci(ty = "preferences")]
struct StoredRemoteAccess {
    remote_access: Option<String>,
}

/// Turns off `default` and an unset mode; any other mode stays.
async fn turn_off_remote_access(root: &Path) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root(root), &arena, &["startwrt", "firewall"]).await?;
    let mut changed = false;
    let mut legacy = true;
    for section in &mut cfgs["startwrt"].sections {
        if section.name().as_deref() != Some("preferences") {
            continue;
        }
        if let Some(mut prefs) = section.get_typed::<StoredRemoteAccess>()? {
            match prefs.remote_access.as_deref() {
                Some("default") => {
                    prefs.remote_access = Some("never".to_string());
                    section.set(&prefs)?;
                    changed = true;
                }
                Some(_) => legacy = false,
                None => {}
            }
        }
        break;
    }
    if legacy {
        let sections = cfgs["firewall"].sections.len();
        crate::system::apply_remote_access_config(&mut cfgs, "never", None, &[]);
        changed |= cfgs["firewall"].sections.len() != sections;
    }
    if changed {
        dump_all(uci_root(root), cfgs).await?;
    }
    Ok(())
}

async fn strip_unreferenced_wan_zone_vpns(root: &Path) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root(root), &arena, &["firewall", "startwrt"]).await?;
    if crate::profiles::strip_unreferenced_wan_zone_vpns(&mut cfgs)? {
        dump_all(uci_root(root), cfgs).await?;
    }
    Ok(())
}

/// An explicit `ipv6` is a later choice and stays.
async fn pppoe_wan_ipv6(root: &Path) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root(root), &arena, &["network"]).await?;
    let mut changed = false;
    for section in &mut cfgs["network"].sections {
        if section.name().as_deref() != Some(WAN_INTERFACE) {
            continue;
        }
        if let Some(mut wan) = section.get_typed::<NetworkInterface>()? {
            if wan.proto == InterfaceProto::PPPOE && wan.ipv6.is_none() {
                wan.ipv6 = Some("1".to_string());
                section.set(&wan)?;
                changed = true;
            }
        }
        break;
    }
    if changed {
        dump_all(uci_root(root), cfgs).await?;
    }
    Ok(())
}

async fn rank_wan_behind_profiles(root: &Path) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root(root), &arena, &["network"]).await?;
    let mut changed = false;
    for section in &mut cfgs["network"].sections {
        if section.name().as_deref() != Some(WAN_INTERFACE) {
            continue;
        }
        if let Some(mut wan) = section.get_typed::<NetworkInterface>()? {
            if wan.metric.is_none() {
                wan.metric = Some(crate::wan::WAN_ROUTE_METRIC);
                section.set(&wan)?;
                changed = true;
            }
        }
        break;
    }
    if changed {
        dump_all(uci_root(root), cfgs).await?;
    }
    Ok(())
}

async fn bind_device_permissions_to_profiles(root: &Path) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(
        uci_root(root),
        &arena,
        &["dhcp", "firewall", "network", "startwrt"],
    )
    .await?;
    if crate::permissions::bind_unbound(&mut cfgs)? {
        dump_all(uci_root(root), cfgs).await?;
    }
    Ok(())
}

async fn configure_dns_listener_address(root: &Path) -> Result<(), Error> {
    let arena = Arena::new();
    let uci_root = uci_root(root);
    let mut cfgs = parse_all(&uci_root, &arena, &["network"]).await?;
    let is_listener = |section: &uciedit::Section<'_>| {
        section.ty() == NetworkInterface::TY
            && section.name().as_deref() == Some(DNS_LISTENER_INTERFACE)
    };
    if cfgs["network"].sections.iter().any(is_listener) {
        return Ok(());
    }
    let defaults =
        uciedit::Config::parse_str(&arena, include_str!("../../firstboot_config/network"))?;
    let listener = defaults
        .sections
        .into_iter()
        .find(is_listener)
        .expect("factory network config must include the DNS listener");
    cfgs["network"].sections.push(listener);
    dump_all(uci_root, cfgs).await?;
    Ok(())
}

/// A directory other than the shared one is a later choice and stays.
async fn scope_ipv6_names(root: &Path) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root(root), &arena, &["dhcp"]).await?;
    let mut changed = false;
    for section in &mut cfgs["dhcp"].sections {
        if let Some(mut odhcpd) = section.get_typed::<Odhcpd>()? {
            let shared = odhcpd
                .hostsdir
                .as_deref()
                .map(str::trim)
                .filter(|dir| !dir.is_empty())
                .map_or(true, |dir| {
                    Path::new(dir) == Path::new(crate::devices::DNSMASQ_HOSTS_DIR)
                });
            if shared {
                odhcpd.hostsdir = Some(ODHCPD_HOSTS_DIR.to_string());
                section.set(&odhcpd)?;
                changed = true;
            }
        }
    }
    if changed {
        dump_all(uci_root(root), cfgs).await?;
    }
    Ok(())
}

async fn remove_orphaned_profile_routing(root: &Path) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root(root), &arena, &["network", "startwrt"]).await?;
    if crate::profiles::remove_orphaned_routing(&mut cfgs)? {
        dump_all(uci_root(root), cfgs).await?;
    }
    Ok(())
}

/// Omits `RestoreFlowOffloading`: LuCI's "None" clears the setting it restores.
fn replayed_before(migration: Migration) -> impl Iterator<Item = Migration> {
    let at = MIGRATIONS
        .iter()
        .position(|m| *m == migration)
        .expect("listed migration");
    MIGRATIONS[REPLAY_FROM.min(at)..at]
        .iter()
        .copied()
        .filter(|m| *m != Migration::RestoreFlowOffloading)
}

async fn replay_before_trunk_backhaul(root: &Path, package: bool) -> Result<(), Error> {
    for migration in replayed_before(Migration::AddTrunkBackhaul) {
        if migration.applies_to(package) {
            Box::pin(migration.apply(root)).await?;
        }
    }
    Ok(())
}

async fn install_trunk_backhaul(root: &Path) -> Result<(), Error> {
    replay_before_trunk_backhaul(root, crate::adopt::package_install_under(root)).await?;
    let uci = uci_root(root);
    let arena = Arena::new();
    let mut cfgs = parse_all(&uci, &arena, &["network", "firewall", "startwrt"]).await?;
    let changed = crate::backhaul::add_to_trunks(&mut cfgs)?;
    let configured = crate::backhaul::main_device(&cfgs).is_some();
    if changed {
        cfgs.remove("startwrt");
        dump_all(&uci, cfgs).await?;
    }
    if configured && root == Path::new("/") {
        reload_live_backhaul().await?;
    }
    Ok(())
}

/// A pending migration rechecks live effects even if it already wrote UCI.
async fn reload_live_backhaul() -> Result<(), Error> {
    use tokio::process::Command;

    let objects = Command::new("ubus")
        .arg("list")
        .invoke(ErrorKind::Network.into())
        .await?;
    if !String::from_utf8_lossy(&objects)
        .lines()
        .any(|o| o == "network")
    {
        return Ok(());
    }
    for init in ["/etc/init.d/network", "/etc/init.d/firewall"] {
        crate::run_quiet_checked(Command::new(init).arg("reload"), ErrorKind::Network).await?;
    }
    Ok(())
}

async fn name_profile_firewall_sections(root: &Path) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root(root), &arena, &["firewall", "network", "startwrt"]).await?;
    if crate::profiles::name_profile_firewall_sections(&mut cfgs)? {
        dump_all(uci_root(root), cfgs).await?;
    }
    Ok(())
}

async fn admin_profile_on_lan_vlan(root: &Path) -> Result<(), Error> {
    let uci_root = uci_root(root);
    let arena = Arena::new();
    let mut cfgs = parse_all(&uci_root, &arena, &["network", "startwrt"]).await?;
    let Some((old, new)) = crate::profiles::repair_legacy_admin_vlan(&mut cfgs)? else {
        return Ok(());
    };
    cfgs.extend(parse_all(&uci_root, &arena, &["wireless"]).await?);
    let repaired = crate::wifi::repair_admin_wifi_vlan(&mut cfgs, old, new)?;
    // The old Admin tag keeps interrupted Wi-Fi and AP port repairs pending.
    if repaired.changed {
        cfgs["wireless"].dump(uci_root.join("wireless")).await?;
    }
    if root == Path::new("/") && repaired.has_corrected_bindings {
        crate::wifi::reload_wifi_if_netifd_ready().await?;
    }
    crate::access_points::move_port_assignments(root, old, new).await?;
    cfgs.remove("wireless");
    cfgs.remove("network");
    dump_all(uci_root, cfgs).await?;
    Ok(())
}

async fn store_vpn_client_mtus(root: &Path) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root(root), &arena, &["network", "startwrt"]).await?;
    if crate::vpn_client::adopt_interface_mtus(&mut cfgs)? {
        dump_all(uci_root(root), cfgs).await?;
    }
    Ok(())
}

async fn route_vpn_chains_by_parent(root: &Path) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root(root), &arena, &["network", "startwrt"]).await?;
    let before = [cfgs["network"].dump_str(), cfgs["startwrt"].dump_str()];
    crate::vpn_client::rewrite_vpn_chain_routes(&mut cfgs, &crate::boot::id().await?)?;
    if [cfgs["network"].dump_str(), cfgs["startwrt"].dump_str()] != before {
        dump_all(uci_root(root), cfgs).await?;
    }
    Ok(())
}

async fn store_lan_access_mode(root: &Path) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root(root), &arena, &["startwrt", "firewall"]).await?;
    if crate::profiles::migrate_lan_access_mode(ServerContext::default(), &mut cfgs)? {
        dump_all(uci_root(root), cfgs).await?;
    }
    Ok(())
}

#[derive(Debug, TypedSection, Default)]
#[uci(ty = "system")]
struct SystemLog {
    log_file: Option<String>,
    log_size: Option<String>,
    log_buffer_size: Option<String>,
}

/// A size other than the shipped one is a later choice and stays.
async fn expand_log_retention(root: &Path) -> Result<(), Error> {
    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root(root), &arena, &["system"]).await?;
    let mut changed = false;
    for section in &mut cfgs["system"].sections {
        if let Some(mut log) = section.get_typed::<SystemLog>()? {
            if log.log_size.as_deref() == Some("512") && log.log_buffer_size.is_none() {
                log.log_size = Some("32768".to_string());
                log.log_buffer_size = Some("512".to_string());
                section.set(&log)?;
                changed = true;
            }
            break;
        }
    }
    if changed {
        dump_all(uci_root(root), cfgs).await?;
    }
    Ok(())
}

const LEGACY_ACTIVITY_DB: &str = "etc/startwrt/activity.db";

/// Lines the follower wrote to the old file on this boot follow a log
/// already at the new location. A log file other than the shipped one stays.
async fn store_logs_under_var(root: &Path) -> Result<(), Error> {
    for (from, to) in crate::logs::LEGACY_HISTORY_FILES
        .into_iter()
        .zip(crate::logs::HISTORY_FILES)
    {
        move_file(&root.join(from), &root.join(to), Collision::Append).await?;
    }
    let _ = tokio::fs::remove_dir(root.join("etc/log")).await;
    move_file(
        &root.join(LEGACY_ACTIVITY_DB),
        &root.join(crate::activity::ACTIVITY_DB.trim_start_matches('/')),
        Collision::Keep,
    )
    .await?;

    let arena = Arena::new();
    let mut cfgs = parse_all(uci_root(root), &arena, &["system"]).await?;
    let mut changed = false;
    for section in &mut cfgs["system"].sections {
        if let Some(mut log) = section.get_typed::<SystemLog>()? {
            if log.log_file.as_deref() == Some("/etc/log/messages") {
                log.log_file = Some("/var/log/messages".to_string());
                section.set(&log)?;
                changed = true;
            }
            break;
        }
    }
    if changed {
        dump_all(uci_root(root), cfgs).await?;
    }
    Ok(())
}

/// What becomes of a file moved onto one already at the destination.
#[derive(Clone, Copy)]
enum Collision {
    /// Its contents follow the destination's.
    Append,
    /// It stays where it was.
    Keep,
}

/// A missing source is a no-op. Crosses filesystems.
async fn move_file(from: &Path, to: &Path, collision: Collision) -> Result<(), Error> {
    match tokio::fs::symlink_metadata(from).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    if let Some(parent) = to.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    if tokio::fs::try_exists(to).await? {
        match collision {
            Collision::Keep => return Ok(()),
            Collision::Append => {
                let moved = tokio::fs::read(from).await?;
                let mut dest = tokio::fs::OpenOptions::new().append(true).open(to).await?;
                dest.write_all(&moved).await?;
                dest.flush().await?;
                tokio::fs::remove_file(from).await?;
                return Ok(());
            }
        }
    }
    if tokio::fs::rename(from, to).await.is_ok() {
        return Ok(());
    }
    tokio::fs::copy(from, to).await?;
    tokio::fs::remove_file(from).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_outcomes_say_what_changed() {
        let v = env!("CARGO_PKG_VERSION");
        let progress = |applied: &[Migration], failed| Progress {
            applied: applied.to_vec(),
            failed,
        };
        let dhcp = Migration::ForceDhcpPools;
        let cert = Migration::RemoveServerCert;
        let offload = Migration::EnableFlowOffloading;
        assert_eq!(progress(&[], None).summary(true), None);
        assert_eq!(
            progress(&[cert], None).summary(true),
            Some(format!(
                "Updated settings for v{v} to remove the single HTTPS certificate earlier versions used"
            ))
        );
        assert_eq!(
            progress(&[dhcp, cert, offload], None).summary(true),
            Some(format!(
                "Updated settings for v{v} to hand out addresses without first checking for another DHCP server, remove the single HTTPS certificate earlier versions used, and speed up forwarding of established connections"
            ))
        );
        let disable = Migration::DisableFlowOffloading;
        let restore = Migration::RestoreFlowOffloading;
        assert_eq!(
            progress(&[offload, cert, disable, restore], None).summary(true),
            Some(format!(
                "Updated settings for v{v} to remove the single HTTPS certificate earlier versions used and speed up forwarding of established connections"
            ))
        );
        assert_eq!(
            progress(&[], Some(cert)).summary(false),
            Some(format!(
                "Couldn't update settings for v{v} to remove the single HTTPS certificate earlier versions used"
            ))
        );
        assert_eq!(
            progress(&[], None).summary(false),
            Some(format!("Couldn't update settings for v{v}"))
        );
        assert_eq!(
            progress(&[cert, offload], Some(Migration::ScopeReservedNames)).summary(false),
            Some(format!(
                "Updated settings for v{v} to remove the single HTTPS certificate earlier versions used and speed up forwarding of established connections, but couldn't serve each reserved device's name only within its own profile"
            ))
        );
        assert_eq!(
            progress(&[cert], None).summary(false),
            Some(format!(
                "Updated settings for v{v} to remove the single HTTPS certificate earlier versions used, but couldn't finish"
            ))
        );
    }

    const SHIPPED_SYSTEM: &str = "\
config system
\toption hostname 'router'
\toption log_size '512'
\toption log_file '/etc/log/messages'
";

    const SHIPPED_FIREWALL_DEFAULTS: &str = "\
config defaults
\toption syn_flood '1'
\toption input 'REJECT'
\toption output 'ACCEPT'
\toption forward 'REJECT'
";

    const LEGACY_UHTTPD: &str = "\
config uhttpd 'main'
\tlist listen_http '0.0.0.0:8080'
\tlist listen_http '[::]:8080'
\toption redirect_https '0'
\toption home '/www'

config cert 'defaults'
\toption days '397'
";

    const PPPOE_WAN: &str = "\
config interface 'wan'
\toption device 'eth1'
\toption proto 'pppoe'
\toption username 'user'
\toption password 'pass'
";

    const LEGACY_DHCP: &str = "\
config dnsmasq
\toption domain 'lan'

config dhcp 'lan'
\toption interface 'lan'
\toption start '2'
\toption limit '198'
\toption leasetime '12h'

config dhcp 'wan'
\toption interface 'wan'
\toption ignore '1'

config dhcp 'guest'
\toption interface 'guest'
\toption start '2'
\toption limit '198'
\toption leasetime '12h'
\toption force '0'

config odhcpd 'odhcpd'
\toption maindhcp '0'
\toption leasefile '/tmp/odhcpd.leases'
\toption hostsdir '/tmp/hosts'

config host 'host_aabbccddeeff'
\toption mac 'AA:BB:CC:DD:EE:FF'
\toption name 'nas'
\toption ip '192.168.1.50'
\toption dns '1'
";

    fn router(record: Option<&str>, has_run: bool) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("etc/config")).unwrap();
        std::fs::create_dir_all(dir.path().join("etc/startwrt")).unwrap();
        if let Some(record) = record {
            std::fs::write(dir.path().join(RECORD), record).unwrap();
        }
        if has_run {
            let ca = crate::ssl::ca_cert_path();
            let ca = dir.path().join(ca.strip_prefix("/").unwrap());
            std::fs::create_dir_all(ca.parent().unwrap()).unwrap();
            std::fs::write(ca, "ca").unwrap();
        }
        dir
    }

    fn write(dir: &tempfile::TempDir, path: &str, text: &str) {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn read(dir: &tempfile::TempDir, path: &str) -> String {
        std::fs::read_to_string(dir.path().join(path)).unwrap()
    }

    fn record(dir: &tempfile::TempDir) -> String {
        read(dir, RECORD)
    }

    fn wan_ipv6(dir: &tempfile::TempDir) -> Option<String> {
        read(dir, "etc/config/network")
            .lines()
            .find_map(|l| l.trim().strip_prefix("option ipv6 "))
            .map(|v| v.trim_matches('\'').to_string())
    }

    const LEGACY_PROFILES: &str = "\
config profile 'lan'
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '99'
\toption access_to_new_profiles '1'

config profile 'guest'
\toption fullname 'Guest'
\toption interface 'guest'
\toption vlan_tag '101'
";

    const LEGACY_PROFILE_ZONES: &str = "
config zone
\toption name 'lan'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'
\tlist network 'lan'

config zone
\toption name 'vlan_guest'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'
\tlist network 'guest'

config forwarding
\toption src 'lan'
\toption dest 'vlan_guest'
";

    fn current() -> String {
        format!("{}\n", MIGRATIONS.len())
    }

    fn pending(migration: Migration) -> String {
        let index = MIGRATIONS
            .iter()
            .position(|m| std::mem::discriminant(m) == std::mem::discriminant(&migration))
            .unwrap();
        format!("{index}\n")
    }

    const SAVED_TRUNK: &str = "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'

config interface 'lan'
\toption device 'br-lan.99'
\toption proto 'static'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '99'
\tlist ports 'eth0:t'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '101'
\tlist ports 'eth0:t'
";

    async fn assert_backhaul_installed(dir: &tempfile::TempDir) {
        assert_eq!(record(dir), current());
        let arena = Arena::new();
        let cfgs = parse_all(uci_root(dir.path()), &arena, &["network", "firewall"])
            .await
            .unwrap();
        assert_eq!(
            crate::backhaul::main_device(&cfgs).as_deref(),
            Some("br-lan.4094")
        );
    }

    #[tokio::test]
    async fn every_earlier_migration_done_still_gives_a_trunk_its_backhaul() {
        let dir = router(Some(&pending(Migration::AddTrunkBackhaul)), true);
        write(&dir, "etc/config/network", SAVED_TRUNK);
        write(&dir, "etc/config/startwrt", LEGACY_PROFILES);
        write(&dir, "etc/config/firewall", "");
        run(dir.path()).await.unwrap();
        assert_backhaul_installed(&dir).await;
    }

    #[tokio::test]
    async fn a_managed_package_gives_its_saved_trunk_a_backhaul_without_image_replay() {
        for count in [Migration::ReservedTrunkReplay, Migration::AddTrunkBackhaul] {
            let prior = pending(count);
            let dir = router(Some(&prior), true);
            crate::adopt::stage_package(dir.path());
            write(&dir, "etc/config/network", SAVED_TRUNK);
            write(&dir, "etc/config/firewall", "");
            let package =
                format!("{LEGACY_PROFILES}\nconfig install 'install'\n\toption mode 'apk'\n");
            write(&dir, "etc/config/startwrt", &package);
            run(dir.path()).await.unwrap();
            assert_eq!(record(&dir), prior);
            assert_eq!(read(&dir, "etc/config/network"), SAVED_TRUNK);
            assert_eq!(read(&dir, "etc/config/firewall"), "");

            let package = format!("{package}\toption adopted '1'\n");
            write(&dir, "etc/config/startwrt", &package);
            run(dir.path()).await.unwrap();
            assert_backhaul_installed(&dir).await;
            let network = read(&dir, "etc/config/network");
            let firewall = read(&dir, "etc/config/firewall");
            assert!(!network.contains(DNS_LISTENER_INTERFACE));
            assert_eq!(read(&dir, "etc/config/startwrt"), package);
            run(dir.path()).await.unwrap();
            assert_eq!(read(&dir, "etc/config/network"), network);
            assert_eq!(read(&dir, "etc/config/firewall"), firewall);
        }
    }

    #[tokio::test]
    async fn completed_remote_access_migration_still_splits_automatic_transports() {
        let dir = router(Some("16\n"), true);
        write(&dir, "etc/config/startwrt", &preferences(Some("always")));
        write(
            &dir,
            "etc/config/firewall",
            "config redirect 'apf_legacy'\n\toption name 'retained label'\n\toption src 'wan'\n\toption target 'DNAT'\n\toption _apf_label 'PCP'\n\toption enabled '0'\n\tlist proto 'tcp'\n\tlist proto 'udp'\n",
        );
        run(dir.path()).await.unwrap();
        assert_eq!(record(&dir), current());
        assert_eq!(
            read(&dir, "etc/config/startwrt"),
            preferences(Some("always"))
        );
        let firewall = read(&dir, "etc/config/firewall");
        let arena = Arena::new();
        let parsed = uciedit::Config::parse_str(&arena, &firewall).unwrap();
        assert_eq!(parsed.sections.len(), 2);
        for protocol in ["tcp", "udp"] {
            let section = parsed
                .sections
                .iter()
                .find(|section| {
                    section.name().as_deref() == Some(&format!("apf_legacy_{protocol}"))
                })
                .unwrap();
            let redirect = section.get::<uciedit::openwrt::FirewallRedirect>().unwrap();
            assert_eq!(redirect.proto, vec![protocol.to_string()]);
            assert_eq!(redirect.name, "retained label");
            assert_eq!(redirect.enabled.as_deref(), Some("0"));
        }
        run(dir.path()).await.unwrap();
        assert_eq!(read(&dir, "etc/config/firewall"), firewall);
    }

    #[tokio::test]
    async fn log_migration_record_runs_session_cleanup_next() {
        let dir = router(Some("6\n"), true);
        write(&dir, "etc/startwrt/sessions.json", "{}");
        write(&dir, "etc/startwrt/auth.db", "enrolled keys");
        run(dir.path()).await.unwrap();
        assert!(!dir.path().join("etc/startwrt/sessions.json").exists());
        assert_eq!(read(&dir, "etc/startwrt/auth.db"), "enrolled keys");
        assert_eq!(read(&dir, RECORD), current());
    }

    #[tokio::test]
    async fn fresh_config_is_recorded_current_without_migrating() {
        let dir = router(None, false);
        write(&dir, "etc/config/network", PPPOE_WAN);
        run(dir.path()).await.unwrap();
        assert_eq!(record(&dir), current());
        assert_eq!(wan_ipv6(&dir), None);
    }

    #[tokio::test]
    async fn upgrade_installs_the_factory_dns_listener_on_loopback() {
        let migration = Migration::ConfigureDnsListenerAddress;
        let dir = router(Some(&pending(migration)), true);
        let loopback = "config interface 'loopback'\n\toption device 'lo'\n\toption proto 'static'\n\toption ipaddr '127.0.0.1/8'\n";
        write(
            &dir,
            "etc/config/network",
            &format!("{loopback}\n{PPPOE_WAN}"),
        );
        run(dir.path()).await.unwrap();
        assert_eq!(record(&dir), current());

        let once = read(&dir, "etc/config/network");
        let arena = Arena::new();
        let cfg = uciedit::Config::parse_str(&arena, &once).unwrap();
        let mut listeners = cfg
            .sections
            .iter()
            .filter(|section| section.name().as_deref() == Some(DNS_LISTENER_INTERFACE));
        let listener = listeners.next().unwrap().get::<NetworkInterface>().unwrap();
        assert!(listeners.next().is_none());
        assert_eq!(listener.device, "@loopback");
        assert_eq!(listener.proto, InterfaceProto::STATIC);
        let addr = listener.ipaddr.unwrap();
        assert_eq!(addr.addr, crate::dns_inject::DNS_UPDATE_ADDR);
        assert_eq!(addr.prefix, Some(32));

        migration.apply(dir.path()).await.unwrap();
        assert_eq!(read(&dir, "etc/config/network"), once);
    }

    #[test]
    fn the_backhaul_replays_the_entries_bench_builds_may_have_skipped() {
        let replayed: Vec<_> = replayed_before(Migration::AddTrunkBackhaul).collect();
        assert_eq!(
            replayed,
            [
                Migration::BindDevicePermissionsToProfiles,
                Migration::ConfigureDnsListenerAddress,
                Migration::StoreVpnClientMtus,
                Migration::RouteVpnChainsByParent,
                Migration::ScopeIpv6Names,
                Migration::AdminProfileOnLanVlan,
                Migration::RemoveOrphanedProfileRouting,
                Migration::ReservedTrunkReplay,
            ]
        );
    }

    #[tokio::test]
    async fn flow_offloading_turned_off_in_luci_after_it_was_restored_stays_off() {
        for done in [Migration::ReservedTrunkReplay, Migration::AddTrunkBackhaul] {
            let dir = router(Some(&pending(done)), true);
            write(&dir, "etc/config/firewall", SHIPPED_FIREWALL_DEFAULTS);
            run(dir.path()).await.unwrap();
            assert_eq!(record(&dir), current());
            assert_eq!(read(&dir, "etc/config/firewall"), SHIPPED_FIREWALL_DEFAULTS);
        }
    }

    #[tokio::test]
    async fn previous_backhaul_counts_preserve_dns_and_device_permissions() {
        for (count, grant, bound) in [
            ("19\n", "1", "lan"),
            ("20\n", "guest", "guest"),
            ("21\n", "guest", "guest"),
        ] {
            let dir = router(Some(count), true);
            write(
                &dir,
                "etc/config/network",
                "config interface 'loopback'\n\toption device 'lo'\n\toption proto 'static'\n\toption ipaddr '127.0.0.1/8'\n",
            );
            write(&dir, "etc/config/startwrt", LEGACY_PROFILES);
            write(
                &dir,
                "etc/config/dhcp",
                &format!(
                    "config host 'nas'\n\toption mac 'AA:BB:CC:DD:EE:02'\n\toption _allow_dns_inject '{grant}'\n"
                ),
            );
            run(dir.path()).await.unwrap();
            assert_eq!(record(&dir), current());
            assert!(read(&dir, "etc/config/dhcp")
                .contains(&format!("option _allow_dns_inject '{bound}'")));

            let arena = Arena::new();
            let network = read(&dir, "etc/config/network");
            let cfg = uciedit::Config::parse_str(&arena, &network).unwrap();
            let listener = cfg
                .sections
                .iter()
                .find(|section| section.name().as_deref() == Some(DNS_LISTENER_INTERFACE))
                .unwrap()
                .get::<NetworkInterface>()
                .unwrap();
            assert_eq!(listener.device, "@loopback");
            let addr = listener.ipaddr.unwrap();
            assert_eq!(addr.addr, crate::dns_inject::DNS_UPDATE_ADDR);
            assert_eq!(addr.prefix, Some(32));
        }
    }

    #[tokio::test]
    async fn upgrade_removes_routing_left_by_deleted_profiles_on_images() {
        let live = "config route6 'prt6_guest'\n\toption interface 'wg_new'\n\toption target '::/0'\n\toption table '101'\n\nconfig rule6 'prr6_guest'\n\toption in 'guest'\n\toption lookup '101'\n\toption priority '200'\n";
        let network = format!("{live}\nconfig route6 'prt6_old'\n\toption interface 'wg_old'\n\toption target '::/0'\n\toption table '101'\n\nconfig rule6 'vsr6_old'\n\toption in 'wg_old'\n\toption lookup '101'\n\toption priority '200'\n");
        for (prior, package) in [
            (pending(Migration::RemoveOrphanedProfileRouting), false),
            ("26\n".to_owned(), false),
            ("26\n".to_owned(), true),
        ] {
            let dir = router(Some(&prior), true);
            let mut startwrt = LEGACY_PROFILES.to_owned();
            if package {
                crate::adopt::stage_package(dir.path());
                startwrt.push_str(
                    "\nconfig install 'install'\n\toption mode 'apk'\n\toption adopted '1'\n",
                );
            } else {
                crate::adopt::stage_image(dir.path());
            }
            write(&dir, "etc/config/startwrt", &startwrt);
            write(&dir, "etc/config/network", &network);
            run(dir.path()).await.unwrap();
            assert_eq!(record(&dir), current());
            let migrated = read(&dir, "etc/config/network");
            if package {
                assert_eq!(migrated, network);
            } else {
                assert!(!migrated.contains("_old'"), "{migrated}");
                assert!(migrated.contains("prt6_guest") && migrated.contains("prr6_guest"));
            }

            write(&dir, RECORD, &prior);
            run(dir.path()).await.unwrap();
            assert_eq!(record(&dir), current());
            assert_eq!(read(&dir, "etc/config/network"), migrated);
        }
    }

    #[tokio::test]
    async fn an_unadopted_package_install_is_left_alone() {
        for stamp in ["config install 'install'\n\toption mode 'apk'\n", ""] {
            let dir = router(None, true);
            crate::adopt::stage_package(dir.path());
            write(&dir, "etc/config/network", PPPOE_WAN);
            write(&dir, "etc/config/startwrt", stamp);
            run(dir.path()).await.unwrap();
            assert!(!dir.path().join(RECORD).exists(), "stamp {stamp:?}");
            assert_eq!(wan_ipv6(&dir), None, "stamp {stamp:?}");
        }
    }

    #[tokio::test]
    async fn a_package_install_marks_image_migrations_applied_without_running_them() {
        let dir = router(Some("0\n"), true);
        crate::adopt::stage_package(dir.path());
        write(&dir, "etc/config/network", PPPOE_WAN);
        write(
            &dir,
            "etc/config/startwrt",
            "config install 'install'\n\toption mode 'apk'\n\toption adopted '1'\n",
        );
        run(dir.path()).await.unwrap();
        assert_eq!(record(&dir), current());
        assert_eq!(wan_ipv6(&dir), None);
        assert!(!read(&dir, "etc/config/network").contains(DNS_LISTENER_INTERFACE));
    }

    #[tokio::test]
    async fn only_an_adopted_package_install_repairs_the_legacy_admin_vlan() {
        for image in [false, true] {
            let dir = router(Some(&pending(Migration::AdminProfileOnLanVlan)), true);
            crate::adopt::stage_package(dir.path());
            if image {
                crate::adopt::stage_image(dir.path());
            }
            let network = "\nconfig interface 'lan'\n\toption device 'br-lan.10'\n\toption proto 'static'\n\n\
                           config bridge-vlan\n\toption device 'br-lan'\n\toption vlan '1'\n\tlist ports 'eth0:t'\n\n\
                           config bridge-vlan\n\toption device 'br-lan'\n\toption vlan '10'\n\tlist ports 'eth1:t'\n";
            write(&dir, "etc/config/network", network);
            write(
                &dir,
                "etc/config/startwrt",
                "config install 'install'\n\toption mode 'apk'\n\toption adopted '1'\n\n\
                 config profile 'lan'\n\toption fullname 'Admin'\n\toption interface 'lan'\n\toption vlan_tag '1'\n",
            );
            if image {
                replay_before_trunk_backhaul(dir.path(), false)
                    .await
                    .unwrap();
            }
            let network = read(&dir, "etc/config/network");
            run(dir.path()).await.unwrap();
            assert_eq!(record(&dir), current());
            assert_eq!(read(&dir, "etc/config/network"), network);
            assert!(!dir.path().join("etc/config/wireless").exists());
            let startwrt = read(&dir, "etc/config/startwrt");
            let tag = if image { 1 } else { 10 };
            assert!(
                startwrt.contains(&format!("option vlan_tag '{tag}'\n")),
                "{startwrt}"
            );
            let arena = Arena::new();
            let cfgs = parse_all(uci_root(dir.path()), &arena, &["network", "startwrt"])
                .await
                .unwrap();
            let tags = std::collections::BTreeSet::from([tag]);
            let trunks = crate::trunk::trunk_ports(&cfgs, "br-lan", &tags).unwrap();
            assert_eq!(
                trunks,
                std::collections::BTreeSet::from(["eth0".to_owned()])
            );
        }
    }

    #[tokio::test]
    async fn legacy_admin_wifi_and_access_point_ports_follow_the_lan_vlan() {
        use uciedit::openwrt::{WifiStation, WifiVlan};

        let dir = router(Some(&pending(Migration::AdminProfileOnLanVlan)), true);
        crate::adopt::stage_package(dir.path());
        let startwrt = "config install 'install'\n\toption mode 'apk'\n\toption adopted '1'\n\n\
                        config profile 'lan'\n\toption fullname 'Admin'\n\toption interface 'lan'\n\toption vlan_tag '1'\n";
        write(&dir, "etc/config/startwrt", startwrt);
        write(
            &dir,
            "etc/startwrt/access-points.json",
            r#"[{"name":"hall","publicKey":"key","mgmtAddress":"10.42.1.2","ports":{"eth0":1,"eth2":101,"eth3":null}}]"#,
        );
        write(
            &dir,
            "etc/config/network",
            "config interface 'lan'\n\toption device 'br-lan.10'\n\toption proto 'static'\n\n\
             config bridge-vlan\n\toption device 'br-lan'\n\toption vlan '10'\n",
        );
        write(
            &dir,
            "etc/config/wireless",
            "\
config wifi-device 'radio0'
\toption type 'mac80211'
\toption band '2g'
\toption channel '1'

config wifi-iface 'main'
\toption device 'radio0'
\toption mode 'ap'
\toption ssid 'Main'
\toption network 'lan'

config wifi-iface 'second'
\toption device 'radio0'
\toption mode 'ap'
\toption ssid 'Second'
\toption network 'lan'

config wifi-iface 'stock'
\toption device 'radio0'
\toption mode 'ap'
\toption ssid 'Other'
\toption network 'other'

config wifi-vlan
\toption name 'lan'
\toption network 'lan'
\toption iface 'main'
\toption vid '1'

config wifi-vlan
\toption name 'other'
\toption network 'other'
\toption iface 'stock'
\toption vid '1'

config wifi-station
\toption label 'Explicit'
\toption iface 'main'
\toption key 'fixture-password'
\toption vid '1'

config wifi-station
\toption label 'Additional'
\toption iface 'second'
\toption key 'fixture-password'
\toption vid '1'

config wifi-station
\toption label 'Default'
\toption iface 'main'
\toption key 'fixture-default'

config wifi-station
\toption iface 'stock'
\toption key 'fixture-other'
\toption vid '1'
",
        );
        run(dir.path()).await.unwrap();
        let wireless = read(&dir, "etc/config/wireless");
        let arena = Arena::new();
        let cfg = uciedit::Config::parse_str(&arena, &wireless).unwrap();
        let tag_for = |label: &str| {
            cfg.sections
                .iter()
                .filter_map(|section| section.get::<WifiStation>().ok())
                .find(|station| station.label.as_deref() == Some(label))
                .unwrap()
                .vid
        };
        assert_eq!(tag_for("Explicit"), Some(10));
        assert_eq!(tag_for("Additional"), Some(10));
        assert_eq!(tag_for("Default"), None);
        let stock = cfg
            .sections
            .iter()
            .filter_map(|section| section.get::<WifiStation>().ok())
            .find(|station| station.iface.as_deref() == Some("stock"))
            .unwrap();
        assert_eq!(stock.vid, Some(1));
        let bindings: std::collections::BTreeMap<_, _> = cfg
            .sections
            .iter()
            .filter_map(|section| section.get::<WifiVlan>().ok())
            .map(|vlan| (vlan.iface.unwrap(), (vlan.network, vlan.vid)))
            .collect();
        assert_eq!(bindings["main"], ("lan".to_owned(), 10));
        assert_eq!(bindings["second"], ("lan".to_owned(), 10));
        assert_eq!(bindings["stock"], ("other".to_owned(), 1));
        let registry = read(&dir, "etc/startwrt/access-points.json");
        let [ap] =
            serde_json::from_str::<[crate::access_points::AccessPoint; 1]>(&registry).unwrap();
        assert_eq!(
            ap.ports,
            std::collections::BTreeMap::from([
                ("eth0".to_owned(), Some(10)),
                ("eth2".to_owned(), Some(101)),
                ("eth3".to_owned(), None),
            ])
        );

        write(&dir, "etc/config/startwrt", startwrt);
        // Earlier backhaul builds recorded 25 without the Admin VLAN repair.
        write(&dir, RECORD, "25\n");
        run(dir.path()).await.unwrap();
        assert_eq!(record(&dir), current());
        assert!(read(&dir, "etc/config/startwrt").contains("option vlan_tag '10'"));
        assert_eq!(read(&dir, "etc/config/wireless"), wireless);
        assert_eq!(read(&dir, "etc/startwrt/access-points.json"), registry);
    }

    #[tokio::test]
    async fn repaired_admin_vlan_reaches_the_backhaul_trunk() {
        use uciedit::openwrt::NetworkBridgeVlan;

        for (admin, previous_backhaul, expected_backhaul) in [
            (10, None, 4094),
            (10, Some(4094), 4094),
            (4094, Some(4094), 4093),
        ] {
            let dir = router(Some("25\n"), true);
            crate::adopt::stage_package(dir.path());
            write(
                &dir,
                "etc/config/startwrt",
                "config install 'install'\n\toption mode 'apk'\n\toption adopted '1'\n\n\
                 config profile 'lan'\n\toption fullname 'Admin'\n\toption interface 'lan'\n\toption vlan_tag '1'\n",
            );
            let shared_tag = previous_backhaul == Some(admin);
            let previous_membership = if shared_tag {
                "\tlist ports 'eth0:u*'\n"
            } else {
                ""
            };
            write(
                &dir,
                "etc/config/network",
                &format!(
                    "config device\n\toption name 'br-lan'\n\toption type 'bridge'\n\tlist ports 'eth0'\n\tlist ports 'eth1'\n\tlist ports 'eth2'\n\n\
                     config interface 'lan'\n\toption device 'br-lan.{admin}'\n\toption proto 'static'\n\n\
                     config bridge-vlan\n\toption device 'br-lan'\n\toption vlan '1'\n\tlist ports 'eth0:t'\n\tlist ports 'eth2:t'\n\n\
                     config bridge-vlan\n\toption device 'br-lan'\n\toption vlan '{admin}'\n\tlist ports 'eth1:t'\n{previous_membership}\n\
                     config bridge-vlan\n\toption device 'br-lan'\n\toption vlan '4000'\n\tlist ports 'eth2:u*'\n"
                ),
            );
            if let Some(tag) = previous_backhaul {
                let uci = uci_root(dir.path());
                let arena = Arena::new();
                let mut cfgs = parse_all(&uci, &arena, &["network", "firewall"])
                    .await
                    .unwrap();
                crate::backhaul::sync_main_backhaul(&mut cfgs, "br-lan", Some(tag)).unwrap();
                if !shared_tag {
                    cfgs["network"]
                        .append(
                            &crate::backhaul::backhaul_bridge_vlan(
                                "br-lan",
                                tag,
                                &["eth0".to_owned()].into(),
                            ),
                            None,
                        )
                        .unwrap();
                }
                dump_all(&uci, cfgs).await.unwrap();
            }

            run(dir.path()).await.unwrap();
            assert_eq!(record(&dir), current());
            let arena = Arena::new();
            let cfgs = parse_all(
                uci_root(dir.path()),
                &arena,
                &["network", "firewall", "startwrt"],
            )
            .await
            .unwrap();
            assert_eq!(crate::profiles::admin_vlan(&cfgs["startwrt"]), admin);
            assert_eq!(
                crate::backhaul::main_device(&cfgs),
                Some(format!("br-lan.{expected_backhaul}"))
            );
            let members = |tag| {
                let mut members: Vec<_> = cfgs["network"]
                    .sections
                    .iter()
                    .filter_map(|section| section.get::<NetworkBridgeVlan>().ok())
                    .filter(|vlan| vlan.device == "br-lan" && vlan.vlan == tag)
                    .flat_map(|vlan| vlan.ports)
                    .map(|port| port.to_string())
                    .collect();
                members.sort();
                members
            };
            assert_eq!(members(admin), ["eth0:t", "eth1:t"]);
            assert_eq!(members(expected_backhaul), ["eth0:u*"]);
            assert_eq!(members(4000), ["eth2:u*"]);

            let network = read(&dir, "etc/config/network");
            let firewall = read(&dir, "etc/config/firewall");
            write(&dir, RECORD, "25\n");
            run(dir.path()).await.unwrap();
            assert_eq!(record(&dir), current());
            assert_eq!(read(&dir, "etc/config/network"), network);
            assert_eq!(read(&dir, "etc/config/firewall"), firewall);
        }
    }

    #[tokio::test]
    async fn adoption_marks_every_migration_applied() {
        let dir = router(None, true);
        write(&dir, "etc/config/network", PPPOE_WAN);
        assert_eq!(on_adopt(dir.path()).await.unwrap(), 0);
        assert_eq!(record(&dir), current());
        run(dir.path()).await.unwrap();
        assert_eq!(wan_ipv6(&dir), None);
    }

    #[tokio::test]
    async fn adopting_again_advances_the_kept_record() {
        let dir = router(Some("2\n"), true);
        crate::adopt::stage_package(dir.path());
        write(&dir, "etc/config/network", PPPOE_WAN);
        write(
            &dir,
            "etc/config/startwrt",
            "config install 'install'\n\toption mode 'apk'\n",
        );
        run(dir.path()).await.unwrap();
        assert_eq!(record(&dir), "2\n", "guest mode");

        let package_migrations = MIGRATIONS[2..]
            .iter()
            .filter(|m| m.applies_to(true))
            .count();
        assert_eq!(on_adopt(dir.path()).await.unwrap(), package_migrations);
        assert_eq!(record(&dir), current());
        assert_eq!(on_adopt(dir.path()).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn pre_runner_install_runs_every_migration() {
        let dir = router(None, true);
        write(&dir, "etc/config/network", PPPOE_WAN);
        write(&dir, "etc/nftables.d/12-startwrt-sni-divert.nft", "");
        write(&dir, "etc/nftables.d/user.nft", "");
        write(
            &dir,
            "etc/config/firewall",
            "config zone 'wan'\n\toption name 'wan'\n\toption input 'REJECT'\n\toption output 'ACCEPT'\n\toption forward 'REJECT'\n\tlist network 'wan'\n\tlist network 'wg_old'\n",
        );
        run(dir.path()).await.unwrap();
        assert_eq!(record(&dir), current());
        assert_eq!(wan_ipv6(&dir).as_deref(), Some("1"));
        assert!(!dir
            .path()
            .join("etc/nftables.d/12-startwrt-sni-divert.nft")
            .exists());
        assert!(dir.path().join("etc/nftables.d/user.nft").exists());
        let firewall = read(&dir, "etc/config/firewall");
        assert!(!firewall.contains("wg_old"));
        assert!(firewall.contains("list network 'wan'"));
    }

    #[tokio::test]
    async fn every_migration_is_safe_to_rerun() {
        let dir = router(None, true);
        write(&dir, "etc/config/network", PPPOE_WAN);
        write(&dir, "etc/nftables.d/12-startwrt-sni-divert.nft", "");
        write(
            &dir,
            "etc/config/firewall",
            &format!("{SHIPPED_FIREWALL_DEFAULTS}\nconfig zone 'wan'\n\toption name 'wan'\n\toption input 'REJECT'\n\toption output 'ACCEPT'\n\toption forward 'REJECT'\n\tlist network 'wan'\n\tlist network 'wg_old'\n{LEGACY_PROFILE_ZONES}"),
        );
        write(&dir, "etc/config/startwrt", LEGACY_PROFILES);
        write(&dir, "etc/config/system", SHIPPED_SYSTEM);
        write(&dir, "etc/config/dhcp", LEGACY_DHCP);
        write(&dir, "etc/config/uhttpd", LEGACY_UHTTPD);
        for migration in MIGRATIONS {
            migration.apply(dir.path()).await.unwrap();
        }
        let migrated = [
            read(&dir, "etc/config/network"),
            read(&dir, "etc/config/firewall"),
            read(&dir, "etc/config/startwrt"),
            read(&dir, "etc/config/system"),
            read(&dir, "etc/config/dhcp"),
            read(&dir, "etc/config/uhttpd"),
        ];
        for migration in MIGRATIONS {
            migration.apply(dir.path()).await.unwrap();
        }
        assert_eq!(read(&dir, "etc/config/network"), migrated[0]);
        assert_eq!(read(&dir, "etc/config/firewall"), migrated[1]);
        assert_eq!(read(&dir, "etc/config/startwrt"), migrated[2]);
        assert_eq!(read(&dir, "etc/config/system"), migrated[3]);
        assert_eq!(read(&dir, "etc/config/dhcp"), migrated[4]);
        assert_eq!(read(&dir, "etc/config/uhttpd"), migrated[5]);
        assert_eq!(wan_ipv6(&dir).as_deref(), Some("1"));
        assert!(migrated[1].contains("option dest 'vlan_guest'"));
        assert!(migrated[1].contains("option flow_offloading '1'"));
        assert!(migrated[2].contains("option lan_access 'all'"));
        assert!(migrated[2].contains("option lan_access 'same_profile'"));
        assert!(migrated[5].contains("list listen_http '127.0.0.1:8080'"));
    }

    #[tokio::test]
    async fn pending_chain_migration_replaces_old_routes_before_network_start() {
        let migration = Migration::RouteVpnChainsByParent;
        let dir = router(Some(&pending(migration)), true);
        write(
            &dir,
            "etc/config/startwrt",
            "\
config vpn_client 'wg_parent'
\toption interface 'wg_parent'
\toption label 'Parent'
\toption target 'Internet'

config vpn_client 'wg_child'
\toption interface 'wg_child'
\toption label 'Child'
\toption target 'Parent'
",
        );
        write(
            &dir,
            "etc/config/network",
            "\
config interface 'wg_parent'
\toption proto 'wireguard'
\toption private_key 'parent-key'
\tlist addresses '10.0.0.2/32'

config interface 'wg_child'
\toption proto 'wireguard'
\toption private_key 'child-key'
\toption nohostroute '1'

config route 'vcr_wg_child'
\toption interface 'wg_parent'
\toption target '192.0.2.1/32'

config route 'vcrb_wg_child'
\toption interface 'loopback'
\toption target '192.0.2.1/32'
\toption type 'unreachable'
",
        );

        run(dir.path()).await.unwrap();
        assert_eq!(record(&dir), current());
        let network = read(&dir, "etc/config/network");
        let startwrt = read(&dir, "etc/config/startwrt");
        let arena = Arena::new();
        let config = uciedit::Config::parse_str(&arena, &network).unwrap();
        let section = |name| {
            config
                .sections
                .iter()
                .find(|section| section.name().as_deref() == Some(name))
        };
        assert!(section("vcr_wg_child").is_none());
        assert!(section("vcrb_wg_child").is_none());
        assert!(section("wg_child").unwrap().lines.iter().any(|line| {
            matches!(line, uciedit::Line::Option { option, value, .. }
                if option.as_str() == "fwmark" && value.as_str() == "0x1000000")
        }));
        assert!(section("vcm_wg_parent").is_some());
        assert!(section("vcm6_out_wg_parent").is_some());

        migration.apply(dir.path()).await.unwrap();
        assert_eq!(read(&dir, "etc/config/network"), network);
        assert_eq!(read(&dir, "etc/config/startwrt"), startwrt);
    }

    #[tokio::test]
    async fn migrations_after_the_record_run_in_order() {
        let dir = router(Some("2\n"), true);
        write(&dir, "etc/config/network", PPPOE_WAN);
        write(&dir, "etc/nftables.d/12-startwrt-sni-divert.nft", "");
        run(dir.path()).await.unwrap();
        assert_eq!(record(&dir), current());
        assert_eq!(wan_ipv6(&dir).as_deref(), Some("1"));
        assert!(dir
            .path()
            .join("etc/nftables.d/12-startwrt-sni-divert.nft")
            .exists());
    }

    #[tokio::test]
    async fn current_record_leaves_luci_pppoe_on_automatic() {
        let dir = router(Some(&current()), true);
        write(&dir, "etc/config/network", PPPOE_WAN);
        let before = read(&dir, "etc/config/network");
        run(dir.path()).await.unwrap();
        run(dir.path()).await.unwrap();
        assert_eq!(read(&dir, "etc/config/network"), before);
        assert_eq!(record(&dir), current());
    }

    #[tokio::test]
    async fn failed_migration_stays_pending() {
        let dir = router(Some("2\n"), true);
        std::fs::create_dir_all(dir.path().join("etc/config/network")).unwrap();
        assert!(run(dir.path()).await.is_err());
        assert_eq!(record(&dir), "2\n");
    }

    #[tokio::test]
    async fn invalid_record_runs_nothing() {
        let dir = router(Some("two\n"), true);
        write(&dir, "etc/config/network", PPPOE_WAN);
        assert!(run(dir.path()).await.is_err());
        assert_eq!(wan_ipv6(&dir), None);
    }

    #[tokio::test]
    async fn pppoe_migration_keeps_explicit_and_non_pppoe_settings() {
        for (network, expected) in [
            (format!("{PPPOE_WAN}\toption ipv6 'auto'\n"), Some("auto")),
            (format!("{PPPOE_WAN}\toption ipv6 '0'\n"), Some("0")),
            (
                "config interface 'wan'\n\toption device 'eth1'\n\toption proto 'dhcp'\n"
                    .to_string(),
                None,
            ),
            (
                "config interface 'lan'\n\toption proto 'pppoe'\n".to_string(),
                None,
            ),
        ] {
            let dir = router(Some("2\n"), true);
            write(&dir, "etc/config/network", &network);
            run(dir.path()).await.unwrap();
            assert_eq!(wan_ipv6(&dir).as_deref(), expected, "{network}");
            assert_eq!(record(&dir), current());
        }
    }

    #[tokio::test]
    async fn wan_ranks_behind_profiles_unless_its_metric_is_set() {
        const WAN: &str = "config interface 'wan'\n\toption device 'eth1'\n\toption proto 'dhcp'\n";
        for (network, expected) in [
            (WAN.to_string(), "\toption metric '10'\n"),
            (
                format!("{WAN}\toption metric '5'\n"),
                "\toption metric '5'\n",
            ),
        ] {
            let dir = router(None, true);
            write(&dir, "etc/config/network", &network);
            rank_wan_behind_profiles(dir.path()).await.unwrap();
            rank_wan_behind_profiles(dir.path()).await.unwrap();
            assert_eq!(read(&dir, "etc/config/network"), format!("{WAN}{expected}"));
        }
    }

    #[tokio::test]
    async fn device_permissions_bind_to_a_profile() {
        let dir = router(None, true);
        write(
            &dir,
            "etc/config/network",
            "config interface 'lan'\n\toption device 'br-lan.1'\n\toption proto 'static'\n\
             \toption ipaddr '192.168.1.1'\n\toption netmask '255.255.255.0'\n\n\
             config interface 'guest'\n\toption device 'br-lan.101'\n\toption proto 'static'\n\
             \toption ipaddr '192.168.101.1'\n\toption netmask '255.255.255.0'\n",
        );
        write(&dir, "etc/config/startwrt", LEGACY_PROFILES);
        write(
            &dir,
            "etc/config/dhcp",
            "config host 'phone'\n\toption mac 'AA:BB:CC:DD:EE:01'\n\toption ip '192.168.101.20'\n\
             \toption _allow_pcp '1'\n\toption _allow_ra '1'\n\n\
             config host 'nas'\n\toption mac 'AA:BB:CC:DD:EE:02'\n\toption _allow_dns_inject '1'\n",
        );
        bind_device_permissions_to_profiles(dir.path())
            .await
            .unwrap();
        let once = read(&dir, "etc/config/dhcp");
        bind_device_permissions_to_profiles(dir.path())
            .await
            .unwrap();
        assert_eq!(read(&dir, "etc/config/dhcp"), once);
        for bound in [
            "option _allow_pcp 'guest'",
            "option _allow_ra 'guest'",
            "option _allow_dns_inject 'lan'",
        ] {
            assert!(once.contains(bound), "{once}");
        }
        assert!(!once.contains("'1'"), "{once}");
    }

    #[tokio::test]
    async fn ipv6_names_leave_the_shared_hosts_dir() {
        const ODHCPD: &str = "config odhcpd 'odhcpd'\n\toption maindhcp '0'\n";
        let moved = format!("{ODHCPD}\toption hostsdir '/tmp/odhcpd-hosts'\n");
        for (dhcp, expected) in [
            (
                format!("{ODHCPD}\toption hostsdir '/tmp/hosts'\n"),
                moved.clone(),
            ),
            (
                format!("{ODHCPD}\toption hostsdir '/tmp/hosts/'\n"),
                moved.clone(),
            ),
            (ODHCPD.to_string(), moved.clone()),
            (
                format!("{ODHCPD}\toption hostsdir '/var/odhcpd'\n"),
                format!("{ODHCPD}\toption hostsdir '/var/odhcpd'\n"),
            ),
        ] {
            let dir = router(Some(&pending(Migration::ScopeIpv6Names)), true);
            write(&dir, "etc/config/dhcp", &dhcp);
            run(dir.path()).await.unwrap();
            assert_eq!(record(&dir), current());
            assert_eq!(read(&dir, "etc/config/dhcp"), expected, "{dhcp}");
        }
    }

    #[tokio::test]
    async fn the_shipped_dhcp_config_keeps_ipv6_names_scoped() {
        let shipped = include_str!("../../firstboot_config/dhcp");
        let dir = router(None, true);
        write(&dir, "etc/config/dhcp", shipped);
        scope_ipv6_names(dir.path()).await.unwrap();
        assert_eq!(read(&dir, "etc/config/dhcp"), shipped);
    }

    #[tokio::test]
    async fn log_retention_expands_only_the_shipped_size() {
        let dir = router(None, true);
        write(&dir, "etc/config/system", SHIPPED_SYSTEM);
        expand_log_retention(dir.path()).await.unwrap();
        let system = read(&dir, "etc/config/system");
        assert!(system.contains("option log_size '32768'"), "{system}");
        assert!(system.contains("option log_buffer_size '512'"), "{system}");
        assert!(system.contains("option hostname 'router'"), "{system}");
        assert!(
            system.contains("option log_file '/etc/log/messages'"),
            "{system}"
        );

        for custom in [
            SHIPPED_SYSTEM.replace("'512'", "'2048'"),
            format!("{SHIPPED_SYSTEM}\toption log_buffer_size '128'\n"),
        ] {
            let dir = router(None, true);
            write(&dir, "etc/config/system", &custom);
            expand_log_retention(dir.path()).await.unwrap();
            assert_eq!(read(&dir, "etc/config/system"), custom);
        }
    }

    #[tokio::test]
    async fn logs_move_from_etc_into_var() {
        let dir = router(None, true);
        write(&dir, "etc/config/system", SHIPPED_SYSTEM);
        write(&dir, "etc/log/messages.old", "a\n");
        write(&dir, "etc/log/messages", "b\n");
        write(&dir, LEGACY_ACTIVITY_DB, "db");
        store_logs_under_var(dir.path()).await.unwrap();
        assert_eq!(read(&dir, "var/log/messages.old"), "a\n");
        assert_eq!(read(&dir, "var/log/messages"), "b\n");
        assert_eq!(read(&dir, "var/lib/startwrt/activity.db"), "db");
        assert!(!dir.path().join("etc/log").exists());
        assert!(!dir.path().join(LEGACY_ACTIVITY_DB).exists());
        let system = read(&dir, "etc/config/system");
        assert!(
            system.contains("option log_file '/var/log/messages'"),
            "{system}"
        );
        assert!(system.contains("option log_size '512'"), "{system}");
        assert!(system.contains("option hostname 'router'"), "{system}");

        store_logs_under_var(dir.path()).await.unwrap();
        assert_eq!(read(&dir, "var/log/messages"), "b\n");
        assert_eq!(read(&dir, "etc/config/system"), system);
    }

    #[tokio::test]
    async fn lines_logged_before_the_move_follow_the_log_already_in_var() {
        let dir = router(None, true);
        write(&dir, "etc/config/system", SHIPPED_SYSTEM);
        write(&dir, "var/log/messages", "history\n");
        write(&dir, "etc/log/messages", "boot\n");
        write(&dir, "var/lib/startwrt/activity.db", "new");
        write(&dir, LEGACY_ACTIVITY_DB, "old");
        store_logs_under_var(dir.path()).await.unwrap();
        assert_eq!(read(&dir, "var/log/messages"), "history\nboot\n");
        assert!(!dir.path().join("etc/log").exists());
        assert_eq!(read(&dir, "var/lib/startwrt/activity.db"), "new");
        assert_eq!(read(&dir, LEGACY_ACTIVITY_DB), "old");
    }

    #[tokio::test]
    async fn a_custom_log_file_stays_where_it_is() {
        let dir = router(None, true);
        let custom = SHIPPED_SYSTEM.replace("/etc/log/messages", "/mnt/usb/messages");
        write(&dir, "etc/config/system", &custom);
        store_logs_under_var(dir.path()).await.unwrap();
        assert_eq!(read(&dir, "etc/config/system"), custom);
    }

    #[tokio::test]
    async fn dhcp_pools_skip_the_foreign_server_probe() {
        let dir = router(Some("7\n"), true);
        write(&dir, "etc/config/dhcp", LEGACY_DHCP);
        run(dir.path()).await.unwrap();
        assert_eq!(record(&dir), current());
        let dhcp = read(&dir, "etc/config/dhcp");
        let section = |name: &str| {
            dhcp.split("\n\n")
                .find(|s| s.contains(&format!("config dhcp '{name}'")))
                .unwrap()
                .to_string()
        };
        assert!(section("lan").contains("option force '1'"));
        assert!(section("guest").contains("option force '1'"));
        assert!(!section("guest").contains("option force '0'"));
        assert!(!section("wan").contains("force"));
        assert!(!dhcp.split("\n\n").next().unwrap().contains("force"));
    }

    #[tokio::test]
    async fn flow_offloading_is_enabled_unless_set() {
        let offloaded = format!("{SHIPPED_FIREWALL_DEFAULTS}\toption flow_offloading '1'\n");
        let last = pending(Migration::RestoreFlowOffloading);
        for done in ["9\n", last.as_str()] {
            let dir = router(Some(done), true);
            write(&dir, "etc/config/firewall", SHIPPED_FIREWALL_DEFAULTS);
            run(dir.path()).await.unwrap();
            assert_eq!(record(&dir), current());
            assert_eq!(read(&dir, "etc/config/firewall"), offloaded);

            for kept in ["0", "yes"] {
                let chosen =
                    format!("{SHIPPED_FIREWALL_DEFAULTS}\toption flow_offloading '{kept}'\n");
                let dir = router(Some(done), true);
                write(&dir, "etc/config/firewall", &chosen);
                run(dir.path()).await.unwrap();
                assert_eq!(read(&dir, "etc/config/firewall"), chosen);
            }
        }
    }

    #[tokio::test]
    async fn flow_offloading_an_earlier_release_enabled_is_cleared() {
        let offloaded = format!("{SHIPPED_FIREWALL_DEFAULTS}\toption flow_offloading '1'\n");
        let dir = router(Some("9\n"), true);
        write(&dir, "etc/config/firewall", &offloaded);
        disable_flow_offloading(dir.path()).await.unwrap();
        assert_eq!(read(&dir, "etc/config/firewall"), SHIPPED_FIREWALL_DEFAULTS);

        for kept in ["0", "yes"] {
            let chosen = format!("{SHIPPED_FIREWALL_DEFAULTS}\toption flow_offloading '{kept}'\n");
            let dir = router(Some("9\n"), true);
            write(&dir, "etc/config/firewall", &chosen);
            disable_flow_offloading(dir.path()).await.unwrap();
            assert_eq!(read(&dir, "etc/config/firewall"), chosen);
        }
    }

    const REMOTE_ACCESS_FIREWALL: &str = "\
config zone 'wan'
\toption name 'wan'
\toption input 'REJECT'

config rule 'startwrt_remote_22_ipv4_10'
\toption name 'startwrt_remote_22_ipv4_10'
\toption src 'wan'
\toption src_ip '10.0.0.0/8'
\toption dest_port '22'
\tlist proto 'tcp'
\toption target 'ACCEPT'
\toption family 'ipv4'

config rule 'wg_server'
\toption name 'wg_server'
\toption src 'wan'
\toption dest_port '51820'
\tlist proto 'udp'
\toption target 'ACCEPT'
";

    fn preferences(remote_access: Option<&str>) -> String {
        let mut prefs =
            "config preferences 'preferences'\n\toption language 'de_DE'\n\toption theme 'dark'\n"
                .to_string();
        if let Some(mode) = remote_access {
            prefs.push_str(&format!("\toption remote_access '{mode}'\n"));
        }
        prefs
    }

    #[tokio::test]
    async fn remote_access_on_the_old_default_is_turned_off() {
        for (stored, expected) in [
            (preferences(Some("default")), preferences(Some("never"))),
            (preferences(None), preferences(None)),
            (String::new(), String::new()),
        ] {
            let dir = router(Some(&pending(Migration::TurnOffRemoteAccess)), true);
            write(&dir, "etc/config/startwrt", &stored);
            write(&dir, "etc/config/firewall", REMOTE_ACCESS_FIREWALL);
            run(dir.path()).await.unwrap();
            assert_eq!(record(&dir), current());

            let startwrt = read(&dir, "etc/config/startwrt");
            assert_eq!(startwrt, expected);
            let arena = Arena::new();
            let parsed = uciedit::Config::parse_str(&arena, &startwrt).unwrap();
            let prefs = crate::system::preferences(&parsed).unwrap();
            assert_eq!(prefs.remote_access, "never");

            let firewall = read(&dir, "etc/config/firewall");
            assert!(!firewall.contains("startwrt_remote_"), "{firewall}");
            assert!(firewall.contains("config rule 'wg_server'"), "{firewall}");
            assert!(firewall.contains("config zone 'wan'"), "{firewall}");
        }
    }

    #[tokio::test]
    async fn remote_access_chosen_by_the_owner_stays() {
        for mode in ["never", "behind-nat", "always"] {
            let dir = router(Some(&pending(Migration::TurnOffRemoteAccess)), true);
            write(&dir, "etc/config/startwrt", &preferences(Some(mode)));
            write(&dir, "etc/config/firewall", REMOTE_ACCESS_FIREWALL);
            run(dir.path()).await.unwrap();
            assert_eq!(read(&dir, "etc/config/startwrt"), preferences(Some(mode)));
            assert_eq!(read(&dir, "etc/config/firewall"), REMOTE_ACCESS_FIREWALL);
        }
    }

    #[tokio::test]
    async fn reserved_names_leave_the_shared_hosts_file() {
        let dir = router(Some("9\n"), true);
        write(&dir, "etc/config/dhcp", LEGACY_DHCP);
        run(dir.path()).await.unwrap();
        assert_eq!(record(&dir), current());
        let dhcp = read(&dir, "etc/config/dhcp");
        let host = dhcp
            .split("\n\n")
            .find(|s| s.contains("config host"))
            .unwrap();
        assert!(!host.contains("option dns"));
        assert!(host.contains("option name 'nas'"));
        assert!(host.contains("option ip '192.168.1.50'"));
    }

    #[tokio::test]
    async fn luci_listens_on_loopback_unless_changed() {
        let dir = router(Some("13\n"), true);
        write(&dir, "etc/config/uhttpd", LEGACY_UHTTPD);
        run(dir.path()).await.unwrap();
        assert_eq!(record(&dir), current());
        let uhttpd = read(&dir, "etc/config/uhttpd");
        assert!(
            uhttpd.contains("list listen_http '127.0.0.1:8080'"),
            "{uhttpd}"
        );
        assert!(!uhttpd.contains("0.0.0.0:8080"), "{uhttpd}");
        assert!(!uhttpd.contains("[::]:8080"), "{uhttpd}");
        assert!(uhttpd.contains("option home '/www'"), "{uhttpd}");
        assert!(uhttpd.contains("option days '397'"), "{uhttpd}");

        let custom = LEGACY_UHTTPD.replace("[::]:8080", "[::]:8443");
        let dir = router(Some("13\n"), true);
        write(&dir, "etc/config/uhttpd", &custom);
        run(dir.path()).await.unwrap();
        assert_eq!(read(&dir, "etc/config/uhttpd"), custom);
    }

    #[tokio::test]
    async fn restored_backup_without_record_migrates_on_next_boot() {
        let dir = router(Some(&current()), true);
        forget_unless_restored(
            dir.path(),
            "etc/config/network\netc/ssl/certs/startwrt-ca.pem\n",
        )
        .await
        .unwrap();
        assert!(!dir.path().join(RECORD).exists());

        write(&dir, RECORD, "1\n");
        forget_unless_restored(dir.path(), "etc/config/network\netc/startwrt/migrations\n")
            .await
            .unwrap();
        assert_eq!(record(&dir), "1\n");
    }

    /// A root as earlier releases issued it, its authority key identifier
    /// naming only the issuer and serial.
    fn issuer_only_root(key: &PKey<openssl::pkey::Private>) -> X509 {
        use openssl::asn1::Asn1Time;
        use openssl::bn::BigNum;
        use openssl::conf::{Conf, ConfMethod};
        use openssl::hash::MessageDigest;
        use openssl::x509::extension::{
            AuthorityKeyIdentifier, BasicConstraints, SubjectKeyIdentifier,
        };
        use openssl::x509::{X509Builder, X509NameBuilder};

        let mut name = X509NameBuilder::new().unwrap();
        name.append_entry_by_text("CN", "StartWRT Local Root CA 0123abcd")
            .unwrap();
        let name = name.build();
        let mut builder = X509Builder::new().unwrap();
        builder.set_version(2).unwrap();
        builder
            .set_not_before(&Asn1Time::days_from_now(0).unwrap())
            .unwrap();
        builder
            .set_not_after(&Asn1Time::days_from_now(3640).unwrap())
            .unwrap();
        builder
            .set_serial_number(&BigNum::from_u32(1).unwrap().to_asn1_integer().unwrap())
            .unwrap();
        builder.set_subject_name(&name).unwrap();
        builder.set_issuer_name(&name).unwrap();
        builder.set_pubkey(key).unwrap();
        let cfg = Conf::new(ConfMethod::default()).unwrap();
        let ctx = builder.x509v3_context(None, Some(&cfg));
        let ski = SubjectKeyIdentifier::new().build(&ctx).unwrap();
        let aki = AuthorityKeyIdentifier::new()
            .keyid(false)
            .issuer(true)
            .build(&ctx)
            .unwrap();
        builder.append_extension(ski).unwrap();
        builder.append_extension(aki).unwrap();
        builder
            .append_extension(BasicConstraints::new().critical().ca().build().unwrap())
            .unwrap();
        builder.sign(key, MessageDigest::sha256()).unwrap();
        builder.build()
    }

    fn ca_file(dir: &tempfile::TempDir, path: PathBuf) -> PathBuf {
        under(dir.path(), &path)
    }

    fn write_ca(dir: &tempfile::TempDir, root: &X509, key: &PKey<openssl::pkey::Private>) {
        let write = |path: PathBuf, content: &[u8]| {
            let path = ca_file(dir, path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        };
        write(crate::ssl::ca_cert_path(), &root.to_pem().unwrap());
        write(
            crate::ssl::ca_key_path(),
            &key.private_key_to_pem_pkcs8().unwrap(),
        );
        write(crate::ssl::int_cert_path(), b"intermediate");
        write(crate::ssl::int_key_path(), b"intermediate key");
    }

    fn read_root(dir: &tempfile::TempDir) -> X509 {
        X509::from_pem(&std::fs::read(ca_file(dir, crate::ssl::ca_cert_path())).unwrap()).unwrap()
    }

    fn has_intermediate(dir: &tempfile::TempDir) -> [bool; 2] {
        [crate::ssl::int_cert_path(), crate::ssl::int_key_path()].map(|p| ca_file(dir, p).exists())
    }

    #[tokio::test]
    async fn issuer_only_root_is_reissued_under_its_key() {
        use std::os::unix::fs::PermissionsExt;

        let key = startos::net::ssl::gen_nistp256().unwrap();
        let old = issuer_only_root(&key);
        assert!(old.authority_key_id().is_none());
        let pending = MIGRATIONS
            .iter()
            .position(|m| matches!(m, Migration::ReissueRootCa))
            .unwrap();
        let dir = router(Some(&format!("{pending}\n")), false);
        write_ca(&dir, &old, &key);
        let key_pem = std::fs::read(ca_file(&dir, crate::ssl::ca_key_path())).unwrap();

        run(dir.path()).await.unwrap();
        assert_eq!(record(&dir), current());

        let root = read_root(&dir);
        assert!(root.public_key().unwrap().public_eq(&key));
        assert!(root.verify(&key).unwrap());
        assert_eq!(
            root.subject_name().to_der().unwrap(),
            old.subject_name().to_der().unwrap()
        );
        assert_eq!(root.not_before(), old.not_before());
        assert_eq!(root.not_after(), old.not_after());
        assert_ne!(
            root.serial_number().to_bn().unwrap(),
            old.serial_number().to_bn().unwrap()
        );
        assert_eq!(
            root.authority_key_id().unwrap().as_slice(),
            root.subject_key_id().unwrap().as_slice()
        );
        assert!(root.authority_issuer().is_none());
        assert_eq!(has_intermediate(&dir), [false, false]);
        assert_eq!(
            std::fs::read(ca_file(&dir, crate::ssl::ca_key_path())).unwrap(),
            key_pem
        );
        let mode = std::fs::metadata(ca_file(&dir, crate::ssl::ca_cert_path()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o644);

        let reissued = root.to_der().unwrap();
        Migration::ReissueRootCa.apply(dir.path()).await.unwrap();
        assert_eq!(read_root(&dir).to_der().unwrap(), reissued);
    }

    #[tokio::test]
    async fn replay_reissues_a_root_whose_intermediate_is_gone() {
        let key = startos::net::ssl::gen_nistp256().unwrap();
        let dir = router(Some(&current()), false);
        write_ca(&dir, &issuer_only_root(&key), &key);
        for path in [crate::ssl::int_cert_path(), crate::ssl::int_key_path()] {
            std::fs::remove_file(ca_file(&dir, path)).unwrap();
        }
        Migration::ReissueRootCa.apply(dir.path()).await.unwrap();
        assert!(read_root(&dir).authority_key_id().is_some());
    }

    #[tokio::test]
    async fn conforming_and_unreadable_roots_keep_their_intermediate() {
        let key = startos::net::ssl::gen_nistp256().unwrap();
        let root = startos::net::ssl::make_root_cert(
            &key,
            &crate::ssl::startwrt_branding("0123abcd"),
            std::time::SystemTime::now(),
        )
        .unwrap();
        let dir = router(Some(&current()), false);
        write_ca(&dir, &root, &key);
        Migration::ReissueRootCa.apply(dir.path()).await.unwrap();
        assert_eq!(read_root(&dir).to_der().unwrap(), root.to_der().unwrap());
        assert_eq!(has_intermediate(&dir), [true, true]);

        let dir = router(Some(&current()), false);
        write_ca(&dir, &issuer_only_root(&key), &key);
        std::fs::write(ca_file(&dir, crate::ssl::ca_key_path()), "unreadable").unwrap();
        Migration::ReissueRootCa.apply(dir.path()).await.unwrap();
        assert!(read_root(&dir).authority_key_id().is_none());
        assert_eq!(has_intermediate(&dir), [true, true]);
    }
}
