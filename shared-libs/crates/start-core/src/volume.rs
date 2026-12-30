use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use tokio::sync::{OwnedRwLockReadGuard, RwLock};

pub use crate::VolumeId;
use crate::prelude::*;
use crate::progress::{PhaseProgressTrackerHandle, ProgressUnits};
use crate::util::btrfs::{CONVERT_OLD_SUFFIX, CONVERT_TMP_SUFFIX};
use crate::util::io::Counter;
use crate::util::sync::PathRwLocks;
use crate::util::{VersionString, btrfs};
use crate::{DATA_DIR, PackageId};

pub const PKG_VOLUME_DIR: &str = "package-data/volumes";
pub const BACKUP_DIR: &str = "/media/startos/backups";

const INSTALL_BACKUP_SUFFIX: &str = ".install-backup";
const INSTALL_BACKUP_TMP_SUFFIX: &str = ".install-backup-tmp";
const INSTALL_FRESH_SUFFIX: &str = ".install-fresh";
const RESTORE_OLD_SUFFIX: &str = ".restore-old";

pub fn data_dir<P: AsRef<Path>>(datadir: P, pkg_id: &PackageId, volume_id: &VolumeId) -> PathBuf {
    datadir
        .as_ref()
        .join(PKG_VOLUME_DIR)
        .join(pkg_id)
        .join("data")
        .join(volume_id)
}

pub fn asset_dir<P: AsRef<Path>>(
    datadir: P,
    pkg_id: &PackageId,
    version: &VersionString,
) -> PathBuf {
    datadir
        .as_ref()
        .join(PKG_VOLUME_DIR)
        .join(pkg_id)
        .join("assets")
        .join(version.as_str())
}

pub fn backup_dir(pkg_id: &PackageId) -> PathBuf {
    Path::new(BACKUP_DIR).join(pkg_id).join("data")
}

fn volumes_dir() -> PathBuf {
    Path::new(DATA_DIR).join(PKG_VOLUME_DIR)
}

pub(crate) fn pkg_volume_dir(pkg_id: &PackageId) -> PathBuf {
    volumes_dir().join(pkg_id)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    // PackageId never contains a dot, so with_extension only ever appends.
    path.with_extension(&suffix[1..])
}

/// A package's install backup and the protocol around it. `snapshot` stages a CoW copy of
/// the live root at `backup`; `restore` swaps it back in through `restore_old`, whose
/// presence marks a restore in flight — one that survives the empty volume roots the load
/// and mount paths recreate.
pub struct InstallBackup {
    pkg_id: PackageId,
    live: PathBuf,
    backup: PathBuf,
    backup_tmp: PathBuf,
    fresh: PathBuf,
    restore_old: PathBuf,
}

impl InstallBackup {
    pub fn of(pkg_id: &PackageId) -> Self {
        Self::new(&volumes_dir(), pkg_id)
    }

    fn new(volumes: &Path, pkg_id: &PackageId) -> Self {
        let live = volumes.join(pkg_id);
        Self {
            pkg_id: pkg_id.clone(),
            backup: with_suffix(&live, INSTALL_BACKUP_SUFFIX),
            backup_tmp: with_suffix(&live, INSTALL_BACKUP_TMP_SUFFIX),
            fresh: with_suffix(&live, INSTALL_FRESH_SUFFIX),
            restore_old: with_suffix(&live, RESTORE_OLD_SUFFIX),
            live,
        }
    }

    fn root_lock(&self) -> Arc<RwLock<()>> {
        static LOCKS: LazyLock<PathRwLocks> = LazyLock::new(PathRwLocks::default);
        LOCKS.for_path(&self.live)
    }

    /// Excludes root replacement until the mount worker publishes the bind.
    pub(crate) async fn lock_for_bind(&self) -> OwnedRwLockReadGuard<()> {
        self.root_lock().read_owned().await
    }

    pub async fn exists(&self) -> bool {
        tokio::fs::metadata(&self.backup).await.is_ok()
    }

    /// Resolves pending restores, discards the previous rollback point, and marks a rootless
    /// install. The caller must hold the package write lock and propagate errors before
    /// entering Installing or Updating.
    pub async fn begin(&self) -> Result<(), Error> {
        // A pending restore can hold the only copy of a root that reads as absent.
        self.resolve_pending().await?;
        btrfs::delete_tree(&self.backup).await?;
        // An unreadable root is not absent.
        if matches!(
            tokio::fs::metadata(&self.live).await,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound
        ) {
            crate::util::io::create_file(&self.fresh).await?;
        } else {
            crate::util::io::delete_file(&self.fresh).await?;
        }
        Ok(())
    }

    pub async fn is_fresh(&self) -> bool {
        tokio::fs::metadata(&self.fresh).await.is_ok()
    }

