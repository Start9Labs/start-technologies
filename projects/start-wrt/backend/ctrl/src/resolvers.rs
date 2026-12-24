//! Replacing the resolver processes that serve the profiles.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use crate::dns;
use crate::prelude::*;

/// Outlasts the 5 s procd gives a process before killing it.
const RETIRE_TIMEOUT: Duration = Duration::from_secs(20);

/// A process ID with its start time, which a reused ID does not share.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Process {
    pid: String,
    started: String,
}

/// Restarts SmartDNS and dnsmasq on the saved configuration, and returns once no
/// process from before still runs. procd replaces a process after its init command
/// has returned.
pub(crate) async fn replace(uci_root: &Path) -> Result<(), Error> {
    let proc = Path::new("/proc");
    let old = running(proc).await?;
    dns::apply_smartdns_groups(dns::load_smartdns_groups(uci_root).await?).await?;
    crate::run_init_script(Path::new("/etc/init.d/dnsmasq"), "restart").await?;
    retired(proc, &old, RETIRE_TIMEOUT).await
}

async fn retired(proc: &Path, old: &BTreeSet<Process>, timeout: Duration) -> Result<(), Error> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if running(proc).await?.is_disjoint(old) {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(Error::new(
                eyre!("A DNS resolver is still running with its previous configuration"),
                ErrorKind::Network,
            ));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn running(proc: &Path) -> Result<BTreeSet<Process>, Error> {
    let mut found = BTreeSet::new();
    let mut entries = tokio::fs::read_dir(proc).await?;
    while let Some(entry) = entries.next_entry().await? {
        let pid = entry.file_name().to_string_lossy().into_owned();
        if !pid.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        // A process can exit between the reads.
        let Ok(cmdline) = tokio::fs::read(entry.path().join("cmdline")).await else {
            continue;
        };
        if !is_resolver(&cmdline) {
            continue;
        }
        let Ok(stat) = tokio::fs::read_to_string(entry.path().join("stat")).await else {
            continue;
        };
        if let Some(started) = start_time(&stat) {
            found.insert(Process {
                pid,
                started: started.into(),
            });
        }
    }
    Ok(found)
}

/// Whether a command line names a configuration the profiles' resolvers run on. Its
/// jail names the same file.
fn is_resolver(cmdline: &[u8]) -> bool {
    cmdline.split(|&b| b == 0).any(|arg| {
        arg == dns::SMARTDNS_CONF_PATH.as_bytes() || arg.starts_with(b"/var/etc/dnsmasq.conf.")
    })
}

/// Field 22 of `/proc/<pid>/stat`. The command in field 2 can contain spaces.
fn start_time(stat: &str) -> Option<&str> {
    stat.rsplit_once(')')?.1.split_whitespace().nth(19)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(proc: &Path, pid: &str, started: &str, cmdline: &str) {
        let dir = proc.join(pid);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cmdline"), cmdline.replace(' ', "\0")).unwrap();
        let fields = ["0"; 18].join(" ");
        std::fs::write(
            dir.join("stat"),
            format!("{pid} (a (b) c) S {fields} {started} 0 0"),
        )
        .unwrap();
    }

    const GUEST: &str = "/usr/sbin/dnsmasq -C /var/etc/dnsmasq.conf.dns_guest -k";

    #[tokio::test]
    async fn a_resolver_replaced_after_its_init_command_is_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let proc = dir.path().to_path_buf();
        process(&proc, "10", "100", GUEST);
        process(
            &proc,
            "11",
            "100",
            "/usr/sbin/smartdns -f -c /etc/smartdns/smartdns.conf",
        );
        process(&proc, "12", "100", "/usr/sbin/dnsmasq -C /etc/other.conf");
        std::fs::create_dir(proc.join("sys")).unwrap();
        let old = running(&proc).await.unwrap();
        assert_eq!(old.len(), 2);

        let short = Duration::from_millis(50);
        assert!(retired(&proc, &old, short).await.is_err());
        std::fs::remove_dir_all(proc.join("11")).unwrap();
        process(&proc, "20", "200", GUEST);
        assert!(
            retired(&proc, &old, short).await.is_err(),
            "the old instance runs beside its replacement"
        );

        let later = proc.clone();
        let replaced = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            process(&later, "10", "300", GUEST);
        });
        retired(&proc, &old, Duration::from_secs(10)).await.unwrap();
        assert!(replaced.is_finished(), "released before the replacement");
    }
}
