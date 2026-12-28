//! What adopting changes beyond the asserted configuration.

use std::path::Path;

use super::{AdoptReport, OWNED_SMARTDNS_INIT};

/// The changes `reconcile_after_adopt` and the daemon make on every adopted router.
const ALWAYS: &[(&str, &str)] = &[
    (
        "dhcp",
        "LAN DNS and DHCP move to a new dnsmasq instance, 'dns_lan', that StartWRT rebuilds at \
         every boot; settings on your existing dnsmasq instance, such as upstream servers, \
         rebind exceptions and drop-in files, stop applying to LAN devices. Compatible IPv4 \
         leases from the previous LAN DHCP server are carried over when available, unless the \
         LAN address changes",
    ),
    (
        "dhcp",
        "Firefox's built-in DNS over HTTPS is switched off for LAN devices",
    ),
    ("dhcp", "router.lan resolves to the router"),
    (
        "devices",
        "dnsmasq's DHCP event script records each client's fingerprint, and LAN devices' IPv6 \
         addresses are kept for 60 days, so StartWRT can recognise devices",
    ),
    (
        "firewall",
        "connections that arrive through a port forward are accepted before the firewall's \
         forward rules",
    ),
    (
        "firewall",
        "Remote Access is set to Never, or to the setting a removed install left behind; \
         Never closes SSH sessions to the router's WAN address",
    ),
    (
        "luci",
        "LuCI is served over HTTPS only; http:// addresses redirect to https://",
    ),
    (
        "services",
        "StartWRT answers port-mapping requests (PCP, NAT-PMP and UPnP) from LAN devices, \
         refusing each device until you allow automatic port forwarding on its page",
    ),
    (
        "wireless",
        "StartWRT adds its default automatic channel list to 2.4 and 5 GHz radios without \
         a list, and removes that default on other bands. It switches a radio off a \
         disallowed channel to Auto and narrows a width the channel selection cannot use. \
         These changes can briefly disconnect Wi-Fi clients",
    ),
    (
        "usb",
        "USB Ethernet adapters and tethered phones join the LAN when plugged in",
    ),
];

/// Notes what a first adopt changes beyond its configuration edits.
pub(super) fn note(etc: &Path, report: &mut AdoptReport) {
    if !report.first_adopt {
        return;
    }
    for (area, what) in ALWAYS {
        report.note(area, *what);
    }
    let owned_smartdns = Path::new(OWNED_SMARTDNS_INIT)
        .file_name()
        .unwrap_or_default();
    if etc.join("init.d").join(owned_smartdns).exists() && enabled(etc, "smartdns") {
        report.note(
            "smartdns",
            "the stock SmartDNS service is stopped and disabled; StartWRT runs its own",
        );
    }
    for (service, what) in HELD {
        if etc.join("init.d").join(service).exists() && !enabled(etc, service) {
            report.note(service, *what);
        }
    }
    if etc.join("init.d/cron").exists() && (!enabled(etc, "cron") || !has_crontab(etc)) {
        report.note(
            "cron",
            "cron is started at every boot to run StartWRT's schedules",
        );
    }
}

/// OpenWrt's cron service starts only with a crontab in place.
fn has_crontab(etc: &Path) -> bool {
    std::fs::read_dir(etc.join("crontabs")).is_ok_and(|mut entries| entries.next().is_some())
}

/// Services the package holds back until adoption when only it needs them, in
/// start order.
const HELD: &[(&str, &str)] = &[
    ("dbus", "dbus is enabled and started for avahi-daemon"),
    (
        "avahi-daemon",
        "avahi-daemon (mDNS) is enabled and started; StartWRT uses it to learn device names",
    ),
    (
        "nlbwmon",
        "nlbwmon is enabled and started; StartWRT reads its per-device bandwidth counts",
    ),
];

const BUS_SOCKET: &str = "/var/run/dbus/system_bus_socket";