    /// Stages a snapshot of the live root as this operation's rollback point. Call `begin`
    /// before starting the operation. Returns false when the root is not a subvolume or
    /// snapshot creation fails.
    pub async fn snapshot(&self) -> Result<bool, Error> {
        self.resolve_pending().await?;
        if !btrfs::is_subvolume(&self.live).await {
            if tokio::fs::metadata(&self.live).await.is_ok() {
                tracing::warn!(
                    "Could not create install backup for {}: volume root is not a btrfs subvolume",
                    self.pkg_id
                );
            }
            return Ok(false);
        }
        btrfs::delete_tree(&self.backup_tmp).await.log_err();
        let staged = async {
            btrfs::snapshot_subvolume(&self.live, &self.backup_tmp).await?;
            btrfs::delete_tree(&self.backup).await?;
            crate::util::io::rename(&self.backup_tmp, &self.backup).await
        }
        .await;
        if let Err(e) = staged {
            tracing::warn!("Could not create install backup for {}: {e}", self.pkg_id);
            btrfs::delete_tree(&self.backup_tmp).await.log_err();
            return Ok(false);
        }
        tracing::info!(
            "Created install backup for {} at {:?}",
            self.pkg_id,
            self.backup
        );
        Ok(true)
    }

    /// Swaps the backup in as the live root, moving the live root aside to `restore_old` —
    /// the marker that a restore is in flight — and dropping it once the backup has landed.
    pub async fn restore(&self) -> Result<(), Error> {
        let _swap = self.root_lock().write_owned().await;
        if !self.exists().await {
            return Ok(());
        }
        btrfs::delete_tree(&self.restore_old).await?;
        if tokio::fs::metadata(&self.live).await.is_ok() {
            crate::util::io::rename(&self.live, &self.restore_old).await?;
        }
        crate::util::io::rename(&self.backup, &self.live).await?;
        // The aside tree is superseded, so failing to drop it is not a failed restore.
        btrfs::delete_tree(&self.restore_old).await.log_err();
        tracing::info!("Restored volumes from install backup for {}", self.pkg_id);
        Ok(())
    }

    /// Mountpoints bound to a volume root that a restore replaced.
    #[cfg(target_os = "linux")]
    pub fn superseded_mounts(&self) -> Result<Vec<PathBuf>, Error> {
        let mounts = procfs::process::Process::myself()
            .and_then(|process| process.mountinfo())
            .with_kind(ErrorKind::Filesystem)?;
        Ok(self.superseded_among(mounts))
    }

    #[cfg(not(target_os = "linux"))]
    pub fn superseded_mounts(&self) -> Result<Vec<PathBuf>, Error> {
        Ok(Vec::new())
    }

    // The kernel reports a mount's source under the last name of its root, even once deleted.
    #[cfg(target_os = "linux")]
    fn superseded_among(&self, mounts: procfs::process::MountInfos) -> Vec<PathBuf> {
        let volumes = self.restore_old.parent().expect("volume root has a parent");
        let Some((storage, path)) = mounts
            .iter()
            .filter_map(|mount| {
                volumes
                    .strip_prefix(&mount.mount_point)
                    .ok()
                    .map(|path| (mount, path))
            })
            .max_by_key(|(mount, _)| mount.mount_point.as_os_str().len())
        else {
            return Vec::new();
        };
        let root = Path::new(&storage.root).join(path).join(
            self.restore_old
                .file_name()
                .expect("volume root has a name"),
        );
        let device = storage.majmin.clone();
        mounts
            .into_iter()
            .filter(|mount| mount.majmin == device && Path::new(&mount.root).starts_with(&root))
            .map(|mount| mount.mount_point)
            .collect()
    }

    /// Drives a half-applied restore — marked by the restore-old tree, which unlike the
    /// live root is never recreated by the load/mount paths — to a terminal state.
    pub async fn resolve_pending(&self) -> Result<(), Error> {
        let _swap = self.root_lock().write_owned().await;
        if tokio::fs::metadata(&self.restore_old).await.is_err() {
            return Ok(());
        }
        if self.exists().await {
            // The backup never landed, so it is the only complete copy. Anything at `live`
            // should be a recreated skeleton; real files there mean we cannot pick a winner.
            if holds_files(&self.live).await? {
                return Err(Error::new(
                    eyre!(
                        "{}",
                        t!("volume.restore-conflict", id = self.pkg_id.to_string())
                    ),
                    ErrorKind::Filesystem,
                ));
            }
            btrfs::delete_tree(&self.live).await?;
            crate::util::io::rename(&self.backup, &self.live).await?;
        } else if tokio::fs::metadata(&self.live).await.is_err() {
            // The backup was consumed and the live root never came back.
            crate::util::io::rename(&self.restore_old, &self.live).await?;
            tracing::info!("Completed interrupted volume restore for {}", self.pkg_id);
            return Ok(());
        }
        btrfs::delete_tree(&self.restore_old).await?;
        tracing::info!("Completed interrupted volume restore for {}", self.pkg_id);
        Ok(())
    }

