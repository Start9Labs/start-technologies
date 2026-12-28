//! Updates a package install from Start9's signed apk feed.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use color_eyre::eyre::eyre;
use imbl_value::InternedString;
use rpc_toolkit::RpcStream;
use serde::Deserialize;
use tokio::process::Command;

use super::{
    begin, clear_marker, log_applying, no_update, write_marker, UpdateSystemRes,
    PENDING_UPDATE_MARKER,
};
use crate::error::{Error, ErrorKind};
use crate::invoke::Invoke;
use crate::progress::{FullProgress, FullProgressTracker};
use crate::ServerContext;

const PACKAGE: &str = "startwrt";

/// The largest cache age apk can convert to seconds without overflow.
const SNAPSHOT_MAX_AGE: &str = "35791394";

/// apk and the files a package update reads and writes.
pub struct Apk {
    program: PathBuf,
    /// The feed's repository lists by precedence: an operator's, then the default
    /// `package/startwrt/Makefile` installs.
    feeds: [PathBuf; 2],
    world: PathBuf,
    /// apk's cache for one update: the indexes its check reads and its upgrade installs from.
    snapshot: PathBuf,
    log: PathBuf,
    marker: PathBuf,
}

struct UpdateLock(File);

impl Apk {
    pub fn system() -> Self {
        Self {
            program: "apk".into(),
            feeds: [
                "/etc/apk/repositories.d/startwrt.list".into(),
                "/lib/apk/repositories.d/startwrt.list".into(),
            ],
            world: "/etc/apk/world".into(),
            snapshot: "/run/startwrt/update-cache".into(),
            log: "/run/startwrt/upgrade.log".into(),
            marker: PENDING_UPDATE_MARKER.into(),
        }
    }

