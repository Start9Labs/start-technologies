//! Post-install takeover for package-mode installs (`startwrt-cli adopt`).
//!
//! On the K1 image, StartWRT's UCI defaults are baked into `/etc/config` at
//! image build time (`build/stage-files.sh`). An apk install lands on a router
//! with a live stock configuration instead, so the takeover happens here —
//! idempotently, invoked by the package postinst. The deferred guest-mode
//! feature later moves only the *trigger* (postinst → opt-in UI screen);
//! this stays its backend.
//!
//! Strategy per config file (defaults shipped by the package at
//! [`CONFIG_DEFAULTS_DIR`]):
//!
//! - **wholesale on FIRST adopt only** — `dhcp`, `dropbear`, `firewall`,
//!   `luci`, `nlbwmon`, `rpcd`, `system`, `uhttpd`: service-level config
//!   StartWRT owns. Re-adopts (postinst on upgrade/reinstall, including after
//!   a stock sysupgrade restores the router's config) leave them alone so
//!   changes made through the UI survive.
//! - **merged on every adopt** — `network`: the port/bridge layout is
//!   per-board (DSA port names differ per device), so only StartWRT's LAN
//!   addressing is asserted; devices, wan, and globals stay as the board
//!   configured them.
//! - **never applied** — `wireless` (board-specific radio paths; the daemon's
//!   existing restore/configure flow owns SSID+key), `fstab`, `mdadm`
//!   (K1 hardware) — the package doesn't ship these at all.

use std::net::Ipv4Addr;
use std::path::Path;

use uciedit::openwrt::{InterfaceProto, NetworkInterface};
use uciedit::Arena;

use crate::prelude::*;

/// UCI defaults shipped by the apk (see `projects/start-wrt/package/`).
pub const CONFIG_DEFAULTS_DIR: &str = "/usr/share/startwrt/config-defaults";
pub const STATE_DIR: &str = "/etc/startwrt";
const ADOPTED_MARKER: &str = "adopted";

/// Our smartdns init script under the name the apk owns (the image overwrites
/// the stock `/etc/init.d/smartdns` in place instead; see `dns.rs`).
pub const OWNED_SMARTDNS_INIT: &str = "/etc/init.d/startwrt-smartdns";

const WHOLESALE: &[&str] = &[
    "dhcp", "dropbear", "firewall", "luci", "nlbwmon", "rpcd", "system", "uhttpd",
];

const LAN_ADDR: Ipv4Addr = Ipv4Addr::new(192, 168, 0, 1);
const LAN_NETMASK: Ipv4Addr = Ipv4Addr::new(255, 255, 255, 0);
const LAN_IP6ASSIGN: &str = "60";

#[derive(Debug, Default)]
pub struct AdoptReport {
    pub first_adopt: bool,
    pub files_written: Vec<&'static str>,
    /// The LAN interface's addressing was changed (a `network reload` is due,
    /// and the operator's session likely moves to 192.168.0.1).
    pub lan_changed: bool,
}

/// Pure(-on-directories) core of adopt: apply the config strategy above under
/// `uci_root`, reading defaults from `defaults_dir` and keeping the
/// first-adopt marker in `state_dir`. No services are touched — that's
/// [`run_adopt`]'s job — so tests drive this on temp dirs.
pub async fn adopt_configs(
    uci_root: &Path,
    defaults_dir: &Path,
    state_dir: &Path,
) -> Result<AdoptReport, Error> {
    let marker = state_dir.join(ADOPTED_MARKER);
    let mut report = AdoptReport {
        first_adopt: !marker.exists(),
        ..Default::default()
    };

    if report.first_adopt {
        for name in WHOLESALE {
            let src = defaults_dir.join(name);
            if !src.exists() {
                // The package ships all of WHOLESALE; tolerate a subset so a
                // trimmed defaults dir (or a future platform variant) degrades
                // to "keep the stock file" instead of failing the install.
                tracing::warn!("adopt: no default for '{name}' in {defaults_dir:?}; keeping stock");
                continue;
            }
            tokio::fs::copy(&src, uci_root.join(name))
                .await
                .map_err(|e| {
                    Error::new(
                        eyre!("adopt: installing default '{name}': {e}"),
                        ErrorKind::Filesystem,
                    )
                })?;
            report.files_written.push(name);
        }
        // The default `system` config logs to /etc/log/messages — make sure
        // the directory exists before logd rotates onto it.
        tokio::fs::create_dir_all(uci_root.parent().unwrap_or(Path::new("/")).join("log"))
            .await
            .ok();
    }

    report.lan_changed = merge_network(uci_root).await?;

    tokio::fs::create_dir_all(state_dir).await.map_err(|e| {
        Error::new(
            eyre!("adopt: creating {state_dir:?}: {e}"),
            ErrorKind::Filesystem,
        )
    })?;
    tokio::fs::write(&marker, b"").await.map_err(|e| {
        Error::new(
            eyre!("adopt: writing {marker:?}: {e}"),
            ErrorKind::Filesystem,
        )
    })?;

    Ok(report)
}

