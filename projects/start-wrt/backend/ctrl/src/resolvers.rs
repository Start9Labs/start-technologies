//! Replacing the resolver processes that serve the profiles.

use std::ffi::OsStr;
use std::future::Future;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;

use tokio::time::Instant;

use crate::adopt::OWNED_SMARTDNS_INIT;
use crate::devices::{published_dnsmasq_instance, DNSMASQ_GENERATED_DIR};
use crate::dns;
use crate::prelude::*;

const DNSMASQ_INIT: &str = "/etc/init.d/dnsmasq";

/// Outlasts the 5 s procd gives a process before killing it.
const STOP_INTERVAL: Duration = Duration::from_secs(7);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(28);

/// Moves SmartDNS and dnsmasq onto the saved configuration, with no process left on
/// an earlier one. An error can leave such a process running. The caller holds the
/// outbound policy lock.
pub(crate) async fn replace(uci_root: &Path) -> Result<(), Error> {
    let drained = drain(Path::new("/proc"), stop, STOP_INTERVAL, DRAIN_TIMEOUT).await;
    // The other profiles need their resolvers back whether or not the drain succeeded.
    let smartdns = dns::regenerate_smartdns(uci_root).await;
    let dnsmasq = crate::run_init_script(Path::new(DNSMASQ_INIT), "start").await;
    drained.and(smartdns).and(dnsmasq)
}

/// Removes the generated configurations too. A process procd starts late then finds
/// none, or one generated from the saved settings.
async fn stop() -> Result<(), Error> {
    // An init script's status does not tell whether its processes stopped.
    for init in [DNSMASQ_INIT, OWNED_SMARTDNS_INIT] {
        let _ = crate::init_script_status(Path::new(init), "stop").await;
    }
    remove_generated(
        Path::new(DNSMASQ_GENERATED_DIR),
        Path::new(dns::SMARTDNS_CONF_PATH),
    )
    .await
}