#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// `/etc/init.d/<service> <action>`.
    Init(&'static str, &'static str),
    /// SIGHUP, on which a running dbus-daemon rereads its policies.
    ReloadDbus,
    /// Waits until the system bus accepts connections.
    AwaitBus,
}

/// A starting dbus reads every policy; a running one rereads them only on SIGHUP, which
/// kills a dbus-daemon still starting.
fn bus_steps(dbus_running: bool) -> Vec<Step> {
    match dbus_running {
        true => vec![Step::ReloadDbus],
        false => vec![Step::Init("dbus", "start"), Step::AwaitBus],
    }
}

fn start_steps(present: impl Fn(&str) -> bool, dbus_running: bool) -> Vec<Step> {
    let mut steps = Vec::new();
    for (service, _) in HELD {
        if !present(service) {
            continue;
        }
        steps.push(Step::Init(service, "enable"));
        match *service {
            "dbus" => steps.extend(bus_steps(dbus_running)),
            _ => steps.push(Step::Init(service, "restart")),
        }
    }
    steps
}

fn refresh_steps(avahi_enabled: bool, dbus_running: bool) -> Vec<Step> {
    if !avahi_enabled {
        return Vec::new();
    }
    let mut steps = bus_steps(dbus_running);
    steps.push(Step::Init("avahi-daemon", "restart"));
    steps
}

/// Enables and starts every held service, and any the package found running.
pub(super) async fn start_services() {
    let present = |service: &str| Path::new("/etc/init.d").join(service).exists();
    run(start_steps(present, dbus_running())).await;
}

/// Restarts an enabled avahi-daemon once dbus has read the policy a package transaction
/// may have installed after dbus started.
pub(super) async fn refresh_avahi(etc: &Path) {
    run(refresh_steps(enabled(etc, "avahi-daemon"), dbus_running())).await;
}

fn dbus_running() -> bool {
    std::fs::read_dir("/proc").is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            std::fs::read_to_string(entry.path().join("comm"))
                .is_ok_and(|comm| comm.trim_end() == "dbus-daemon")
        })
    })
}

