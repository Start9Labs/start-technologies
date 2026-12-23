//! Updates a package install from Start9's signed apk feed.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use imbl_value::InternedString;
use rpc_toolkit::RpcStream;
use serde::Deserialize;
use tokio::process::Command;
use tokio::sync::OwnedMutexGuard;

use super::{
    begin, clear_pending_marker, log_applying, no_update, write_pending_marker, UpdateSystemRes,
    PENDING_UPDATE_MARKER,
};
use crate::error::{Error, ErrorKind};
use crate::invoke::Invoke;
use crate::progress::{FullProgress, FullProgressTracker};
use crate::ServerContext;

const PACKAGE: &str = "startwrt";

/// apk's `--cache-max-age` in minutes, the most its seconds arithmetic holds: the upgrade
/// never refreshes the snapshot's indexes.
const SNAPSHOT_MAX_AGE: &str = "35791394";

/// apk and the files a package update reads and writes.
pub struct Apk {
    program: PathBuf,
    /// The feed's repository lists by precedence: an operator's, then the default
    /// `package/startwrt/Makefile` installs.
    feeds: [PathBuf; 2],
    /// apk's cache for one update: the indexes its check reads and its upgrade installs from.
    snapshot: PathBuf,
    log: PathBuf,
    marker: PathBuf,
}

