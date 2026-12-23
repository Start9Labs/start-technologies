//! Hands a package install's router to StartWRT; [`assert`] holds the requirements.

pub mod assert;
mod effects;
mod includes;
mod leases;

use std::io::IsTerminal;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use rpc_toolkit::{from_fn_async, from_fn_async_local, HandlerExt, ParentHandler};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uciedit::{Arena, TypedSection};

use crate::prelude::*;
use crate::utils::DeserializeStdin;
use crate::CtrlContext;

pub const STATE_DIR: &str = "/etc/startwrt";

const STARTWRT_CONFIG: &str = "startwrt";
const INSTALL_SECTION: &str = "install";

/// Snapshot of `/etc/config` before StartWRT's first change.
const STOCK_CONFIG_DIR: &str = "stock-config";
/// Lists which saved files existed, for a complete revert.
const STOCK_MANIFEST: &str = ".manifest";
/// Present once a full adopt has run; the package's removal then keeps the snapshot.
const STOCK_ADOPTED: &str = ".adopted";
/// Mirrors `dependency_configs` in the package's `files/packages.sh`.
const DEPENDENCY_CONFIGS: &[&str] = &["nlbwmon", "ddns", "smartdns"];
/// What a revert restores.
const SAVED: &[&str] = &[
    "network", "dhcp", "firewall", "uhttpd", "luci", "nlbwmon", "upnpd", "ddns", "wireless",
];

/// Stamped by the package's preinst; a firmware image carries no stamp.
pub const MODE_APK: &str = "apk";

/// The area a missing root password is reported under.
pub const PASSWORD_AREA: &str = "password";
const SMARTDNS_AREA: &str = "smartdns";
/// The SmartDNS configuration adoption replaced; the package's removal puts it back.
const STOCK_SMARTDNS_CONF: &str = "smartdns.conf";
const ADOPT_LOCK_PATH: &str = "/var/lock/startwrt-adopt.lock";
/// Present from an apply's writes until its reloads finish; a reboot clears it.
/// Names the widest scope still owed.
const RELOAD_PENDING_PATH: &str = "/var/run/startwrt-adopt.reload";
/// The services the package's commit hook disabled, in `startwrt.install`.
const HELD_OPTION: &str = "held";

/// StartWRT's SmartDNS service; the stock name is smartdns's own.
pub const OWNED_SMARTDNS_INIT: &str = "/etc/init.d/startwrt-smartdns";

const LAN_IP6ASSIGN: &str = "60";
/// Survives reboot and sysupgrade; nlbwmon's default is on tmpfs.
const NLBWMON_DATA_DIR: &str = "/etc/nlbwmon/data";

/// Install state, kept in UCI to survive a stock sysupgrade.
#[derive(Debug, Default, TypedSection)]
#[uci(ty = "install")]
pub struct UciInstall {
    /// `apk`, or empty when unstamped.
    #[uci(default)]
    pub mode: String,
    #[uci(default)]
    pub adopted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct AdoptChange {
    pub file: String,
    pub what: String,
}
rpc_toolkit::reflect_ts!(AdoptChange);

/// A requirement the router's configuration contradicts. Without a remedy it blocks adoption.
#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct Conflict {
    pub file: String,
    pub found: String,
    pub requirement: String,
    pub remedy: Option<String>,
}
rpc_toolkit::reflect_ts!(Conflict);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Full,
    /// Only the LuCI port move (`startwrt-cli prepare`).
    Guest,
}

#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub dry_run: bool,
    /// The user's confirmation; never defaulted on.
    pub resolve: bool,
    pub scope: Scope,
    /// The preflight the user confirmed; a different plan cannot apply UCI edits.
    pub plan: Option<PlanId>,
}

impl Options {
    /// Resolves while previewing, so no conflict hides the ones behind it.
    pub const PREVIEW: Options = Options {
        dry_run: true,
        resolve: true,
        scope: Scope::Full,
        plan: None,
    };
}

pub type PlanId = [u8; 32];

/// Consent binds to the configuration read by preflight, not just its display text.
fn plan_id(mut inputs: Sha256, report: &AdoptReport, smartdns: Option<&str>) -> PlanId {
    let summary = serde_json::to_vec(&(
        smartdns,
        report.current_lan,
        report.lan,
        &report.changes,
        &report.warnings,
        &report.conflicts,
    ))
    .expect("adopt preflight serializes");
    inputs.update(summary);
    inputs.finalize().into()
}

fn plan_changed() -> Error {
    Error::new(
        eyre!(
            "the router's configuration changed since the changes were reviewed; review \
             them again, then confirm"
        ),
        ErrorKind::InvalidRequest,
    )
}

fn plan_hex(plan: &PlanId) -> String {
    plan.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn parse_plan(hex: &str) -> Option<PlanId> {
    let mut plan = [0; 32];
    if hex.len() != plan.len() * 2 || !hex.is_ascii() {
        return None;
    }
    for (byte, pair) in plan.iter_mut().zip(hex.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(plan)
}

/// Set at boot for an unadopted package install; cleared by [`apply`].
static GUEST: AtomicBool = AtomicBool::new(false);

pub(crate) fn guest_flag() -> &'static AtomicBool {
    &GUEST
}

pub fn is_guest() -> bool {
    GUEST.load(Ordering::Relaxed)
}

pub fn set_guest(guest: bool) {
    GUEST.store(guest, Ordering::Relaxed);
}

/// RPC methods served in guest mode.
pub fn guest_allows(method: &str) -> bool {
    method.starts_with("auth.")
        || matches!(
            method,
            "setup.status"
                | "adopt.status"
                | "adopt.apply"
                | "system.info"
                | "system.get-timezones"
        )
}

/// Every other Host is proxied to LuCI in guest mode.
pub const GUEST_HOST: &str = crate::ssl::ROUTER_HOSTNAME;

#[derive(Debug, Default, Clone, Copy)]
pub struct ReloadSet {
    pub network: bool,
    pub dnsmasq: bool,
    pub odhcpd: bool,
    pub firewall: bool,
    pub uhttpd: bool,
    pub miniupnpd: bool,
}

impl ReloadSet {
    /// Every service the scope's assertions reload.
    fn all(scope: Scope) -> Self {
        match scope {
            Scope::Full => ReloadSet {
                network: true,
                dnsmasq: true,
                odhcpd: true,
                firewall: true,
                uhttpd: true,
                miniupnpd: true,
            },
            Scope::Guest => ReloadSet {
                uhttpd: true,
                ..Default::default()
            },
        }
    }

    fn union(self, other: Self) -> Self {
        ReloadSet {
            network: self.network || other.network,
            dnsmasq: self.dnsmasq || other.dnsmasq,
            odhcpd: self.odhcpd || other.odhcpd,
            firewall: self.firewall || other.firewall,
            uhttpd: self.uhttpd || other.uhttpd,
            miniupnpd: self.miniupnpd || other.miniupnpd,
        }
    }
}

impl Scope {
    fn marker(self) -> &'static [u8] {
        match self {
            Scope::Full => b"full",
            Scope::Guest => b"guest",
        }
    }
}

/// The scope an interrupted apply left unreloaded. A marker without a scope is `Full`.
async fn pending_scope(marker: &Path) -> Option<Scope> {
    let bytes = tokio::fs::read(marker).await.ok()?;
    Some(match bytes.as_slice() {
        b"guest" => Scope::Guest,
        _ => Scope::Full,
    })
}

/// Marks writes whose reloads have not run; returns the reloads an earlier
/// interrupted apply owes within this scope.
async fn begin_writes(marker: &Path, scope: Scope) -> Result<ReloadSet, Error> {
    let pending = pending_scope(marker).await;
    let widest = match pending {
        Some(Scope::Full) => Scope::Full,
        _ => scope,
    };
    tokio::fs::write(marker, widest.marker())
        .await
        .with_kind(ErrorKind::Filesystem)?;
    Ok(match pending {
        Some(_) => ReloadSet::all(scope),
        None => ReloadSet::default(),
    })
}

/// A guest apply leaves a full apply's reloads owed.
async fn end_writes(marker: &Path, scope: Scope) {
    if scope == Scope::Guest && pending_scope(marker).await == Some(Scope::Full) {
        return;
    }
    let _ = tokio::fs::remove_file(marker).await;
}

#[derive(Debug, Default)]
pub struct AdoptReport {
    pub first_adopt: bool,
    /// `None` when `lan` is missing or has no address.
    pub current_lan: Option<Ipv4Addr>,
    /// Differs from `current_lan` only when a remedy readdresses.
    pub lan: Option<Ipv4Addr>,
    pub changes: Vec<AdoptChange>,
    pub warnings: Vec<String>,
    pub conflicts: Vec<Conflict>,
    pub reload: ReloadSet,
    plan: PlanId,
    lan_leases: Option<leases::LanLeaseSource>,
}

impl AdoptReport {
    fn note(&mut self, file: &'static str, what: impl Into<String>) {
        self.changes.push(AdoptChange {
            file: file.into(),
            what: what.into(),
        });
    }

    fn warn(&mut self, message: String) {
        self.warnings.push(message);
    }

    fn conflict(
        &mut self,
        file: &'static str,
        found: String,
        requirement: &str,
        remedy: Option<String>,
    ) {
        self.conflicts.push(Conflict {
            file: file.into(),
            found,
            requirement: requirement.into(),
            remedy,
        });
    }

    pub fn blockers(&self) -> impl Iterator<Item = &Conflict> {
        self.conflicts.iter().filter(|c| c.remedy.is_none())
    }

    /// Untouched files must leave the write set; `write_all` would create or touch them.
    fn touched(&self, file: &str) -> bool {
        self.changes.iter().any(|c| c.file == file)
    }
}

/// Anything unreadable reads as unstamped and not adopted.
pub async fn read_install(uci_root: &Path) -> Result<UciInstall, Error> {
    let Ok(bytes) = uciedit::read_all(uci_root, &[STARTWRT_CONFIG]).await else {
        return Ok(UciInstall::default());
    };
    let arena = Arena::new();
    let Ok(cfgs) = bytes.parse(&arena) else {
        return Ok(UciInstall::default());
    };
    read_install_config(&cfgs[STARTWRT_CONFIG])
}

fn read_install_config(config: &uciedit::Config<'_>) -> Result<UciInstall, Error> {
    let mut install = UciInstall::default();
    config.try_each(|name, i: UciInstall| {
        if name == Some(INSTALL_SECTION) {
            install = i;
        }
        Ok::<_, Error>(())
    })?;
    Ok(install)
}

/// A package install under this filesystem root the user has not adopted, stamped or not.
pub async fn awaits_adoption(root: &Path) -> Result<bool, Error> {
    Ok(package_install_under(root) && !read_install(&root.join("etc/config")).await?.adopted)
}

/// apk's record of the installed package's files.
const PACKAGE_FILES: &str = "lib/apk/packages/startwrt.list";
const IMAGE_SERIAL_CONSOLE: &str = "rom/usr/sbin/startwrt-serial";

/// A Start9 firmware image: the only install a registry update, setup mode
/// or an eMMC flash may touch. Every firmware layout bakes the serial setup
/// console into the read-only rootfs; a stock sideload has none.
pub fn is_image_install() -> bool {
    image_install_under(Path::new("/"))
}

fn image_install_under(root: &Path) -> bool {
    root.join(IMAGE_SERIAL_CONSOLE).is_file()
}

/// apk lists the package on a router that is no firmware image.
pub fn is_package_install() -> bool {
    package_install_under(Path::new("/"))
}

pub(crate) fn package_install_under(root: &Path) -> bool {
    !image_install_under(root) && root.join(PACKAGE_FILES).exists()
}

#[cfg(test)]
pub(crate) fn stage_image(root: &Path) {
    stage(root, &[("rom/usr/sbin/startwrt-serial", "#!/bin/sh\n")]);
}

#[cfg(test)]
pub(crate) fn stage_package(root: &Path) {
    stage(root, &[(PACKAGE_FILES, "/usr/bin/startwrt\n")]);
}

#[cfg(test)]
fn stage(root: &Path, files: &[(&str, &str)]) {
    for (path, contents) in files {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }
}

/// Sets `mode` when unset and `adopted` when adopting; the section's other options stay.
async fn write_install(uci_root: &Path, adopted: bool, mode_if_unset: &str) -> Result<(), Error> {
    let mut retries = 4;
    loop {
        let bytes = uciedit::read_all(uci_root, &[STARTWRT_CONFIG]).await?;
        let frozen = {
            let arena = Arena::new();
            let mut cfgs = bytes.parse(&arena)?;
            let config = &mut cfgs[STARTWRT_CONFIG];
            match config
                .sections
                .iter_mut()
                .find(|s| s.name().as_deref() == Some(INSTALL_SECTION))
            {
                Some(section) => {
                    if section.option("mode").unwrap_or_default().is_empty() {
                        section.set_option("mode", mode_if_unset);
                    }
                    if adopted {
                        section.set_option("adopted", "1");
                        // Adoption starts every held service.
                        section.remove_option(HELD_OPTION);
                    }
                }
                None => {
                    let install = UciInstall {
                        mode: mode_if_unset.to_string(),
                        adopted,
                    };
                    config.append(&install, Some(INSTALL_SECTION))?;
                }
            }
            cfgs.freeze()
        };
        match uciedit::write_all(uci_root, frozen).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => return Err(err.into()),
            Ok(()) => return Ok(()),
        }
    }
}

/// This router's stock-config snapshot, held while a configuration restore
/// overwrites `/etc`. `None` holds the absence of one.
pub struct HeldSnapshot(Option<Vec<(std::ffi::OsString, Vec<u8>, std::fs::Permissions)>>);

pub async fn hold_snapshot(state_dir: &Path) -> Result<HeldSnapshot, Error> {
    let dir = state_dir.join(STOCK_CONFIG_DIR);
    let mut entries = match tokio::fs::read_dir(&dir).await {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HeldSnapshot(None)),
        entries => entries?,
    };
    let mut files = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        let permissions = tokio::fs::metadata(&path).await?.permissions();
        files.push((
            entry.file_name(),
            tokio::fs::read(&path).await?,
            permissions,
        ));
    }
    Ok(HeldSnapshot(Some(files)))
}

impl HeldSnapshot {
    /// Replaces whatever snapshot the restore brought.
    pub async fn put_back(self, state_dir: &Path) -> Result<(), Error> {
        let dir = state_dir.join(STOCK_CONFIG_DIR);
        match tokio::fs::remove_dir_all(&dir).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => (),
        }
        let Some(files) = self.0 else {
            return Ok(());
        };
        tokio::fs::create_dir_all(&dir).await?;
        for (name, bytes, permissions) in files {
            let path = dir.join(name);
            tokio::fs::write(&path, bytes).await?;
            tokio::fs::set_permissions(&path, permissions).await?;
        }
        Ok(())
    }
}

/// Replaces the record a configuration restore brought with this router's own.
pub async fn keep_install(uci_root: &Path, install: &UciInstall) -> Result<(), Error> {
    let unstamped = install.mode.is_empty() && !install.adopted;
    let mut retries = 4;
    loop {
        let bytes = uciedit::read_all(uci_root, &[STARTWRT_CONFIG]).await?;
        let frozen = {
            let arena = Arena::new();
            let mut cfgs = bytes.parse(&arena)?;
            let sections = &mut cfgs[STARTWRT_CONFIG].sections;
            let restored = sections.len();
            sections.retain(|s| s.name().as_deref() != Some(INSTALL_SECTION));
            if unstamped && sections.len() == restored {
                return Ok(());
            }
            if !unstamped {
                cfgs[STARTWRT_CONFIG].append(install, Some(INSTALL_SECTION))?;
            }
            cfgs.freeze()
        };
        match uciedit::write_all(uci_root, frozen).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => retries -= 1,
            Err(err) => return Err(err.into()),
            Ok(()) => return Ok(()),
        }
    }
}

/// Saves the files the manifest does not list; a listed file stays as saved.
/// The package's removal unlists the ones it puts back.
async fn save_stock_configs(uci_root: &Path, state_dir: &Path) -> Result<(), Error> {
    let dir = state_dir.join(STOCK_CONFIG_DIR);
    let manifest_path = dir.join(STOCK_MANIFEST);
    let mut manifest = tokio::fs::read_to_string(&manifest_path)
        .await
        .unwrap_or_default();
    let listed: Vec<String> = manifest
        .lines()
        .filter_map(|line| line.split(' ').next())
        .map(str::to_owned)
        .collect();
    let unlisted = |name: &str| !listed.iter().any(|l| l == name);
    if !SAVED.iter().copied().any(unlisted) && !unlisted(STARTWRT_CONFIG) {
        return Ok(());
    }
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| Error::new(eyre!("adopt: creating {dir:?}: {e}"), ErrorKind::Filesystem))?;

    for name in SAVED.iter().copied().filter(|name| unlisted(name)) {
        let src = uci_root.join(name);
        if !src.exists() {
            manifest.push_str(&format!("{name} absent\n"));
            continue;
        }
        tokio::fs::copy(&src, dir.join(name)).await.map_err(|e| {
            Error::new(
                eyre!("adopt: saving stock '{name}': {e}"),
                ErrorKind::Filesystem,
            )
        })?;
        manifest.push_str(&format!("{name} present\n"));
    }
    // The package's preinst creates it.
    if unlisted(STARTWRT_CONFIG) {
        manifest.push_str(&format!("{STARTWRT_CONFIG} absent\n"));
    }
    tokio::fs::write(&manifest_path, manifest.as_bytes())
        .await
        .map_err(|e| {
            Error::new(
                eyre!("adopt: writing {manifest_path:?}: {e}"),
                ErrorKind::Filesystem,
            )
        })?;
    Ok(())
}