/// Assert StartWRT's LAN addressing on the existing `lan` interface, leaving
/// the board's device/port layout, wan, and globals untouched. Returns whether
/// anything changed.
async fn merge_network(uci_root: &Path) -> Result<bool, Error> {
    let mut retries = 4;
    loop {
        let bytes = uciedit::read_all(uci_root, &["network"]).await?;
        let (frozen, changed) = {
            let arena = Arena::new();
            let mut cfgs = bytes.parse(&arena)?;
            let mut changed = false;
            let mut found = false;
            for s in &mut cfgs["network"].sections {
                if s.name().as_deref() != Some("lan") {
                    continue;
                }
                let Some(mut lan) = s.get_typed::<NetworkInterface>()? else {
                    continue;
                };
                found = true;
                if lan.proto != InterfaceProto::STATIC {
                    lan.proto = InterfaceProto::STATIC;
                    changed = true;
                }
                if lan.ipaddr != Some(LAN_ADDR) {
                    lan.ipaddr = Some(LAN_ADDR);
                    changed = true;
                }
                if lan.netmask != Some(LAN_NETMASK) {
                    lan.netmask = Some(LAN_NETMASK);
                    changed = true;
                }
                if lan.ip6assign.is_none() {
                    lan.ip6assign = Some(LAN_IP6ASSIGN.into());
                    changed = true;
                }
                if changed {
                    s.set(&lan)?;
                }
                break;
            }
            if !found {
                return Err(Error::new(
                    eyre!(
                        "no 'lan' interface in {:?} — refusing to adopt an \
                         unrecognized network layout",
                        uci_root.join("network")
                    ),
                    ErrorKind::InvalidRequest,
                ));
            }
            (cfgs.freeze(), changed)
        };
        if !changed {
            return Ok(false);
        }
        match uciedit::write_all(uci_root, frozen).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(err) => return Err(err.into()),
            Ok(()) => return Ok(true),
        }
    }
}