    /// Discards the backup and the marker once the install is over.
    pub async fn remove(&self) -> Result<(), Error> {
        crate::util::io::delete_file(&self.fresh).await?;
        // While a restore is in flight the backup can be the only complete copy.
        self.resolve_pending().await?;
        btrfs::delete_tree(&self.backup).await
    }
}

/// True if the tree holds anything other than directories.
async fn holds_files(path: &Path) -> Result<bool, Error> {
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries = match tokio::fs::read_dir(&dir).await {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::new(e, ErrorKind::Filesystem)),
        };
        while let Some(entry) = entries.next_entry().await? {
            if entry.file_type().await?.is_dir() {
                stack.push(entry.path());
            } else {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Creates the package volume root if missing — as a btrfs subvolume where
/// possible, so install backups are constant-time snapshots.
pub async fn ensure_volume_root(pkg_id: &PackageId) -> Result<(), Error> {
    // Everything that trusts or creates the live root funnels through here.
    InstallBackup::of(pkg_id).resolve_pending().await?;
    let path = pkg_volume_dir(pkg_id);
    if tokio::fs::metadata(&path).await.is_ok() {
        return Ok(());
    }
    let volumes_dir = Path::new(DATA_DIR).join(PKG_VOLUME_DIR);
    let volumes = volumes_dir.as_path();
    tokio::fs::create_dir_all(volumes)
        .await
        .with_ctx(|_| (ErrorKind::Filesystem, lazy_format!("mkdir -p {volumes:?}")))?;
    if btrfs::is_btrfs(volumes).await {
        match btrfs::create_subvolume(&path).await {
            Ok(()) => return Ok(()),
            Err(e) => tracing::warn!("Could not create subvolume for {pkg_id}: {e}"),
        }
    }
    tokio::fs::create_dir_all(&path)
        .await
        .with_ctx(|_| (ErrorKind::Filesystem, lazy_format!("mkdir -p {path:?}")))
}

async fn with_byte_progress(
    phase: &mut PhaseProgressTrackerHandle,
    base: u64,
    ctr: &Counter,
    fut: impl std::future::Future<Output = Result<(), Error>>,
) -> Result<(), Error> {
    tokio::pin!(fut);
    loop {
        tokio::select! {
            res = &mut fut => break res,
            _ = tokio::time::sleep(std::time::Duration::from_millis(500)) => {
                phase.set_done(base + ctr.load());
            }
        }
    }
}

/// Boot-time volume maintenance, run after the db loads and before any service
/// container exists (so nothing can hold a mount on a volume): recovers any
/// interrupted conversion, sweeps orphaned install backups, and converts
/// plain-directory volume roots of installed packages into btrfs subvolumes so
/// install backups become constant-time snapshots. The conversion is a reflink
/// clone — O(extents), minutes for a large fragmented volume — hence the byte
/// progress on `phase`; it runs once per package, and re-checking on later
/// boots is a stat per package. Per-package failures degrade that package to
/// the legacy clone path rather than failing boot.
pub async fn boot_volume_maintenance(
    installed: &BTreeSet<PackageId>,
    all: &BTreeSet<PackageId>,
    phase: &mut PhaseProgressTrackerHandle,
) -> Result<(), Error> {
    let volumes = Path::new(DATA_DIR).join(PKG_VOLUME_DIR);
    if tokio::fs::metadata(&volumes).await.is_err() {
        return Ok(());
    }
    recover_and_sweep(&volumes, installed, all).await?;
    convert_to_subvolumes(&volumes, installed, phase).await
}

async fn recover_and_sweep(
    volumes: &Path,
    installed: &BTreeSet<PackageId>,
    all: &BTreeSet<PackageId>,
) -> Result<(), Error> {
    let mut names = Vec::new();
    let mut entries = tokio::fs::read_dir(volumes)
        .await
        .with_ctx(|_| (ErrorKind::Filesystem, lazy_format!("read dir {volumes:?}")))?;
    while let Some(entry) = entries.next_entry().await? {
        if let Some(name) = entry.file_name().to_str() {
            names.push(name.to_owned());
        }
    }

    // Resolve restores first: readdir order could otherwise reap a backup that a
    // restore-old marker still needs.
    for name in &names {
        if let Some(owner) = name.strip_suffix(CONVERT_TMP_SUFFIX) {
            btrfs::recover_conversion(&volumes.join(owner))
                .await
                .log_err();
        } else if name.ends_with(INSTALL_BACKUP_TMP_SUFFIX) {
            btrfs::delete_tree(volumes.join(name)).await.log_err();
        } else if let Some(owner) = name.strip_suffix(RESTORE_OLD_SUFFIX) {
            if let Ok(owner) = owner.parse::<PackageId>() {
                InstallBackup::new(volumes, &owner)
                    .resolve_pending()
                    .await
                    .log_err();
            }
        }
    }

    for name in &names {
        let entry_path = volumes.join(name);
        let name = name.as_str();
        if let Some(owner) = name.strip_suffix(CONVERT_OLD_SUFFIX) {
            btrfs::recover_conversion(&volumes.join(owner))
                .await
                .log_err();
        } else if let Some(owner) = name.strip_suffix(INSTALL_BACKUP_SUFFIX) {
            let Ok(owner) = owner.parse::<PackageId>() else {
                continue;
            };
            // Backups beside a mid-install/update package belong to service
            // load recovery — never touch those.
            if !installed.contains(&owner) && all.contains(&owner) {
                continue;
            }
            let live = volumes.join(&owner);
            if tokio::fs::metadata(&live).await.is_err() {
                // No live root: the backup is the only copy, so finish the rename.
                tracing::info!("Completing interrupted volume restore for {owner}");
                crate::util::io::rename(&entry_path, &live).await.log_err();
            } else if !all.contains(&owner) {
                tracing::info!("Removing orphaned install backup {:?}", entry_path);
                btrfs::delete_tree(&entry_path).await.log_err();
            }
            // No restore-old marker: the live tree is authoritative, so leave the backup
            // as a rollback point.
        } else if let Some(owner) = name.strip_suffix(INSTALL_FRESH_SUFFIX) {
            let Ok(owner) = owner.parse::<PackageId>() else {
                continue;
            };
            // A marker beside a mid-install package belongs to service load recovery.
            if installed.contains(&owner) || !all.contains(&owner) {
                crate::util::io::delete_file(&entry_path).await.log_err();
            }
        }
    }
    Ok(())
}

pub(crate) async fn needs_subvolume_conversion(path: &Path) -> bool {
    tokio::fs::metadata(path)
        .await
        .map(|m| m.is_dir())
        .unwrap_or(false)
        && !btrfs::is_subvolume(path).await
        && btrfs::is_btrfs(path).await
}

async fn convert_to_subvolumes(
    volumes: &Path,
    installed: &BTreeSet<PackageId>,
    phase: &mut PhaseProgressTrackerHandle,
) -> Result<(), Error> {
    convert_directories_to_subvolumes(installed.iter().map(|id| volumes.join(id)).collect(), phase)
        .await
}

/// The caller must exclude mounts and writers throughout maintenance.
pub(crate) async fn convert_directories_to_subvolumes(
    paths: Vec<PathBuf>,
    phase: &mut PhaseProgressTrackerHandle,
) -> Result<(), Error> {
    let mut pending = Vec::new();
    for src in paths {
        if let Err(error) = btrfs::recover_conversion(&src).await {
            tracing::warn!("Could not recover volume {src:?}: {error}");
            continue;
        }
        if needs_subvolume_conversion(&src).await {
            pending.push(src);
        }
    }
    if pending.is_empty() {
        return Ok(());
    }
    let mut sized = Vec::new();
    let mut total = 0u64;
    for src in pending {
        match crate::util::io::dir_size(&src, None).await {
            Ok(size) => {
                total += size;
                sized.push((src, size));
            }
            Err(e) => tracing::warn!("Could not size volume {src:?} for conversion: {e}"),
        }
    }
    phase.set_units(Some(ProgressUnits::Bytes));
    phase.set_total(total);
    phase.set_done(0);
    let mut done = 0;
    for (src, size) in sized {
        if let Err(e) = convert_directory_to_subvolume(&src, Some((&mut *phase, done))).await {
            tracing::warn!("Could not convert volume {src:?} to a subvolume: {e}");
        }
        done += size;
        phase.set_done(done);
    }
    Ok(())
}

/// The caller must exclude mounts and writers throughout conversion.
pub(crate) async fn convert_directory_to_subvolume(
    src: &Path,
    progress: Option<(&mut PhaseProgressTrackerHandle, u64)>,
) -> Result<(), Error> {
    let counter = Arc::new(Counter::new(0, std::sync::atomic::Ordering::Relaxed));
    let conversion = btrfs::convert_directory(src, counter.clone());
    if let Some((phase, base)) = progress {
        with_byte_progress(phase, base, &counter, conversion).await
    } else {
        conversion.await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::io::TmpDir;

    async fn write(path: &Path, contents: &str) -> Result<(), Error> {
        tokio::fs::create_dir_all(path.parent().unwrap()).await?;
        tokio::fs::write(path, contents).await?;
        Ok(())
    }

    // data/db/PG_VERSION stands in for "this tree holds the user's database".
    async fn seed_tree(root: &Path, marker: &str) -> Result<(), Error> {
        write(&root.join("data/db/PG_VERSION"), marker).await
    }

    async fn read_marker(root: &Path) -> Option<String> {
        tokio::fs::read_to_string(root.join("data/db/PG_VERSION"))
            .await
            .ok()
    }

    fn pkg() -> PackageId {
        "testpkg".parse().unwrap()
    }

    struct Case {
        _tmp: TmpDir,
        volumes: PathBuf,
        ib: InstallBackup,
    }

    async fn case() -> Result<Case, Error> {
        let tmp = TmpDir::new().await?;
        let volumes = tmp.join("volumes");
        tokio::fs::create_dir_all(&volumes).await?;
        Ok(Case {
            ib: InstallBackup::new(&volumes, &pkg()),
            volumes,
            _tmp: tmp,
        })
    }

    async fn btrfs_case() -> Result<Case, Error> {
        let mut c = case().await?;
        let parent = PathBuf::from(
            std::env::var_os("BTRFS_TEST_VOLUMES_DIR")
                .expect("BTRFS_TEST_VOLUMES_DIR must name a writable btrfs test directory"),
        );
        assert!(btrfs::is_btrfs(&parent).await);
        c.volumes = parent.join(c._tmp.file_name().unwrap());
        assert!(tokio::fs::symlink_metadata(&c.volumes).await.is_err());
        btrfs::create_subvolume(&c.volumes).await?;
        c.ib = InstallBackup::new(&c.volumes, &pkg());
        Ok(c)
    }

    async fn set_readonly(path: &Path, readonly: bool) -> Result<(), Error> {
        use crate::util::Invoke;

        tokio::process::Command::new("btrfs")
            .args(["property", "set", "-ts"])
            .arg(path)
            .args(["ro", if readonly { "true" } else { "false" }])
            .invoke(ErrorKind::Filesystem)
            .await?;
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires BTRFS_TEST_VOLUMES_DIR and btrfs subvolume permissions"]
    async fn btrfs_begin_replaces_a_stale_backup_with_the_current_snapshot() -> Result<(), Error> {
        let c = btrfs_case().await?;
        btrfs::create_subvolume(&c.ib.live).await?;
        btrfs::create_subvolume(&c.ib.backup).await?;
        seed_tree(&c.ib.live, "current").await?;
        seed_tree(&c.ib.backup, "stale").await?;

        c.ib.begin().await?;
        assert!(!c.ib.exists().await);
        assert!(c.ib.snapshot().await?);
        assert_eq!(read_marker(&c.ib.backup).await.as_deref(), Some("current"));
        seed_tree(&c.ib.live, "updated").await?;
        c.ib.restore().await?;

        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("current"));
        assert!(!c.ib.exists().await);
        assert!(tokio::fs::metadata(&c.ib.restore_old).await.is_err());
        btrfs::delete_tree(&c.ib.live).await?;
        btrfs::delete_tree(&c.volumes).await?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn superseded_mounts_are_those_of_the_replaced_root() {
        let backup = InstallBackup::new(Path::new("/package-data/volumes"), &pkg());
        let mountinfo = concat!(
            "30 20 0:40 /nested /package-data rw - btrfs /dev/dm-1 rw\n",
            "31 20 0:40 /nested/volumes/testpkg.restore-old/data/public /lxc/a/dep ro - btrfs /dev/dm-1 rw\n",
            "32 20 0:40 /nested/volumes/testpkg/data/public /lxc/b/dep ro - btrfs /dev/dm-1 rw\n",
            "33 20 0:40 /nested/volumes/other/data/public/volumes/testpkg.restore-old /lxc/c/dep ro - btrfs /dev/dm-1 rw\n",
            "34 20 0:41 /nested/volumes/testpkg.restore-old/data/public /lxc/d/dep ro - btrfs /dev/dm-2 rw\n",
        );
        let mounts =
            <procfs::process::MountInfos as procfs::FromRead>::from_read(mountinfo.as_bytes())
                .unwrap();
        assert_eq!(
            backup.superseded_among(mounts),
            [PathBuf::from("/lxc/a/dep")]
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires BTRFS_TEST_VOLUMES_DIR, btrfs subvolume and mount permissions"]
    async fn btrfs_restore_supersedes_the_mounts_of_the_old_root() -> Result<(), Error> {
        use crate::util::Invoke;

        async fn bind(source: &Path, target: &Path) -> Result<(), Error> {
            tokio::fs::create_dir_all(target).await?;
            tokio::process::Command::new("mount")
                .arg("--bind")
                .args([source, target])
                .invoke(ErrorKind::Filesystem)
                .await?;
            Ok(())
        }

        let c = btrfs_case().await?;
        btrfs::create_subvolume(&c.ib.live).await?;
        seed_tree(&c.ib.live, "before").await?;
        let stranded = c._tmp.join("stranded");
        bind(&c.ib.live.join("data"), &stranded).await?;
        c.ib.begin().await?;
        assert!(c.ib.snapshot().await?);
        assert!(c.ib.superseded_mounts()?.is_empty());

        c.ib.restore().await?;
        let remounted = c._tmp.join("remounted");
        bind(&c.ib.live.join("data"), &remounted).await?;
        let superseded = c.ib.superseded_mounts();
        for target in [&stranded, &remounted] {
            tokio::process::Command::new("umount")
                .arg(target)
                .invoke(ErrorKind::Filesystem)
                .await?;
        }

        // Propagation can list one mount at several paths.
        let superseded = superseded?;
        assert!(superseded.contains(&stranded));
        assert!(superseded.iter().all(|mount| mount.ends_with("stranded")));
        btrfs::delete_tree(&c.ib.live).await?;
        btrfs::delete_tree(&c.volumes).await?;
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires BTRFS_TEST_VOLUMES_DIR and btrfs subvolume permissions"]
    async fn btrfs_failed_snapshot_cannot_restore_a_stale_backup() -> Result<(), Error> {
        let c = btrfs_case().await?;
        btrfs::create_subvolume(&c.ib.live).await?;
        btrfs::create_subvolume(&c.ib.backup).await?;
        seed_tree(&c.ib.live, "current").await?;
        seed_tree(&c.ib.backup, "stale").await?;

        c.ib.begin().await?;
        set_readonly(&c.volumes, true).await?;
        let snapshot = c.ib.snapshot().await;
        set_readonly(&c.volumes, false).await?;
        assert!(!snapshot?);
        c.ib.restore().await?;

        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("current"));
        assert!(!c.ib.exists().await);
        assert!(tokio::fs::metadata(&c.ib.backup_tmp).await.is_err());
        btrfs::delete_tree(&c.ib.live).await?;
        btrfs::delete_tree(&c.volumes).await?;
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires BTRFS_TEST_VOLUMES_DIR and btrfs subvolume permissions"]
    async fn btrfs_begin_aborts_when_the_stale_backup_cannot_be_deleted() -> Result<(), Error> {
        let c = btrfs_case().await?;
        btrfs::create_subvolume(&c.ib.live).await?;
        btrfs::create_subvolume(&c.ib.backup).await?;
        seed_tree(&c.ib.live, "current").await?;
        seed_tree(&c.ib.backup, "stale").await?;
        write(&c.ib.fresh, "unchanged").await?;
        set_readonly(&c.ib.backup, true).await?;
        set_readonly(&c.volumes, true).await?;

        let begin = c.ib.begin().await;
        set_readonly(&c.volumes, false).await?;
        set_readonly(&c.ib.backup, false).await?;

        assert!(begin.is_err());
        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("current"));
        assert_eq!(read_marker(&c.ib.backup).await.as_deref(), Some("stale"));
        assert_eq!(tokio::fs::read_to_string(&c.ib.fresh).await?, "unchanged");
        btrfs::delete_tree(&c.ib.backup).await?;
        btrfs::delete_tree(&c.ib.live).await?;
        btrfs::delete_tree(&c.volumes).await?;
        Ok(())
    }

    #[tokio::test]
    async fn restore_puts_the_backup_in_place_and_leaves_no_debris() -> Result<(), Error> {
        let c = case().await?;
        seed_tree(&c.ib.live, "new").await?;
        seed_tree(&c.ib.backup, "pre-update").await?;

        c.ib.restore().await?;

        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("pre-update"));
        assert!(!c.ib.exists().await);
        assert!(tokio::fs::metadata(&c.ib.restore_old).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn snapshot_of_a_plain_directory_takes_no_backup_and_leaves_it_intact()
    -> Result<(), Error> {
        let c = case().await?;
        seed_tree(&c.ib.live, "live").await?;

        assert!(!c.ib.snapshot().await?);

        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("live"));
        assert!(!c.ib.exists().await);
        Ok(())
    }

    #[tokio::test]
    async fn begin_invalidates_a_stale_backup_before_a_non_subvolume_snapshot() -> Result<(), Error>
    {
        let c = case().await?;
        seed_tree(&c.ib.live, "current").await?;
        seed_tree(&c.ib.backup, "stale").await?;

        c.ib.begin().await?;
        assert!(!c.ib.snapshot().await?);
        c.ib.restore().await?;

        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("current"));
        assert!(!c.ib.exists().await);
        assert!(!c.ib.is_fresh().await);
        Ok(())
    }

    #[tokio::test]
    async fn begin_discards_a_stale_backup_when_the_live_root_is_missing() -> Result<(), Error> {
        let c = case().await?;
        seed_tree(&c.ib.backup, "stale").await?;

        c.ib.begin().await?;
        assert!(!c.ib.snapshot().await?);
        c.ib.restore().await?;

        assert!(!c.ib.exists().await);
        assert!(tokio::fs::metadata(&c.ib.live).await.is_err());
        assert!(c.ib.is_fresh().await);
        c.ib.remove().await?;
        assert!(!c.ib.is_fresh().await);
        Ok(())
    }

    #[tokio::test]
    async fn begin_resolves_a_pending_restore_before_invalidating_the_backup() -> Result<(), Error>
    {
        let c = case().await?;
        seed_tree(&c.ib.restore_old, "discarded").await?;
        seed_tree(&c.ib.backup, "recovered").await?;
        tokio::fs::create_dir_all(c.ib.live.join("data/db")).await?;

        c.ib.begin().await?;

        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("recovered"));
        assert!(!c.ib.exists().await);
        assert!(!c.ib.is_fresh().await);
        assert!(tokio::fs::metadata(&c.ib.restore_old).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn begin_marks_a_rootless_install_until_it_is_removed() -> Result<(), Error> {
        let c = case().await?;

        c.ib.begin().await?;
        assert!(c.ib.is_fresh().await);

        c.ib.remove().await?;
        assert!(!c.ib.is_fresh().await);
        Ok(())
    }

    #[tokio::test]
    async fn begin_clears_a_stale_marker_beside_existing_data() -> Result<(), Error> {
        let c = case().await?;
        seed_tree(&c.ib.live, "kept").await?;
        write(&c.ib.fresh, "").await?;

        c.ib.begin().await?;

        assert!(!c.ib.is_fresh().await);
        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("kept"));
        Ok(())
    }

    #[tokio::test]
    async fn begin_settles_a_pending_restore_before_judging_the_root() -> Result<(), Error> {
        let c = case().await?;
        seed_tree(&c.ib.restore_old, "only-copy").await?;

        c.ib.begin().await?;

        assert!(!c.ib.is_fresh().await);
        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("only-copy"));
        Ok(())
    }

    #[tokio::test]
    async fn sweep_drops_a_finished_installs_marker_and_keeps_its_data() -> Result<(), Error> {
        let c = case().await?;
        seed_tree(&c.ib.live, "kept").await?;
        write(&c.ib.fresh, "").await?;

        recover_and_sweep(&c.volumes, &BTreeSet::new(), &BTreeSet::new()).await?;

        assert!(!c.ib.is_fresh().await);
        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("kept"));
        Ok(())
    }

    #[tokio::test]
    async fn sweep_leaves_the_marker_of_an_install_in_flight() -> Result<(), Error> {
        let c = case().await?;
        write(&c.ib.fresh, "").await?;

        recover_and_sweep(&c.volumes, &BTreeSet::new(), &BTreeSet::from([pkg()])).await?;

        assert!(c.ib.is_fresh().await);
        Ok(())
    }

    #[tokio::test]
    async fn root_replacement_waits_for_a_bind_in_progress() -> Result<(), Error> {
        let wait = std::time::Duration::from_millis(100);
        let c = case().await?;
        seed_tree(&c.ib.live, "updated").await?;
        seed_tree(&c.ib.backup, "before").await?;

        let bind = InstallBackup::new(&c.volumes, &pkg()).lock_for_bind().await;
        let restore = c.ib.restore();
        tokio::pin!(restore);
        assert!(tokio::time::timeout(wait, &mut restore).await.is_err());
        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("updated"));
        drop(bind);
        restore.await?;
        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("before"));

        crate::util::io::rename(&c.ib.live, &c.ib.restore_old).await?;
        let bind = c.ib.lock_for_bind().await;
        let resolve = c.ib.resolve_pending();
        tokio::pin!(resolve);
        assert!(tokio::time::timeout(wait, &mut resolve).await.is_err());
        assert!(tokio::fs::metadata(&c.ib.live).await.is_err());
        drop(bind);
        resolve.await?;
        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("before"));
        Ok(())
    }

    #[tokio::test]
    async fn restore_is_a_noop_without_a_backup() -> Result<(), Error> {
        let c = case().await?;
        seed_tree(&c.ib.live, "live").await?;

        c.ib.restore().await?;

        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("live"));
        Ok(())
    }

    /// Interrupted between the renames, with the live root since recreated as a skeleton.
    #[tokio::test]
    async fn resolve_finishes_a_restore_interrupted_between_the_renames() -> Result<(), Error> {
        let c = case().await?;
        seed_tree(&c.ib.restore_old, "new").await?;
        seed_tree(&c.ib.backup, "pre-update").await?;
        tokio::fs::create_dir_all(c.ib.live.join("data/db")).await?; // recreated skeleton

        c.ib.resolve_pending().await?;

        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("pre-update"));
        assert!(!c.ib.exists().await);
        assert!(tokio::fs::metadata(&c.ib.restore_old).await.is_err());
        Ok(())
    }

    /// Interrupted after the backup landed but before the moved-aside tree was dropped.
    #[tokio::test]
    async fn resolve_drops_the_aside_tree_once_the_backup_landed() -> Result<(), Error> {
        let c = case().await?;
        seed_tree(&c.ib.live, "pre-update").await?;
        seed_tree(&c.ib.restore_old, "new").await?;

        c.ib.resolve_pending().await?;

        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("pre-update"));
        assert!(tokio::fs::metadata(&c.ib.restore_old).await.is_err());
        Ok(())
    }

    /// Nothing at the live path and no backup: the moved-aside tree is the only copy left.
    #[tokio::test]
    async fn resolve_recovers_the_aside_tree_when_nothing_else_survives() -> Result<(), Error> {
        let c = case().await?;
        seed_tree(&c.ib.restore_old, "pre-update").await?;

        c.ib.resolve_pending().await?;

        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("pre-update"));
        assert!(tokio::fs::metadata(&c.ib.restore_old).await.is_err());
        Ok(())
    }

    /// Two populated trees: fail loudly rather than pick a winner.
    #[tokio::test]
    async fn resolve_refuses_to_choose_between_two_populated_trees() -> Result<(), Error> {
        let c = case().await?;
        seed_tree(&c.ib.live, "written-since").await?;
        seed_tree(&c.ib.restore_old, "new").await?;
        seed_tree(&c.ib.backup, "pre-update").await?;

        assert!(c.ib.resolve_pending().await.is_err());
        assert_eq!(
            read_marker(&c.ib.live).await.as_deref(),
            Some("written-since")
        );
        assert_eq!(
            read_marker(&c.ib.backup).await.as_deref(),
            Some("pre-update")
        );
        Ok(())
    }

    #[tokio::test]
    async fn resolve_is_a_noop_with_no_pending_restore() -> Result<(), Error> {
        let c = case().await?;
        seed_tree(&c.ib.live, "live").await?;
        seed_tree(&c.ib.backup, "rollback-point").await?;

        c.ib.resolve_pending().await?;

        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("live"));
        assert_eq!(
            read_marker(&c.ib.backup).await.as_deref(),
            Some("rollback-point")
        );
        Ok(())
    }

    /// A rollback point stranded beside a gutted live tree must not be discarded.
    #[tokio::test]
    async fn sweep_completes_a_stranded_restore_rather_than_stranding_it() -> Result<(), Error> {
        let c = case().await?;
        seed_tree(&c.ib.restore_old, "new").await?;
        seed_tree(&c.ib.backup, "pre-update").await?;
        tokio::fs::create_dir_all(c.ib.live.join("data/db")).await?;

        let installed = [pkg()].into_iter().collect();
        recover_and_sweep(&c.volumes, &installed, &installed).await?;

        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("pre-update"));
        assert!(tokio::fs::metadata(&c.ib.restore_old).await.is_err());
        Ok(())
    }

    /// The orphan-reaping arm must not delete a backup a restore-old marker still needs.
    #[tokio::test]
    async fn sweep_resolves_before_reaping_an_orphaned_backup() -> Result<(), Error> {
        let c = case().await?;
        seed_tree(&c.ib.restore_old, "new").await?;
        seed_tree(&c.ib.backup, "pre-update").await?;
        tokio::fs::create_dir_all(c.ib.live.join("data/db")).await?;

        // owner present on disk but absent from the db, i.e. the orphan-reaping branch
        recover_and_sweep(&c.volumes, &BTreeSet::new(), &BTreeSet::new()).await?;

        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("pre-update"));
        assert!(tokio::fs::metadata(&c.ib.restore_old).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn sweep_clears_a_half_written_snapshot() -> Result<(), Error> {
        let c = case().await?;
        seed_tree(&c.ib.live, "live").await?;
        seed_tree(&c.ib.backup_tmp, "partial").await?;

        let installed = [pkg()].into_iter().collect();
        recover_and_sweep(&c.volumes, &installed, &installed).await?;

        assert!(tokio::fs::metadata(&c.ib.backup_tmp).await.is_err());
        assert_eq!(read_marker(&c.ib.live).await.as_deref(), Some("live"));
        Ok(())
    }
}