#[cfg(test)]
async fn adopt_configs(
    uci_root: &Path,
    state_dir: &Path,
    opts: Options,
) -> Result<AdoptReport, Error> {
    configure(uci_root, state_dir, opts, &[], None, &|_| ()).await
}

/// Refusing a preflight leaves the service reload marker untouched. `finish`
/// adds what the preview shows beyond the configuration edits.
async fn configure(
    uci_root: &Path,
    state_dir: &Path,
    opts: Options,
    wan_v4: &[Ipv4Addr],
    mut reload_marker: Option<&Path>,
    finish: &(dyn Fn(&mut AdoptReport) + Sync),
) -> Result<AdoptReport, Error> {
    let smartdns_conf = smartdns_conf_beside(uci_root);
    let written_past = state_dir
        .join(STOCK_CONFIG_DIR)
        .join(STOCK_ADOPTED)
        .exists();

    let mut retries = 4;
    let mut owed = ReloadSet::default();
    let mut report = loop {
        let bytes = uciedit::read_all(uci_root, assert::ASSERTED).await?;
        let inputs = Sha256::new_with_prefix(
            serde_json::to_vec(&bytes.contents().collect::<Vec<_>>())
                .expect("UCI snapshot serializes"),
        );
        let (mut report, frozen) = {
            let arena = Arena::new();
            let mut cfgs = bytes.parse(&arena)?;
            let mut report = AdoptReport {
                first_adopt: !read_install_config(&cfgs[STARTWRT_CONFIG])?.adopted,
                ..Default::default()
            };
            match opts.scope {
                Scope::Full => assert::assert_all(
                    &mut cfgs,
                    &arena,
                    report.first_adopt,
                    opts.resolve,
                    wan_v4,
                    &mut report,
                )?,
                Scope::Guest => assert::assert_luci_proxy(&mut cfgs, &mut report),
            }
            for name in assert::ASSERTED {
                if !report.touched(name) {
                    cfgs.remove(name);
                }
            }
            (report, cfgs.freeze())
        };
        let own_smartdns_conf = if opts.scope == Scope::Full && report.first_adopt {
            // The daemon blocks the LAN behind setup until root has a password.
            if !crate::captive::admin_password_set_at(&shadow_beside(uci_root))? {
                report.conflict(
                    PASSWORD_AREA,
                    "the root account has no password".into(),
                    "a root password, which is also StartWRT's login",
                    None,
                );
            }
            startos::util::io::maybe_read_file_to_string(&smartdns_conf)
                .await?
                .filter(|conf| !crate::dns::is_generated(conf))
        } else {
            None
        };
        if own_smartdns_conf.is_some() {
            report.conflict(
                SMARTDNS_AREA,
                format!(
                    "{} holds a SmartDNS configuration of your own",
                    crate::dns::SMARTDNS_CONF_PATH
                ),
                "that file for the SmartDNS configuration it generates",
                Some(
                    "save your file with the stock-config snapshot and write StartWRT's in \
                     its place; removing the package puts yours back"
                        .into(),
                ),
            );
        }
        finish(&mut report);
        report.plan = plan_id(inputs, &report, own_smartdns_conf.as_deref());
        if opts.dry_run {
            return Ok(report);
        }
        if let Some(refusal) = refusal(&report, opts.resolve) {
            return Err(Error::new(eyre!("{refusal}"), ErrorKind::InvalidRequest));
        }
        if opts.plan.is_some_and(|plan| plan != report.plan) {
            return Err(plan_changed());
        }
        if report.first_adopt {
            save_stock_configs(uci_root, state_dir).await?;
            if opts.scope == Scope::Full && !written_past {
                refresh_stock_configs(uci_root, state_dir).await?;
            }
        }
        if let Some(contents) = own_smartdns_conf {
            let saved = state_dir.join(STOCK_CONFIG_DIR).join(STOCK_SMARTDNS_CONF);
            tokio::fs::copy(&smartdns_conf, &saved).await.map_err(|e| {
                Error::new(eyre!("adopt: saving {saved:?}: {e}"), ErrorKind::Filesystem)
            })?;
            if tokio::fs::read_to_string(&saved).await? != contents {
                return Err(plan_changed());
            }
        }
        if let Some(marker) = reload_marker.take() {
            owed = begin_writes(marker, opts.scope).await?;
        }
        // A partial write must not be mistaken for stock.
        if opts.scope == Scope::Full {
            mark_snapshot_adopted(state_dir).await?;
        }
        match uciedit::write_all(uci_root, frozen).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => retries -= 1,
            Err(err) => return Err(err.into()),
            Ok(()) => break report,
        }
    };

    if opts.scope == Scope::Guest {
        write_install(uci_root, false, MODE_APK).await?;
    }
    report.reload = report.reload.union(owed);
    Ok(report)
}

/// `/etc/smartdns/smartdns.conf` for `/etc/config`.
fn smartdns_conf_beside(uci_root: &Path) -> std::path::PathBuf {
    uci_root.with_file_name("smartdns").join("smartdns.conf")
}

/// `/etc/shadow` for `/etc/config`.
fn shadow_beside(uci_root: &Path) -> std::path::PathBuf {
    uci_root.with_file_name("shadow")
}

/// The opt-in, written once everything a first adopt runs has run.
pub async fn record_adopted(uci_root: &Path) -> Result<(), Error> {
    write_install(uci_root, true, MODE_APK).await
}

/// Brings the install-time snapshot up to the configuration being adopted.
/// `prepare` already changed uhttpd and luci.
async fn refresh_stock_configs(uci_root: &Path, state_dir: &Path) -> Result<(), Error> {
    let dir = state_dir.join(STOCK_CONFIG_DIR);
    let manifest_path = dir.join(STOCK_MANIFEST);
    let manifest = tokio::fs::read_to_string(&manifest_path)
        .await
        .unwrap_or_default();
    let mut refreshed = String::new();
    for line in manifest.lines() {
        let saved = match line.split_once(' ') {
            Some((name, state)) if SAVED.contains(&name) && !matches!(name, "uhttpd" | "luci") => {
                Some((name, state))
            }
            _ => None,
        };
        let src = saved.map(|(name, _)| uci_root.join(name));
        match (saved, src) {
            // The package's commit hook owns a dependency's config.
            (Some((name, state)), Some(src))
                if src.exists() && (state == "present" || !DEPENDENCY_CONFIGS.contains(&name)) =>
            {
                tokio::fs::copy(&src, dir.join(name)).await.map_err(|e| {
                    Error::new(
                        eyre!("adopt: saving stock '{name}': {e}"),
                        ErrorKind::Filesystem,
                    )
                })?;
                refreshed.push_str(&format!("{name} present\n"));
            }
            _ => refreshed.push_str(&format!("{line}\n")),
        }
    }
    tokio::fs::write(&manifest_path, refreshed)
        .await
        .map_err(|e| {
            Error::new(
                eyre!("adopt: writing {manifest_path:?}: {e}"),
                ErrorKind::Filesystem,
            )
        })
}

async fn mark_snapshot_adopted(state_dir: &Path) -> Result<(), Error> {
    let dir = state_dir.join(STOCK_CONFIG_DIR);
    if !dir.exists() {
        return Ok(());
    }
    let marker = dir.join(STOCK_ADOPTED);
    tokio::fs::write(&marker, b"").await.map_err(|e| {
        Error::new(
            eyre!("adopt: writing {marker:?}: {e}"),
            ErrorKind::Filesystem,
        )
    })
}

/// The unconfirmed or unresolvable conflicts; `None` when a write may proceed.
fn refusal(report: &AdoptReport, resolve: bool) -> Option<String> {
    let unresolved: Vec<&Conflict> = report
        .conflicts
        .iter()
        .filter(|c| c.remedy.is_none() || !resolve)
        .collect();
    if unresolved.is_empty() {
        return None;
    }
    let mut msg = String::from("this router's configuration conflicts with what StartWRT needs:");
    for c in &unresolved {
        msg.push_str(&format!(
            "\n  {}: {} — needs {}",
            c.file, c.found, c.requirement
        ));
        match &c.remedy {
            Some(r) => msg.push_str(&format!(" (confirming would {r})")),
            None if c.file == PASSWORD_AREA => (),
            None => msg.push_str(" (no automatic fix — change the router's configuration)"),
        }
    }
    Some(msg)
}

/// Re-points the guest announcement at the LAN address; `false` once adopted.
pub async fn follow_guest_portal() -> Result<bool, Error> {
    let _lock = startos::util::FileLock::new(ADOPT_LOCK_PATH, true).await?;
    if !awaits_adoption(Path::new("/")).await? {
        return Ok(false);
    }
    crate::captive::enable_guest_portal().await?;
    Ok(true)
}

/// Reports success after required service reloads succeed.
pub async fn apply(opts: Options) -> Result<AdoptReport, Error> {
    if is_image_install() {
        return Err(Error::new(
            eyre!("this router runs the StartWRT firmware image, which is already StartWRT's"),
            ErrorKind::InvalidRequest,
        ));
    }
    let _lock = match opts.dry_run {
        true => None,
        false => Some(startos::util::FileLock::new(ADOPT_LOCK_PATH, true).await?),
    };
    let uci_root = Path::new("/etc/config");
    let marker = Path::new(RELOAD_PENDING_PATH);
    let mut include_report = AdoptReport::default();
    let pending_includes = if opts.scope == Scope::Full {
        Some(includes::plan(
            Path::new(includes::STAGED),
            Path::new(includes::LIVE),
            &mut include_report,
        )?)
    } else {
        None
    };
    let finish = |report: &mut AdoptReport| {
        if opts.scope == Scope::Full {
            report
                .conflicts
                .extend_from_slice(&include_report.conflicts);
            report.changes.extend_from_slice(&include_report.changes);
            report.reload = report.reload.union(include_report.reload);
            effects::note(Path::new("/etc"), report);
        }
    };
    let wan_v4 = crate::system::wan_ipv4_addrs();
    let mut report = configure(
        uci_root,
        Path::new(STATE_DIR),
        opts,
        &wan_v4,
        Some(marker),
        &finish,
    )
    .await?;
    let Some(pending_includes) = pending_includes else {
        if !opts.dry_run {
            reload_services(&report).await?;
            end_writes(marker, Scope::Guest).await;
        }
        return Ok(report);
    };
    if opts.dry_run {
        return Ok(report);
    }
    let finished = take_over(uci_root, marker, pending_includes, &mut report).await;
    if report.first_adopt {
        match &finished {
            Ok(()) => crate::activity::log(
                "system",
                "adopt",
                true,
                "Set up StartWRT on this router",
                None,
            ),
            Err(e) => crate::activity::log(
                "system",
                "adopt",
                false,
                "Setting up StartWRT failed",
                Some(&e.to_string()),
            ),
        }
    }
    finished.map(|()| report)
}

async fn take_over(
    uci_root: &Path,
    marker: &Path,
    pending_includes: includes::Pending,
    report: &mut AdoptReport,
) -> Result<(), Error> {
    if let Some((source, lan)) = report.lan_leases.as_ref().zip(report.lan) {
        let running = crate::devices::dnsmasq_instance_option("dhcp-leasefile");
        if let Err(e) = source.seed(lan, Path::new("/"), &running).await {
            tracing::warn!("adopt: carrying the LAN's DHCP leases: {e}");
        }
    }
    pending_includes.apply()?;

    // smartdns stays down until the daemon generates its conf.
    crate::dns::own_smartdns_service().await;
    let migrated = match report.first_adopt {
        true => crate::migrate::on_adopt(Path::new("/")).await,
        false => Ok(0),
    };
    if !matches!(migrated, Ok(0)) {
        report.reload.network = true;
        report.reload.firewall = true;
        report.reload.dnsmasq = true;
        report.reload.odhcpd = true;
    }
    reload_services(report).await?;
    migrated?;
    establish_policy(uci_root).await?;
    if report.first_adopt {
        effects::start_services().await;
    } else {
        effects::refresh_avahi(Path::new("/etc")).await;
    }
    if report.first_adopt {
        record_adopted(uci_root).await?;
    }
    end_writes(marker, Scope::Full).await;
    // Withdraws option 114 from devices joining an adopted router.
    if let Err(e) = crate::captive::disable_guest_portal().await {
        tracing::warn!("adopt: guest portal teardown: {e}");
    }
    Ok(())
}

/// The profile policy an adopted router reports, live before adoption is recorded.
async fn establish_policy(uci_root: &Path) -> Result<(), Error> {
    let uci_root = uci_root.to_owned();
    // The writers hold a uciedit `Arena` across awaits, which RPC futures cannot.
    crate::port_control::uci_task(move || async move {
        crate::profiles::bootstrap_admin_profile(&uci_root).await?;
        crate::profiles::establish_dns_forwarding(&uci_root).await
    })
    .await
}

async fn reload_services(report: &AdoptReport) -> Result<(), Error> {
    for (service, arg, wanted) in [
        ("network", "reload", report.reload.network),
        ("firewall", "reload", report.reload.firewall),
        ("dnsmasq", "restart", report.reload.dnsmasq),
        ("odhcpd", "restart", report.reload.odhcpd),
        // The running uhttpd holds :80 until restarted.
        ("uhttpd", "restart", report.reload.uhttpd),
        ("miniupnpd", "stop", report.reload.miniupnpd),
    ] {
        if !wanted {
            continue;
        }
        let init = format!("/etc/init.d/{service}");
        let init = Path::new(&init);
        if matches!(service, "uhttpd" | "miniupnpd") && !init.is_file() {
            continue;
        }
        if service == "miniupnpd" && !init_script_status(init, "running").await?.success() {
            continue;
        }
        run_init_script(init, arg).await?;
    }
    if report.reload.uhttpd {
        wait_for_port_80().await?;
    }
    Ok(())
}

async fn init_script_status(init: &Path, arg: &str) -> Result<std::process::ExitStatus, Error> {
    crate::run_quiet_async(tokio::process::Command::new(init).arg(arg))
        .await
        .with_ctx(|_| (ErrorKind::Network, format!("{} {arg}", init.display())))
}

async fn run_init_script(init: &Path, arg: &str) -> Result<(), Error> {
    let status = init_script_status(init, arg).await?;
    if !status.success() {
        return Err(Error::new(
            eyre!("{} {arg} failed: {status}", init.display()),
            ErrorKind::Network,
        ));
    }
    Ok(())
}

fn print_report(report: &AdoptReport, opts: Options) {
    for line in report_lines(report, opts) {
        println!("{line}");
    }
}

/// A dry run's report describes what applying would do.
fn report_lines(report: &AdoptReport, opts: Options) -> Vec<String> {
    let mut lines = Vec::new();
    if report.changes.is_empty() {
        lines.push("StartWRT: this router already satisfies everything StartWRT needs.".into());
    } else {
        lines.push(format!(
            "StartWRT {}:",
            if opts.dry_run {
                "would change"
            } else {
                "changed"
            }
        ));
        for change in &report.changes {
            lines.push(format!("  {}: {}", change.file, change.what));
        }
    }
    for warning in &report.warnings {
        lines.push(format!("  note: {warning}"));
    }
    if !report.conflicts.is_empty() {
        lines.push("Conflicts with this router's configuration:".into());
        for c in &report.conflicts {
            lines.push(format!(
                "  {}: {} — StartWRT needs {}",
                c.file, c.found, c.requirement
            ));
            lines.push(match &c.remedy {
                Some(r) if opts.resolve && !opts.dry_run => format!("    resolved: {r}"),
                Some(r) => format!("    --resolve-conflicts would: {r}"),
                None if c.file == PASSWORD_AREA => {
                    "    `startwrt-cli adopt` asks for one when run from a terminal".into()
                }
                None => "    no automatic fix — change the router's configuration".into(),
            });
        }
    }
    let adoptable = report.blockers().all(|c| c.file == PASSWORD_AREA);
    if let Some(lan) = report.lan.filter(|_| adoptable) {
        let after = if opts.dry_run { "After adopting, " } else { "" };
        lines.push(format!(
            "{after}StartWRT is reachable at http://{lan}/ (LuCI at http://{lan}/luci)."
        ));
    }
    lines
}

/// A root password is all that stands between this report and an adopt.
fn only_password_blocks(report: &AdoptReport, resolve: bool) -> bool {
    let mut blocking = report
        .conflicts
        .iter()
        .filter(|c| c.remedy.is_none() || !resolve);
    blocking.next().is_some_and(|c| c.file == PASSWORD_AREA) && blocking.next().is_none()
}