/// Effectful adopt, as run by the package postinst (and the CLI): apply the
/// config strategy, migrate the smartdns service to our owned init, enable and
/// start the daemon, and reload the services whose config changed.
pub async fn run_adopt() -> Result<(), Error> {
    let report = adopt_configs(
        Path::new("/etc/config"),
        Path::new(CONFIG_DEFAULTS_DIR),
        Path::new(STATE_DIR),
    )
    .await?;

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

    let _ =
        crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/startwrt").arg("enable"))
            .await;
    let _ =
        crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/startwrt").arg("restart"))
            .await;

    if report.first_adopt {
        let _ = crate::run_quiet_async(
            tokio::process::Command::new("/etc/init.d/dnsmasq").arg("restart"),
        )
        .await;
        let _ = crate::run_quiet_async(
            tokio::process::Command::new("/etc/init.d/firewall").arg("reload"),
        )
        .await;
    }

    println!(
        "StartWRT adopted this router{}.",
        if report.first_adopt {
            " (first adopt: StartWRT defaults installed)"
        } else {
            " (already adopted: existing config preserved)"
        }
    );
    if report.lan_changed {
        println!(
            "LAN addressing moved to {LAN_ADDR} — applying with 'network reload'; \
             reconnect to http://{LAN_ADDR}/ if your session drops."
        );
        let _ = crate::run_quiet_async(
            tokio::process::Command::new("/etc/init.d/network").arg("reload"),
        )
        .await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const STOCK_NETWORK: &str = r#"
config interface 'loopback'
	option device 'lo'
	option proto 'static'
	option ipaddr '127.0.0.1'
	option netmask '255.0.0.0'

config globals 'globals'
	option ula_prefix 'fd11:2233:4455::/48'

config device
	option name 'br-lan'
	option type 'bridge'
	list ports 'lan1'
	list ports 'lan2'
	list ports 'lan3'
	list ports 'lan4'
	list ports 'lan5'

config interface 'lan'
	option device 'br-lan'
	option proto 'static'
	option ipaddr '192.168.1.1'
	option netmask '255.255.255.0'
	option ip6assign '60'

config interface 'wan'
	option device 'eth1'
	option proto 'dhcp'

config interface 'wan6'
	option device 'eth1'
	option proto 'dhcpv6'
"#;

    fn setup() -> (
        tempfile::TempDir,
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let uci_root = tmp.path().join("config");
        let defaults = tmp.path().join("defaults");
        let state = tmp.path().join("startwrt");
        std::fs::create_dir_all(&uci_root).unwrap();
        std::fs::create_dir_all(&defaults).unwrap();
        std::fs::write(uci_root.join("network"), STOCK_NETWORK).unwrap();
        std::fs::write(
            uci_root.join("dhcp"),
            "config dnsmasq\n\toption stock '1'\n",
        )
        .unwrap();
        for name in super::WHOLESALE {
            std::fs::write(
                defaults.join(name),
                format!("config {name}\n\toption startwrt '1'\n"),
            )
            .unwrap();
        }
        (tmp, uci_root, defaults, state)
    }

    #[tokio::test]
    async fn first_adopt_installs_defaults_and_merges_network() {
        let (_tmp, uci_root, defaults, state) = setup();
        let report = adopt_configs(&uci_root, &defaults, &state).await.unwrap();
        assert!(report.first_adopt);
        assert!(report.lan_changed);
        assert_eq!(report.files_written.len(), WHOLESALE.len());

        // Wholesale file replaced with the StartWRT default.
        let dhcp = std::fs::read_to_string(uci_root.join("dhcp")).unwrap();
        assert!(dhcp.contains("startwrt"), "dhcp not replaced: {dhcp}");

        // LAN readdressed, board layout untouched.
        let network = std::fs::read_to_string(uci_root.join("network")).unwrap();
        assert!(network.contains("192.168.0.1"), "lan not readdressed");
        assert!(!network.contains("192.168.1.1"), "old lan ip survived");
        for port in ["lan1", "lan5"] {
            assert!(network.contains(port), "bridge port {port} lost");
        }
        assert!(network.contains("eth1"), "wan device lost");
        assert!(
            network.contains("fd11:2233:4455::/48"),
            "board ULA prefix lost"
        );
        assert!(state.join(ADOPTED_MARKER).exists());
    }

    #[tokio::test]
    async fn readopt_preserves_user_config_but_reasserts_lan() {
        let (_tmp, uci_root, defaults, state) = setup();
        adopt_configs(&uci_root, &defaults, &state).await.unwrap();

        // The user edits DHCP through the UI and moves the LAN IP by hand.
        std::fs::write(uci_root.join("dhcp"), "config dnsmasq\n\toption user '1'\n").unwrap();
        let network = std::fs::read_to_string(uci_root.join("network")).unwrap();
        std::fs::write(
            uci_root.join("network"),
            network.replace("192.168.0.1", "10.9.8.1"),
        )
        .unwrap();

        let report = adopt_configs(&uci_root, &defaults, &state).await.unwrap();
        assert!(!report.first_adopt);
        assert!(report.lan_changed, "lan should be reasserted");
        assert!(report.files_written.is_empty());

        let dhcp = std::fs::read_to_string(uci_root.join("dhcp")).unwrap();
        assert!(dhcp.contains("user"), "re-adopt clobbered user dhcp config");
        let network = std::fs::read_to_string(uci_root.join("network")).unwrap();
        assert!(network.contains("192.168.0.1"));
    }

    #[tokio::test]
    async fn adopt_is_a_noop_when_converged() {
        let (_tmp, uci_root, defaults, state) = setup();
        adopt_configs(&uci_root, &defaults, &state).await.unwrap();
        let before = std::fs::read_to_string(uci_root.join("network")).unwrap();
        let report = adopt_configs(&uci_root, &defaults, &state).await.unwrap();
        assert!(!report.first_adopt);
        assert!(!report.lan_changed);
        let after = std::fs::read_to_string(uci_root.join("network")).unwrap();
        assert_eq!(before, after);
    }

    #[tokio::test]
    async fn missing_lan_refuses_to_adopt() {
        let (_tmp, uci_root, defaults, state) = setup();
        std::fs::write(
            uci_root.join("network"),
            "config interface 'wan'\n\toption device 'eth1'\n\toption proto 'dhcp'\n",
        )
        .unwrap();
        let err = adopt_configs(&uci_root, &defaults, &state)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("lan"), "unexpected error: {err}");
        assert!(
            !state.join(ADOPTED_MARKER).exists(),
            "marker written despite failure"
        );
    }
}