    /// The end of apk's output from the last package update, for the daemon that update
    /// restarted. None when no update has run since boot.
    pub fn last_output(&self) -> Option<String> {
        let tail = log_tail(&self.log);
        (!tail.is_empty()).then_some(tail)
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

    /// Admission spans daemon restarts and ends after the snapshot is retired.
    fn lock_update(&self) -> Result<UpdateLock, Error> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.snapshot.with_extension("lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(UpdateLock(file)),
            Err(TryLockError::WouldBlock) => Err(Error::new(
                eyre!("update already in progress"),
                ErrorKind::InvalidRequest,
            )),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    /// The version Start9's feed offers above the running one, without changing apk's cache.
    pub async fn newer_version(&self) -> Result<Option<String>, Error> {
        let Some(feed) = self.feed() else {
            return Ok(None);
        };
        Ok(Self::upgradable(self.feed_command(feed).arg("--no-cache"))
            .await?
            .map(|package| package.product_version().to_owned()))
    }

    async fn upgradable(command: &mut Command) -> Result<Option<Listed>, Error> {
        let package = startwrt_package(Self::query(command, &["--upgradable"]).await?);
        Ok(package.filter(|package| {
            crate::system::is_newer_version(package.product_version(), env!("CARGO_PKG_VERSION"))
        }))
    }

    async fn query(command: &mut Command, options: &[&str]) -> Result<Vec<Listed>, Error> {
        let json = command
            .args([
                "query",
                "--format",
                "json",
                "--fields",
                "name,version,repositories",
            ])
            .args(options)
            .arg(PACKAGE)
            .invoke(ErrorKind::Network.into())
            .await?;
        serde_json::from_slice(&json)
            .map_err(|e| Error::other(format!("parsing apk query output: {e}")))
    }

    /// The replacement daemon records the outcome if apk stops this one.
    async fn upgrade(&self, target_ver: &str, lock: &UpdateLock) -> Result<(), Error> {
        let Some(feed) = self.feed() else {
            return Err(Error::other("the StartWRT feed is not configured"));
        };
        if let Err(e) = self.select_from_snapshot(feed, target_ver).await {
            self.cleanup_snapshot().await;
            return Err(e);
        }
        log_applying(target_ver);
        write_marker(&self.marker, target_ver);
        let status = match self.upgrade_command(lock) {
            Ok(mut command) => command.status().await,
            Err(e) => Err(e),
        };
        self.cleanup_snapshot().await;
        let installed = Self::query(&mut self.command(), &["--installed"])
            .await
            .ok()
            .and_then(startwrt_package);
        let installed_version = installed.as_ref().map(Listed::product_version);
        if installed_version == Some(target_ver) {
            return Ok(());
        }
        clear_marker(&self.marker);
        Err(Error::other(match status {
            Ok(status) if status.success() => {
                format!(
                    "apk left StartWRT at v{}",
                    installed_version.unwrap_or_default()
                )
            }
            Ok(status) => format!(
                "apk upgrade exited with code {}: {}",
                status.code().unwrap_or(-1),
                log_tail(&self.log)
            ),
            Err(e) => format!("running apk upgrade: {e}"),
        }))
    }

    /// Only the confirmed package is a replacement candidate in the snapshot.
    async fn select_from_snapshot(&self, feed: &Path, target_ver: &str) -> Result<(), Error> {
        remove_snapshot(&self.snapshot).await?;
        tokio::fs::create_dir_all(&self.snapshot).await?;
        self.snapshot_command()
            .args(["update", "--quiet"])
            .invoke(ErrorKind::Network.into())
            .await?;
        let mut feed_alone = self.snapshot_command();
        feed_alone.arg("--repositories-file").arg(feed);
        let Some(from_feed) = Self::upgradable(&mut feed_alone)
            .await?
            .filter(|package| package.product_version() == target_ver)
        else {
            return Err(Error::other(format!(
                "v{target_ver} is no longer available from the StartWRT feed"
            )));
        };
        let candidates = Self::query(
            &mut self.snapshot_command(),
            &[
                "--from",
                "repositories",
                "--all-matches",
                "--match",
                "name,provides",
            ],
        )
        .await?;
        if let [candidate] = candidates.as_slice() {
            if candidate.name == PACKAGE
                && candidate.version == from_feed.version
                && candidate
                    .repositories
                    .iter()
                    .any(|repo| from_feed.repositories.contains(repo))
            {
                return Ok(());
            }
        }
        Err(Error::other(format!(
            "v{target_ver} is not the only StartWRT candidate in the configured feeds; check the apk repositories"
        )))
    }

    async fn cleanup_snapshot(&self) {
        if let Err(e) = remove_snapshot(&self.snapshot).await {
            tracing::warn!("removing {}: {e}", self.snapshot.display());
        }
    }

    fn upgrade_command(&self, lock: &UpdateLock) -> std::io::Result<Command> {
        let log = File::create(&self.log)?;
        // The detached shell holds the inherited lock through cleanup; apk reads no stdin.
        let mut command = Command::new("sh");
        command
            .args([
                "-c",
                r#"snapshot=$1; shift; "$@" </dev/null; status=$?; rm -rf -- "$snapshot"; exit "$status""#,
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
            .stdin(Stdio::from(lock.0.try_clone()?))
            .stdout(log.try_clone()?)
            .stderr(log)
            .process_group(0);
        Ok(command)
    }
}

/// Starts an update to the version the feed offers, which a request may name.
pub(super) async fn update(
    ctx: &ServerContext,
    apk: Apk,
    requested: Option<String>,
    signer: Option<InternedString>,
    rpc_stream: Option<RpcStream<FullProgress>>,
) -> Result<UpdateSystemRes, Error> {
    let lock = apk.lock_update()?;
    if has_file_install_pin(&tokio::fs::read_to_string(&apk.world).await?) {
        return Err(Error::new(
            eyre!(
                "StartWRT is pinned to an APK file. Run the first step in Installing on Your Own \
                 OpenWrt Router to switch to Start9's signed feed."
            ),
            ErrorKind::InvalidRequest,
        ));
    }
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
        let result = apk.upgrade(&version, &lock).await;
        if result.is_ok() {
            phase.complete();
        }
        (lock, result)
    };
    begin(ctx, signer, rpc_stream, target_ver, tracker, update).await
}

#[derive(Deserialize)]
struct Listed {
    name: String,
    version: String,
    repositories: Vec<String>,
}

impl Listed {
    fn product_version(&self) -> &str {
        product_version(&self.version)
    }
}

// apk records file installs as untagged `><` checksum constraints.
fn has_file_install_pin(world: &str) -> bool {
    world.split_ascii_whitespace().any(|dependency| {
        dependency
            .strip_prefix(PACKAGE)
            .is_some_and(|constraint| constraint.starts_with("><"))
    })
}

fn startwrt_package(listed: Vec<Listed>) -> Option<Listed> {
    listed.into_iter().find(|package| package.name == PACKAGE)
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

async fn remove_snapshot(snapshot: &Path) -> std::io::Result<()> {
    match tokio::fs::remove_dir_all(snapshot).await {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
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
            Some(version) => serde_json::json!([{
                "name": PACKAGE,
                "version": version,
                "repositories": ["http://feed/x86_64/packages.adb"],
            }])
            .to_string(),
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
            std::fs::write(root.join("world"), "base-files=1722~be3d18fc70\nstartwrt\n").unwrap();
            let script = format!(
                r##"#!/bin/sh
ROOT='{root}'
SNAPSHOT="$ROOT/snapshot"
QUERY='query --format json --fields name,version,repositories'
echo "$*" >>"$ROOT/calls"
case "$*" in
"--cache-dir $SNAPSHOT update --quiet") [ -d "$SNAPSHOT" ] && [ ! -e "$SNAPSHOT/leftover" ] && [ ! -f "$ROOT/stale" ] ;;
"--repositories-file $ROOT/"*".list --no-cache $QUERY --upgradable startwrt"|"--cache-dir $SNAPSHOT --repositories-file $ROOT/"*".list $QUERY --upgradable startwrt") cat "$ROOT/upgradable.json" ;;
"--cache-dir $SNAPSHOT $QUERY --from repositories --all-matches --match name,provides startwrt") cat "$ROOT/all-repos.json" ;;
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
                world: root.join("world"),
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

        async fn upgrade(&self, version: &str) -> Result<(), Error> {
            let lock = self.apk.lock_update()?;
            self.apk.upgrade(version, &lock).await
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
    fn a_world_constraint_is_not_necessarily_a_file_install_pin() {
        for dependency in [
            "base-files=1722~be3d18fc70",
            "startwrt-image><Q1x=",
            "startwrt",
            "startwrt@beta",
            "startwrt=1.6.0-r1",
            "startwrt>=1.6.0-r1",
            "startwrt~1.6",
        ] {
            assert!(!has_file_install_pin(dependency), "{dependency}");
        }
    }

    #[tokio::test]
    async fn a_file_install_returns_feed_setup_instructions_before_accepting_an_update() {
        for requested in [Some(NEWER.to_owned()), None] {
            let Router { dir, apk } =
                Router::new(Some(&format!("{NEWER}-r2")), "0.0.1-r1", "exit 1");
            let root = dir.path();
            let world = "luci\nstartwrt><Q1g9T4t6Pr1zRJdevV1v9McuoTjF8=\n";
            std::fs::write(root.join("world"), world).unwrap();
            let error = update(&ServerContext::default(), apk, requested, None, None)
                .await
                .unwrap_err();
            assert_eq!(error.kind, ErrorKind::InvalidRequest);
            let message = error.to_string();
            assert!(message.contains("Run the first step"), "{message}");
            assert!(!root.join("calls").exists());
            assert!(!root.join("snapshot").exists());
            assert!(!root.join("pending-update").exists());
            assert_eq!(std::fs::read_to_string(root.join("world")).unwrap(), world);
        }
    }

    #[test]
    fn a_restarted_daemon_reads_the_error_apk_left() {
        let router = Router::new(Some(&format!("{NEWER}-r2")), "0.0.1-r1", "exit 1");
        assert_eq!(router.apk.last_output(), None);
        std::fs::write(
            &router.apk.log,
            "(1/1) Upgrading startwrt (0.0.1-r1 -> 999.0.0-r2)\n  \
             Executing startwrt-999.0.0-r2.pre-upgrade\n\
             ERROR: startwrt-999.0.0-r2: failed to extract opt/sw/bin: No space left on device\n",
        )
        .unwrap();
        let output = router.apk.last_output().unwrap();
        assert!(output.contains("No space left on device"), "{output}");
    }

    #[test]
    fn the_listing_names_startwrt_alone() {
        let json = br#"[{"name":"startwrt-image","version":"2.0.0-r1","repositories":[]},{"name":"startwrt","version":"1.6.1-r3","repositories":[]}]"#;
        let package = startwrt_package(serde_json::from_slice(json).unwrap()).unwrap();
        assert_eq!(package.product_version(), "1.6.1");
        assert!(startwrt_package(Vec::new()).is_none());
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
                "--repositories-file {feed} --no-cache query --format json --fields name,version,repositories --upgradable startwrt"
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
                "--repositories-file {} --no-cache query --format json --fields name,version,repositories --upgradable startwrt",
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
        router.upgrade(NEWER).await.unwrap();
        assert_eq!(router.marker().as_deref(), Some(NEWER));
        let feed = router.path("default.list");
        let snapshot = router.path("snapshot");
        let (feed, snapshot) = (feed.display(), snapshot.display());
        assert_eq!(
            router.calls(),
            [
                format!("--cache-dir {snapshot} update --quiet"),
                format!("--cache-dir {snapshot} --repositories-file {feed} query --format json --fields name,version,repositories --upgradable startwrt"),
                format!("--cache-dir {snapshot} query --format json --fields name,version,repositories --from repositories --all-matches --match name,provides startwrt"),
                format!("--cache-dir {snapshot} --cache-max-age {SNAPSHOT_MAX_AGE} --cache-predownload upgrade startwrt"),
                "query --format json --fields name,version,repositories --installed startwrt".into(),
            ]
        );
        assert!(!router.path("snapshot").exists());
    }

    #[tokio::test]
    async fn apk_owns_the_snapshot_until_cleanup_even_if_the_daemon_is_gone() {
        let router = Router::new(
            Some(&format!("{NEWER}-r2")),
            "0.0.1-r1",
            r#"for i in 1 2 3 4 5 6 7 8 9 10; do [ ! -e "$ROOT/release" ] || exit 3; sleep 1; done; exit 67"#,
        );
        let lock = router.apk.lock_update().unwrap();
        std::fs::create_dir(router.path("snapshot")).unwrap();
        let mut worker = router
            .apk
            .upgrade_command(&lock)
            .unwrap()
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        drop(lock);
        let overlap = router.upgrade(NEWER).await;
        let snapshot_exists = router.path("snapshot").is_dir();
        std::fs::write(router.path("release"), "").unwrap();
        assert_eq!(overlap.unwrap_err().kind, ErrorKind::InvalidRequest);
        assert!(snapshot_exists);
        let status = worker.wait().await.unwrap();
        assert_eq!(status.code(), Some(3));
        assert!(!router.path("snapshot").exists());
        assert!(router.apk.lock_update().is_ok());
    }

    #[tokio::test]
    async fn a_failed_upgrade_reports_apk_and_clears_its_marker() {
        let router = Router::new(
            Some(&format!("{NEWER}-r2")),
            "0.0.1-r1",
            "echo 'ERROR: unable to select packages:' >&2; echo '  so:libfoo.so.1 (no such package)' >&2; exit 1",
        );
        let error = router.upgrade(NEWER).await.unwrap_err().to_string();
        assert!(error.contains("exited with code 1"), "{error}");
        assert!(error.contains("unable to select packages"), "{error}");
        assert_eq!(router.marker(), None);
        assert!(!router.path("snapshot").exists());
    }

    #[tokio::test]
    async fn an_upgrade_that_keeps_the_old_version_fails() {
        let router = Router::new(Some(&format!("{NEWER}-r2")), "0.0.1-r1", "true");
        let error = router.upgrade(NEWER).await.unwrap_err().to_string();
        assert!(error.contains("left StartWRT at v0.0.1"), "{error}");
        assert_eq!(router.marker(), None);
    }

    #[tokio::test]
    async fn a_version_present_in_another_repo_but_gone_from_start9s_feed_is_not_installed() {
        let router = Router::new(None, "0.0.1-r1", "exit 1");
        std::fs::write(router.path("all-repos.json"), listing(Some("999.0.0-r2"))).unwrap();
        let error = router.upgrade(NEWER).await.unwrap_err().to_string();
        assert!(error.contains("no longer available"), "{error}");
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
        let error = router.upgrade(NEWER).await.unwrap_err().to_string();
        assert!(error.contains("no longer available"), "{error}");
        assert!(!router
            .calls()
            .iter()
            .any(|call| call.ends_with(" upgrade startwrt")));
        assert_eq!(router.marker(), None);
    }

    #[tokio::test]
    async fn the_snapshot_cannot_offer_an_alternative_to_the_confirmed_package() {
        for version in ["999.0.0-r3", "998.0.0-r1"] {
            let router = Router::new(Some("999.0.0-r2"), "0.0.1-r1", "exit 1");
            let mut candidates: Vec<serde_json::Value> =
                serde_json::from_str(&listing(Some("999.0.0-r2"))).unwrap();
            candidates.push(serde_json::json!({
                "name": PACKAGE,
                "version": version,
                "repositories": ["http://other/x86_64/packages.adb"],
            }));
            std::fs::write(
                router.path("all-repos.json"),
                serde_json::to_vec(&candidates).unwrap(),
            )
            .unwrap();
            let error = router.upgrade(NEWER).await.unwrap_err().to_string();
            assert!(error.contains("not the only StartWRT candidate"), "{error}");
            assert!(!router
                .calls()
                .iter()
                .any(|call| call.ends_with(" upgrade startwrt")));
            assert_eq!(router.marker(), None);
        }
    }

    #[tokio::test]
    async fn an_update_that_cannot_fetch_every_index_installs_nothing() {
        let router = Router::new(Some(&format!("{NEWER}-r2")), "0.0.1-r1", "exit 1");
        std::fs::write(router.path("stale"), "").unwrap();
        assert!(router.upgrade(NEWER).await.is_err());
        let snapshot = router.path("snapshot");
        assert_eq!(
            router.calls(),
            [format!("--cache-dir {} update --quiet", snapshot.display())]
        );
        assert_eq!(router.marker(), None);
        assert!(!snapshot.exists());
    }
}
