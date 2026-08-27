//! Post-install takeover for package-mode installs (`startwrt-cli adopt`).
//!
//! On the K1 image, StartWRT's configuration is baked into `/etc/config` at
//! image build time (`build/stage-files.sh`). An apk install lands on a router
//! with a live stock configuration instead — someone's working router, with
//! their hostname, firewall rules, DHCP reservations and SSH settings on it.
//! So adoption **asserts** the handful of things StartWRT requires and leaves
//! everything else exactly as it was; see [`assert`] for the audited set and
//! the reasoning behind each entry. The deferred guest-mode feature moves only
//! the *trigger* (postinst → opt-in UI screen); this stays its backend.
//!
//! Two files are still handled outside the assertion set: `wireless` (the
//! daemon's own restore/configure flow owns SSID and key, and radio paths are
//! board-specific) and StartWRT's own `startwrt` config, which carries the
//! install state below.

pub mod assert;

use std::net::Ipv4Addr;
use std::path::Path;

use uciedit::{Arena, TypedSection};

use crate::prelude::*;

pub const STATE_DIR: &str = "/etc/startwrt";

/// StartWRT's own UCI config, which carries the install state alongside
/// everything else the daemon keeps there.
const STARTWRT_CONFIG: &str = "startwrt";
/// Named section holding [`UciInstall`].
const INSTALL_SECTION: &str = "install";

/// Where the stock `/etc/config` files are saved aside at first adopt, under
/// [`STATE_DIR`]. First adopt is the only moment they are still untouched.
const STOCK_CONFIG_DIR: &str = "stock-config";
/// Records which of those files existed beforehand, so a revert knows which to
/// restore and which to delete.
const STOCK_MANIFEST: &str = ".manifest";
/// Configs saved aside: the ones adopt asserts, plus the two the daemon edits
/// on its own (`ddns` is keyed on a section named `wan`, which can collide with
/// an existing service). `system`, `rpcd` and `dropbear` are not saved because
/// nothing touches them.
const SAVED: &[&str] = &[
    "network", "dhcp", "firewall", "uhttpd", "luci", "nlbwmon", "ddns", "wireless",
];

/// How StartWRT got onto this router. `image` is a Start9 firmware image
/// (config baked at build time, registry OTA applies); `apk` is the package
/// on someone else's OpenWrt (updated with `apk`, and revertible).
pub const MODE_IMAGE: &str = "image";
pub const MODE_APK: &str = "apk";

/// Our smartdns init script under the name the apk owns (the image overwrites
/// the stock `/etc/init.d/smartdns` in place instead; see `dns.rs`).
pub const OWNED_SMARTDNS_INIT: &str = "/etc/init.d/startwrt-smartdns";

/// The only LAN shape StartWRT can manage: profile subnets are derived as /24s
/// inside the LAN's /16 (`profiles.rs`), and `lan::LAN_NETMASK` is a constant.
pub const LAN_NETMASK: Ipv4Addr = Ipv4Addr::new(255, 255, 255, 0);
const LAN_IP6ASSIGN: &str = "60";
/// Persistent, and in `keep.d` — nlbwmon's default lives on tmpfs.
const NLBWMON_DATA_DIR: &str = "/etc/nlbwmon/data";

/// `config install 'install'` in `/etc/config/startwrt` — install mode and
/// opt-in state.
///
/// This lives in UCI rather than a marker file under [`STATE_DIR`] for one
/// load-bearing reason: `sysupgrade` preserves `/etc/config` unconditionally,
/// while anything else needs a `keep.d` entry to survive. A stock sysupgrade
/// strips packages but keeps config, so the reinstall that follows it must
/// still see `adopted` — otherwise the stock save below would capture
/// StartWRT's own config as if it were the router's original.
#[derive(Debug, Default, TypedSection)]
#[uci(ty = "install")]
pub struct UciInstall {
    /// [`MODE_IMAGE`] or [`MODE_APK`]; empty when unstamped.
    #[uci(default)]
    pub mode: String,
    /// Whether the user has handed this router to StartWRT.
    #[uci(default)]
    pub adopted: bool,
}