async fn run(steps: Vec<Step>) {
    for step in steps {
        match step {
            Step::Init(service, action) => {
                let init = Path::new("/etc/init.d").join(service);
                let _ =
                    crate::run_quiet_async(tokio::process::Command::new(init).arg(action)).await;
            }
            Step::ReloadDbus => {
                let _ = crate::run_quiet_async(
                    tokio::process::Command::new("killall").args(["-HUP", "dbus-daemon"]),
                )
                .await;
            }
            Step::AwaitBus => {
                for _ in 0..50 {
                    if tokio::net::UnixStream::connect(BUS_SOCKET).await.is_ok() {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            }
        }
    }
}

/// procd's boot link for the service exists.
fn enabled(etc: &Path, service: &str) -> bool {
    std::fs::read_dir(etc.join("rc.d")).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let name = entry.file_name();
            name.to_string_lossy()
                .strip_prefix('S')
                .map(|link| link.trim_start_matches(|c: char| c.is_ascii_digit()))
                == Some(service)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_commit_hook_holds_every_held_service() {
        let hook = include_str!("../../../../package/startwrt/files/commit-hook");
        let mut held_by_hook: Vec<&str> = hook
            .lines()
            .filter_map(|line| line.trim_start().strip_prefix("hold "))
            .map(|args| args.split_whitespace().next().unwrap())
            .collect();
        let mut held: Vec<&str> = HELD.iter().map(|(service, _)| *service).collect();
        held_by_hook.sort_unstable();
        held.sort_unstable();
        assert_eq!(held_by_hook, held);
    }

    fn etc(init: &[&str], rc: &[&str]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("init.d")).unwrap();
        std::fs::create_dir_all(tmp.path().join("rc.d")).unwrap();
        for name in init {
            std::fs::write(tmp.path().join("init.d").join(name), "").unwrap();
        }
        for name in rc {
            std::fs::write(tmp.path().join("rc.d").join(name), "").unwrap();
        }
        tmp
    }

    fn areas(report: &AdoptReport) -> Vec<&str> {
        report.changes.iter().map(|c| c.file.as_str()).collect()
    }

    #[test]
    fn a_first_adopt_lists_every_router_wide_change() {
        let etc = etc(
            &[
                "avahi-daemon",
                "cron",
                "dbus",
                "nlbwmon",
                "smartdns",
                "startwrt-smartdns",
            ],
            &["S50cron", "S19smartdns", "S60dbus"],
        );
        std::fs::create_dir_all(etc.path().join("crontabs")).unwrap();
        std::fs::write(etc.path().join("crontabs/root"), "").unwrap();
        let mut report = AdoptReport {
            first_adopt: true,
            ..Default::default()
        };
        note(etc.path(), &mut report);
        assert_eq!(report.changes.len(), ALWAYS.len() + 3, "{report:?}");
        assert!(report.changes.iter().any(|change| {
            change.file == "wireless"
                && change.what.contains("default automatic channel list")
                && change.what.contains("disconnect Wi-Fi clients")
        }));
        assert!(areas(&report).contains(&"avahi-daemon"));
        assert!(areas(&report).contains(&"nlbwmon"));
        assert!(!areas(&report).contains(&"dbus"));
        assert!(areas(&report).contains(&"smartdns"));
        assert!(!areas(&report).contains(&"cron"));
        assert!(!areas(&report).contains(&"network"));
    }

    #[test]
    fn an_enabled_avahi_and_a_disabled_cron_are_told_apart() {
        let etc = etc(&["avahi-daemon", "cron"], &["S61avahi-daemon"]);
        let mut report = AdoptReport {
            first_adopt: true,
            ..Default::default()
        };
        note(etc.path(), &mut report);
        assert!(!areas(&report).contains(&"avahi-daemon"));
        assert!(areas(&report).contains(&"cron"));
    }

    #[test]
    fn an_enabled_cron_without_a_crontab_is_listed() {
        let etc = etc(&["cron"], &["S50cron"]);
        std::fs::create_dir_all(etc.path().join("crontabs")).unwrap();
        let mut report = AdoptReport {
            first_adopt: true,
            ..Default::default()
        };
        note(etc.path(), &mut report);
        assert!(areas(&report).contains(&"cron"));
    }

    #[test]
    fn a_stopped_dbus_is_started_without_a_reload() {
        let steps = start_steps(|_| true, false);
        assert!(!steps.contains(&Step::ReloadDbus), "{steps:?}");
        assert_eq!(
            steps,
            [
                Step::Init("dbus", "enable"),
                Step::Init("dbus", "start"),
                Step::AwaitBus,
                Step::Init("avahi-daemon", "enable"),
                Step::Init("avahi-daemon", "restart"),
                Step::Init("nlbwmon", "enable"),
                Step::Init("nlbwmon", "restart"),
            ]
        );
    }

    #[test]
    fn a_running_dbus_is_reloaded_before_avahi_starts() {
        let steps = start_steps(|service| service != "nlbwmon", true);
        assert_eq!(
            steps,
            [
                Step::Init("dbus", "enable"),
                Step::ReloadDbus,
                Step::Init("avahi-daemon", "enable"),
                Step::Init("avahi-daemon", "restart"),
            ]
        );
    }

    #[test]
    fn a_repair_restarts_only_an_enabled_avahi() {
        assert!(refresh_steps(false, true).is_empty());
        assert_eq!(
            refresh_steps(true, true),
            [Step::ReloadDbus, Step::Init("avahi-daemon", "restart")]
        );
        assert_eq!(
            refresh_steps(true, false),
            [
                Step::Init("dbus", "start"),
                Step::AwaitBus,
                Step::Init("avahi-daemon", "restart"),
            ]
        );
    }

    #[test]
    fn a_repair_lists_nothing() {
        let etc = etc(&["avahi-daemon"], &[]);
        let mut report = AdoptReport::default();
        note(etc.path(), &mut report);
        assert!(report.changes.is_empty());
    }

    /// The package's commit hook, run by `sh` against stub init scripts, `uci`
    /// and `only_startwrt` under a temporary root.
    struct Hook {
        root: tempfile::TempDir,
    }

    impl Hook {
        const SERVICES: [&'static str; 3] = ["avahi-daemon", "dbus", "nlbwmon"];

        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let r = root.path().to_str().unwrap().to_string();
            for dir in ["init.d", "tmp", "state", "needed", "startwrt", "bin"] {
                std::fs::create_dir_all(root.path().join(dir)).unwrap();
            }
            let hook = include_str!("../../../../package/startwrt/files/commit-hook")
                .replace("/tmp/", &format!("{r}/tmp/"))
                .replace("/etc/init.d", &format!("{r}/init.d"))
                .replace("/etc/startwrt", &format!("{r}/startwrt"))
                .replace(
                    "/usr/share/startwrt/packages.sh",
                    &format!("{r}/packages.sh"),
                );
            let files = [
                ("hook", hook),
                (
                    "packages.sh",
                    format!("dependency_configs=''\nonly_startwrt() {{ [ ! -e {r}/needed/$1 ]; }}\n"),
                ),
                (
                    "bin/uci",
                    format!(
                        "#!/bin/sh\n[ \"$1\" = -q ] && shift\ndb={r}/uci\ntouch $db\n\
                         case $1 in\n\
                         get) v=$(sed -n \"s/^$2=//p\" $db | head -n 1); [ -n \"$v\" ] || exit 1; echo \"$v\" ;;\n\
                         set) sed -i \"/^${{2%%=*}}=/d\" $db; echo \"$2\" >>$db ;;\n\
                         delete) sed -i \"/^$2=/d\" $db ;;\n\
                         esac\n"
                    ),
                ),
            ];
            for (name, body) in files {
                std::fs::write(root.path().join(name), body).unwrap();
            }
            let hook = Hook { root };
            hook.chmod("bin/uci");
            hook.stamp(crate::adopt::MODE_APK);
            hook
        }

        /// What the package's preinst writes; a firmware image has none.
        fn stamp(&self, mode: &str) {
            std::fs::write(
                self.root.path().join("uci"),
                format!("startwrt.install.mode={mode}\n"),
            )
            .unwrap();
        }

        fn chmod(&self, name: &str) {
            use std::os::unix::fs::PermissionsExt;
            let path = self.root.path().join(name);
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        fn install(&self, service: &str) {
            let state = self.root.path().join("state").join(service);
            let state = state.to_str().unwrap();
            let log = self.root.path().join("log");
            let log = log.display();
            std::fs::write(
                self.root.path().join("init.d").join(service),
                format!(
                    "#!/bin/sh\ncase $1 in\n\
                     enable) touch {state}.enabled ;;\n\
                     disable) rm -f {state}.enabled ;;\n\
                     enabled) [ -e {state}.enabled ] ;;\n\
                     running) [ -e {state}.running ] ;;\n\
                     start) touch {state}.running; echo {service} >>{log} ;;\n\
                     stop) rm -f {state}.running ;;\n\
                     esac\n"
                ),
            )
            .unwrap();
            self.chmod(&format!("init.d/{service}"));
        }

        /// Read by `sh`: a stub just written can be open in another test's fork.
        fn is(&self, service: &str, action: &str) -> bool {
            std::process::Command::new("sh")
                .arg(self.root.path().join("init.d").join(service))
                .arg(action)
                .status()
                .unwrap()
                .success()
        }

        fn init(&self, service: &str, action: &str) {
            assert!(self.is(service, action));
        }

        fn run(&self, phase: &str) {
            let path = format!(
                "{}:{}",
                self.root.path().join("bin").display(),
                std::env::var("PATH").unwrap_or_default()
            );
            let status = std::process::Command::new("sh")
                .arg(self.root.path().join("hook"))
                .arg(phase)
                .env("PATH", path)
                .status()
                .unwrap();
            assert!(status.success());
        }

        fn transaction(&self, during: impl FnOnce(&Self)) {
            self.run("pre-commit");
            during(self);
            self.run("post-commit");
        }

        fn held(&self) -> String {
            std::fs::read_to_string(self.root.path().join("uci"))
                .unwrap_or_default()
                .lines()
                .find_map(|line| line.strip_prefix("startwrt.install.held="))
                .unwrap_or_default()
                .to_string()
        }

        fn started(&self) -> Vec<String> {
            let log = std::fs::read_to_string(self.root.path().join("log")).unwrap_or_default();
            std::fs::remove_file(self.root.path().join("log")).ok();
            log.lines().map(str::to_string).collect()
        }

        /// The install transaction, which runs no pre-commit of the hook it brings.
        fn fresh_install(&self) {
            for service in Self::SERVICES {
                self.install(service);
                self.init(service, "enable");
                self.init(service, "start");
            }
            std::fs::write(self.root.path().join("tmp/startwrt.installed"), "first\n").unwrap();
            self.run("post-commit");
            self.started();
        }

        fn idle(&self, service: &str) -> bool {
            !self.is(service, "enabled") && !self.is(service, "running")
        }
    }

    #[test]
    fn the_commit_hook_holds_what_arrived_with_startwrt() {
        let hook = Hook::new();
        hook.fresh_install();
        assert!(Hook::SERVICES.iter().all(|s| hook.idle(s)));
        assert_eq!(hook.held(), "avahi-daemon dbus nlbwmon");

        // An upgrade of nlbwmon's package starts it.
        hook.transaction(|h| h.init("nlbwmon", "start"));
        assert!(hook.idle("nlbwmon"));
    }

    #[test]
    fn the_commit_hook_leaves_a_firmware_image_alone() {
        let hook = Hook::new();
        hook.stamp("");
        hook.fresh_install();
        assert!(Hook::SERVICES
            .iter()
            .all(|s| hook.is(s, "enabled") && hook.is(s, "running")));
        assert_eq!(hook.held(), "");
    }

    #[test]
    fn the_commit_hook_leaves_a_service_the_user_started_running() {
        let hook = Hook::new();
        hook.fresh_install();
        hook.init("dbus", "start");
        hook.init("avahi-daemon", "start");
        hook.transaction(|_| ());
        assert!(hook.is("dbus", "running") && hook.is("avahi-daemon", "running"));
    }

    #[test]
    fn the_commit_hook_releases_a_service_the_user_enabled() {
        let hook = Hook::new();
        hook.fresh_install();
        hook.init("dbus", "enable");
        hook.transaction(|_| ());
        assert!(hook.is("dbus", "enabled"));
        assert_eq!(hook.held(), "avahi-daemon nlbwmon");
    }

    #[test]
    fn the_commit_hook_releases_services_another_package_needs_in_start_order() {
        let hook = Hook::new();
        hook.fresh_install();
        for package in ["avahi-dbus-daemon", "dbus", "nlbwmon"] {
            std::fs::write(hook.root.path().join("needed").join(package), "").unwrap();
        }
        hook.transaction(|_| ());
        assert!(Hook::SERVICES
            .iter()
            .all(|s| hook.is(s, "enabled") && hook.is(s, "running")));
        assert_eq!(hook.held(), "");
        assert_eq!(hook.started(), ["nlbwmon", "dbus", "avahi-daemon"]);
    }

    #[test]
    fn the_commit_hook_holds_a_dependency_an_upgrade_adds() {
        let hook = Hook::new();
        hook.fresh_install();
        std::fs::remove_file(hook.root.path().join("init.d/nlbwmon")).unwrap();
        hook.transaction(|_| ());
        assert_eq!(hook.held(), "avahi-daemon dbus");
        hook.transaction(|h| {
            h.install("nlbwmon");
            h.init("nlbwmon", "enable");
            h.init("nlbwmon", "start");
        });
        assert!(hook.idle("nlbwmon"));
        assert!(hook.held().contains("nlbwmon"));
    }
}