impl Apk {
    pub fn system() -> Self {
        Self {
            program: "apk".into(),
            feeds: [
                "/etc/apk/repositories.d/startwrt.list".into(),
                "/lib/apk/repositories.d/startwrt.list".into(),
            ],
            snapshot: "/run/startwrt/update-cache".into(),
            log: "/run/startwrt/upgrade.log".into(),
            marker: PENDING_UPDATE_MARKER.into(),
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.stdin(Stdio::null());
        command
    }

    /// The feed list apk reads: an operator's same-named list replaces the default.
    fn feed(&self) -> Option<&Path> {
        self.feeds
            .iter()
            .map(PathBuf::as_path)
            .find(|list| list.is_file())
    }

    fn feed_command(&self, feed: &Path) -> Command {
        let mut command = self.command();
        command.arg("--repositories-file").arg(feed);
        command
    }

    fn snapshot_command(&self) -> Command {
        let mut command = self.command();
        command.arg("--cache-dir").arg(&self.snapshot);
        command
    }

    /// The version Start9's feed offers above the running one, without changing apk's cache.
    pub async fn newer_version(&self) -> Result<Option<String>, Error> {
        let Some(feed) = self.feed() else {
            return Ok(None);
        };
        Self::upgradable(self.feed_command(feed).arg("--no-cache")).await
    }

    async fn upgradable(command: &mut Command) -> Result<Option<String>, Error> {
        Ok(Self::listed(command, "--upgradable")
            .await?
            .filter(|version| crate::system::is_newer_version(version, env!("CARGO_PKG_VERSION"))))
    }

    async fn listed(command: &mut Command, filter: &str) -> Result<Option<String>, Error> {
        let json = command
            .args([
                "query",
                "--format",
                "json",
                "--fields",
                "name,version",
                filter,
                PACKAGE,
            ])
            .invoke(ErrorKind::Network.into())
            .await?;
        listed_version(&json)
    }

    /// Installs a version through `apk upgrade`, whose pre-install script stops the daemon.
    /// Returns when apk exits first; the started daemon logs the outcome otherwise.
    /// apk installs that version from Start9's feed or leaves the running one installed.
    pub async fn upgrade(&self, target_ver: &str) -> Result<(), Error> {
        let Some(feed) = self.feed() else {
            return Err(Error::other("the StartWRT feed is not configured"));
        };
        if let Err(e) = self.select_from_snapshot(feed, target_ver).await {
            remove_snapshot(&self.snapshot);
            return Err(e);
        }
        log_applying(target_ver);
        write_pending_marker(&self.marker, target_ver);
        let status = self.run_upgrade().await;
        remove_snapshot(&self.snapshot);
        let installed = Self::listed(&mut self.command(), "--installed")
            .await
            .ok()
            .flatten();
        if installed.as_deref() == Some(target_ver) {
            return Ok(());
        }
        clear_pending_marker(&self.marker);
        Err(Error::other(match status {
            Ok(status) if status.success() => {
                format!("apk left StartWRT at v{}", installed.unwrap_or_default())
            }
            Ok(status) => format!(
                "apk upgrade exited with code {}: {}",
                status.code().unwrap_or(-1),
                log_tail(&self.log)
            ),
            Err(e) => format!("running apk upgrade: {e}"),
        }))
    }

    /// Fetches every feed's index into a fresh snapshot, where apk must choose the target
    /// both from Start9's feed alone and from every feed.
    async fn select_from_snapshot(&self, feed: &Path, target_ver: &str) -> Result<(), Error> {
        remove_snapshot(&self.snapshot);
        tokio::fs::create_dir_all(&self.snapshot).await?;
        self.snapshot_command()
            .args(["update", "--quiet"])
            .invoke(ErrorKind::Network.into())
            .await?;
        let mut feed_alone = self.snapshot_command();
        feed_alone.arg("--repositories-file").arg(feed);
        let from_feed = Self::upgradable(&mut feed_alone).await?;
        let from_every_feed = Self::upgradable(&mut self.snapshot_command()).await?;
        if from_feed.as_deref() != Some(target_ver)
            || from_every_feed.as_deref() != Some(target_ver)
        {
            return Err(Error::other(format!(
                "apk no longer selects v{target_ver} from the StartWRT feed"
            )));
        }
        Ok(())
    }

    async fn run_upgrade(&self) -> std::io::Result<std::process::ExitStatus> {
        let log = std::fs::File::create(&self.log)?;
        // apk outlives the daemon it stops: no pipe to it, and no signal to its process group.
        // The shell removes the snapshot once apk exits.
        Command::new("sh")
            .args([
                "-c",
                r#"snapshot=$1; shift; "$@"; status=$?; rm -rf -- "$snapshot"; exit "$status""#,
                "sh",
            ])
            .arg(&self.snapshot)
            .arg(&self.program)
            .arg("--cache-dir")
            .arg(&self.snapshot)
            .args([
                "--cache-max-age",
                SNAPSHOT_MAX_AGE,
                "--cache-predownload",
                "upgrade",
                PACKAGE,
            ])
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .process_group(0)
            .status()
            .await
    }
}

/// Starts an update to the version the feed offers, which a request may name.
pub(super) async fn update(
    ctx: &ServerContext,
    in_flight: OwnedMutexGuard<()>,
    apk: Apk,
    requested: Option<String>,
    signer: Option<InternedString>,
    rpc_stream: Option<RpcStream<FullProgress>>,
) -> Result<UpdateSystemRes, Error> {
    let target_ver = if let Some(version) = requested {
        version
    } else {
        let Some(version) = apk.newer_version().await? else {
            return Ok(no_update(rpc_stream));
        };
        version
    };
    let tracker = FullProgressTracker::new();
    let mut phase = tracker.add_phase("Installing update".into(), Some(1));
    let version = target_ver.clone();
    let update = async move {
        phase.start();
        apk.upgrade(&version).await?;
        phase.complete();
        Ok(())
    };
    begin(
        ctx, in_flight, signer, rpc_stream, target_ver, tracker, update,
    )
    .await
}

#[derive(Deserialize)]
struct Listed {
    name: String,
    version: String,
}

/// StartWRT's version in `apk query` JSON.
fn listed_version(json: &[u8]) -> Result<Option<String>, Error> {
    let listed: Vec<Listed> = serde_json::from_slice(json)
        .map_err(|e| Error::other(format!("parsing apk query output: {e}")))?;
    Ok(listed
        .into_iter()
        .find(|package| package.name == PACKAGE)
        .map(|package| product_version(&package.version).to_owned()))
}

/// The version without apk's package release, `-r<n>`.
fn product_version(version: &str) -> &str {
    match version.rsplit_once("-r") {
        Some((product, release))
            if !release.is_empty() && release.bytes().all(|b| b.is_ascii_digit()) =>
        {
            product
        }
        _ => version,
    }
}

fn remove_snapshot(snapshot: &Path) {
    if let Err(e) = std::fs::remove_dir_all(snapshot) {
        if e.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!("removing {}: {e}", snapshot.display());
        }
    }
}