/// One thing adopt changed, as the operator sees it.
#[derive(Debug, Clone)]
pub struct AdoptChange {
    pub file: &'static str,
    pub what: String,
}

/// Which services the changes call for. Reloading is driven off this rather
/// than off "is this the first adopt?", so a repair on a later run still
/// restarts what it touched.
#[derive(Debug, Default, Clone, Copy)]
pub struct ReloadSet {
    pub network: bool,
    pub dnsmasq: bool,
    pub odhcpd: bool,
    pub firewall: bool,
    pub uhttpd: bool,
}

#[derive(Debug, Default)]
pub struct AdoptReport {
    pub first_adopt: bool,
    /// The LAN address adopt converged on — the router's existing one.
    pub lan: Option<Ipv4Addr>,
    pub changes: Vec<AdoptChange>,
    pub warnings: Vec<String>,
    pub reload: ReloadSet,
}

impl AdoptReport {
    fn note(&mut self, file: &'static str, what: impl Into<String>) {
        self.changes.push(AdoptChange {
            file,
            what: what.into(),
        });
    }

    fn warn(&mut self, message: String) {
        self.warnings.push(message);
    }

    /// Files the assertions actually changed. Everything else is dropped from
    /// the write set — `write_all` opens each file with `create(true)`, so
    /// keeping an untouched config in the set would churn its mtime, and
    /// keeping one that never existed would create it empty.
    fn touched(&self, file: &str) -> bool {
        self.changes.iter().any(|c| c.file == file)
    }
}

/// Read the install state. A missing config, missing section, or unparsable
/// file all read as "unstamped, not adopted" — the state this router is in
/// before anything has claimed it.
pub async fn read_install(uci_root: &Path) -> Result<UciInstall, Error> {
    // The read is awaited before the arena exists: an `Arena` held across an
    // await would make every caller's future non-Send, and these callers are
    // RPC handlers.
    let Ok(bytes) = uciedit::read_all(uci_root, &[STARTWRT_CONFIG]).await else {
        return Ok(UciInstall::default());
    };
    let arena = Arena::new();
    let Ok(cfgs) = bytes.parse(&arena) else {
        return Ok(UciInstall::default());
    };
    let mut install = UciInstall::default();
    cfgs[STARTWRT_CONFIG].try_each(|name, i: UciInstall| {
        if name == Some(INSTALL_SECTION) {
            install = i;
        }
        Ok::<_, Error>(())
    })?;
    Ok(install)
}

/// Whether registry (firmware image) updates apply to this install.
///
/// Only an image install can take one: the payload is a whole-device
/// `sysupgrade` for a specific board. An unstamped router reads as package
/// mode deliberately — the failure it guards against is flashing a K1 image
/// onto someone else's router, which is unrecoverable, while the cost of
/// being wrong the other way is an image install updating by hand.
pub async fn registry_updates_apply(uci_root: &Path) -> bool {
    match read_install(uci_root).await {
        Ok(install) => install.mode == MODE_IMAGE,
        Err(e) => {
            tracing::warn!("install mode unreadable ({e}); assuming package mode");
            false
        }
    }
}