/// Restarts the daemon out of guest mode.
pub async fn run_adopt(dry_run: bool, resolve: bool) -> Result<(), Error> {
    let opts = Options {
        dry_run,
        resolve,
        scope: Scope::Full,
        plan: None,
    };
    // Resolving while previewing shows the conflicts behind the first.
    let preview = apply(Options::PREVIEW).await?;
    if dry_run {
        print_report(&preview, opts);
        println!("Dry run — nothing was changed. Run `startwrt-cli adopt` to apply.");
        return Ok(());
    }
    let mut preview = preview;
    if only_password_blocks(&preview, resolve) && std::io::stdin().is_terminal() {
        crate::auth::prompt_first_root_password().await?;
        preview = apply(Options::PREVIEW).await?;
    }
    if let Some(refusal) = refusal(&preview, resolve) {
        print_report(
            &preview,
            Options {
                dry_run: true,
                ..opts
            },
        );
        return Err(Error::new(eyre!("{refusal}"), ErrorKind::InvalidRequest));
    }
    let report = apply(Options {
        plan: Some(preview.plan),
        ..opts
    })
    .await?;
    print_report(&report, opts);

    let init = Path::new("/etc/init.d/startwrt");
    run_init_script(init, "enable").await?;
    // The package's install scripts already started the daemon a repair finds running.
    let action = if report.first_adopt || report.reload.uhttpd {
        "restart"
    } else {
        "start"
    };
    run_init_script(init, action).await
}

/// The daemon restarts in guest mode.
pub async fn run_prepare() -> Result<(), Error> {
    let opts = Options {
        dry_run: false,
        resolve: false,
        scope: Scope::Guest,
        plan: None,
    };
    let report = apply(opts).await?;
    print_report(&report, opts);
    let luci = match report
        .lan
        .or(crate::profiles::configured_lan_ip(Path::new("/etc/config")).await)
    {
        Some(lan) => format!("http://{lan}/"),
        None => "this router's LAN address".into(),
    };
    println!(
        "StartWRT is installed but not yet managing this router. Open http://{GUEST_HOST}/ \
         to review and confirm, or run `startwrt-cli adopt --dry-run`. LuCI is still at \
         {luci}."
    );
    let init = Path::new("/etc/init.d/startwrt");
    run_init_script(init, "enable").await?;
    run_init_script(init, "restart").await
}

pub(crate) async fn run_release_network() -> Result<(), Error> {
    if !is_package_install() {
        return Err(Error::new(
            eyre!("only a StartWRT package install releases network policy"),
            ErrorKind::InvalidRequest,
        ));
    }
    let uci_root = Path::new("/etc/config");
    if !read_install(uci_root).await?.adopted
        && !Path::new(STATE_DIR)
            .join(STOCK_CONFIG_DIR)
            .join(STOCK_ADOPTED)
            .is_file()
    {
        return Ok(());
    }
    if release_network_configuration(uci_root).await? {
        run_init_script(Path::new("/etc/init.d/network"), "reload").await?;
    }
    Ok(())
}