async fn remove_generated(dnsmasq_dir: &Path, smartdns: &Path) -> Result<(), Error> {
    let mut stale = vec![smartdns.to_path_buf()];
    match tokio::fs::read_dir(dnsmasq_dir).await {
        Ok(mut entries) => {
            while let Some(entry) = entries.next_entry().await? {
                if published_dnsmasq_instance(&entry.file_name()).is_some() {
                    stale.push(entry.path());
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    for path in stale {
        match tokio::fs::remove_file(&path).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

/// Returns once no resolver runs. Stops them again at every interval: netifd's
/// triggers can start one meanwhile.
async fn drain<F: Future<Output = Result<(), Error>>>(
    proc: &Path,
    stop: impl Fn() -> F,
    interval: Duration,
    timeout: Duration,
) -> Result<(), Error> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        stop().await?;
        let again = Instant::now() + interval;
        while Instant::now() < again {
            if !any_running(proc).await? {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    Err(Error::new(
        eyre!("A DNS resolver is still running with its previous configuration"),
        ErrorKind::Network,
    ))
}

async fn any_running(proc: &Path) -> Result<bool, Error> {
    let mut entries = tokio::fs::read_dir(proc).await?;
    while let Some(entry) = entries.next_entry().await? {
        let is_pid = entry
            .file_name()
            .to_string_lossy()
            .bytes()
            .all(|b| b.is_ascii_digit());
        if !is_pid {
            continue;
        }
        // A process can exit before the read. A zombie has an empty command line.
        let cmdline = tokio::fs::read(entry.path().join("cmdline")).await;
        if cmdline.is_ok_and(|cmdline| is_resolver(&cmdline)) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_resolver(cmdline: &[u8]) -> bool {
    let mut args = cmdline.split(|&b| b == 0);
    let mut program = args.next().unwrap_or_default();
    if program == b"/sbin/ujail" {
        program = args
            .by_ref()
            .skip_while(|arg| *arg != b"--")
            .nth(1)
            .unwrap_or_default();
    }
    match program {
        b"/usr/sbin/dnsmasq" => args.any(|arg| {
            let path = Path::new(OsStr::from_bytes(arg));
            path.parent() == Some(Path::new(DNSMASQ_GENERATED_DIR))
                && path
                    .file_name()
                    .and_then(published_dnsmasq_instance)
                    .is_some()
        }),
        b"/usr/sbin/smartdns" => args.any(|arg| arg == dns::SMARTDNS_CONF_PATH.as_bytes()),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(proc: &Path, pid: &str, cmdline: &str) {
        std::fs::create_dir_all(proc.join(pid)).unwrap();
        std::fs::write(proc.join(pid).join("cmdline"), cmdline.replace(' ', "\0")).unwrap();
    }

    const GUEST: &str = "/usr/sbin/dnsmasq -C /var/etc/dnsmasq.conf.dns_guest -k";

    #[test]
    fn a_resolver_jail_counts_but_a_config_reader_does_not() {
        let jailed = format!("/sbin/ujail -n dnsmasq -- {GUEST}").replace(' ', "\0");
        assert!(is_resolver(jailed.as_bytes()));
        assert!(!is_resolver(
            b"/usr/bin/tail\0-f\0/etc/smartdns/smartdns.conf\0"
        ));
        assert!(!is_resolver(
            b"/bin/sh\0-c\0copy\0/var/etc/dnsmasq.conf.dns_guest\0"
        ));
    }

    const INTERVAL: Duration = Duration::from_millis(250);
    const TIMEOUT: Duration = Duration::from_secs(10);

    #[tokio::test]
    async fn a_resolver_respawned_after_the_stop_is_stopped_too() {
        let dir = tempfile::tempdir().unwrap();
        let proc = dir.path();
        process(proc, "10", GUEST);
        process(proc, "12", "/usr/sbin/dnsmasq -C /etc/other.conf");
        std::fs::create_dir(proc.join("sys")).unwrap();
        let stops = std::cell::Cell::new(0);
        let stop = || async {
            stops.set(stops.get() + 1);
            if stops.get() == 1 {
                process(proc, "20", GUEST);
                std::fs::remove_dir_all(proc.join("10")).unwrap();
            } else {
                std::fs::remove_dir_all(proc.join("20")).unwrap();
            }
            Ok(())
        };
        drain(proc, stop, INTERVAL, TIMEOUT).await.unwrap();
        assert_eq!(stops.get(), 2);
        assert!(proc.join("12").exists());
    }

    #[tokio::test]
    async fn a_resolver_is_waited_for_after_its_init_command() {
        let dir = tempfile::tempdir().unwrap();
        let proc = dir.path().to_path_buf();
        process(&proc, "10", GUEST);
        let stop = || async { Ok(()) };
        assert!(drain(&proc, stop, INTERVAL, INTERVAL).await.is_err());

        let exiting = proc.clone();
        let exit = tokio::spawn(async move {
            tokio::time::sleep(INTERVAL * 2).await;
            std::fs::remove_dir_all(exiting.join("10")).unwrap();
        });
        drain(&proc, stop, INTERVAL, TIMEOUT).await.unwrap();
        exit.await.unwrap();
        assert!(!proc.join("10").exists());
    }

    #[tokio::test]
    async fn stopping_removes_published_configs_without_disrupting_generation() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        for name in [
            "dnsmasq.conf.dns_guest",
            "dnsmasq.conf.dns_guest.1234",
            "smartdns.conf",
            "other.conf",
        ] {
            std::fs::write(path(name), name).unwrap();
        }
        for _ in 0..2 {
            remove_generated(dir.path(), &path("smartdns.conf"))
                .await
                .unwrap();
        }
        assert!(!path("dnsmasq.conf.dns_guest").exists());
        assert_eq!(
            std::fs::read_to_string(path("dnsmasq.conf.dns_guest.1234")).unwrap(),
            "dnsmasq.conf.dns_guest.1234"
        );
        assert!(!path("smartdns.conf").exists());
        assert!(path("other.conf").exists());
        remove_generated(&path("absent"), &path("smartdns.conf"))
            .await
            .unwrap();
    }
}