/// Record the install state, preserving every other section in
/// `/etc/config/startwrt` (profiles, VPNs, preferences, …). `mode` is only
/// written when the section carries none yet: the installer stamps it, and a
/// later adopt must not relabel a router.
async fn write_install(uci_root: &Path, adopted: bool, mode_if_unset: &str) -> Result<(), Error> {
    let mut retries = 4;
    loop {
        let bytes = uciedit::read_all(uci_root, &[STARTWRT_CONFIG]).await?;
        let frozen = {
            let arena = Arena::new();
            let mut cfgs = bytes.parse(&arena)?;
            let mut install = UciInstall::default();
            cfgs[STARTWRT_CONFIG].try_each(|name, i: UciInstall| {
                if name == Some(INSTALL_SECTION) {
                    install = i;
                }
                Ok::<_, Error>(())
            })?;
            if install.mode.is_empty() {
                install.mode = mode_if_unset.to_string();
            }
            install.adopted = adopted;
            cfgs[STARTWRT_CONFIG]
                .sections
                .retain(|s| s.name().as_deref() != Some(INSTALL_SECTION));
            cfgs[STARTWRT_CONFIG].append(&install, Some(INSTALL_SECTION))?;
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

/// Snapshot the router's configuration at first adopt, under
/// `<state_dir>/stock-config/`, with a manifest recording which files existed.
///
/// The manifest is what makes a revert complete: without it there is no way to
/// tell a config StartWRT modified from one it created, so a restore would
/// leave StartWRT's own files behind. Never overwrites an existing snapshot —
/// the first one is the only true one.
async fn save_stock_configs(uci_root: &Path, state_dir: &Path) -> Result<(), Error> {
    let dir = state_dir.join(STOCK_CONFIG_DIR);
    let manifest_path = dir.join(STOCK_MANIFEST);
    if manifest_path.exists() {
        return Ok(());
    }
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| Error::new(eyre!("adopt: creating {dir:?}: {e}"), ErrorKind::Filesystem))?;

    let mut manifest = String::new();
    for name in SAVED {
        let src = uci_root.join(name);
        if !src.exists() {
            manifest.push_str(&format!("{name} absent\n"));
            continue;
        }
        if let Err(e) = tokio::fs::copy(&src, dir.join(name)).await {
            tracing::warn!("adopt: saving stock '{name}': {e}");
            continue;
        }
        manifest.push_str(&format!("{name} present\n"));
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

/// Pure(-on-directories) core of adopt: assert StartWRT's requirements under
/// `uci_root` in one transaction, snapshot the stock config under `state_dir`,
/// and record the opt-in. No services are touched — that's [`run_adopt`]'s job
/// — so tests drive this on temp dirs.
///
/// With `dry_run`, nothing is written at all: the report describes what would
/// change, and a blocking requirement still surfaces as an error.
pub async fn adopt_configs(
    uci_root: &Path,
    state_dir: &Path,
    dry_run: bool,
) -> Result<AdoptReport, Error> {
    let install = read_install(uci_root).await?;
    let mut report = AdoptReport {
        first_adopt: !install.adopted,
        ..Default::default()
    };

    if report.first_adopt && !dry_run {
        save_stock_configs(uci_root, state_dir).await?;
    }

    let mut retries = 4;
    loop {
        let bytes = uciedit::read_all(uci_root, assert::ASSERTED).await?;
        let frozen = {
            let arena = Arena::new();
            let mut cfgs = bytes.parse(&arena)?;
            // A failed assertion abandons the whole set unwritten, so a router
            // adopt refuses to manage is left exactly as it was.
            assert::assert_all(&mut cfgs, &arena, report.first_adopt, &mut report)?;
            for name in assert::ASSERTED {
                if !report.touched(name) {
                    cfgs.remove(name);
                }
            }
            cfgs.freeze()
        };
        if dry_run {
            return Ok(report);
        }
        match uciedit::write_all(uci_root, frozen).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                // Assertions re-run from scratch on the retry.
                report.changes.clear();
                report.warnings.clear();
                report.reload = ReloadSet::default();
                continue;
            }
            Err(err) => return Err(err.into()),
            Ok(()) => break,
        }
    }

    // Only reached on a live system, which the image's config never is.
    write_install(uci_root, true, MODE_APK).await?;

    Ok(report)
}

/// Effectful adopt, as run by the package postinst (and the CLI): assert the
/// requirements, migrate the smartdns service to our owned init, reload what
/// changed, and enable and start the daemon.
pub async fn run_adopt(dry_run: bool) -> Result<(), Error> {
    let report = adopt_configs(Path::new("/etc/config"), Path::new(STATE_DIR), dry_run).await?;

    if report.changes.is_empty() {
        println!("StartWRT: this router already satisfies everything StartWRT needs.");
    } else {
        println!(
            "StartWRT {}:",
            if dry_run { "would change" } else { "changed" }
        );
        for change in &report.changes {
            println!("  {}: {}", change.file, change.what);
        }
    }
    for warning in &report.warnings {
        println!("  note: {warning}");
    }
    if let Some(lan) = report.lan {
        println!("StartWRT is reachable at http://{lan}/ (LuCI at http://{lan}/luci).");
    }
    if dry_run {
        println!("Dry run — nothing was changed. Run `startwrt-cli adopt` to apply.");
        return Ok(());
    }

    // Migrate DNS to our generated-config smartdns service. The stock service
    // may be stopped/disabled already (or absent) — best-effort.
    if Path::new(OWNED_SMARTDNS_INIT).exists() {
        for arg in ["stop", "disable"] {
            let _ = crate::run_quiet_async(
                tokio::process::Command::new("/etc/init.d/smartdns").arg(arg),
            )
            .await;
        }
        let _ =
            crate::run_quiet_async(tokio::process::Command::new(OWNED_SMARTDNS_INIT).arg("enable"))
                .await;
        // No conf is generated here: without groups smartdns must stay down
        // (its init refuses to start without /etc/smartdns/smartdns.conf,
        // which would otherwise steal :53 from dnsmasq). The daemon writes
        // the conf and restarts the service when DNS config calls for it.
    }

    for (service, arg, wanted) in [
        ("network", "reload", report.reload.network),
        ("firewall", "reload", report.reload.firewall),
        ("dnsmasq", "restart", report.reload.dnsmasq),
        ("odhcpd", "restart", report.reload.odhcpd),
        // The rewritten config moves LuCI off :80, but the running instance
        // keeps the port until it re-reads it — and the daemon binds :80 as
        // soon as it starts.
        ("uhttpd", "restart", report.reload.uhttpd),
    ] {
        if wanted {
            let _ = crate::run_quiet_async(
                tokio::process::Command::new(format!("/etc/init.d/{service}")).arg(arg),
            )
            .await;
        }
    }
    wait_for_port_80().await;

    let _ =
        crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/startwrt").arg("enable"))
            .await;
    let _ =
        crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/startwrt").arg("restart"))
            .await;
    Ok(())
}

/// uhttpd takes a moment to drop :80 after its restart. Waiting here turns
/// what would otherwise be a bare `Address already in use` from the daemon
/// into either success or a message naming the cause.
async fn wait_for_port_80() {
    use std::net::{Ipv6Addr, SocketAddr};
    let addr = SocketAddr::from((Ipv6Addr::UNSPECIFIED, 80));
    for _ in 0..10 {
        match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => {
                drop(listener);
                return;
            }
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(200)).await,
        }
    }
    eprintln!(
        "StartWRT: port 80 is still held by another service (usually uhttpd). \
         StartWRT's web UI cannot start until it is free — check \
         `uci show uhttpd` and restart uhttpd."
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real stock OpenWrt 25.12 configuration: the `firewall`, `dhcp`,
    /// `uhttpd`, `luci`, `nlbwmon` and `dropbear` files are the upstream
    /// package defaults verbatim, plus a board-shaped `network` and a `system`
    /// carrying settings only an operator would have set.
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

    fn setup() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let uci_root = tmp.path().join("config");
        let state = tmp.path().join("startwrt");
        std::fs::create_dir_all(&uci_root).unwrap();
        for (name, contents) in STOCK {
            std::fs::write(uci_root.join(name), contents).unwrap();
        }
        (tmp, uci_root, state)
    }

    fn read(uci_root: &Path, name: &str) -> String {
        std::fs::read_to_string(uci_root.join(name)).unwrap()
    }

    async fn adopt(uci_root: &Path, state: &Path) -> AdoptReport {
        adopt_configs(uci_root, state, false).await.unwrap()
    }

    /// The headline: adopting a working router does not cost the operator
    /// anything they configured.
    #[tokio::test]
    async fn stock_openwrt_survives_adopt() {
        let (_tmp, uci_root, state) = setup();
        let report = adopt(&uci_root, &state).await;
        assert!(report.first_adopt);

        // Files StartWRT has no requirement of are not even opened.
        for name in ["system", "dropbear"] {
            let (_, original) = STOCK.iter().find(|(n, _)| *n == name).unwrap();
            assert_eq!(&read(&uci_root, name), original, "{name} was modified");
        }

        // The firewall keeps the operator's policy and every stock rule.
        let firewall = read(&uci_root, "firewall");
        for expected in [
            "Allow-DHCP-Renew",
            "Allow-Ping",
            "config defaults",
            "synflood_protect",
        ] {
            assert!(firewall.contains(expected), "firewall lost {expected}");
        }
        // dnsmasq keeps its tuning; the LAN pool keeps its bounds.
        let dhcp = read(&uci_root, "dhcp");
        for expected in [
            "cachesize",
            "rebind_protection",
            "option start",
            "option limit",
        ] {
            assert!(dhcp.contains(expected), "dhcp lost {expected}");
        }
        // The board's ports and its ULA are untouched.
        let network = read(&uci_root, "network");
        for expected in ["lan1", "lan4", "fdd1:9dc3:c8d4::/48", "packet_steering"] {
            assert!(network.contains(expected), "network lost {expected}");
        }
    }

    /// The single biggest UX consequence: the operator's session survives,
    /// because their LAN address is theirs.
    #[tokio::test]
    async fn keeps_the_users_lan_address() {
        let (_tmp, uci_root, state) = setup();
        let report = adopt(&uci_root, &state).await;

        assert_eq!(report.lan, Some(Ipv4Addr::new(192, 168, 1, 1)));
        assert!(read(&uci_root, "network").contains("192.168.1.1"));
        assert!(!read(&uci_root, "network").contains("192.168.0.1"));
        assert!(!report.reload.network, "no network reload was needed");
    }

    /// LuCI has to leave :80 for the daemon — and that is the whole of what
    /// adopt wants from uhttpd.
    #[tokio::test]
    async fn moves_luci_off_port_80() {
        let (_tmp, uci_root, state) = setup();
        let report = adopt(&uci_root, &state).await;

        let uhttpd = read(&uci_root, "uhttpd");
        assert!(uhttpd.contains("0.0.0.0:8080"), "{uhttpd}");
        assert!(uhttpd.contains("[::]:8080"), "{uhttpd}");
        assert!(
            !uhttpd.contains(":80\n") && !uhttpd.contains(":80\t"),
            "{uhttpd}"
        );
        // TLS is the daemon's (ssl.rs) — the listeners and their key material
        // go, though uhttpd's own commentary about them is left alone.
        assert!(!uhttpd.contains("list listen_https"), "{uhttpd}");
        assert!(!uhttpd.contains("option cert"), "{uhttpd}");
        assert!(!uhttpd.contains("option key\t"), "{uhttpd}");
        assert!(uhttpd.contains("option rfc1918_filter '0'"), "{uhttpd}");
        // Untouched uhttpd settings survive.
        assert!(uhttpd.contains("option home"), "{uhttpd}");
        assert!(report.reload.uhttpd);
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
        let report = adopt_configs(&uci_root, &state, true).await.unwrap();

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

    /// The scenario the whole every-adopt design exists for: `sysupgrade`
    /// keeps `/etc/config` and strips packages, so the reinstall that follows
    /// finds the router's *stock* dhcp and firewall back in place.
    #[tokio::test]
    async fn post_sysupgrade_repair() {
        let (_tmp, uci_root, state) = setup();
        adopt(&uci_root, &state).await;

        // sysupgrade restored the pre-StartWRT dhcp/firewall from the backup,
        // and the operator has their own setting in there.
        let (_, stock_dhcp) = STOCK.iter().find(|(n, _)| *n == "dhcp").unwrap();
        std::fs::write(
            uci_root.join("dhcp"),
            stock_dhcp.replace("config dhcp lan", "config dhcp lan_renamed"),
        )
        .unwrap();
        let (_, stock_fw) = STOCK.iter().find(|(n, _)| *n == "firewall").unwrap();
        std::fs::write(
            uci_root.join("firewall"),
            stock_fw.replace("option name\t\twan", "option name\t\twan_isp"),
        )
        .unwrap();
        std::fs::remove_dir_all(&state).ok();

        let report = adopt(&uci_root, &state).await;
        assert!(!report.first_adopt, "re-adopted from scratch");

        // Requirements are re-asserted even though this is not a first adopt.
        let dhcp = read(&uci_root, "dhcp");
        assert!(
            dhcp.contains("config dhcp 'lan'"),
            "LAN pool not repaired: {dhcp}"
        );
        let firewall = read(&uci_root, "firewall");
        assert!(
            firewall.contains("option name 'wan'"),
            "wan zone not repaired: {firewall}"
        );
        assert!(
            firewall.contains("wan_isp"),
            "operator's renamed zone was removed"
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
        // With both zones invented, the LAN would otherwise have no way out.
        assert!(firewall.contains("config forwarding"), "{firewall}");
        assert!(report.reload.firewall);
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
        assert!(dhcp.contains("config dhcp 'lan'"), "{dhcp}");
        // Renamed, not duplicated — one pool for one interface.
        assert_eq!(dhcp.matches("option interface").count(), 2, "{dhcp}");
        assert!(
            dhcp.contains("option leasetime"),
            "pool settings lost: {dhcp}"
        );
    }

    #[tokio::test]
    async fn generates_a_ula_when_the_router_has_none() {
        let (_tmp, uci_root, state) = setup();
        let (_, stock_net) = STOCK.iter().find(|(n, _)| *n == "network").unwrap();
        std::fs::write(
            uci_root.join("network"),
            stock_net.replace("fdd1:9dc3:c8d4::/48", "auto"),
        )
        .unwrap();

        adopt(&uci_root, &state).await;
        let network = read(&uci_root, "network");
        let prefix = network
            .lines()
            .find_map(|l| l.trim().strip_prefix("option ula_prefix "))
            .unwrap()
            .trim_matches('\'');
        // Parsed the way vpn_server.rs parses it before handing a peer an
        // address; 'auto' would have failed that check.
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

    /// Every refusal must leave the router untouched and un-adopted, and say
    /// what to do about it.
    async fn assert_refuses(mutate: impl FnOnce(&str) -> String, expect: &str) {
        let (_tmp, uci_root, state) = setup();
        let (_, stock_net) = STOCK.iter().find(|(n, _)| *n == "network").unwrap();
        let before = mutate(stock_net);
        std::fs::write(uci_root.join("network"), &before).unwrap();

        let err = adopt_configs(&uci_root, &state, false)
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
            "uci rename network.<yours>=lan",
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

        let err = adopt_configs(&uci_root, &state, false)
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
        // A file that never existed is recorded too — a revert has to delete
        // whatever StartWRT created, not just restore what it replaced.
        assert!(manifest.contains("nlbwmon absent"), "{manifest}");
        assert!(manifest.contains("ddns absent"), "{manifest}");
    }

    #[tokio::test]
    async fn adopt_does_not_relabel_an_image_install() {
        let (_tmp, uci_root, state) = setup();
        std::fs::write(
            uci_root.join("startwrt"),
            format!("config install 'install'\n\toption mode '{MODE_IMAGE}'\n"),
        )
        .unwrap();
        adopt(&uci_root, &state).await;
        assert_eq!(read_install(&uci_root).await.unwrap().mode, MODE_IMAGE);
    }

    /// The image bakes its config at build time and never runs adopt, so the
    /// two must agree by construction: anything adopt would change here is a
    /// requirement `firstboot_config/` has drifted away from.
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
        // The image's ULA is 'auto' until OpenWrt's firstboot hook resolves it,
        // which has run by the time anything reads it.
        let network = read(&uci_root, "network").replace("'auto'", "'fd00:1:2::/48'");
        std::fs::write(uci_root.join("network"), network).unwrap();

        let report = adopt_configs(&uci_root, &state, true).await.unwrap();
        assert!(
            report.changes.is_empty(),
            "firstboot_config no longer satisfies adopt's requirements — add the \
             new requirement to backend/firstboot_config/ too: {:?}",
            report.changes
        );
        drop(tmp);
    }
}