/// Returns whether netifd must reload after removal, including on replay.
async fn release_network_configuration(uci_root: &Path) -> Result<bool, Error> {
    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = uciedit::parse_all(
            uci_root,
            &arena,
            &["dhcp", "firewall", "network", "startwrt"],
        )
        .await?;
        let custom = crate::dns::system_dns_settings(&cfgs).is_some();
        let router_vpn = crate::outbound::system(&cfgs["startwrt"]).gateway
            != crate::profiles::DEFAULT_WAN_ZONE;
        let dhcp_changed = crate::profiles::remove_smartdns_forwarding(&mut cfgs);
        let (rules_changed, firewall_changed) = crate::outbound::remove_router_policy(&mut cfgs);
        let network_changed =
            (custom && crate::wan::restore_suppressed_wan_dns(&mut cfgs["network"])?)
                || rules_changed;
        let reload = custom || router_vpn || network_changed;
        if !dhcp_changed && !network_changed && !firewall_changed {
            return Ok(reload);
        }
        cfgs.remove("startwrt");
        if !dhcp_changed {
            cfgs.remove("dhcp");
        }
        if !network_changed {
            cfgs.remove("network");
        }
        if !firewall_changed {
            cfgs.remove("firewall");
        }
        match uciedit::dump_all(uci_root, cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => retries -= 1,
            Err(err) => return Err(err.into()),
            Ok(()) => return Ok(reload),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct AdoptStatusRes {
    /// `apk`, or empty when unstamped.
    pub mode: String,
    pub adopted: bool,
    /// The daemon is serving the opt-in screen.
    pub guest: bool,
    pub current_lan: Option<Ipv4Addr>,
    /// The LAN address once every remediable conflict is resolved.
    pub lan: Option<Ipv4Addr>,
    pub changes: Vec<AdoptChange>,
    pub warnings: Vec<String>,
    pub conflicts: Vec<Conflict>,
    /// A conflict has no remedy; apply refuses regardless.
    pub blocked: bool,
    /// Names this preview for `adopt.apply`.
    pub plan: String,
}
rpc_toolkit::reflect_ts!(AdoptStatusRes);

async fn status_impl<C: CtrlContext>(ctx: C) -> Result<AdoptStatusRes, Error> {
    let uci_root = ctx.uci_root();
    let install = read_install(&uci_root).await?;
    let report = apply(Options::PREVIEW).await?;
    let blocked = report.blockers().next().is_some();
    let plan = plan_hex(&report.plan);
    Ok(AdoptStatusRes {
        mode: install.mode,
        adopted: install.adopted,
        guest: is_guest(),
        current_lan: report.current_lan,
        lan: report.lan,
        changes: report.changes,
        warnings: report.warnings,
        conflicts: report.conflicts,
        blocked,
        plan,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct AdoptApplyReq {
    /// Confirms replacing every remediable conflict.
    #[serde(default)]
    pub resolve_conflicts: bool,
    /// The `adopt.status` plan being confirmed.
    pub plan: String,
}
rpc_toolkit::reflect_ts!(AdoptApplyReq);

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct AdoptApplyRes {
    pub lan: Option<Ipv4Addr>,
    pub changes: Vec<AdoptChange>,
    pub warnings: Vec<String>,
}
rpc_toolkit::reflect_ts!(AdoptApplyRes);

/// Leaves guest mode without a restart, keeping the response and the session.
async fn apply_impl<C: CtrlContext + Clone>(
    ctx: C,
    DeserializeStdin(req): DeserializeStdin<AdoptApplyReq>,
) -> Result<AdoptApplyRes, Error> {
    let plan = parse_plan(&req.plan)
        .ok_or_else(|| Error::new(eyre!("malformed adopt plan"), ErrorKind::InvalidRequest))?;
    let report = apply(Options {
        dry_run: false,
        resolve: req.resolve_conflicts,
        scope: Scope::Full,
        plan: Some(plan),
    })
    .await?;
    static LEAVING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _leaving = LEAVING.lock().await;
    if is_guest() {
        crate::bins::daemon::reconcile_after_adopt(&ctx).await;
        set_guest(false);
    }
    Ok(AdoptApplyRes {
        lan: report.lan,
        changes: report.changes,
        warnings: report.warnings,
    })
}

pub fn adopt<C: CtrlContext + Clone>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand("status", from_fn_async(status_impl::<C>).no_cli())
        .subcommand("apply", from_fn_async_local(apply_impl::<C>).no_cli())
}

/// uhttpd releases :80 a moment after its restart.
async fn wait_for_port_80() -> Result<(), Error> {
    use std::net::{Ipv6Addr, SocketAddr};
    let addr = SocketAddr::from((Ipv6Addr::UNSPECIFIED, 80));
    for _ in 0..10 {
        if daemon_can_bind(addr) {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    Err(Error::new(
        eyre!("port 80 is still held by another service — check the uhttpd listeners"),
        ErrorKind::Network,
    ))
}

/// Binds as the daemon's HTTP listener does, so a running daemon's own socket
/// does not count. Never listens, so none of the daemon's connections land here.
fn daemon_can_bind(addr: std::net::SocketAddr) -> bool {
    use socket2::{Domain, Protocol, Socket, Type};
    let Ok(socket) = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))
    else {
        return false;
    };
    socket.set_reuse_address(true).is_ok()
        && socket.set_reuse_port(true).is_ok()
        && socket.bind(&addr.into()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn package_removal_detaches_smartdns_and_restores_wan_upstreams() {
        use uciedit::openwrt::{NetworkInterface, ProfileDnsmasq};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let settings = "\
config system_dns 'system_dns'
\tlist servers '{\"address\":\"9.9.9.9\",\"ssl\":false}'
";
        std::fs::write(root.join("startwrt"), settings).unwrap();
        std::fs::write(
            root.join("dhcp"),
            "config dnsmasq
\toption noresolv '1'
\tlist server '127.0.0.1#5300'
\tlist server '/corp.example/192.0.2.53'

config dnsmasq 'dns_lan'
\toption noresolv '1'
\tlist server '127.0.0.1#5300'
\tlist server '/use-application-dns.net/'

config dnsmasq 'dns_vpn'
\toption noresolv '1'
\tlist server '192.0.2.54@wg_client'
",
        )
        .unwrap();
        std::fs::write(
            root.join("network"),
            "config interface 'wan'
\toption proto 'static'
\toption gateway '192.0.2.1'
\toption peerdns '0'

config interface 'wan6'
\toption proto 'dhcpv6'
\toption peerdns '0'
",
        )
        .unwrap();

        assert!(release_network_configuration(root).await.unwrap());
        let contents = ["startwrt", "dhcp", "network"].map(|name| read(root, name));
        assert!(release_network_configuration(root).await.unwrap());
        assert_eq!(
            contents,
            ["startwrt", "dhcp", "network"].map(|name| read(root, name))
        );
        assert_eq!(contents[0], settings);

        let arena = Arena::new();
        let cfgs = uciedit::parse_all(root, &arena, &["dhcp", "network"])
            .await
            .unwrap();
        let dhcp = &cfgs["dhcp"].sections;
        let main = dhcp[0].get::<ProfileDnsmasq>().unwrap();
        assert_eq!(main.server, ["/corp.example/192.0.2.53"]);
        assert_eq!(main.noresolv, None);
        let admin = dhcp[1].get::<ProfileDnsmasq>().unwrap();
        assert_eq!(admin.server, ["/use-application-dns.net/"]);
        assert_eq!(admin.noresolv, None);
        let vpn = dhcp[2].get::<ProfileDnsmasq>().unwrap();
        assert_eq!(vpn.server, ["192.0.2.54@wg_client"]);
        assert_eq!(vpn.noresolv.as_deref(), Some("1"));

        let wan = cfgs["network"].sections[0]
            .get::<NetworkInterface>()
            .unwrap();
        let wan6 = cfgs["network"].sections[1]
            .get::<NetworkInterface>()
            .unwrap();
        assert_eq!(wan.dns, ["192.0.2.1"]);
        assert_eq!(wan6.peerdns.as_deref(), Some("1"));
    }

    #[tokio::test]
    async fn package_removal_releases_router_policy_without_forgetting_the_gateway() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let write = |name, contents| std::fs::write(root.join(name), contents).unwrap();
        let intent = "config system_outbound 'system_outbound'\n\toption gateway 'wg_client'\n";
        write("startwrt", intent);
        write(
            "network",
            "config rule6 'router_outbound6_fallback'\n\toption in 'loopback'\n\toption lookup '6007'\n\n\
             config rule6 'stock_rule'\n\toption lookup '200'\n",
        );
        write(
            "firewall",
            "config include 'router_outbound'\n\toption type 'nftables'\n\n\
             config include 'stock_include'\n\toption type 'nftables'\n",
        );
        assert!(release_network_configuration(root).await.unwrap());
        let network = read(root, "network");
        let firewall = read(root, "firewall");
        assert!(!network.contains("router_outbound6_fallback"));
        assert!(!firewall.contains("router_outbound"));
        assert!(network.contains("stock_rule"));
        assert!(firewall.contains("stock_include"));
        assert!(release_network_configuration(root).await.unwrap());
        assert_eq!(read(root, "network"), network);
        assert_eq!(read(root, "firewall"), firewall);
        assert_eq!(read(root, "startwrt"), intent);
    }

    #[tokio::test]
    async fn a_restore_keeps_this_routers_snapshot() {
        use std::os::unix::fs::PermissionsExt;
        let write = |dir: &Path, name: &str, contents: &str| {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(name), contents).unwrap();
        };
        let dir = tempfile::tempdir().unwrap();
        let snapshot = dir.path().join(STOCK_CONFIG_DIR);
        write(&snapshot, "network", "this router's network");
        write(&snapshot, STOCK_MANIFEST, "network present\n");
        std::fs::set_permissions(
            snapshot.join("network"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let held = hold_snapshot(dir.path()).await.unwrap();
        write(&snapshot, "network", "the backup's network");
        write(&snapshot, STOCK_ADOPTED, "");
        held.put_back(dir.path()).await.unwrap();
        assert_eq!(read(&snapshot, "network"), "this router's network");
        assert_eq!(read(&snapshot, STOCK_MANIFEST), "network present\n");
        assert!(!snapshot.join(STOCK_ADOPTED).exists());
        let mode = std::fs::metadata(snapshot.join("network"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);

        let bare = tempfile::tempdir().unwrap();
        let held = hold_snapshot(bare.path()).await.unwrap();
        write(&bare.path().join(STOCK_CONFIG_DIR), STOCK_ADOPTED, "");
        held.put_back(bare.path()).await.unwrap();
        assert!(!bare.path().join(STOCK_CONFIG_DIR).exists());
    }

    fn reloads_all(set: ReloadSet) -> bool {
        let ReloadSet {
            network,
            dnsmasq,
            odhcpd,
            firewall,
            uhttpd,
            miniupnpd,
        } = set;
        network && dnsmasq && odhcpd && firewall && uhttpd && miniupnpd
    }

    #[tokio::test]
    async fn a_guest_apply_leaves_an_interrupted_full_apply_owed() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("reload");
        assert!(!reloads_all(
            begin_writes(&marker, Scope::Full).await.unwrap()
        ));
        let guest = begin_writes(&marker, Scope::Guest).await.unwrap();
        assert!(guest.uhttpd && !guest.network && !guest.miniupnpd);
        end_writes(&marker, Scope::Guest).await;
        assert!(reloads_all(
            begin_writes(&marker, Scope::Full).await.unwrap()
        ));
        end_writes(&marker, Scope::Full).await;
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn a_full_apply_after_an_interrupted_guest_apply_reloads_everything() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("reload");
        begin_writes(&marker, Scope::Guest).await.unwrap();
        assert!(reloads_all(
            begin_writes(&marker, Scope::Full).await.unwrap()
        ));
        end_writes(&marker, Scope::Full).await;
        let clean = begin_writes(&marker, Scope::Guest).await.unwrap();
        assert!(!clean.uhttpd);
        end_writes(&marker, Scope::Guest).await;
        assert!(!marker.exists());

        // An older binary's empty marker.
        std::fs::write(&marker, b"").unwrap();
        begin_writes(&marker, Scope::Guest).await.unwrap();
        end_writes(&marker, Scope::Guest).await;
        assert!(marker.exists());
    }

    #[tokio::test]
    async fn a_port_the_daemon_holds_still_counts_as_free() {
        use std::net::{Ipv4Addr, SocketAddr};
        let any = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0));
        let daemon = startos::net::utils::bind_tokio_listener_reuse_port(any).unwrap();
        assert!(daemon_can_bind(daemon.local_addr().unwrap()));
        let uhttpd = std::net::TcpListener::bind(any).unwrap();
        assert!(!daemon_can_bind(uhttpd.local_addr().unwrap()));
    }

    #[tokio::test]
    async fn a_failed_init_action_returns_an_error() {
        let error = run_init_script(Path::new("/bin/false"), "reload")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("/bin/false reload failed"));
    }

    #[test]
    fn a_refused_adopt_reports_what_it_would_have_changed() {
        let report = AdoptReport {
            first_adopt: true,
            lan: Some(Ipv4Addr::new(192, 168, 1, 1)),
            changes: vec![AdoptChange {
                file: "firewall".into(),
                what: "wan zone: input REJECT".into(),
            }],
            ..Default::default()
        };
        let refused = report_lines(
            &report,
            Options {
                dry_run: true,
                ..APPLY
            },
        );
        assert_eq!(refused[0], "StartWRT would change:");
        assert!(
            refused
                .iter()
                .all(|line| !line.starts_with("StartWRT is reachable")),
            "{refused:?}"
        );
        let applied = report_lines(&report, APPLY);
        assert_eq!(applied[0], "StartWRT changed:");
        assert!(applied
            .last()
            .is_some_and(|line| line.starts_with("StartWRT is reachable")));

        let mut blocked = report;
        blocked.conflict(
            "network",
            "a bridge StartWRT cannot take over".into(),
            "a LAN bridge it manages",
            None,
        );
        let refused = report_lines(
            &blocked,
            Options {
                dry_run: true,
                ..APPLY
            },
        );
        assert!(
            refused.iter().all(|line| !line.contains("reachable at")),
            "{refused:?}"
        );
    }

    /// Stock OpenWrt 25.12 package defaults, a board-shaped `network`, an operator's `system`.
    const STOCK: &[(&str, &str)] = &[
        ("network", include_str!("testdata/network")),
        ("dhcp", include_str!("testdata/dhcp")),
        ("firewall", include_str!("testdata/firewall")),
        ("uhttpd", include_str!("testdata/uhttpd")),
        ("luci", include_str!("testdata/luci")),
        ("nlbwmon", include_str!("testdata/nlbwmon")),
        ("system", include_str!("testdata/system")),
        ("dropbear", include_str!("testdata/dropbear")),
    ];

    const APPLY: Options = Options {
        dry_run: false,
        resolve: false,
        scope: Scope::Full,
        plan: None,
    };
    const RESOLVE: Options = Options {
        dry_run: false,
        resolve: true,
        scope: Scope::Full,
        plan: None,
    };

    fn setup() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let uci_root = tmp.path().join("config");
        let state = tmp.path().join("startwrt");
        std::fs::create_dir_all(&uci_root).unwrap();
        for (name, contents) in STOCK {
            std::fs::write(uci_root.join(name), contents).unwrap();
        }
        std::fs::write(
            shadow_beside(&uci_root),
            "root:$6$salt$hash:19000:0:99999:7:::\n",
        )
        .unwrap();
        (tmp, uci_root, state)
    }

    fn read(uci_root: &Path, name: &str) -> String {
        std::fs::read_to_string(uci_root.join(name)).unwrap()
    }

    fn has_section(config: &str, ty: &str, name: &str) -> bool {
        config.lines().any(|line| {
            line == format!("config {ty} {name}") || line == format!("config {ty} '{name}'")
        })
    }

    #[tokio::test]
    async fn only_existing_bandwidth_history_is_noted() {
        const HISTORY: &str = "existing bandwidth history";
        let (tmp, uci_root, state) = setup();
        let report = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        assert!(
            report.warnings.iter().all(|w| !w.contains(HISTORY)),
            "{:?}",
            report.warnings
        );

        let history = tmp.path().join("nlbwmon");
        std::fs::create_dir_all(&history).unwrap();
        std::fs::write(history.join("20261201.db.gz"), "").unwrap();
        let stock = read(&uci_root, "nlbwmon").replace(
            "option database_directory /var/lib/nlbwmon",
            &format!("option database_directory {}", history.display()),
        );
        std::fs::write(uci_root.join("nlbwmon"), stock).unwrap();
        let report = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        assert!(
            report.warnings.iter().any(|w| w.contains(HISTORY)),
            "{:?}",
            report.warnings
        );
    }

    #[tokio::test]
    async fn the_ipv6_note_names_the_options_it_sets() {
        let (_tmp, uci_root, state) = setup();
        let dhcp = read(&uci_root, "dhcp").replace(
            "config dhcp lan\n",
            "config dhcp lan\n\toption ra server\n\toption dhcpv6 server\n",
        );
        std::fs::write(uci_root.join("dhcp"), dhcp).unwrap();
        let report = adopt(&uci_root, &state).await;
        let ipv6: Vec<&str> = report
            .changes
            .iter()
            .filter(|c| c.file == "dhcp" && c.what.contains("DHCPv6"))
            .map(|c| c.what.as_str())
            .collect();
        assert_eq!(
            ipv6,
            ["lan: the router serves IPv6 announcements and DHCPv6 (ra_management 1)"]
        );
    }

    /// The configuration half of [`apply`], with its opt-in recorded.
    async fn adopt(uci_root: &Path, state: &Path) -> AdoptReport {
        let report = adopt_configs(uci_root, state, APPLY).await.unwrap();
        record_adopted(uci_root).await.unwrap();
        report
    }

    #[tokio::test]
    async fn stock_openwrt_survives_adopt() {
        let (_tmp, uci_root, state) = setup();
        let report = adopt(&uci_root, &state).await;
        assert!(report.first_adopt);

        for name in ["system", "dropbear"] {
            let (_, original) = STOCK.iter().find(|(n, _)| *n == name).unwrap();
            assert_eq!(&read(&uci_root, name), original, "{name} was modified");
        }

        let firewall = read(&uci_root, "firewall");
        for expected in [
            "Allow-DHCP-Renew",
            "Allow-Ping",
            "config defaults",
            "synflood_protect",
        ] {
            assert!(firewall.contains(expected), "firewall lost {expected}");
        }
        let dhcp = read(&uci_root, "dhcp");
        for expected in [
            "cachesize",
            "rebind_protection",
            "option start",
            "option limit",
        ] {
            assert!(dhcp.contains(expected), "dhcp lost {expected}");
        }
        let network = read(&uci_root, "network");
        for expected in ["lan1", "lan4", "fdd1:9dc3:c8d4::/48", "packet_steering"] {
            assert!(network.contains(expected), "network lost {expected}");
        }
    }

    #[tokio::test]
    async fn the_admin_profile_owns_the_stock_wan_forwarding() {
        let (_tmp, uci_root, state) = setup();
        adopt(&uci_root, &state).await;

        let text = read(&uci_root, "firewall");
        let arena = Arena::new();
        let firewall = uciedit::Config::parse_str(&arena, &text).unwrap();
        let mut names = Vec::new();
        firewall
            .try_each(|name, forwarding: uciedit::openwrt::FirewallForwarding| {
                if forwarding.src == "lan" && forwarding.dest == "wan" {
                    names.push(name.map(str::to_owned));
                }
                Ok::<_, Error>(())
            })
            .unwrap();
        assert_eq!(names, [Some("profile_lan_wan".to_string())]);
    }

    #[tokio::test]
    async fn keeps_the_users_lan_address() {
        let (_tmp, uci_root, state) = setup();
        let report = adopt(&uci_root, &state).await;

        assert_eq!(report.lan, Some(Ipv4Addr::new(192, 168, 1, 1)));
        assert!(read(&uci_root, "network").contains("192.168.1.1"));
        assert!(!read(&uci_root, "network").contains("192.168.0.1"));
        assert!(!report.reload.network, "no network reload was needed");
    }

    #[tokio::test]
    async fn moves_luci_off_port_80() {
        let (_tmp, uci_root, state) = setup();
        let report = adopt(&uci_root, &state).await;

        let uhttpd = read(&uci_root, "uhttpd");
        assert!(uhttpd.contains("127.0.0.1:8080"), "{uhttpd}");
        assert!(uhttpd.contains("[::1]:8080"), "{uhttpd}");
        assert!(!uhttpd.contains("0.0.0.0"), "{uhttpd}");
        assert!(
            !uhttpd.contains(":80\n") && !uhttpd.contains(":80\t"),
            "{uhttpd}"
        );
        // uhttpd's own comments about TLS remain.
        assert!(!uhttpd.contains("list listen_https"), "{uhttpd}");
        assert!(!uhttpd.contains("option cert"), "{uhttpd}");
        assert!(!uhttpd.contains("option key\t"), "{uhttpd}");
        assert!(!uhttpd.contains("rfc1918_filter '0'"), "{uhttpd}");
        assert!(uhttpd.contains("option home"), "{uhttpd}");
        assert!(report.reload.uhttpd);
    }

    #[tokio::test]
    async fn guest_preparation_leaves_luci_reachable_without_an_ipv4_http_listener() {
        for listeners in [
            "list listen_https '0.0.0.0:443'",
            "list listen_http '[::]:80'",
        ] {
            let (_tmp, uci_root, state) = setup();
            std::fs::write(
                uci_root.join("uhttpd"),
                format!("config uhttpd 'main'\n\t{listeners}\n\toption ubus_prefix '/custom'\n"),
            )
            .unwrap();
            adopt_configs(
                &uci_root,
                &state,
                Options {
                    scope: Scope::Guest,
                    ..APPLY
                },
            )
            .await
            .unwrap();

            let uhttpd = read(&uci_root, "uhttpd");
            assert!(
                uhttpd.contains("list listen_http '127.0.0.1:8080'"),
                "{uhttpd}"
            );
            assert!(uhttpd.contains("option ubus_prefix '/ubus'"), "{uhttpd}");
            assert!(read(&uci_root, "luci").contains("/ubus/"));
        }
    }

    #[tokio::test]
    async fn idempotent() {
        let (_tmp, uci_root, state) = setup();
        adopt(&uci_root, &state).await;
        let before: Vec<String> = STOCK.iter().map(|(n, _)| read(&uci_root, n)).collect();

        let report = adopt(&uci_root, &state).await;
        assert!(!report.first_adopt);
        assert!(
            report.changes.is_empty(),
            "second adopt changed things: {:?}",
            report.changes
        );
        let after: Vec<String> = STOCK.iter().map(|(n, _)| read(&uci_root, n)).collect();
        assert_eq!(before, after);
    }

    #[tokio::test]
    async fn dry_run_writes_nothing() {
        let (_tmp, uci_root, state) = setup();
        let report = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();

        assert!(!report.changes.is_empty(), "nothing to preview?");
        assert!(
            read(&uci_root, "uhttpd").contains("0.0.0.0:80\n"),
            "uhttpd was written"
        );
        assert!(
            !read_install(&uci_root).await.unwrap().adopted,
            "dry run recorded an opt-in"
        );
        assert!(
            !state.join(STOCK_CONFIG_DIR).exists(),
            "dry run saved a snapshot"
        );
    }

    #[tokio::test]
    async fn a_repair_restores_a_renamed_lan_pool() {
        let (_tmp, uci_root, state) = setup();
        adopt(&uci_root, &state).await;

        let dhcp = read(&uci_root, "dhcp").replace("config dhcp lan", "config dhcp lan_renamed");
        std::fs::write(uci_root.join("dhcp"), dhcp).unwrap();
        std::fs::remove_dir_all(&state).ok();

        let report = adopt(&uci_root, &state).await;
        assert!(!report.first_adopt, "re-adopted from scratch");
        let dhcp = read(&uci_root, "dhcp");
        assert!(
            has_section(&dhcp, "dhcp", "lan"),
            "LAN pool not repaired: {dhcp}"
        );
    }

    #[tokio::test]
    async fn a_repair_accepts_the_lan_on_its_profile_vlan() {
        let (_tmp, uci_root, state) = setup();
        adopt(&uci_root, &state).await;
        {
            let bytes = uciedit::read_all(&uci_root, &["network"]).await.unwrap();
            let frozen = {
                let arena = Arena::new();
                let mut cfgs = bytes.parse(&arena).unwrap();
                crate::profiles::attach_lan_to_vlan(&mut cfgs, "br-lan", 1).unwrap();
                cfgs.freeze()
            };
            uciedit::write_all(&uci_root, frozen).await.unwrap();
        }
        let before = read(&uci_root, "network");
        assert!(before.contains("option device 'br-lan.1'"), "{before}");

        let report = adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
        assert_eq!(read(&uci_root, "network"), before);
    }

    #[tokio::test]
    async fn a_wan_zone_under_another_name_is_renamed_only_with_consent() {
        let (_tmp, uci_root, state) = setup();
        write_cfg(&uci_root, "firewall", |fw| {
            fw.replace("option name\t\twan", "option name\t\tinternet")
                .replace("option src\t\twan", "option src\t\tinternet")
                .replace("option dest\t\twan", "option dest\t\tinternet")
        });
        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        assert!(
            preview
                .conflicts
                .iter()
                .any(|c| c.found.contains("'internet'")),
            "{:?}",
            preview.conflicts
        );
        assert!(adopt_configs(&uci_root, &state, APPLY).await.is_err());

        append_cfg(
            &uci_root,
            "firewall",
            "config redirect\n\toption src 'internet'\n\toption dest 'lan'\n\tlist reflection_zone 'lan'\n\tlist reflection_zone 'internet'\n",
        );
        adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        let firewall: String = read(&uci_root, "firewall")
            .lines()
            .filter(|line| !line.starts_with('#'))
            .map(|line| format!("{line}\n"))
            .collect();
        assert!(!firewall.contains("internet"), "{firewall}");
        assert_eq!(
            firewall.matches("config zone").count(),
            STOCK
                .iter()
                .find(|(n, _)| *n == "firewall")
                .unwrap()
                .1
                .matches("config zone")
                .count(),
            "{firewall}"
        );
    }

    #[tokio::test]
    async fn creates_the_wan_zone_when_missing() {
        let (_tmp, uci_root, state) = setup();
        std::fs::write(uci_root.join("firewall"), "").unwrap();

        let report = adopt(&uci_root, &state).await;
        let firewall = read(&uci_root, "firewall");
        assert!(firewall.contains("option name 'wan'"), "{firewall}");
        assert!(firewall.contains("option name 'lan'"), "{firewall}");
        // A LAN with no forwarding to wan has no way out.
        assert!(firewall.contains("config forwarding"), "{firewall}");
        assert!(report.reload.firewall);
    }

    #[tokio::test]
    async fn adoption_refuses_disabled_firewall_includes_without_scheduling_reloads() {
        let (tmp, uci_root, state) = setup();
        let marker = tmp.path().join("pending-reload");
        write_cfg(&uci_root, "firewall", |firewall| {
            firewall.replacen(
                "config defaults\n",
                "config defaults\n\toption auto_includes 'off'\n",
                1,
            )
        });
        let error = configure(&uci_root, &state, RESOLVE, &[], Some(&marker), &|_| ())
            .await
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("fw4 automatic includes are disabled"));
        assert!(!marker.exists());
        assert!(!state.exists());
    }

    #[tokio::test]
    async fn confirming_applies_only_the_reviewed_plan() {
        let (_tmp, uci_root, state) = setup();
        let preview = Options::PREVIEW;
        let reviewed = adopt_configs(&uci_root, &state, preview)
            .await
            .unwrap()
            .plan;
        append_cfg(
            &uci_root,
            "firewall",
            "config rule\n\toption name 'luci-wan'\n\toption src 'wan'\n\toption proto 'tcp'\n\
             \toption dest_port '443'\n\toption target 'ACCEPT'\n",
        );
        let edited = read(&uci_root, "firewall");
        let confirm = |plan| Options {
            plan: Some(plan),
            ..RESOLVE
        };
        let error = adopt_configs(&uci_root, &state, confirm(reviewed))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("changed since"), "{error}");
        assert_eq!(read(&uci_root, "firewall"), edited);

        let reviewed = adopt_configs(&uci_root, &state, preview)
            .await
            .unwrap()
            .plan;
        adopt_configs(&uci_root, &state, confirm(reviewed))
            .await
            .unwrap();
        assert!(!read(&uci_root, "firewall").contains("luci-wan"));
    }

    #[tokio::test]
    async fn an_edit_that_leaves_the_preview_description_unchanged_still_needs_consent() {
        let (_tmp, uci_root, state) = setup();
        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        let uhttpd = read(&uci_root, "uhttpd").replace("/etc/uhttpd.crt", "/etc/luci.crt");
        std::fs::write(uci_root.join("uhttpd"), &uhttpd).unwrap();

        let error = adopt_configs(
            &uci_root,
            &state,
            Options {
                plan: Some(preview.plan),
                ..RESOLVE
            },
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("changed since"), "{error}");
        assert_eq!(read(&uci_root, "uhttpd"), uhttpd);
        assert!(!state.exists());
    }

    #[test]
    fn a_plan_id_round_trips() {
        let plan = [0xa7; 32];
        assert_eq!(parse_plan(&plan_hex(&plan)), Some(plan));
        assert_eq!(parse_plan("00"), None);
        assert_eq!(parse_plan(&"zz".repeat(32)), None);
    }

    #[tokio::test]
    async fn an_instance_bound_lan_pool_requires_consent() {
        let (_tmp, uci_root, state) = setup();
        write_cfg(&uci_root, "dhcp", |dhcp| {
            dhcp.replace(
                "config dhcp lan\n",
                "config dhcp lan\n\toption instance 'main'\n",
            )
        });
        assert!(adopt_configs(&uci_root, &state, APPLY).await.is_err());
        assert!(read(&uci_root, "dhcp").contains("option instance 'main'"));
        adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        assert!(!read(&uci_root, "dhcp").contains("option instance"));
    }

    #[tokio::test]
    async fn adopts_a_differently_named_lan_pool() {
        let (_tmp, uci_root, state) = setup();
        let (_, stock_dhcp) = STOCK.iter().find(|(n, _)| *n == "dhcp").unwrap();
        std::fs::write(
            uci_root.join("dhcp"),
            stock_dhcp.replace("config dhcp lan", "config dhcp mylan"),
        )
        .unwrap();

        adopt(&uci_root, &state).await;
        let dhcp = read(&uci_root, "dhcp");
        assert!(has_section(&dhcp, "dhcp", "lan"), "{dhcp}");
        assert_eq!(dhcp.matches("option interface").count(), 2, "{dhcp}");
        assert!(
            dhcp.contains("option leasetime"),
            "pool settings lost: {dhcp}"
        );
    }

    #[tokio::test]
    async fn confirmation_generates_a_ula_when_the_router_has_none() {
        let (_tmp, uci_root, state) = setup();
        let (_, stock_net) = STOCK.iter().find(|(n, _)| *n == "network").unwrap();
        std::fs::write(
            uci_root.join("network"),
            stock_net.replace("fdd1:9dc3:c8d4::/48", "auto"),
        )
        .unwrap();

        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        adopt_configs(
            &uci_root,
            &state,
            Options {
                plan: Some(preview.plan),
                ..APPLY
            },
        )
        .await
        .unwrap();
        let network = read(&uci_root, "network");
        let prefix = network
            .lines()
            .find_map(|l| l.trim().strip_prefix("option ula_prefix "))
            .unwrap()
            .trim_matches('\'');
        // vpn_server.rs parses it this way; 'auto' fails.
        let addr: std::net::Ipv6Addr = prefix.split('/').next().unwrap().parse().unwrap();
        assert_eq!(addr.octets()[0] & 0xfe, 0xfc, "{prefix} is not a ULA");
    }

    #[tokio::test]
    async fn absent_optional_configs_are_not_created() {
        let (_tmp, uci_root, state) = setup();
        for name in ["luci", "nlbwmon"] {
            std::fs::remove_file(uci_root.join(name)).unwrap();
        }

        adopt(&uci_root, &state).await;
        for name in ["luci", "nlbwmon"] {
            assert!(
                !uci_root.join(name).exists(),
                "adopt created an empty /etc/config/{name}"
            );
        }
    }

    /// Refusals leave the router untouched and un-adopted.
    async fn assert_refuses(mutate: impl FnOnce(&str) -> String, expect: &str) {
        let (_tmp, uci_root, state) = setup();
        let (_, stock_net) = STOCK.iter().find(|(n, _)| *n == "network").unwrap();
        let before = mutate(stock_net);
        std::fs::write(uci_root.join("network"), &before).unwrap();

        let err = adopt_configs(&uci_root, &state, APPLY)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains(expect), "unexpected error: {err}");
        assert!(
            !read_install(&uci_root).await.unwrap().adopted,
            "opt-in recorded despite refusing"
        );
        assert_eq!(read(&uci_root, "network"), before, "config was modified");
        assert_eq!(
            &read(&uci_root, "uhttpd"),
            STOCK.iter().find(|(n, _)| *n == "uhttpd").unwrap().1,
            "a later file was written before the refusal"
        );
    }

    #[tokio::test]
    async fn refuses_a_dhcp_lan() {
        assert_refuses(
            |net| {
                net.replace(
                    "config interface 'lan'\n\toption device 'br-lan'\n\toption proto 'static'",
                    "config interface 'lan'\n\toption device 'br-lan'\n\toption proto 'dhcp'",
                )
            },
            "dumb-AP",
        )
        .await;
    }

    #[tokio::test]
    async fn refuses_a_public_lan_address() {
        assert_refuses(
            |net| net.replace("192.168.1.1", "203.0.113.1"),
            "private ranges",
        )
        .await;
    }

    #[tokio::test]
    async fn refuses_a_non_24_lan() {
        assert_refuses(
            |net| {
                net.replace(
                    "option netmask '255.255.255.0'\n\toption ip6assign",
                    "option netmask '255.255.0.0'\n\toption ip6assign",
                )
            },
            "a /24",
        )
        .await;
    }

    #[tokio::test]
    async fn refuses_when_there_is_no_lan_interface() {
        assert_refuses(
            |net| net.replace("config interface 'lan'", "config interface 'lan_main'"),
            "an interface named 'lan'",
        )
        .await;
    }

    #[tokio::test]
    async fn refuses_two_main_dnsmasq_instances() {
        let (_tmp, uci_root, state) = setup();
        let (_, stock_dhcp) = STOCK.iter().find(|(n, _)| *n == "dhcp").unwrap();
        std::fs::write(
            uci_root.join("dhcp"),
            format!("{stock_dhcp}\nconfig dnsmasq 'second'\n\toption port '5353'\n"),
        )
        .unwrap();

        let err = adopt_configs(&uci_root, &state, APPLY)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("cannot tell"), "{err}");
    }

    #[tokio::test]
    async fn records_the_stock_config_with_a_manifest() {
        let (_tmp, uci_root, state) = setup();
        std::fs::remove_file(uci_root.join("nlbwmon")).unwrap();
        adopt(&uci_root, &state).await;

        let dir = state.join(STOCK_CONFIG_DIR);
        assert!(read(&dir, "network").contains("192.168.1.1"));
        let manifest = read(&dir, STOCK_MANIFEST);
        assert!(manifest.contains("network present"), "{manifest}");
        // Absent files are recorded so a revert deletes what StartWRT created.
        assert!(manifest.contains("nlbwmon absent"), "{manifest}");
        assert!(manifest.contains("ddns absent"), "{manifest}");
        assert!(manifest.contains("startwrt absent"), "{manifest}");
        assert!(
            dir.join(STOCK_ADOPTED).exists(),
            "adopt did not mark the snapshot"
        );
    }

    #[tokio::test]
    async fn a_luci_bound_to_one_address_moves_to_loopback_once() {
        let (_tmp, uci_root, state) = setup();
        let uhttpd = read(&uci_root, "uhttpd").replace(
            "list listen_http\t0.0.0.0:80",
            "list listen_http\t192.168.1.1:80\n\tlist listen_http\t0.0.0.0:80",
        );
        std::fs::write(uci_root.join("uhttpd"), uhttpd).unwrap();
        adopt(&uci_root, &state).await;
        let uhttpd = read(&uci_root, "uhttpd");
        assert_eq!(uhttpd.matches("127.0.0.1:8080").count(), 1, "{uhttpd}");
        assert!(!uhttpd.contains("192.168.1.1"), "{uhttpd}");
        let again = adopt(&uci_root, &state).await;
        assert!(again.changes.is_empty(), "{:?}", again.changes);
    }

    #[tokio::test]
    async fn an_enabled_miniupnpd_is_a_conflict() {
        let (_tmp, uci_root, state) = setup();
        std::fs::write(
            uci_root.join("upnpd"),
            "config upnpd 'config'\n\toption enabled '1'\n\toption uuid 'x'\n",
        )
        .unwrap();
        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        assert!(
            preview.conflicts.iter().any(|c| c.file == "upnpd"),
            "{:?}",
            preview.conflicts
        );
        let report = adopt_configs(
            &uci_root,
            &state,
            Options {
                dry_run: false,
                resolve: true,
                scope: Scope::Full,
                plan: None,
            },
        )
        .await
        .unwrap();
        assert!(report.reload.miniupnpd);
        let upnpd = read(&uci_root, "upnpd");
        assert!(
            upnpd.contains("enabled '0'") && upnpd.contains("uuid"),
            "{upnpd}"
        );
    }

    #[tokio::test]
    async fn guest_scope_keeps_an_adopted_router_adopted() {
        let (_tmp, uci_root, state) = setup();
        adopt(&uci_root, &state).await;
        adopt_configs(
            &uci_root,
            &state,
            Options {
                dry_run: false,
                resolve: false,
                scope: Scope::Guest,
                plan: None,
            },
        )
        .await
        .unwrap();
        assert!(read_install(&uci_root).await.unwrap().adopted);
        assert!(state.join(STOCK_CONFIG_DIR).join(STOCK_ADOPTED).exists());
    }

    #[test]
    fn the_package_scripts_recognize_firmware_by_the_same_file() {
        let makefile = include_str!("../../../../package/startwrt/Makefile");
        assert!(makefile.contains(&format!("firmware=/{IMAGE_SERIAL_CONSOLE}\n")));
    }

    #[test]
    fn staged_firmware_is_an_image_without_an_apk_record() {
        let tmp = tempfile::tempdir().unwrap();
        stage_image(tmp.path());
        assert!(image_install_under(tmp.path()));
    }

    #[test]
    fn the_serial_console_must_be_baked_into_the_image() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        stage_package(root);
        stage(root, &[("usr/sbin/startwrt-serial", "#!/bin/sh\n")]);
        assert!(!image_install_under(root));
        assert!(package_install_under(root));

        stage_image(root);
        assert!(image_install_under(root));
        assert!(!package_install_under(root));
    }

    fn append_stock(uci_root: &Path, name: &str, extra: &str) {
        let (_, stock) = STOCK.iter().find(|(n, _)| *n == name).unwrap();
        std::fs::write(uci_root.join(name), format!("{stock}\n{extra}")).unwrap();
    }

    #[tokio::test]
    async fn a_dotted_reservation_name_is_cleared_only_with_consent() {
        let (_tmp, uci_root, state) = setup();
        append_stock(
            &uci_root,
            "dhcp",
            "config host\n\toption name 'nas.home'\n\toption mac '00:11:22:33:44:55'\n\toption ip '192.168.1.50'\n",
        );
        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        assert!(
            preview
                .conflicts
                .iter()
                .any(|c| c.file == "dhcp" && c.found.contains("nas.home") && c.remedy.is_some()),
            "{:?}",
            preview.conflicts
        );
        assert!(adopt_configs(&uci_root, &state, APPLY).await.is_err());
        assert!(read(&uci_root, "dhcp").contains("nas.home"));

        let report = adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        let dhcp = read(&uci_root, "dhcp");
        assert!(!dhcp.contains("nas.home"), "{dhcp}");
        assert!(dhcp.contains("192.168.1.50"), "{dhcp}");
        assert!(report.reload.dnsmasq);
    }

    #[tokio::test]
    async fn a_users_dhcp_script_is_removed_only_with_consent() {
        let (_tmp, uci_root, state) = setup();
        write_cfg(&uci_root, "dhcp", |dhcp| {
            dhcp.replacen(
                "config dnsmasq\n",
                "config dnsmasq\n\toption dhcpscript '/usr/bin/mine.sh'\n",
                1,
            )
        });
        assert!(adopt_configs(&uci_root, &state, APPLY).await.is_err());
        adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        assert!(!read(&uci_root, "dhcp").contains("mine.sh"));
    }

    #[tokio::test]
    async fn wan_admin_access_is_removed_only_with_consent() {
        let (_tmp, uci_root, state) = setup();
        append_stock(
            &uci_root,
            "firewall",
            "config rule\n\toption name 'Allow-SSH-WAN'\n\toption src 'wan'\n\toption proto 'tcp'\n\toption dest_port '22'\n\toption target 'ACCEPT'\n",
        );
        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        assert_eq!(preview.conflicts.len(), 1, "{:?}", preview.conflicts);
        assert!(preview.conflicts[0].found.contains("SSH (22)"));

        adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        let firewall = read(&uci_root, "firewall");
        assert!(!firewall.contains("Allow-SSH-WAN"), "{firewall}");
        assert!(firewall.contains("Allow-Ping"), "{firewall}");
    }

    #[tokio::test]
    async fn wan_admin_access_is_found_under_every_tcp_protocol_spelling() {
        for proto in ["tcpudp", "any", "*", "6", "TCP"] {
            let (_tmp, uci_root, state) = setup();
            append_stock(
                &uci_root,
                "firewall",
                &format!(
                    "config rule\n\toption name 'Allow-SSH-WAN'\n\toption src 'wan'\n\toption proto '{proto}'\n\toption dest_port '22'\n\toption target 'ACCEPT'\n"
                ),
            );
            let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
                .await
                .unwrap();
            assert_eq!(
                preview.conflicts.len(),
                1,
                "{proto}: {:?}",
                preview.conflicts
            );
        }
    }

    #[tokio::test]
    async fn a_blocking_forward_rule_needs_consent_and_stays() {
        let (_tmp, uci_root, state) = setup();
        append_stock(
            &uci_root,
            "firewall",
            "config rule\n\toption name 'Block-NAS'\n\toption src 'wan'\n\toption dest 'lan'\n\toption dest_ip '192.168.1.50'\n\toption target 'REJECT'\n",
        );
        assert!(adopt_configs(&uci_root, &state, APPLY).await.is_err());
        adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        assert!(read(&uci_root, "firewall").contains("Block-NAS"));
    }

    #[tokio::test]
    async fn a_repair_refuses_wan_admin_access_remote_access_does_not_own() {
        let (_tmp, uci_root, state) = setup();
        adopt(&uci_root, &state).await;
        append_cfg(
            &uci_root,
            "firewall",
            "config rule\n\toption name 'Allow-SSH-WAN'\n\toption src 'wan'\n\toption dest_port '22'\n\toption target 'ACCEPT'\n",
        );
        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        assert!(!preview.first_adopt);
        assert_eq!(preview.conflicts.len(), 1, "{:?}", preview.conflicts);
        assert!(preview.conflicts[0].found.contains("SSH (22)"));
        assert!(adopt_configs(&uci_root, &state, APPLY).await.is_err());
        assert!(read(&uci_root, "firewall").contains("Allow-SSH-WAN"));

        adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        assert!(!read(&uci_root, "firewall").contains("Allow-SSH-WAN"));
    }

    fn lan_wan_forwardings(uci_root: &Path) -> Vec<Option<String>> {
        let text = read(uci_root, "firewall");
        let arena = Arena::new();
        let firewall = uciedit::Config::parse_str(&arena, &text).unwrap();
        firewall
            .sections
            .iter()
            .filter(|s| {
                s.ty() == "forwarding"
                    && s.option("src").as_deref() == Some("lan")
                    && s.option("dest").as_deref() == Some("wan")
            })
            .map(|s| s.name().map(|n| n.into_owned()))
            .collect()
    }

    #[tokio::test]
    async fn a_lan_wan_forwarding_the_admin_profile_cannot_own_needs_consent() {
        let (_tmp, uci_root, state) = setup();
        append_stock(
            &uci_root,
            "firewall",
            "config forwarding\n\toption name 'lan-wan-v4'\n\toption src 'lan'\n\toption dest 'wan'\n\toption family 'ipv4'\n\n\
             config rule\n\toption name 'lan-out'\n\toption src 'lan'\n\toption dest 'wan'\n\toption target 'ACCEPT'\n",
        );
        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        let found: Vec<&str> = preview.conflicts.iter().map(|c| c.found.as_str()).collect();
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].contains("forwarding 'lan-wan-v4'"), "{found:?}");
        assert!(found[1].contains("rule 'lan-out'"), "{found:?}");
        assert!(adopt_configs(&uci_root, &state, APPLY).await.is_err());

        adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        record_adopted(&uci_root).await.unwrap();
        let firewall = read(&uci_root, "firewall");
        assert!(!firewall.contains("lan-wan-v4"), "{firewall}");
        assert!(!firewall.contains("lan-out"), "{firewall}");
        assert_eq!(
            lan_wan_forwardings(&uci_root),
            [Some("profile_lan_wan".to_string())]
        );
    }

    #[tokio::test]
    async fn replacing_rule_only_egress_names_the_forwarding_it_adds() {
        let (_tmp, uci_root, state) = setup();
        write_cfg(&uci_root, "firewall", |fw| {
            fw.replacen(
                "config forwarding\n\toption src\t\tlan\n\toption dest\t\twan\n\n",
                "",
                1,
            )
        });
        assert!(lan_wan_forwardings(&uci_root).is_empty());
        append_cfg(
            &uci_root,
            "firewall",
            "config rule\n\toption name 'lan-out-v4'\n\toption src 'lan'\n\toption dest 'wan'\n\toption family 'ipv4'\n\toption target 'ACCEPT'\n",
        );
        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        assert_eq!(preview.conflicts.len(), 1, "{:?}", preview.conflicts);
        assert!(preview.conflicts[0]
            .remedy
            .as_deref()
            .is_some_and(|remedy| remedy.contains("unrestricted lan → wan forwarding")));
        assert!(adopt_configs(&uci_root, &state, APPLY).await.is_err());
        assert!(lan_wan_forwardings(&uci_root).is_empty());

        adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        assert_eq!(
            lan_wan_forwardings(&uci_root),
            [Some("profile_lan_wan".to_string())]
        );
    }

    /// Saves the Admin profile with `mode`, `outbound` and destination `list`.
    async fn save_admin(uci_root: &Path, mode: &str, outbound: &str, list: &[&str]) {
        crate::profiles::bootstrap_admin_profile(uci_root)
            .await
            .unwrap();
        let entries: String = list
            .iter()
            .map(|dest| format!("\tlist wan_access_list '{dest}'\n"))
            .collect();
        let startwrt = read(uci_root, "startwrt")
            .replace(
                "\toption wan_access 'all'\n",
                &format!("\toption wan_access '{mode}'\n{entries}"),
            )
            .replace(
                "\toption access_to_new_profiles",
                &format!("\toption outbound '{outbound}'\n\toption access_to_new_profiles"),
            );
        assert!(startwrt.contains(&format!("'{mode}'")), "{startwrt}");
        std::fs::write(uci_root.join("startwrt"), startwrt).unwrap();
    }

    /// `(type, name, src, dest, dest_ip, target)` of every firewall section the Admin profile owns.
    fn admin_egress(uci_root: &Path) -> Vec<[Option<String>; 6]> {
        let text = read(uci_root, "firewall");
        let arena = Arena::new();
        let firewall = uciedit::Config::parse_str(&arena, &text).unwrap();
        let prefix = crate::profiles::wan_forwarding_name(crate::lan::LAN_INTERFACE);
        let mut owned: Vec<[Option<String>; 6]> = firewall
            .sections
            .iter()
            .filter(|s| s.name().is_some_and(|n| n.starts_with(&prefix)))
            .map(|s| {
                let option = |o: &str| s.option(o).map(|v| v.into_owned());
                [
                    Some(s.ty().into_owned()),
                    s.name().map(|n| n.into_owned()),
                    option("src"),
                    option("dest"),
                    option("dest_ip"),
                    option("target"),
                ]
            })
            .collect();
        owned.sort();
        owned
    }

    fn egress(
        ty: &str,
        name: &str,
        dest: &str,
        dest_ip: Option<&str>,
        target: Option<&str>,
    ) -> [Option<String>; 6] {
        [
            Some(ty.into()),
            Some(name.into()),
            Some("lan".into()),
            Some(dest.into()),
            dest_ip.map(Into::into),
            target.map(Into::into),
        ]
    }

    #[tokio::test]
    async fn re_adoption_and_zone_repair_apply_the_saved_admin_wan_policy() {
        let forwarding = |dest: &str| egress("forwarding", "profile_lan_wan", dest, None, None);
        let cases: [(&str, &str, &[&str], Vec<[Option<String>; 6]>, &str); 4] = [
            ("none", "wan", &[], vec![], "no WAN access"),
            (
                "whitelist",
                "wan",
                &["1.1.1.1"],
                vec![
                    forwarding("wan"),
                    egress(
                        "rule",
                        "profile_lan_wan_allow_0",
                        "wan",
                        Some("1.1.1.1"),
                        Some("ACCEPT"),
                    ),
                    egress(
                        "rule",
                        "profile_lan_wan_reject",
                        "wan",
                        None,
                        Some("REJECT"),
                    ),
                ],
                "only 1.1.1.1 through the WAN",
            ),
            (
                "blacklist",
                "wan",
                &["9.9.9.9"],
                vec![
                    forwarding("wan"),
                    egress(
                        "rule",
                        "profile_lan_wan_block_0",
                        "wan",
                        Some("9.9.9.9"),
                        Some("REJECT"),
                    ),
                ],
                "all destinations but 9.9.9.9 through the WAN",
            ),
            (
                "all",
                "wg_home",
                &[],
                vec![forwarding("vpn_wg_home")],
                "all destinations through VPN 'wg_home'",
            ),
        ];
        for (mode, outbound, list, expected, access) in cases {
            let (_tmp, uci_root, state) = setup();
            save_admin(&uci_root, mode, outbound, list).await;

            let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
                .await
                .unwrap();
            assert!(preview.first_adopt);
            assert_eq!(
                preview.conflicts.len(),
                1,
                "{mode}, {outbound}: {preview:?}"
            );
            let note = format!("the Admin profile's saved WAN Access applies to the LAN: {access}");
            assert!(
                preview
                    .changes
                    .iter()
                    .any(|c| c.file == "firewall" && c.what == note),
                "{mode}: {:?}",
                preview.changes
            );
            assert!(adopt_configs(&uci_root, &state, APPLY).await.is_err());
            assert!(admin_egress(&uci_root).is_empty());
            adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
            assert!(lan_wan_forwardings(&uci_root).iter().all(Option::is_some));
            assert_eq!(admin_egress(&uci_root), expected, "{mode}");
            record_adopted(&uci_root).await.unwrap();

            let again = adopt_configs(&uci_root, &state, APPLY).await.unwrap();
            assert!(again.changes.is_empty(), "{mode}: {:?}", again.changes);

            std::fs::write(uci_root.join("firewall"), "").unwrap();
            let report = adopt_configs(&uci_root, &state, APPLY).await.unwrap();
            assert!(!report.first_adopt);
            assert!(read(&uci_root, "firewall").contains("option name 'wan'"));
            assert_eq!(admin_egress(&uci_root), expected, "{mode} after repair");
        }
    }

    #[tokio::test]
    async fn restoring_wan_policy_preserves_an_unmanaged_zones_isolation() {
        let (_tmp, uci_root, state) = setup();
        save_admin(&uci_root, "whitelist", "wan", &["198.51.100.2"]).await;
        append_cfg(
            &uci_root,
            "network",
            "config interface 'office'\n\toption proto 'static'\n\toption device 'br-lan.20'\n\toption ipaddr '192.168.20.1/24'\n",
        );
        append_cfg(
            &uci_root,
            "firewall",
            "config zone\n\toption name 'office'\n\tlist network 'office'\n\toption input 'REJECT'\n\toption output 'ACCEPT'\n\toption forward 'REJECT'\n",
        );
        adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        let reaches_office = |uci_root: &Path| {
            let arena = Arena::new();
            let text = read(uci_root, "firewall");
            let firewall = uciedit::Config::parse_str(&arena, &text).unwrap();
            firewall.sections.iter().any(|s| {
                s.get::<uciedit::openwrt::FirewallForwarding>()
                    .is_ok_and(|f| f.src == "lan" && f.dest == "office")
            })
        };
        assert!(has_section(
            &read(&uci_root, "firewall"),
            "rule",
            "profile_lan_wan_allow_0"
        ));
        assert!(!reaches_office(&uci_root), "after adoption");
        record_adopted(&uci_root).await.unwrap();

        #[derive(Clone)]
        struct SaveCtx(std::path::PathBuf);
        impl rpc_toolkit::Context for SaveCtx {}
        impl CtrlContext for SaveCtx {
            fn uci_root(&self) -> std::path::PathBuf {
                self.0.clone()
            }
            fn effectful(&self) -> bool {
                false
            }
        }
        let admin = crate::profiles::Profile {
            id: crate::profiles::ProfileIdOpt {
                fullname: None,
                interface: Some(crate::lan::LAN_INTERFACE.into()),
                vlan_tag: None,
            },
            gateway_ip: Ipv4Addr::new(192, 168, 1, 1),
            outbound: None,
            gateway: String::new(),
            lan_access: crate::profiles::LanAccess::All,
            wan_access: crate::profiles::WanAccess::Whitelist(vec!["198.51.100.2".into()]),
            dns_override: Vec::new(),
            dns_source: String::new(),
            access_to_new_profiles: true,
            owns_lan: true,
        };
        crate::profiles::set(
            SaveCtx(uci_root.clone()),
            DeserializeStdin(crate::profiles::ProfileSetRequest {
                profile: admin,
                force: false,
            }),
        )
        .await
        .unwrap();
        assert!(!reaches_office(&uci_root), "after an Admin profile save");
    }

    #[tokio::test]
    async fn adoption_keeps_a_leftover_blackout_ahead_of_the_whitelist() {
        let (_tmp, uci_root, state) = setup();
        save_admin(&uci_root, "whitelist", "wan", &["1.1.1.1"]).await;
        append_cfg(
            &uci_root,
            "firewall",
            "config rule 'sched_lan'\n\toption name 'WAN-Schedule-lan'\n\toption src 'lan'\n\toption dest 'wan'\n\toption target 'REJECT'\n",
        );
        adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        let text = read(&uci_root, "firewall");
        let arena = Arena::new();
        let firewall = uciedit::Config::parse_str(&arena, &text).unwrap();
        let index = |name| {
            firewall
                .sections
                .iter()
                .position(|s| s.name().as_deref() == Some(name))
                .unwrap()
        };
        assert!(
            index("sched_lan") < index("profile_lan_wan_allow_0"),
            "{text}"
        );
        assert!(
            index("sched_lan") < index("profile_lan_wan_reject"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn a_repair_keeps_an_active_wan_blackout() {
        let (_tmp, uci_root, state) = setup();
        let wan = Ipv4Addr::new(198, 51, 100, 2);
        save_admin(&uci_root, "whitelist", "wan", &["198.51.100.2"]).await;
        adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        record_adopted(&uci_root).await.unwrap();
        append_cfg(
            &uci_root,
            "firewall",
            "config rule 'sched_lan'\n\toption name 'WAN-Schedule-lan'\n\toption src 'lan'\n\toption dest 'wan'\n\toption target 'REJECT'\n\n\
             config zone\n\toption name 'servers'\n\tlist network 'servers'\n\toption input 'REJECT'\n\toption output 'ACCEPT'\n\toption forward 'REJECT'\n\n\
             config redirect 'published'\n\toption name 'Service'\n\toption src 'wan'\n\toption dest 'servers'\n\tlist proto 'tcp'\n\toption src_dport '443'\n\toption dest_ip '192.168.30.2'\n\toption dest_port '443'\n\toption target 'DNAT'\n\toption _pp_id 'service'\n\tlist reflection_zone 'servers'\n",
        );
        let report = configure(&uci_root, &state, APPLY, &[wan], None, &|_| ())
            .await
            .unwrap();
        assert!(report.reload.firewall);
        let text = read(&uci_root, "firewall");
        let arena = Arena::new();
        let firewall = uciedit::Config::parse_str(&arena, &text).unwrap();
        let index = |name| {
            firewall
                .sections
                .iter()
                .position(|s| s.name().as_deref() == Some(name))
                .unwrap()
        };
        assert!(index("sched_lan") < index("profile_lan_wan_allow_0"));
        assert_eq!(
            firewall.sections[index("published")].words("reflection_zone"),
            ["servers"]
        );
    }

    #[tokio::test]
    async fn a_vpn_outbound_admin_profile_gets_its_policy_routing_at_adoption() {
        let (_tmp, uci_root, state) = setup();
        save_admin(&uci_root, "all", "wg_home", &[]).await;
        let report = adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        assert!(report.reload.network && report.reload.firewall);
        assert!(
            report
                .changes
                .iter()
                .any(|c| c.file == "network" && c.what.contains("VPN 'wg_home'")),
            "{:?}",
            report.changes
        );
        let network = read(&uci_root, "network");
        for section in ["prt_lan", "prtb_lan", "prr_lan"] {
            assert!(
                network.contains(section),
                "network lacks {section}: {network}"
            );
        }
        assert!(read(&uci_root, "firewall").contains("vpn_wg_home"));
    }

    #[tokio::test]
    async fn an_unrestricted_admin_profile_leaves_stock_policy_alone() {
        let (_tmp, uci_root, state) = setup();
        save_admin(&uci_root, "all", "wan", &[]).await;
        let report = adopt_configs(&uci_root, &state, APPLY).await.unwrap();
        assert!(
            report
                .changes
                .iter()
                .all(|c| !c.what.contains("saved WAN Access")),
            "{:?}",
            report.changes
        );
        assert_eq!(
            admin_egress(&uci_root),
            [egress("forwarding", "profile_lan_wan", "wan", None, None)]
        );
    }

    #[tokio::test]
    async fn a_repair_refuses_a_forwarding_around_wan_access_none() {
        let (_tmp, uci_root, state) = setup();
        adopt(&uci_root, &state).await;
        crate::profiles::bootstrap_admin_profile(&uci_root)
            .await
            .unwrap();
        let startwrt = read(&uci_root, "startwrt")
            .replace("option wan_access 'all'", "option wan_access 'none'");
        assert!(startwrt.contains("'none'"), "{startwrt}");
        std::fs::write(uci_root.join("startwrt"), startwrt).unwrap();
        let firewall = read(&uci_root, "firewall");
        let anonymous = firewall
            .replace("forwarding 'profile_lan_wan'", "forwarding")
            .replace("forwarding profile_lan_wan", "forwarding");
        assert_ne!(anonymous, firewall);
        std::fs::write(uci_root.join("firewall"), &anonymous).unwrap();

        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        assert_eq!(preview.conflicts.len(), 1, "{:?}", preview.conflicts);
        assert_eq!(
            preview.conflicts[0].remedy.as_deref(),
            Some("remove an unnamed lan → wan forwarding")
        );
        assert!(adopt_configs(&uci_root, &state, APPLY).await.is_err());
        assert_eq!(lan_wan_forwardings(&uci_root), [None]);

        adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        assert!(lan_wan_forwardings(&uci_root).is_empty());
    }

    #[tokio::test]
    async fn forwarding_every_zone_by_default_needs_consent() {
        let (_tmp, uci_root, state) = setup();
        write_cfg(&uci_root, "firewall", |fw| {
            fw.replacen("option forward\t\tREJECT", "option forward\t\tACCEPT", 1)
        });
        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        assert_eq!(preview.conflicts.len(), 1, "{:?}", preview.conflicts);
        adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        let arena = Arena::new();
        let text = read(&uci_root, "firewall");
        let firewall = uciedit::Config::parse_str(&arena, &text).unwrap();
        assert_eq!(
            firewall_defaults_forward(&firewall).as_deref(),
            Some("REJECT")
        );
    }

    fn firewall_defaults_forward(firewall: &uciedit::Config<'_>) -> Option<String> {
        firewall
            .sections
            .iter()
            .find(|s| s.ty() == "defaults")
            .and_then(|s| s.option("forward").map(|v| v.into_owned()))
    }

    fn write_cfg(uci_root: &Path, name: &str, mutate: impl FnOnce(&str) -> String) {
        let (_, stock) = STOCK.iter().find(|(n, _)| *n == name).unwrap();
        std::fs::write(uci_root.join(name), mutate(stock)).unwrap();
    }

    fn append_cfg(uci_root: &Path, name: &str, extra: &str) {
        let current = read(uci_root, name);
        std::fs::write(uci_root.join(name), format!("{current}\n{extra}")).unwrap();
    }

    fn write_net(uci_root: &Path, mutate: impl FnOnce(&str) -> String) {
        let (_, stock) = STOCK.iter().find(|(n, _)| *n == "network").unwrap();
        std::fs::write(uci_root.join("network"), mutate(stock)).unwrap();
    }

    #[tokio::test]
    async fn dry_run_enumerates_conflicts() {
        let (_tmp, uci_root, state) = setup();
        write_net(&uci_root, |net| {
            net.replace(
                "option netmask '255.255.255.0'\n\toption ip6assign",
                "option netmask '255.255.0.0'\n\toption ip6assign",
            )
        });
        let before = read(&uci_root, "network");
        let report = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        assert_eq!(report.conflicts.len(), 1, "{:?}", report.conflicts);
        let c = &report.conflicts[0];
        assert_eq!(c.file, "network");
        assert!(c.found.contains("255.255.0.0"), "{c:?}");
        assert!(
            c.remedy.as_deref().unwrap().contains("255.255.255.0"),
            "{c:?}"
        );
        assert!(report.blockers().next().is_none());
        assert_eq!(read(&uci_root, "network"), before);
        assert!(!read_install(&uci_root).await.unwrap().adopted);
    }

    #[tokio::test]
    async fn resolving_keeps_the_address_and_fixes_the_netmask() {
        let (_tmp, uci_root, state) = setup();
        write_net(&uci_root, |net| {
            net.replace(
                "option netmask '255.255.255.0'\n\toption ip6assign",
                "option netmask '255.255.0.0'\n\toption ip6assign",
            )
        });
        let report = adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        assert_eq!(report.lan, Some(Ipv4Addr::new(192, 168, 1, 1)));
        let net = read(&uci_root, "network");
        assert!(net.contains("option netmask '255.255.255.0'"), "{net}");
        assert!(net.contains("option ipaddr '192.168.1.1'"), "{net}");
        assert!(
            !read_install(&uci_root).await.unwrap().adopted,
            "the opt-in is recorded by `apply`, after its services"
        );
    }

    #[tokio::test]
    async fn a_cidr_lan_address_needs_no_netmask() {
        let (_tmp, uci_root, state) = setup();
        write_net(&uci_root, |net| {
            net.replace(
                "option ipaddr '192.168.1.1'\n\toption netmask '255.255.255.0'",
                "option ipaddr '192.168.1.1/24'",
            )
        });
        let report = adopt(&uci_root, &state).await;
        assert_eq!(report.lan, Some(Ipv4Addr::new(192, 168, 1, 1)));
        assert!(!report.reload.network, "no network reload was needed");
        assert!(read(&uci_root, "network").contains("option ipaddr '192.168.1.1/24'"));
    }

    #[tokio::test]
    async fn resolving_a_cidr_lan_keeps_the_address() {
        let (_tmp, uci_root, state) = setup();
        write_net(&uci_root, |net| {
            net.replace(
                "option ipaddr '192.168.1.1'\n\toption netmask '255.255.255.0'",
                "option ipaddr '192.168.1.1/16'",
            )
        });
        let report = adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        assert_eq!(report.lan, Some(Ipv4Addr::new(192, 168, 1, 1)));
        assert!(report.reload.network);
        let net = read(&uci_root, "network");
        assert!(net.contains("option ipaddr '192.168.1.1'"), "{net}");
        assert!(net.contains("option netmask '255.255.255.0'"), "{net}");
    }

    #[tokio::test]
    async fn resolving_a_dhcp_lan_readdresses_to_the_default() {
        let (_tmp, uci_root, state) = setup();
        write_net(&uci_root, |net| {
            net.replace(
                "config interface 'lan'\n\toption device 'br-lan'\n\toption proto 'static'",
                "config interface 'lan'\n\toption device 'br-lan'\n\toption proto 'dhcp'",
            )
        });
        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        // The fixture keeps a stale ipaddr under proto dhcp, as LuCI does.
        assert_eq!(preview.current_lan, Some(Ipv4Addr::new(192, 168, 1, 1)));
        assert_eq!(preview.lan, Some(Ipv4Addr::new(192, 168, 0, 1)));

        let report = adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        assert_eq!(report.lan, Some(Ipv4Addr::new(192, 168, 0, 1)));
        let net = read(&uci_root, "network");
        assert!(net.contains("option proto 'static'"), "{net}");
        assert!(net.contains("option ipaddr '192.168.0.1'"), "{net}");
        assert!(read(&uci_root, "dhcp").contains("option ra 'server'"));
    }

    #[tokio::test]
    async fn resolving_a_missing_lan_renames_the_candidate_and_its_references() {
        let (_tmp, uci_root, state) = setup();
        write_net(&uci_root, |net| {
            net.replace("config interface 'lan'", "config interface 'home'")
        });
        append_cfg(
            &uci_root,
            "network",
            "config route 'ipv4'\n\toption interface 'home'\n\toption target '10.11.0.0/16'\n\n\
             config route6 'ipv6'\n\toption interface 'home'\n\toption target 'fd00:abcd::/64'\n",
        );
        for (file, from, to) in [
            ("firewall", "'lan'", "'home'"),
            ("dhcp", "option interface\tlan", "option interface\thome"),
        ] {
            let text = read(&uci_root, file).replace(from, to);
            assert!(text.contains(to), "fixture lacks {from} in {file}");
            std::fs::write(uci_root.join(file), text).unwrap();
        }
        std::fs::write(
            uci_root.join("wireless"),
            "config wifi-device 'radio0'\n\toption type 'mac80211'\n\n\
             config wifi-iface 'default_radio0'\n\toption device 'radio0'\n\
             \toption network 'home'\n\toption mode 'ap'\n",
        )
        .unwrap();

        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        let c = &preview.conflicts[0];
        assert!(c.remedy.as_deref().unwrap().contains("'home'"), "{c:?}");

        let report = adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        assert_eq!(report.lan, Some(Ipv4Addr::new(192, 168, 1, 1)));
        let network = read(&uci_root, "network");
        assert!(has_section(&network, "interface", "lan"));
        assert_eq!(network.matches("option interface 'lan'").count(), 2);
        assert!(!network.contains("'home'"));
        assert!(read(&uci_root, "firewall").contains("'lan'"));
        assert!(!read(&uci_root, "dhcp").contains("home"));
        assert!(read(&uci_root, "wireless").contains("option network 'lan'"));
    }

    /// What OpenWrt 25.12's first boot writes for a board without Wi-Fi defaults.
    const STOCK_WIRELESS: &str = "\
config wifi-device 'radio0'
\toption type 'mac80211'
\toption path 'platform/soc/18000000.wifi'
\toption band '2g'
\toption channel '1'
\toption htmode 'HE20'

config wifi-iface 'default_radio0'
\toption device 'radio0'
\toption network 'lan'
\toption mode 'ap'
\toption ssid 'OpenWrt'
\toption encryption 'none'
\toption disabled '1'

config wifi-device 'radio1'
\toption type 'mac80211'
\toption path 'platform/soc/18000000.wifi+1'
\toption band '5g'
\toption channel '36'
\toption htmode 'HE80'

config wifi-iface 'default_radio1'
\toption device 'radio1'
\toption network 'lan'
\toption mode 'ap'
\toption ssid 'OpenWrt'
\toption encryption 'none'
\toption disabled '1'
";

    fn wifi_findings(uci_root: &Path) -> Vec<crate::config_check::ConfigFinding> {
        let arena = uciedit::Arena::new();
        let text: &str = arena.alloc(read(uci_root, "wireless"));
        crate::config_check::check_configs(vec![(
            "wireless".into(),
            uciedit::Config::parse_str(&arena, text),
        )])
    }

    #[tokio::test]
    async fn stock_wifi_switched_off_at_its_access_points_is_switched_off_at_the_radio() {
        let (_tmp, uci_root, state) = setup();
        std::fs::write(uci_root.join("wireless"), STOCK_WIRELESS).unwrap();
        assert!(!wifi_findings(&uci_root).is_empty());

        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        let notes: Vec<&str> = preview
            .changes
            .iter()
            .filter(|c| c.file == "wireless")
            .map(|c| c.what.as_str())
            .collect();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].starts_with("radio0: stays off"), "{notes:?}");
        assert!(notes[1].contains("'default_radio1'"), "{notes:?}");

        adopt(&uci_root, &state).await;
        let wireless = read(&uci_root, "wireless");
        assert_eq!(
            wireless.matches("option disabled '1'").count(),
            2,
            "{wireless}"
        );
        for radio in ["radio0", "radio1"] {
            let section = wireless
                .split("\n\n")
                .find(|s| s.starts_with(&format!("config wifi-device '{radio}'")))
                .unwrap();
            assert!(section.contains("option disabled '1'"), "{wireless}");
        }
        assert_eq!(wifi_findings(&uci_root), Vec::new());

        // A repair keeps an access point the user switched off afterwards.
        let luci_off = wireless.replace(
            "config wifi-iface 'default_radio0'\n",
            "config wifi-iface 'default_radio0'\n\toption disabled '1'\n",
        );
        std::fs::write(uci_root.join("wireless"), &luci_off).unwrap();
        let repair = adopt_configs(&uci_root, &state, APPLY).await.unwrap();
        assert!(
            repair.changes.iter().all(|c| c.file != "wireless"),
            "{:?}",
            repair.changes
        );
        assert_eq!(read(&uci_root, "wireless"), luci_off);
    }

    #[tokio::test]
    async fn dns_lan_starts_from_the_lans_leases() {
        let (tmp, uci_root, state) = setup();
        let leases = tmp.path().join("tmp");
        std::fs::create_dir_all(&leases).unwrap();
        let lan = "1893456000 aa:bb:cc:00:00:01 192.168.1.163 laptop 01:aa:bb:cc:00:00:01\n\
                   1893456000 aa:bb:cc:00:00:02 192.168.1.120 * *\n";
        std::fs::write(
            leases.join("dhcp.leases"),
            format!(
                "{lan}1893456000 aa:bb:cc:00:00:03 192.168.8.20 elsewhere *\n\
                 duid 00:01:00:01:2c:5f:aa:bb:cc:dd:ee:ff\n\
                 1893456000 1234 fd00::20 phone 00:01:00:01\n"
            ),
        )
        .unwrap();
        let report = adopt_configs(&uci_root, &state, APPLY).await.unwrap();
        let source = report.lan_leases.unwrap();
        let running = vec![("cfg01411c".into(), "/tmp/dhcp.leases".into())];
        let carried = leases.join("dhcp.leases.dns_lan");
        source
            .seed(report.lan.unwrap(), tmp.path(), &running)
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&carried).unwrap(), lan);

        std::fs::write(&carried, "").unwrap();
        source
            .seed(report.lan.unwrap(), tmp.path(), &running)
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&carried).unwrap(), "");
    }

    #[tokio::test]
    async fn the_lease_source_is_chosen_before_the_lan_and_its_dnsmasq_are_rewritten() {
        let (tmp, uci_root, state) = setup();
        let network = read(&uci_root, "network").replace("'lan'", "'inside'");
        std::fs::write(uci_root.join("network"), network).unwrap();
        let stock = read(&uci_root, "dhcp")
            .replace(
                "config dnsmasq\n",
                "config dnsmasq 'old_lan'\n\tlist interface 'inside'\n",
            )
            .replace("'/tmp/dhcp.leases'", "'/var/run/inside.leases'")
            .replace("option interface\tlan", "option interface\tinside");
        let dhcp = format!("config dnsmasq 'other'\n\tlist interface 'iot'\n\n{stock}");
        std::fs::write(uci_root.join("dhcp"), dhcp).unwrap();
        std::fs::create_dir_all(tmp.path().join("tmp")).unwrap();
        std::fs::create_dir_all(tmp.path().join("var/run")).unwrap();
        let lan = "1893456000 aa:bb:cc:00:00:01 192.168.1.163 laptop *\n";
        std::fs::write(tmp.path().join("var/run/inside.leases"), lan).unwrap();
        std::fs::write(tmp.path().join("tmp/dhcp.leases"), "").unwrap();
        let report = adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        assert!(!read(&uci_root, "dhcp").contains("config dnsmasq 'old_lan'"));
        report
            .lan_leases
            .unwrap()
            .seed(
                report.lan.unwrap(),
                tmp.path(),
                &[
                    ("other".into(), "/tmp/dhcp.leases".into()),
                    ("old_lan".into(), "/var/run/inside.leases".into()),
                ],
            )
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("tmp/dhcp.leases.dns_lan")).unwrap(),
            lan
        );
    }

    #[tokio::test]
    async fn leases_kept_on_flash_are_carried_although_adopt_moves_the_lease_file() {
        let (tmp, uci_root, state) = setup();
        let dhcp = read(&uci_root, "dhcp").replace("'/tmp/dhcp.leases'", "'/etc/dhcp.leases'");
        std::fs::write(uci_root.join("dhcp"), dhcp).unwrap();
        std::fs::create_dir_all(tmp.path().join("etc")).unwrap();
        std::fs::create_dir_all(tmp.path().join("tmp")).unwrap();
        let lan = "1893456000 aa:bb:cc:00:00:01 192.168.1.163 laptop *\n";
        std::fs::write(tmp.path().join("etc/dhcp.leases"), lan).unwrap();
        let report = adopt_configs(&uci_root, &state, APPLY).await.unwrap();
        assert!(!read(&uci_root, "dhcp").contains("/etc/dhcp.leases"));
        report
            .lan_leases
            .unwrap()
            .seed(
                report.lan.unwrap(),
                tmp.path(),
                &[("cfg01411c".into(), "/etc/dhcp.leases".into())],
            )
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("tmp/dhcp.leases.dns_lan")).unwrap(),
            lan
        );
    }

    #[tokio::test]
    async fn readdressing_does_not_import_leases_from_the_destination_subnet() {
        let (tmp, uci_root, state) = setup();
        let network = read(&uci_root, "network").replace("'192.168.1.1'", "'100.64.0.1'");
        std::fs::write(uci_root.join("network"), network).unwrap();
        let leases = tmp.path().join("tmp");
        std::fs::create_dir_all(&leases).unwrap();
        std::fs::write(
            leases.join("dhcp.leases"),
            "1893456000 aa:bb:cc:00:00:01 192.168.0.120 elsewhere *\n",
        )
        .unwrap();
        let report = adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        assert_ne!(report.lan, report.current_lan);
        report
            .lan_leases
            .unwrap()
            .seed(
                report.lan.unwrap(),
                tmp.path(),
                &[("cfg01411c".into(), "/tmp/dhcp.leases".into())],
            )
            .await
            .unwrap();
        assert!(!leases.join("dhcp.leases.dns_lan").exists());
    }

    #[tokio::test]
    async fn first_adopt_leaves_independent_access_point_switches_alone() {
        let (_tmp, uci_root, state) = setup();
        let wireless = format!(
            "{STOCK_WIRELESS}\n\
             config wifi-iface 'guest'\n\toption device 'radio0'\n\toption network 'lan'\n\
             \toption mode 'ap'\n\toption ssid 'Guest'\n\toption disabled '1'\n"
        )
        .replace(
            "option device 'radio1'\n\toption network 'lan'",
            "option device 'radio1'\n\toption network 'iot'",
        );
        std::fs::write(uci_root.join("wireless"), &wireless).unwrap();
        let report = adopt(&uci_root, &state).await;
        assert!(report.changes.iter().all(|c| c.file != "wireless"));
        assert_eq!(read(&uci_root, "wireless"), wireless);
    }

    #[tokio::test]
    async fn a_radio_with_something_still_switched_on_keeps_its_switches() {
        let (_tmp, uci_root, state) = setup();
        let wireless = format!(
            "{STOCK_WIRELESS}\n\
             config wifi-iface 'guest'\n\toption device 'radio0'\n\toption network 'lan'\n\
             \toption mode 'ap'\n\toption ssid 'Guest'\n\toption encryption 'none'\n"
        )
        .replace(
            "config wifi-iface 'default_radio1'\n\toption device 'radio1'\n\toption network 'lan'\n\
             \toption mode 'ap'",
            "config wifi-iface 'default_radio1'\n\toption device 'radio1'\n\toption network 'lan'\n\
             \toption mode 'sta'",
        );
        assert!(wireless.contains("option mode 'sta'"));
        std::fs::write(uci_root.join("wireless"), &wireless).unwrap();
        let report = adopt(&uci_root, &state).await;
        assert!(
            report.changes.iter().all(|c| c.file != "wireless"),
            "{:?}",
            report.changes
        );
        assert_eq!(read(&uci_root, "wireless"), wireless);
    }

    #[tokio::test]
    async fn a_lan_on_a_bare_port_is_bridged_when_resolved() {
        let (_tmp, uci_root, state) = setup();
        write_net(&uci_root, |net| {
            net.replace("option name 'br-lan'", "option name 'switch0'")
                .replace(
                    "config interface 'lan'\n\toption device 'br-lan'",
                    "config interface 'lan'\n\toption device 'eth0'",
                )
        });
        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        assert!(
            preview.conflicts.iter().any(|c| c.found.contains("'eth0'")),
            "{:?}",
            preview.conflicts
        );
        adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        let net = read(&uci_root, "network");
        assert!(net.contains("option device 'br-lan'"), "{net}");
        assert!(net.contains("list ports 'eth0'"), "{net}");
    }

    #[tokio::test]
    async fn an_alternate_lan_bridge_blocks_adoption() {
        assert_refuses(
            |net| net.replace("br-lan", "br-home"),
            "IPv6 VPN return marking",
        )
        .await;
    }

    #[tokio::test]
    async fn a_taken_bridge_name_is_never_reused() {
        let (_tmp, uci_root, state) = setup();
        write_net(&uci_root, |net| {
            net.replace(
                "config interface 'lan'\n\toption device 'br-lan'",
                "config interface 'lan'\n\toption device 'eth0'",
            )
        });
        let before = read(&uci_root, "network");
        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        assert!(
            preview.blockers().next().is_some(),
            "{:?}",
            preview.conflicts
        );
        assert!(adopt_configs(&uci_root, &state, RESOLVE).await.is_err());
        assert_eq!(read(&uci_root, "network"), before);
    }

    #[tokio::test]
    async fn a_first_adopt_needs_a_root_password() {
        let (_tmp, uci_root, state) = setup();
        std::fs::write(shadow_beside(&uci_root), "root:::0:99999:7:::\n").unwrap();
        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        assert!(
            only_password_blocks(&preview, true),
            "{:?}",
            preview.conflicts
        );
        assert!(adopt_configs(&uci_root, &state, RESOLVE).await.is_err());
        assert!(!state.exists(), "a refused adopt left a snapshot");
        assert!(read(&uci_root, "uhttpd").contains("0.0.0.0:80"));

        std::fs::write(shadow_beside(&uci_root), "root:$6$salt$hash:19000::::::\n").unwrap();
        adopt(&uci_root, &state).await;
        std::fs::write(shadow_beside(&uci_root), "root:::0:99999:7:::\n").unwrap();
        let repair = adopt_configs(&uci_root, &state, APPLY).await.unwrap();
        assert!(repair.conflicts.is_empty(), "{:?}", repair.conflicts);
    }

    #[tokio::test]
    async fn only_an_unadopted_package_install_awaits_adoption() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let uci_root = root.join("etc/config");
        std::fs::create_dir_all(&uci_root).unwrap();
        assert!(
            !awaits_adoption(root).await.unwrap(),
            "a host without the package"
        );

        stage_package(root);
        assert!(awaits_adoption(root).await.unwrap(), "unstamped");
        record_adopted(&uci_root).await.unwrap();
        assert!(!awaits_adoption(root).await.unwrap(), "adopted");

        std::fs::remove_file(uci_root.join(STARTWRT_CONFIG)).unwrap();
        assert!(awaits_adoption(root).await.unwrap(), "record lost");
        stage_image(root);
        assert!(!awaits_adoption(root).await.unwrap(), "firmware image");
    }

    #[tokio::test]
    async fn the_held_services_stay_recorded_until_adoption() {
        let (_tmp, uci_root, _state) = setup();
        std::fs::write(
            uci_root.join(STARTWRT_CONFIG),
            "config install 'install'\n\toption mode 'apk'\n\toption held 'dbus nlbwmon'\n",
        )
        .unwrap();
        write_install(&uci_root, false, MODE_APK).await.unwrap();
        assert!(read(&uci_root, STARTWRT_CONFIG).contains("option held 'dbus nlbwmon'"));

        record_adopted(&uci_root).await.unwrap();
        let adopted = read(&uci_root, STARTWRT_CONFIG);
        assert!(!adopted.contains("held"), "{adopted}");
        assert!(read_install(&uci_root).await.unwrap().adopted);
    }

    #[tokio::test]
    async fn a_restored_backup_keeps_this_routers_install_record() {
        let (_tmp, uci_root, state) = setup();
        adopt(&uci_root, &state).await;
        let install = read_install(&uci_root).await.unwrap();
        std::fs::write(
            uci_root.join(STARTWRT_CONFIG),
            "config preferences 'preferences'\n\toption theme 'dark'\n",
        )
        .unwrap();
        assert!(!read_install(&uci_root).await.unwrap().adopted);

        keep_install(&uci_root, &install).await.unwrap();
        let kept = read_install(&uci_root).await.unwrap();
        assert!(kept.adopted);
        assert_eq!(kept.mode, MODE_APK);
        assert!(read(&uci_root, STARTWRT_CONFIG).contains("option theme 'dark'"));
    }

    #[tokio::test]
    async fn a_restored_backup_brings_no_install_record_of_its_own() {
        let (_tmp, uci_root, _state) = setup();
        let restored = "config preferences 'preferences'\n\toption theme 'dark'\n\n\
                        config install 'install'\n\toption mode 'apk'\n\toption adopted '1'\n";

        std::fs::write(uci_root.join(STARTWRT_CONFIG), restored).unwrap();
        keep_install(&uci_root, &UciInstall::default())
            .await
            .unwrap();
        let unstamped = read(&uci_root, STARTWRT_CONFIG);
        assert!(!unstamped.contains("install"), "{unstamped}");
        assert!(unstamped.contains("option theme 'dark'"));

        std::fs::write(uci_root.join(STARTWRT_CONFIG), restored).unwrap();
        let guest = UciInstall {
            mode: MODE_APK.into(),
            adopted: false,
        };
        keep_install(&uci_root, &guest).await.unwrap();
        let kept = read_install(&uci_root).await.unwrap();
        assert!(!kept.adopted);
        assert_eq!(kept.mode, MODE_APK);
    }

    #[tokio::test]
    async fn a_smartdns_configuration_of_the_users_own_is_saved_before_adoption_replaces_it() {
        let (_tmp, uci_root, state) = setup();
        let conf = smartdns_conf_beside(&uci_root);
        std::fs::create_dir_all(conf.parent().unwrap()).unwrap();
        std::fs::write(&conf, "bind [::]:6053\nserver 9.9.9.9\n").unwrap();

        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        let conflict = preview
            .conflicts
            .iter()
            .find(|c| c.file == SMARTDNS_AREA)
            .expect("no smartdns conflict");
        assert!(conflict.remedy.is_some());
        assert!(adopt_configs(&uci_root, &state, APPLY).await.is_err());
        assert!(!state.exists(), "a refused adopt saved something");

        let changed = "bind [::]:6053\nserver 1.1.1.1\n";
        std::fs::write(&conf, changed).unwrap();
        let confirm = |plan| Options {
            plan: Some(plan),
            ..RESOLVE
        };
        let error = adopt_configs(&uci_root, &state, confirm(preview.plan))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("changed since"), "{error}");
        assert!(!state.exists());

        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        adopt_configs(&uci_root, &state, confirm(preview.plan))
            .await
            .unwrap();
        record_adopted(&uci_root).await.unwrap();
        assert_eq!(
            read(&state.join(STOCK_CONFIG_DIR), STOCK_SMARTDNS_CONF),
            changed
        );
        let repair = adopt_configs(&uci_root, &state, APPLY).await.unwrap();
        assert!(repair.conflicts.is_empty(), "{:?}", repair.conflicts);
    }

    #[tokio::test]
    async fn a_configuration_startwrt_generated_is_no_conflict() {
        let (_tmp, uci_root, state) = setup();
        let conf = smartdns_conf_beside(&uci_root);
        std::fs::create_dir_all(conf.parent().unwrap()).unwrap();
        std::fs::write(&conf, crate::dns::generate_smartdns_conf(&[])).unwrap();
        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        assert!(preview.conflicts.is_empty(), "{:?}", preview.conflicts);
    }

    #[tokio::test]
    async fn a_file_the_removal_put_back_is_saved_again_at_the_next_install() {
        let (_tmp, uci_root, state) = setup();
        let prepare = Options {
            dry_run: false,
            resolve: false,
            scope: Scope::Guest,
            plan: None,
        };
        adopt_configs(&uci_root, &state, prepare).await.unwrap();
        let snapshot = state.join(STOCK_CONFIG_DIR);
        let stock_uhttpd = read(&snapshot, "uhttpd");
        let stock_network = read(&snapshot, "network");

        let edited = format!("{stock_uhttpd}# edited after the removal\n");
        std::fs::write(uci_root.join("uhttpd"), &edited).unwrap();
        write_net(&uci_root, |net| net.replace("192.168.1.1", "192.168.7.1"));
        std::fs::remove_file(snapshot.join("uhttpd")).unwrap();
        let unlisted: String = read(&snapshot, STOCK_MANIFEST)
            .lines()
            .filter(|line| !line.starts_with("uhttpd "))
            .map(|line| format!("{line}\n"))
            .collect();
        std::fs::write(snapshot.join(STOCK_MANIFEST), unlisted).unwrap();

        adopt_configs(&uci_root, &state, prepare).await.unwrap();
        assert_eq!(read(&snapshot, "uhttpd"), edited);
        assert_eq!(read(&snapshot, "network"), stock_network);
        assert!(read(&snapshot, STOCK_MANIFEST).contains("uhttpd present"));
    }

    #[test]
    fn dependency_configs_match_the_package_scripts() {
        let script = include_str!("../../../../package/startwrt/files/packages.sh");
        let listed = script
            .lines()
            .find_map(|line| line.strip_prefix("dependency_configs='"))
            .and_then(|rest| rest.strip_suffix('\''))
            .expect("dependency_configs");
        let configs: Vec<&str> = listed
            .split_whitespace()
            .map(|entry| entry.split(':').next().unwrap())
            .collect();
        assert_eq!(configs, DEPENDENCY_CONFIGS);
    }

    #[tokio::test]
    async fn a_config_created_before_confirming_is_saved() {
        let (_tmp, uci_root, state) = setup();
        adopt_configs(
            &uci_root,
            &state,
            Options {
                dry_run: false,
                resolve: false,
                scope: Scope::Guest,
                plan: None,
            },
        )
        .await
        .unwrap();
        let snapshot = state.join(STOCK_CONFIG_DIR);
        assert!(read(&snapshot, STOCK_MANIFEST).contains("wireless absent"));
        std::fs::write(uci_root.join("wireless"), "config wifi-device 'radio0'\n").unwrap();
        std::fs::write(uci_root.join("ddns"), "config ddns 'global'\n").unwrap();

        adopt(&uci_root, &state).await;
        let manifest = read(&snapshot, STOCK_MANIFEST);
        assert!(manifest.contains("wireless present"), "{manifest}");
        assert!(read(&snapshot, "wireless").contains("radio0"));
        assert!(manifest.contains("ddns absent"), "{manifest}");
        assert!(manifest.contains("startwrt absent"), "{manifest}");
    }

    #[tokio::test]
    async fn a_failed_first_adopt_stays_a_first_adopt() {
        let (_tmp, uci_root, state) = setup();
        let first = adopt_configs(&uci_root, &state, APPLY).await.unwrap();
        assert!(first.first_adopt);
        let retry = adopt_configs(&uci_root, &state, APPLY).await.unwrap();
        assert!(
            retry.first_adopt,
            "the opt-in was recorded before `apply` finished"
        );
        assert!(read(&uci_root, "dhcp").contains("option ra 'server'"));
        assert_eq!(
            read(&state.join(STOCK_CONFIG_DIR), "dhcp"),
            STOCK.iter().find(|(n, _)| *n == "dhcp").unwrap().1,
            "the retry replaced the stock snapshot with adopted files"
        );
    }

    #[tokio::test]
    async fn the_snapshot_follows_edits_made_before_confirming() {
        let (_tmp, uci_root, state) = setup();
        adopt_configs(
            &uci_root,
            &state,
            Options {
                dry_run: false,
                resolve: false,
                scope: Scope::Guest,
                plan: None,
            },
        )
        .await
        .unwrap();
        let snapshot = state.join(STOCK_CONFIG_DIR);
        let stock_uhttpd = read(&snapshot, "uhttpd");
        write_net(&uci_root, |net| net.replace("192.168.1.1", "192.168.7.1"));

        adopt(&uci_root, &state).await;
        assert!(read(&snapshot, "network").contains("192.168.7.1"));
        assert_eq!(read(&snapshot, "uhttpd"), stock_uhttpd);
    }

    #[tokio::test]
    async fn listeners_spelled_as_options_move_too() {
        let (_tmp, uci_root, state) = setup();
        write_cfg(&uci_root, "uhttpd", |uhttpd| {
            let kept: String = uhttpd
                .lines()
                .filter(|line| !line.contains("list listen_http"))
                .map(|line| format!("{line}\n"))
                .collect();
            kept.replacen(
                "config uhttpd main\n",
                "config uhttpd main\n\toption listen_http '0.0.0.0:80 [::]:80'\n",
                1,
            )
        });
        assert!(read(&uci_root, "uhttpd").contains("option listen_http"));
        adopt(&uci_root, &state).await;
        let uhttpd = read(&uci_root, "uhttpd");
        assert!(uhttpd.contains("127.0.0.1:8080"), "{uhttpd}");
        assert!(uhttpd.contains("[::1]:8080"), "{uhttpd}");
        assert!(!uhttpd.contains(":80'"), "{uhttpd}");
    }

    #[tokio::test]
    async fn a_repair_leaves_ipv6_switched_off() {
        let (_tmp, uci_root, state) = setup();
        adopt(&uci_root, &state).await;
        let off: String = read(&uci_root, "network")
            .lines()
            .filter(|line| !line.contains("ip6assign"))
            .map(|line| format!("{line}\n"))
            .collect();
        std::fs::write(uci_root.join("network"), &off).unwrap();
        let report = adopt(&uci_root, &state).await;
        assert!(report.changes.is_empty(), "{:?}", report.changes);
        assert_eq!(read(&uci_root, "network"), off);
    }

    #[tokio::test]
    async fn a_lan_without_a_pool_gets_one_only_with_consent() {
        let (_tmp, uci_root, state) = setup();
        write_cfg(&uci_root, "dhcp", |dhcp| {
            dhcp.split("config dhcp lan").next().unwrap().to_string()
        });
        assert!(adopt_configs(&uci_root, &state, APPLY).await.is_err());
        assert!(!read(&uci_root, "dhcp").contains("config dhcp"));

        adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        let bytes = uciedit::read_all(&uci_root, &["dhcp"]).await.unwrap();
        let arena = Arena::new();
        let cfgs = bytes.parse(&arena).unwrap();
        let pool = cfgs["dhcp"]
            .sections
            .iter()
            .find(|s| s.name().as_deref() == Some("lan"))
            .unwrap()
            .get_typed::<uciedit::openwrt::Dhcp>()
            .unwrap()
            .unwrap();
        assert_eq!((pool.start, pool.limit), (100, 150));
    }

    #[tokio::test]
    async fn replacing_the_lans_ipv6_announcements_needs_consent() {
        let (_tmp, uci_root, state) = setup();
        write_cfg(&uci_root, "dhcp", |dhcp| {
            dhcp.replacen(
                "option leasetime\t12h\n",
                "option leasetime\t12h\n\toption ra 'relay'\n",
                1,
            )
        });
        assert!(read(&uci_root, "dhcp").contains("option ra 'relay'"));
        assert!(adopt_configs(&uci_root, &state, APPLY).await.is_err());
        assert!(read(&uci_root, "dhcp").contains("option ra 'relay'"));
        adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        assert!(read(&uci_root, "dhcp").contains("option ra 'server'"));
    }

    #[tokio::test]
    async fn resolving_two_dnsmasq_instances_keeps_the_first() {
        let (_tmp, uci_root, state) = setup();
        let (_, stock_dhcp) = STOCK.iter().find(|(n, _)| *n == "dhcp").unwrap();
        std::fs::write(
            uci_root.join("dhcp"),
            format!("{stock_dhcp}\nconfig dnsmasq 'second'\n\toption port '5353'\n"),
        )
        .unwrap();
        adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        let dhcp = read(&uci_root, "dhcp");
        assert!(!dhcp.contains("'second'"), "{dhcp}");
        assert_eq!(dhcp.matches("config dnsmasq").count(), 1, "{dhcp}");
    }

    #[tokio::test]
    async fn a_disabled_lan_pool_and_dns_are_conflicts() {
        let (_tmp, uci_root, state) = setup();
        let dhcp = read(&uci_root, "dhcp")
            .replace("config dnsmasq\n", "config dnsmasq\n\toption port '0'\n")
            .replace(
                "config dhcp lan\n",
                "config dhcp lan\n\toption ignore '1'\n",
            );
        assert!(
            dhcp.contains("option port '0'") && dhcp.contains("option ignore '1'"),
            "{dhcp}"
        );
        std::fs::write(uci_root.join("dhcp"), dhcp).unwrap();
        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        assert_eq!(preview.conflicts.len(), 2, "{:?}", preview.conflicts);
        assert!(adopt_configs(&uci_root, &state, APPLY).await.is_err());
        adopt_configs(&uci_root, &state, RESOLVE).await.unwrap();
        let dhcp = read(&uci_root, "dhcp");
        assert!(
            !dhcp.contains("option port '0'") && !dhcp.contains("option ignore '1'"),
            "{dhcp}"
        );
    }

    #[tokio::test]
    async fn preview_enumerates_conflicts_behind_a_network_conflict() {
        let (_tmp, uci_root, state) = setup();
        write_net(&uci_root, |net| {
            net.replace(
                "config interface 'lan'\n\toption device 'br-lan'\n\toption proto 'static'",
                "config interface 'lan'\n\toption device 'br-lan'\n\toption proto 'dhcp'",
            )
        });
        let dhcp = read(&uci_root, "dhcp")
            .replace("config dnsmasq\n", "config dnsmasq\n\toption port '0'\n");
        std::fs::write(uci_root.join("dhcp"), dhcp).unwrap();
        let before = read(&uci_root, "dhcp");

        let preview = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        let files: Vec<&str> = preview.conflicts.iter().map(|c| c.file.as_str()).collect();
        assert_eq!(files, ["network", "dhcp"], "{:?}", preview.conflicts);
        assert_eq!(preview.current_lan, Some(Ipv4Addr::new(192, 168, 1, 1)));
        assert_eq!(read(&uci_root, "dhcp"), before, "preview wrote dhcp");
        assert!(!read_install(&uci_root).await.unwrap().adopted);
    }

    #[tokio::test]
    async fn guest_scope_moves_luci_and_nothing_else() {
        let (_tmp, uci_root, state) = setup();
        let before: Vec<String> = ["network", "dhcp", "firewall", "nlbwmon"]
            .iter()
            .map(|f| read(&uci_root, f))
            .collect();
        let report = adopt_configs(
            &uci_root,
            &state,
            Options {
                dry_run: false,
                resolve: false,
                scope: Scope::Guest,
                plan: None,
            },
        )
        .await
        .unwrap();
        assert!(
            report
                .changes
                .iter()
                .all(|c| matches!(c.file.as_str(), "uhttpd" | "luci")),
            "{:?}",
            report.changes
        );
        assert!(read(&uci_root, "uhttpd").contains(":8080"));
        for (f, b) in ["network", "dhcp", "firewall", "nlbwmon"]
            .iter()
            .zip(before)
        {
            assert_eq!(read(&uci_root, f), b, "{f} changed");
        }
        let install = read_install(&uci_root).await.unwrap();
        assert_eq!(install.mode, MODE_APK);
        assert!(!install.adopted, "guest scope must not opt in");
        assert!(state.join(STOCK_CONFIG_DIR).join(STOCK_MANIFEST).exists());
        assert!(
            !state.join(STOCK_CONFIG_DIR).join(STOCK_ADOPTED).exists(),
            "removal would keep a never-adopted router's snapshot"
        );

        adopt(&uci_root, &state).await;
        assert!(state.join(STOCK_CONFIG_DIR).join(STOCK_ADOPTED).exists());
    }

    #[tokio::test]
    async fn firstboot_config_satisfies_every_assertion() {
        let (tmp, uci_root, state) = setup();
        let src = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("firstboot_config");
        for name in assert::ASSERTED {
            let from = src.join(name);
            if from.exists() {
                std::fs::copy(&from, uci_root.join(name)).unwrap();
            }
        }
        // OpenWrt's firstboot resolves the 'auto' ULA before anything reads it.
        let network = read(&uci_root, "network").replace("'auto'", "'fd00:1:2::/48'");
        std::fs::write(uci_root.join("network"), network).unwrap();

        let report = adopt_configs(&uci_root, &state, Options::PREVIEW)
            .await
            .unwrap();
        assert!(
            report.changes.is_empty() && report.conflicts.is_empty(),
            "firstboot_config no longer satisfies adopt's requirements — add the \
             new requirement to backend/firstboot_config/ too: {:?} {:?}",
            report.changes,
            report.conflicts
        );
        drop(tmp);
    }
}