fn log_tail(log: &Path) -> String {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    lines[lines.len().saturating_sub(4)..].join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEWER: &str = "999.0.0";

    fn listing(version: Option<&str>) -> String {
        match version {
            Some(version) => format!(r#"[{{"name":"startwrt","version":"{version}"}}]"#),
            None => "[]".into(),
        }
    }

    /// Writes from a child process: a write descriptor held here can leak into a
    /// concurrent test's fork and fail the exec with ETXTBSY.
    fn write_executable(path: &Path, text: &str) {
        let status = std::process::Command::new("sh")
            .args(["-c", r#"printf '%s' "$1" >"$2" && chmod 755 "$2""#, "sh"])
            .arg(text)
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
    }

    struct Router {
        dir: tempfile::TempDir,
        apk: Apk,
    }

    impl Router {
        /// A fake apk serving the given listings; `upgrade` is shell run with `$ROOT` set.
        fn new(upgradable: Option<&str>, installed: &str, upgrade: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let available = listing(upgradable);
            std::fs::write(root.join("upgradable.json"), &available).unwrap();
            std::fs::write(root.join("all-repos.json"), &available).unwrap();
            std::fs::write(root.join("installed.json"), listing(Some(installed))).unwrap();
            std::fs::write(
                root.join("default.list"),
                "http://feed/x86_64/packages.adb\n",
            )
            .unwrap();
            let script = format!(
                r##"#!/bin/sh
ROOT='{root}'
SNAPSHOT="$ROOT/snapshot"
QUERY='query --format json --fields name,version'
echo "$*" >>"$ROOT/calls"
case "$*" in
"--cache-dir $SNAPSHOT update --quiet") [ -d "$SNAPSHOT" ] && [ ! -e "$SNAPSHOT/leftover" ] && [ ! -f "$ROOT/stale" ] ;;
"--repositories-file $ROOT/"*".list --no-cache $QUERY --upgradable startwrt"|"--cache-dir $SNAPSHOT --repositories-file $ROOT/"*".list $QUERY --upgradable startwrt") cat "$ROOT/upgradable.json" ;;
"--cache-dir $SNAPSHOT $QUERY --upgradable startwrt") cat "$ROOT/all-repos.json" ;;
"$QUERY --installed startwrt") cat "$ROOT/installed.json" ;;
"--cache-dir $SNAPSHOT --cache-max-age {SNAPSHOT_MAX_AGE} --cache-predownload upgrade startwrt") [ -d "$SNAPSHOT" ] || exit 65; {upgrade} ;;
*) exit 64 ;;
esac
"##,
                root = root.display()
            );
            let program = root.join("apk");
            write_executable(&program, &script);
            let apk = Apk {
                program,
                feeds: [root.join("operator.list"), root.join("default.list")],
                snapshot: root.join("snapshot"),
                log: root.join("upgrade.log"),
                marker: root.join("pending-update"),
            };
            Self { dir, apk }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn calls(&self) -> Vec<String> {
            std::fs::read_to_string(self.path("calls"))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
        }

        fn marker(&self) -> Option<String> {
            std::fs::read_to_string(&self.apk.marker).ok()
        }
    }

    #[test]
    fn the_package_installs_the_default_feed_list_the_daemon_reads() {
        let makefile = include_str!("../../../../package/startwrt/Makefile");
        let [_, default] = Apk::system().feeds;
        assert!(makefile.contains(&format!("> $(1){}", default.display())));
    }

    #[test]
    fn the_package_release_is_not_part_of_the_version() {
        assert_eq!(product_version("1.6.1-r3"), "1.6.1");
        assert_eq!(product_version("1.6.1-r12"), "1.6.1");
        assert_eq!(product_version("1.6.1"), "1.6.1");
        assert_eq!(product_version("1.6.1-rc"), "1.6.1-rc");
    }

    #[test]
    fn the_listing_names_startwrt_alone() {
        let json = br#"[{"name":"startwrt-image","version":"2.0.0-r1"},{"name":"startwrt","version":"1.6.1-r3"}]"#;
        assert_eq!(listed_version(json).unwrap().as_deref(), Some("1.6.1"));
        assert_eq!(listed_version(b"[]").unwrap(), None);
    }

    #[tokio::test]
    async fn discovery_reads_start9s_feed_without_updating_the_shared_cache() {
        let router = Router::new(Some(&format!("{NEWER}-r2")), "0.0.1-r1", "exit 1");
        std::fs::write(router.path("all-repos.json"), listing(Some("999.0.1-r1"))).unwrap();
        assert_eq!(
            router.apk.newer_version().await.unwrap().as_deref(),
            Some(NEWER)
        );
        let feed = router.path("default.list");
        let feed = feed.display();
        assert_eq!(
            router.calls(),
            [format!(
                "--repositories-file {feed} --no-cache query --format json --fields name,version --upgradable startwrt"
            )]
        );
    }

    #[tokio::test]
    async fn an_operators_feed_list_replaces_the_default() {
        let router = Router::new(Some(&format!("{NEWER}-r2")), "0.0.1-r1", "exit 1");
        let operator = router.path("operator.list");
        std::fs::write(&operator, "http://beta/x86_64/packages.adb\n").unwrap();
        router.apk.newer_version().await.unwrap();
        assert_eq!(
            router.calls(),
            [format!(
                "--repositories-file {} --no-cache query --format json --fields name,version --upgradable startwrt",
                operator.display()
            )]
        );
    }

    #[tokio::test]
    async fn a_router_without_the_feed_is_offered_nothing() {
        let router = Router::new(Some(&format!("{NEWER}-r2")), "0.0.1-r1", "exit 1");
        std::fs::remove_file(router.path("default.list")).unwrap();
        assert_eq!(router.apk.newer_version().await.unwrap(), None);
        assert!(router.calls().is_empty());
    }

    #[tokio::test]
    async fn a_rebuild_of_the_running_version_is_not_offered() {
        let running = format!("{}-r9", env!("CARGO_PKG_VERSION"));
        let router = Router::new(Some(&running), "0.0.1-r1", "exit 1");
        assert_eq!(router.apk.newer_version().await.unwrap(), None);
        let router = Router::new(None, "0.0.1-r1", "exit 1");
        assert_eq!(router.apk.newer_version().await.unwrap(), None);
    }

    #[tokio::test]
    async fn an_update_checks_and_installs_from_one_snapshot_of_every_index() {
        let router = Router::new(
            Some(&format!("{NEWER}-r2")),
            "0.0.1-r1",
            r#"cp "$ROOT/upgradable.json" "$ROOT/installed.json""#,
        );
        std::fs::create_dir(router.path("snapshot")).unwrap();
        std::fs::write(router.path("snapshot/leftover"), "").unwrap();
        router.apk.upgrade(NEWER).await.unwrap();
        assert_eq!(router.marker().as_deref(), Some(NEWER));
        let feed = router.path("default.list");
        let snapshot = router.path("snapshot");
        let (feed, snapshot) = (feed.display(), snapshot.display());
        assert_eq!(
            router.calls(),
            [
                format!("--cache-dir {snapshot} update --quiet"),
                format!("--cache-dir {snapshot} --repositories-file {feed} query --format json --fields name,version --upgradable startwrt"),
                format!("--cache-dir {snapshot} query --format json --fields name,version --upgradable startwrt"),
                format!("--cache-dir {snapshot} --cache-max-age {SNAPSHOT_MAX_AGE} --cache-predownload upgrade startwrt"),
                "query --format json --fields name,version --installed startwrt".into(),
            ]
        );
        assert!(!router.path("snapshot").exists());
    }

    #[tokio::test]
    async fn apk_removes_the_snapshot_without_the_daemon() {
        let router = Router::new(Some(&format!("{NEWER}-r2")), "0.0.1-r1", "exit 3");
        std::fs::create_dir(router.path("snapshot")).unwrap();
        let status = router.apk.run_upgrade().await.unwrap();
        assert_eq!(status.code(), Some(3));
        assert!(!router.path("snapshot").exists());
    }

    #[tokio::test]
    async fn a_failed_upgrade_reports_apk_and_clears_its_marker() {
        let router = Router::new(
            Some(&format!("{NEWER}-r2")),
            "0.0.1-r1",
            "echo 'ERROR: unable to select packages:' >&2; echo '  so:libfoo.so.1 (no such package)' >&2; exit 1",
        );
        let error = router.apk.upgrade(NEWER).await.unwrap_err().to_string();
        assert!(error.contains("exited with code 1"), "{error}");
        assert!(error.contains("unable to select packages"), "{error}");
        assert_eq!(router.marker(), None);
        assert!(!router.path("snapshot").exists());
    }

    #[tokio::test]
    async fn an_upgrade_that_keeps_the_old_version_fails() {
        let router = Router::new(Some(&format!("{NEWER}-r2")), "0.0.1-r1", "true");
        let error = router.apk.upgrade(NEWER).await.unwrap_err().to_string();
        assert!(error.contains("left StartWRT at v0.0.1"), "{error}");
        assert_eq!(router.marker(), None);
    }

    #[tokio::test]
    async fn a_version_present_in_another_repo_but_gone_from_start9s_feed_is_not_installed() {
        let router = Router::new(None, "0.0.1-r1", "exit 1");
        std::fs::write(router.path("all-repos.json"), listing(Some("999.0.0-r2"))).unwrap();
        let error = router.apk.upgrade(NEWER).await.unwrap_err().to_string();
        assert!(error.contains("no longer selects"), "{error}");
        assert!(!router
            .calls()
            .iter()
            .any(|call| call.ends_with(" upgrade startwrt")));
        assert_eq!(router.marker(), None);
        assert!(!router.path("snapshot").exists());
    }

    #[tokio::test]
    async fn a_newer_release_published_since_the_confirmation_is_not_installed() {
        let router = Router::new(Some("999.0.1-r1"), "0.0.1-r1", "exit 1");
        let error = router.apk.upgrade(NEWER).await.unwrap_err().to_string();
        assert!(error.contains("no longer selects"), "{error}");
        assert!(!router
            .calls()
            .iter()
            .any(|call| call.ends_with(" upgrade startwrt")));
        assert_eq!(router.marker(), None);
    }

    #[tokio::test]
    async fn an_update_that_cannot_fetch_every_index_installs_nothing() {
        let router = Router::new(Some(&format!("{NEWER}-r2")), "0.0.1-r1", "exit 1");
        std::fs::write(router.path("stale"), "").unwrap();
        assert!(router.apk.upgrade(NEWER).await.is_err());
        let snapshot = router.path("snapshot");
        assert_eq!(
            router.calls(),
            [format!("--cache-dir {} update --quiet", snapshot.display())]
        );
        assert_eq!(router.marker(), None);
        assert!(!snapshot.exists());
    }
}
