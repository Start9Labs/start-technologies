use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::{Arc, LazyLock, Weak};
use std::time::Instant;

use chrono::Utc;
use clap::Parser;
use imbl::OrdSet;
use nix::errno::Errno;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use super::target::{BackupTargetId, BackupTargetSource, SharedVolumeBackupInfo, TargetMount};
use super::trash::remove_tree_until_cancelled;
use super::{PackageBackupReport, VolumeBackupReport};
use crate::context::{CliContext, RpcContext};
use crate::disk::mount::backup::BackupMountGuard;
use crate::disk::mount::filesystem::block_dev::BlockDev;
use crate::disk::mount::filesystem::{FileSystem, ReadOnly, ReadWrite};
use crate::disk::mount::guard::GenericMountGuard;
use crate::disk::mount::util::sync_directory;
use crate::prelude::*;
use crate::rpc_continuations::Guid;
use crate::shared_volumes::{
    SharedVolume, SharedVolumeAvailability, SharedVolumeId, SharedVolumeSource, local_path,
    parse_id, source,
};
use crate::util::check_command_output;
use crate::util::cleanup::spawn_filesystem_cleanup;
use crate::util::io::blocking_fs_at;
use crate::util::sync::SyncMutex;

pub(super) fn selected_ids(
    requested: Option<Vec<SharedVolumeId>>,
    defined: impl IntoIterator<Item = SharedVolumeId>,
) -> OrdSet<SharedVolumeId> {
    requested.map_or_else(
        || defined.into_iter().collect(),
        |ids| ids.into_iter().collect(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owners {
    /// Numeric owners as the source holds them.
    Keep,
    /// Root, the container root, for a view whose owners are forced rather than stored.
    Root,
}

fn copy_cancelled() -> Error {
    Error::new(
        std::io::Error::from(std::io::ErrorKind::Interrupted),
        ErrorKind::Cancelled,
    )
}

/// Teardown joins the copy after requesting cancellation.
async fn run_copy<T: Send + 'static, F>(
    copy: impl FnOnce(CancellationToken) -> F,
) -> Result<T, Error>
where
    F: Future<Output = Result<T, Error>> + Send + 'static,
{
    let cancelled = CancellationToken::new();
    let _cancel_on_drop = cancelled.clone().drop_guard();
    spawn_filesystem_cleanup(copy(cancelled))
        .await
        .with_kind(ErrorKind::Cancelled)?
}

/// The caller must retain the copy lock and mounts until this returns.
async fn run_local_rsync(
    command: &mut Command,
    cancelled: &CancellationToken,
) -> Result<(), Error> {
    if cancelled.is_cancelled() {
        return Err(copy_cancelled());
    }
    let mut child = command
        .process_group(0)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_ctx(|_| (ErrorKind::Backup, "rsync"))?;
    let group = Pid::from_raw(child.id().expect("rsync child not reaped") as i32);
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let (mut stdout_bytes, mut stderr_bytes) = (Vec::new(), Vec::new());
    let (read_out, read_err, status) = {
        // Local workers inherit stderr; the unreaped leader pins the group ID.
        let finish = async {
            let (read_out, read_err) = tokio::join!(
                stdout.read_to_end(&mut stdout_bytes),
                stderr.read_to_end(&mut stderr_bytes),
            );
            (read_out, read_err, child.wait().await)
        };
        tokio::pin!(finish);
        tokio::select! {
            biased;
            result = &mut finish => result,
            _ = cancelled.cancelled() => {
                match killpg(group, Signal::SIGTERM) {
                    Ok(()) | Err(Errno::ESRCH) => (),
                    Err(error) => tracing::warn!(%error, "could not stop rsync process group"),
                }
                finish.await
            }
        }
    };
    let status = status.with_ctx(|_| (ErrorKind::Backup, "rsync"))?;
    read_out
        .and(read_err)
        .with_ctx(|_| (ErrorKind::Backup, "rsync"))?;
    if cancelled.is_cancelled() {
        return Err(copy_cancelled());
    }
    check_command_output(
        Output {
            status,
            stdout: stdout_bytes,
            stderr: stderr_bytes,
        },
        ErrorKind::Backup,
        "rsync",
    )?;
    Ok(())
}

/// Failed copies can leave partial updates. Split hard links can remain joined.
/// Equal size and nanosecond mtime skip contents; CIFS limits metadata fidelity.
async fn mirror_folder(
    source: &Path,
    destination: &Path,
    owners: Owners,
    cancelled: &CancellationToken,
) -> Result<(), Error> {
    let mut contents = source.as_os_str().to_os_string();
    contents.push("/");
    let mut command = Command::new("rsync");
    command
        .args([
            "-aHAXS",
            "--delete",
            "--modify-window=-1",
            "--numeric-ids",
            "--timeout=300",
        ])
        .args(match owners {
            Owners::Keep => &[][..],
            Owners::Root => &["--no-owner", "--no-group"][..],
        })
        .arg("--")
        .arg(contents)
        .arg(destination);
    run_local_rsync(&mut command, cancelled).await
}

/// The recorded generation, or the volume id for a retry of a failed first backup to resume.
fn target_generation(id: &SharedVolumeId, saved: Option<&SharedVolumeBackupInfo>) -> String {
    saved.map_or_else(|| id.to_string(), |info| info.generation.clone())
}

/// A managed backup update excludes restores of the same copy.
fn backup_copy_lock(copy: &Path) -> Arc<RwLock<()>> {
    static LOCKS: LazyLock<SyncMutex<BTreeMap<PathBuf, Weak<RwLock<()>>>>> =
        LazyLock::new(SyncMutex::default);
    LOCKS.mutate(|locks| {
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(copy).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(RwLock::new(()));
        locks.insert(copy.to_owned(), Arc::downgrade(&lock));
        lock
    })
}

async fn update_copy(
    copy: &Path,
    source: &Path,
    owners: Owners,
    cancelled: &CancellationToken,
) -> Result<(), Error> {
    let _access = cancelled
        .run_until_cancelled(backup_copy_lock(copy).write_owned())
        .await
        .ok_or_else(copy_cancelled)?;
    tokio::fs::create_dir_all(copy).await?;
    mirror_folder(source, copy, owners, cancelled).await?;
    sync_directory(copy).await
}

/// Leaves unfinished pruning for the next backup.
async fn remove_abandoned_copies(copy: &Path, cancelled: &CancellationToken) -> Result<(), Error> {
    let data = copy.parent().or_not_found("volume data directory")?;
    let copy = copy
        .file_name()
        .or_not_found("volume copy name")?
        .to_owned();
    let cancelled = cancelled.clone();
    blocking_fs_at(data, move |root| {
        if cancelled.is_cancelled() {
            return Ok(());
        }
        for entry in root.read_dir("")? {
            if cancelled.is_cancelled() {
                break;
            }
            if entry.name != copy {
                remove_tree_until_cancelled(&root, entry.name, &cancelled)?;
            }
        }
        Ok(())
    })
    .await
}

fn generation_path(data: &Path, generation: &str) -> Result<PathBuf, Error> {
    let generation = generation.parse::<Guid>().map_err(|_| {
        Error::new(
            eyre!(t!("backup.volume.invalid-generation")),
            ErrorKind::Backup,
        )
    })?;
    Ok(data.join(generation.to_string()))
}

pub(super) async fn measure_backup(
    name: String,
    operation: impl Future<Output = Result<SharedVolumeBackupInfo, Error>>,
) -> (Option<SharedVolumeBackupInfo>, VolumeBackupReport) {
    let started = Instant::now();
    let (info, error) = match operation.await {
        Ok(info) => (Some(info), None),
        Err(error) => (None, Some(error.to_string())),
    };
    (
        info,
        VolumeBackupReport {
            name,
            result: PackageBackupReport {
                error,
                duration_ms: started.elapsed().as_millis() as u64,
            },
        },
    )
}

/// Copies the host view: container ids, as package backups hold. A CIFS copy is owned by root.
pub(super) async fn backup_volume(
    ctx: &RpcContext,
    backup: Arc<BackupMountGuard<TargetMount>>,
    id: &SharedVolumeId,
    destination: &BackupTargetSource,
) -> Result<SharedVolumeBackupInfo, Error> {
    let volume = ctx
        .db
        .peek()
        .await
        .as_public()
        .as_shared_volumes()
        .as_idx(id)
        .or_not_found(id)?
        .de()?;
    if source_overlaps_target(
        &volume.source,
        &destination.source,
        &backup.encrypted_relative_path(),
    )
    .await?
    {
        return Err(overlapping_target_error());
    }
    let source = source::open_source(ctx, id, ReadOnly).await?;
    let id = id.clone();
    let generation = run_copy(move |cancelled| async move {
        let result = async {
            let target_data = backup
                .backup_disk_path()
                .join(backup.encrypted_relative_path());
            if crate::util::io::directories_overlap(source.path(), &target_data).await? {
                return Err(overlapping_target_error());
            }
            let owners = if source.stores_container_ids() {
                Owners::Keep
            } else {
                Owners::Root
            };
            let generation = target_generation(&id, backup.metadata.shared_volume_backups.get(&id));
            let copy = generation_path(&backup.shared_volume_data(&id), &generation)?;
            update_copy(&copy, source.path(), owners, &cancelled).await?;
            remove_abandoned_copies(&copy, &cancelled).await.log_err();
            Ok(generation)
        }
        .await;
        source.unmount().await?;
        result
    })
    .await?;
    Ok(SharedVolumeBackupInfo {
        name: volume.name,
        timestamp: Utc::now(),
        generation,
    })
}

fn overlapping_target_error() -> Error {
    Error::new(
        eyre!(t!("backup.volume.overlapping-target")),
        ErrorKind::Backup,
    )
}

async fn source_overlaps_target(
    source: &SharedVolumeSource,
    destination: &SharedVolumeSource,
    encrypted_relative_path: &Path,
) -> Result<bool, Error> {
    Ok(match (source, destination) {
        (
            SharedVolumeSource::Cifs { hostname, path, .. },
            SharedVolumeSource::Cifs {
                hostname: target_hostname,
                path: target_path,
                ..
            },
        ) => {
            let target_path = Path::new("/")
                .join(target_path)
                .join(encrypted_relative_path);
            crate::disk::mount::filesystem::cifs::locations_overlap(
                (hostname, path),
                (target_hostname, &target_path),
            )
            .await?
        }
        (
            SharedVolumeSource::Disk {
                logicalname, path, ..
            },
            SharedVolumeSource::Disk {
                logicalname: target,
                path: target_path,
                ..
            },
        ) => {
            let target_path = target_path.join(encrypted_relative_path);
            crate::util::io::paths_overlap(
                &crate::util::io::case_folded(path),
                &crate::util::io::case_folded(&target_path),
            ) && BlockDev::new(logicalname).source_hash().await?
                == BlockDev::new(target).source_hash().await?
        }
        _ => false,
    })
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct RestoreVolumeParams {
    #[arg(help = "help.arg.backup-target-id")]
    pub target_id: BackupTargetId,
    #[arg(skip)]
    pub password: String,
    #[arg(help = "help.arg.volume-ids-to-restore", value_parser = parse_id)]
    pub ids: Vec<SharedVolumeId>,
    #[arg(long, help = "help.arg.server-id")]
    pub server_id: Option<String>,
}

rpc_toolkit::reflect_ts!(RestoreVolumeParams);
rpc_toolkit::ts_export!(RestoreVolumeParams, namespaces = [""]);

#[derive(Debug, Default, Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct RestoreVolumeResult {
    pub restored: BTreeMap<SharedVolumeId, SharedVolumeId>,
    pub errors: BTreeMap<SharedVolumeId, String>,
}

rpc_toolkit::reflect_ts!(RestoreVolumeResult);
rpc_toolkit::ts_export!(RestoreVolumeResult, namespaces = [""]);

#[tracing::instrument(skip_all)]
pub(super) async fn cli_restore_volumes(
    mut args: rpc_toolkit::HandlerArgs<CliContext, RestoreVolumeParams>,
) -> Result<Value, Error> {
    args.params.password = super::read_password()?;
    super::call_remote(args).await
}

#[tracing::instrument(skip_all)]
pub async fn restore_volumes_rpc(
    ctx: RpcContext,
    RestoreVolumeParams {
        target_id,
        password,
        ids,
        server_id,
    }: RestoreVolumeParams,
) -> Result<RestoreVolumeResult, Error> {
    let db = ctx.db.peek().await;
    let fs = target_id.load(&db)?;
    let server_id = match server_id {
        Some(id) => id,
        None => db.as_public().as_server_info().as_id().de()?,
    };
    let backup =
        Arc::new(BackupMountGuard::mount(fs.mount(ReadWrite).await?, &server_id, &password).await?);
    let owner = ctx.clone();
    let result = owner.spawn_background_result(async move {
        let mut result = RestoreVolumeResult::default();
        for id in selected_ids(Some(ids), []) {
            match restore_volume(&ctx, backup.clone(), &id).await {
                Ok(created) => {
                    result.restored.insert(id, created);
                }
                Err(error) => {
                    result.errors.insert(id, error.to_string());
                }
            }
        }
        backup.unmount().await.log_err();
        Ok(result)
    })?;
    result.await.with_kind(ErrorKind::Unknown)?
}

struct IncompleteRestore(Option<PathBuf>);

impl IncompleteRestore {
    async fn clean(&mut self) {
        if let Some(path) = self.0.as_ref()
            && crate::util::btrfs::delete_tree(path)
                .await
                .log_err()
                .is_some()
        {
            self.0.take();
        }
    }
}

impl Drop for IncompleteRestore {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = spawn_filesystem_cleanup(async move {
                crate::util::btrfs::delete_tree(path).await.log_err();
            });
        }
    }
}

fn new_local_restore(name: String) -> (SharedVolumeId, SharedVolume) {
    let mut volume = SharedVolume::new(name, SharedVolumeSource::Local);
    volume.inspection.availability = SharedVolumeAvailability::Available;
    (SharedVolumeId::new(), volume)
}

async fn restore_local_copy<F: Future<Output = Result<(), Error>>>(
    package_data: &Path,
    source: &Path,
    name: String,
    cancelled: &CancellationToken,
    publish: impl FnOnce(SharedVolumeId, SharedVolume) -> F,
) -> Result<SharedVolumeId, Error> {
    if cancelled.is_cancelled() {
        return Err(copy_cancelled());
    }
    let (id, volume) = new_local_restore(name);
    let path = local_path(package_data, &id);
    tokio::fs::create_dir_all(path.parent().expect("local volume parent")).await?;
    crate::util::btrfs::create_subvolume(&path).await?;
    let mut incomplete = IncompleteRestore(Some(path.clone()));
    let result = async {
        source::set_volume_root_permissions(&path).await?;
        {
            let _access = cancelled
                .run_until_cancelled(backup_copy_lock(source).read_owned())
                .await
                .ok_or_else(copy_cancelled)?;
            mirror_folder(source, &path, Owners::Keep, cancelled).await?;
        }
        source::set_volume_root_permissions(&path).await?;
        sync_directory(&path).await?;
        if cancelled.is_cancelled() {
            return Err(copy_cancelled());
        }
        // Publication can commit after its caller cancels.
        incomplete.0.take();
        source::finish_directory_publication(&path, publish(id.clone(), volume).await).await?;
        Ok(id)
    }
    .await;
    if result.is_err() {
        incomplete.clean().await;
    }
    result
}

pub(super) async fn restore_volume<G: GenericMountGuard>(
    ctx: &RpcContext,
    backup: Arc<BackupMountGuard<G>>,
    id: &SharedVolumeId,
) -> Result<SharedVolumeId, Error> {
    let info = backup
        .metadata
        .shared_volume_backups
        .get(id)
        .or_not_found(id)?;
    let source = generation_path(&backup.shared_volume_data(id), &info.generation)?;
    let name = info.name.clone();
    let db = ctx.db.clone();
    run_copy(move |cancelled| async move {
        let _mount = backup;
        restore_local_copy(
            Path::new(crate::PACKAGE_DATA),
            &source,
            name,
            &cancelled,
            |id, volume| async move {
                db.mutate(|db| {
                    crate::shared_volumes::insert_with_unused_name(
                        db.as_public_mut().as_shared_volumes_mut(),
                        &id,
                        volume.clone(),
                    )
                })
                .await
                .result
            },
        )
        .await
    })
    .await
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::time::{Duration, SystemTime};

    use super::*;

    async fn update_copy(copy: &Path, source: &Path, owners: Owners) -> Result<(), Error> {
        super::update_copy(copy, source, owners, &CancellationToken::new()).await
    }

    #[tokio::test]
    async fn external_volume_backups_reject_overlapping_folders_through_any_device_alias() {
        let fixture = tempfile::tempdir().unwrap();
        let disk = fixture.path().join("disk");
        let alias = fixture.path().join("filesystem-uuid");
        let other = fixture.path().join("other-disk");
        std::fs::write(&disk, "source").unwrap();
        std::fs::write(&other, "destination").unwrap();
        symlink(&disk, &alias).unwrap();
        let source = |path: &str| SharedVolumeSource::Disk {
            logicalname: alias.clone(),
            path: path.into(),
            drive: None,
        };
        let target = |logicalname, path: &str| SharedVolumeSource::Disk {
            logicalname,
            path: path.into(),
            drive: None,
        };
        for (source_path, target_path, overlaps) in [
            ("", "", true),
            ("media", "backups", false),
            ("media", "media", true),
            ("media/backup/photos", "media", true),
            ("media/backups", "media", false),
            ("Photos", "photos", true),
            ("MEDIA/BACKUP/photos", "media", true),
            ("Photos-old", "photos", false),
        ] {
            assert_eq!(
                source_overlaps_target(
                    &source(source_path),
                    &target(disk.clone(), target_path),
                    Path::new("backup")
                )
                .await
                .unwrap(),
                overlaps
            );
            assert!(
                !source_overlaps_target(
                    &source(source_path),
                    &target(other.clone(), target_path),
                    Path::new("backup")
                )
                .await
                .unwrap()
            );
        }
    }

    fn info(generation: String) -> SharedVolumeBackupInfo {
        SharedVolumeBackupInfo {
            name: "Photos".into(),
            timestamp: Utc::now(),
            generation,
        }
    }

    #[test]
    fn restore_cli_omits_password_but_keeps_it_in_rpc_params() {
        let id = SharedVolumeId::new();
        let target = BackupTargetId::new();
        let mut params = RestoreVolumeParams::try_parse_from([
            "restore",
            target.as_ref(),
            id.as_ref(),
            "--server-id",
            "old-server",
        ])
        .unwrap();
        assert!(params.password.is_empty());
        assert_eq!(params.ids, vec![id.clone()]);
        assert_eq!(params.server_id.as_deref(), Some("old-server"));
        assert!(
            RestoreVolumeParams::try_parse_from([
                "restore",
                target.as_ref(),
                "plaintext-password",
                id.as_ref(),
            ])
            .is_err()
        );
        params.password = "provided out of band".into();
        assert_eq!(
            serde_json::to_value(params).unwrap()["password"],
            "provided out of band"
        );
    }

    #[test]
    fn selection_distinguishes_omitted_empty_and_explicit_ids() {
        let first = SharedVolumeId::new();
        let second = SharedVolumeId::new();
        let all = [first.clone(), second.clone()];
        assert_eq!(selected_ids(None, all.clone()).len(), 2);
        assert!(selected_ids(Some(vec![]), all.clone()).is_empty());
        assert_eq!(
            selected_ids(Some(vec![second.clone(), second.clone()]), all),
            [second].into_iter().collect()
        );
    }

    #[test]
    fn every_restore_has_a_new_local_identity_and_no_grants() {
        let (first, first_volume) = new_local_restore("Photos".into());
        let (second, second_volume) = new_local_restore("Photos".into());
        assert_ne!(first, second);
        for volume in [first_volume, second_volume] {
            assert_eq!(volume.name, "Photos");
            assert_eq!(volume.source, SharedVolumeSource::Local);
            assert!(volume.grants.is_empty());
        }
    }

    #[test]
    fn backup_volume_namespace_cannot_be_a_service_id() {
        assert!(".shared-volumes".parse::<crate::PackageId>().is_err());
    }

    #[test]
    fn backup_generations_cannot_escape_the_volume_namespace() {
        let generation = Guid::new().to_string();
        let data = Path::new("/backup/data");
        assert_eq!(
            generation_path(data, &generation).unwrap(),
            data.join(generation)
        );
        for generation in [
            "../other",
            "/etc",
            "",
            "../../shared-volumes",
            "7cb12a88-783d-4909-9923-d5eb47c7e01f",
        ] {
            assert!(generation_path(Path::new("/backup/data"), generation).is_err());
        }
    }

    #[tokio::test]
    async fn copy_preserves_the_full_tree_and_archive_metadata() {
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join("source");
        let copy = fixture.path().join("archive/data/copy");
        std::fs::create_dir_all(source.join("nested")).unwrap();
        let file = source.join("nested/.contents");
        std::fs::write(&file, b"complete folder contents").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::fs::File::open(&file)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1234567890))
            .unwrap();
        std::fs::hard_link(&file, source.join("hard-link")).unwrap();
        symlink("nested/.contents", source.join("symbolic-link")).unwrap();
        update_copy(&copy, &source, Owners::Keep).await.unwrap();
        let copied = copy.join("nested/.contents");
        assert_eq!(std::fs::read(&copied).unwrap(), b"complete folder contents");
        assert_eq!(
            std::fs::read_link(copy.join("symbolic-link")).unwrap(),
            Path::new("nested/.contents")
        );
        let metadata = std::fs::metadata(&copied).unwrap();
        let original = std::fs::metadata(file).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o640);
        assert_eq!(metadata.uid(), original.uid());
        assert_eq!(metadata.gid(), original.gid());
        assert_eq!(metadata.modified().unwrap(), original.modified().unwrap());
        assert_eq!(
            metadata.ino(),
            std::fs::metadata(copy.join("hard-link")).unwrap().ino()
        );
    }

    #[test]
    fn repeat_backups_keep_the_recorded_copy_and_a_first_backup_uses_the_volume_id() {
        let id = SharedVolumeId::new();
        let recorded = info(Guid::new().to_string());
        assert_eq!(target_generation(&id, Some(&recorded)), recorded.generation);
        let first = target_generation(&id, None);
        assert_eq!(first, id.to_string());
        assert!(generation_path(Path::new("/backup/data"), &first).is_ok());
    }

    #[tokio::test]
    async fn later_backups_update_the_existing_copy_in_place() {
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join("source");
        let copy = fixture.path().join("archive/data/copy");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("unchanged"), b"large media file").unwrap();
        let changed = source.join("changed");
        let set_modified = |nanos| {
            std::fs::File::open(&changed)
                .unwrap()
                .set_modified(SystemTime::UNIX_EPOCH + Duration::new(1234567890, nanos))
                .unwrap()
        };
        std::fs::write(&changed, b"old contents").unwrap();
        set_modified(100);
        std::fs::create_dir(source.join("deleted")).unwrap();
        std::fs::write(source.join("deleted/file"), b"removed from source").unwrap();
        update_copy(&copy, &source, Owners::Keep).await.unwrap();
        let ino = |name| std::fs::metadata(copy.join(name)).unwrap().ino();
        let unchanged = ino("unchanged");
        std::fs::write(&changed, b"new contents").unwrap();
        set_modified(200);
        std::fs::remove_dir_all(source.join("deleted")).unwrap();
        update_copy(&copy, &source, Owners::Keep).await.unwrap();
        assert_eq!(ino("unchanged"), unchanged);
        assert_eq!(
            std::fs::read(copy.join("changed")).unwrap(),
            b"new contents"
        );
        assert!(!copy.join("deleted").exists());
        assert_eq!(
            std::fs::read_dir(copy.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[tokio::test]
    async fn abandoned_copies_are_removed_without_touching_the_recorded_copy_or_other_volumes() {
        let fixture = tempfile::tempdir().unwrap();
        let data = fixture.path().join("volume/data");
        let copy = generation_path(&data, Guid::new().as_ref()).unwrap();
        let staging = data.join(format!(".{}.staging", Guid::new()));
        let unpublished = generation_path(&data, Guid::new().as_ref()).unwrap();
        let other = fixture.path().join("other/data/copy");
        for path in [&copy, &staging, &unpublished, &other] {
            std::fs::create_dir_all(path).unwrap();
            std::fs::write(path.join("file"), b"contents").unwrap();
        }
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        remove_abandoned_copies(&copy, &cancelled).await.unwrap();
        assert!(staging.exists());
        assert!(unpublished.exists());

        remove_abandoned_copies(&copy, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(std::fs::read(copy.join("file")).unwrap(), b"contents");
        assert!(!staging.exists());
        assert!(!unpublished.exists());
        assert!(other.join("file").exists());
    }

    #[tokio::test]
    async fn an_update_waits_for_restores_of_the_same_copy() {
        let fixture = tempfile::tempdir().unwrap();
        let copy = fixture.path().join("copy");
        let source = fixture.path().join("source");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("file"), b"new contents").unwrap();

        let restore = backup_copy_lock(&copy).read_owned().await;
        let mut update = std::pin::pin!(update_copy(&copy, &source, Owners::Keep));
        assert!(futures::poll!(update.as_mut()).is_pending());
        assert!(backup_copy_lock(&copy).try_read_owned().is_err());
        let other = fixture.path().join("other");
        assert!(backup_copy_lock(&other).try_read_owned().is_ok());
        assert!(!copy.exists());

        drop(restore);
        update.await.unwrap();
        assert_eq!(std::fs::read(copy.join("file")).unwrap(), b"new contents");
    }

    #[tokio::test]
    async fn cancelled_copy_keeps_mount_and_lock_until_local_children_stop() {
        use crate::util::cleanup::{FILESYSTEM_CLEANUP_TEST_LOCK, wait_for_filesystem_cleanup};
        use crate::util::future::NonDetachingJoinHandle;

        async fn wait_for_marker(path: &Path) {
            tokio::time::timeout(Duration::from_secs(5), async {
                while !tokio::fs::try_exists(path).await.unwrap() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("missing marker {path:?}"));
        }

        let _serial = FILESYSTEM_CLEANUP_TEST_LOCK.lock().await;
        wait_for_filesystem_cleanup().await;
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().to_owned();
        let lock = backup_copy_lock(&root.join("copy"));
        let lock_for_copy = lock.clone();
        let mount_lease = Arc::new(());
        let lease_probe = Arc::downgrade(&mount_lease);
        let copy = run_copy(move |cancelled| async move {
            let _mount = mount_lease;
            let _access = lock_for_copy.write_owned().await;
            let mut command = Command::new("sh");
            command
                .arg("-c")
                .arg(
                    r#"(
                        trap ': > "$1/stopping"; while [ -d "$1" ] && [ ! -e "$1/release" ]; do sleep 0.01; done; exit 0' TERM
                        : > "$1/ready"
                        while [ -d "$1" ]; do sleep 0.01; done
                    ) &
                    wait"#,
                )
                .arg("rsync-fixture")
                .arg(root);
            run_local_rsync(&mut command, &cancelled).await
        });
        let worker = NonDetachingJoinHandle::from(tokio::spawn(copy));
        wait_for_marker(&fixture.path().join("ready")).await;
        assert!(worker.wait_for_abort().await.unwrap_err().is_cancelled());
        wait_for_marker(&fixture.path().join("stopping")).await;

        let drain = wait_for_filesystem_cleanup();
        tokio::pin!(drain);
        assert!(futures::poll!(&mut drain).is_pending());
        assert!(lock.clone().try_read_owned().is_err());
        assert!(lease_probe.upgrade().is_some());

        std::fs::write(fixture.path().join("release"), b"").unwrap();
        tokio::time::timeout(Duration::from_secs(5), drain)
            .await
            .expect("copy cleanup did not release the lock");
        assert!(lock.try_read_owned().is_ok());
        assert!(lease_probe.upgrade().is_none());
    }

    #[tokio::test]
    async fn cancellation_stops_a_copy_waiting_for_readers_without_starting_rsync() {
        let fixture = tempfile::tempdir().unwrap();
        let copy = fixture.path().join("copy");
        let reader = backup_copy_lock(&copy).read_owned().await;
        let cancelled = CancellationToken::new();
        let mut update = Box::pin(super::update_copy(
            &copy,
            fixture.path(),
            Owners::Keep,
            &cancelled,
        ));
        assert!(futures::poll!(&mut update).is_pending());
        cancelled.cancel();
        assert_eq!(update.await.unwrap_err().kind, ErrorKind::Cancelled);
        assert!(!copy.exists());
        drop(reader);
        assert!(backup_copy_lock(&copy).try_write_owned().is_ok());
    }

    #[tokio::test]
    async fn cancellation_stops_a_copy_after_its_output_pipes_close() {
        let fixture = tempfile::tempdir().unwrap();
        let cancelled = CancellationToken::new();
        let mut command = Command::new("sh");
        command
            .args([
                "-c",
                "exec 1>&- 2>&-; : > \"$1/closed\"; exec sleep 60",
                "rsync-fixture",
            ])
            .arg(fixture.path());
        let copy = run_local_rsync(&mut command, &cancelled);
        tokio::pin!(copy);
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                tokio::select! {
                    result = &mut copy => panic!("copy finished before cancellation: {result:?}"),
                    _ = tokio::time::sleep(Duration::from_millis(10)) => {
                        if fixture.path().join("closed").exists() {
                            break;
                        }
                    }
                }
            }
        })
        .await
        .unwrap();
        assert!(futures::poll!(&mut copy).is_pending());
        cancelled.cancel();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), copy)
                .await
                .expect("copy did not stop after closing output")
                .unwrap_err()
                .kind,
            ErrorKind::Cancelled,
        );
    }

    #[tokio::test]
    async fn a_symlink_in_the_copy_cannot_redirect_a_later_backup() {
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join("source");
        let outside = fixture.path().join("outside");
        let copy = fixture.path().join("archive/data/copy");
        let modified = SystemTime::UNIX_EPOCH + Duration::new(1234567890, 100);
        let write = |path: PathBuf, contents: &[u8]| {
            std::fs::write(&path, contents).unwrap();
            std::fs::File::open(path)
                .unwrap()
                .set_modified(modified)
                .unwrap();
        };
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&outside).unwrap();
        write(outside.join("file"), b"elsewhere");
        std::fs::write(outside.join("other"), b"not in source").unwrap();
        symlink(&outside, source.join("folder")).unwrap();
        update_copy(&copy, &source, Owners::Keep).await.unwrap();
        std::fs::remove_file(source.join("folder")).unwrap();
        std::fs::create_dir(source.join("folder")).unwrap();
        write(source.join("folder/file"), b"in source");
        update_copy(&copy, &source, Owners::Keep).await.unwrap();
        let folder = copy.join("folder");
        assert!(std::fs::symlink_metadata(&folder).unwrap().is_dir());
        assert_eq!(std::fs::read(folder.join("file")).unwrap(), b"in source");
        assert_eq!(std::fs::read(outside.join("file")).unwrap(), b"elsewhere");
        assert!(outside.join("other").exists());
    }

    #[tokio::test]
    async fn an_unreadable_source_deletes_nothing_from_the_copy() {
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join("source");
        let copy = fixture.path().join("archive/data/copy");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("sentinel"), b"backed up").unwrap();
        update_copy(&copy, &source, Owners::Keep).await.unwrap();
        assert!(
            update_copy(&copy, &fixture.path().join("missing-source"), Owners::Keep)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(copy.join("sentinel")).unwrap(), b"backed up");
    }

    fn container_owned_source(root: &Path) -> Option<PathBuf> {
        let source = root.join("source");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("sentinel"), b"container data").unwrap();
        std::os::unix::fs::chown(source.join("sentinel"), Some(1000), Some(2000)).ok()?;
        Some(source)
    }

    #[tokio::test]
    async fn a_backup_copy_keeps_container_ids() {
        let root = tempfile::tempdir().unwrap();
        let Some(source) = container_owned_source(root.path()) else {
            eprintln!("skipped: needs permission to chown to container ids");
            return;
        };
        let copy = root.path().join("kept");
        update_copy(&copy, &source, Owners::Keep).await.unwrap();
        let metadata = std::fs::metadata(copy.join("sentinel")).unwrap();
        assert_eq!((metadata.uid(), metadata.gid()), (1000, 2000));
        let copy = root.path().join("root-owned");
        update_copy(&copy, &source, Owners::Root).await.unwrap();
        let metadata = std::fs::metadata(copy.join("sentinel")).unwrap();
        assert_eq!(
            (metadata.uid(), metadata.gid()),
            (
                nix::unistd::geteuid().as_raw(),
                nix::unistd::getegid().as_raw()
            )
        );
    }

    #[tokio::test]
    #[ignore = "requires root, BTRFS_TEST_VOLUMES_DIR and a private Linux mount namespace"]
    async fn backup_and_restore_round_trip_preserves_container_ids() {
        let fixture = crate::util::btrfs::tests::directory();
        let source = container_owned_source(fixture.path()).unwrap();
        let copy = fixture.path().join("archive/data/copy");
        update_copy(&copy, &source, Owners::Keep).await.unwrap();
        let created = restore_local_copy(
            fixture.path(),
            &copy,
            "Photos".into(),
            &CancellationToken::new(),
            |_, _| async { Ok(()) },
        )
        .await
        .unwrap();
        let metadata =
            std::fs::metadata(local_path(fixture.path(), &created).join("sentinel")).unwrap();
        assert_eq!((metadata.uid(), metadata.gid()), (1000, 2000));
    }

    #[tokio::test]
    #[ignore = "requires root, BTRFS_TEST_VOLUMES_DIR and a private Linux mount namespace"]
    async fn restore_creates_a_new_local_volume_without_touching_existing_data() {
        let fixture = crate::util::btrfs::tests::directory();
        let old_id = SharedVolumeId::new();
        let old_path = local_path(fixture.path(), &old_id);
        let source = fixture.path().join("backup");
        std::fs::create_dir_all(&old_path).unwrap();
        std::fs::create_dir(&source).unwrap();
        std::fs::write(old_path.join("sentinel"), b"existing data").unwrap();
        std::fs::write(source.join("sentinel"), b"restored data").unwrap();
        std::os::unix::fs::chown(source.join("sentinel"), Some(1000), Some(2000)).unwrap();
        let created = restore_local_copy(
            fixture.path(),
            &source,
            "Photos".into(),
            &CancellationToken::new(),
            |id, volume| {
                assert_ne!(id, old_id);
                assert_eq!(volume.name, "Photos");
                assert_eq!(volume.source, SharedVolumeSource::Local);
                assert!(volume.grants.is_empty());
                assert_eq!(
                    std::fs::read(local_path(fixture.path(), &id).join("sentinel")).unwrap(),
                    b"restored data"
                );
                async { Ok(()) }
            },
        )
        .await
        .unwrap();
        assert_ne!(created, old_id);
        assert_eq!(
            std::fs::read(old_path.join("sentinel")).unwrap(),
            b"existing data"
        );
        assert_eq!(
            std::fs::read(source.join("sentinel")).unwrap(),
            b"restored data"
        );
        assert!(crate::util::btrfs::is_subvolume(local_path(fixture.path(), &created)).await);
        let metadata = std::fs::metadata(local_path(fixture.path(), &created)).unwrap();
        assert_eq!(metadata.uid(), 0);
        assert_eq!(metadata.gid(), 0);
        assert_eq!(metadata.permissions().mode() & 0o777, 0o777);
        let restored = local_path(fixture.path(), &created).join("sentinel");
        let metadata = std::fs::metadata(&restored).unwrap();
        assert_eq!((metadata.uid(), metadata.gid()), (1000, 2000));
    }

    #[tokio::test]
    #[ignore = "requires root, BTRFS_TEST_VOLUMES_DIR and a private Linux mount namespace"]
    async fn failed_restore_copy_or_publication_leaves_no_new_data() {
        let fixture = crate::util::btrfs::tests::directory();
        let source = fixture.path().join("backup");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("sentinel"), b"backup data").unwrap();
        let failed_copy = restore_local_copy(
            fixture.path(),
            &fixture.path().join("missing"),
            "Photos".into(),
            &CancellationToken::new(),
            |_, _| async {
                panic!("failed copy must not publish a catalog entry");
            },
        )
        .await;
        assert_eq!(failed_copy.unwrap_err().kind, ErrorKind::Backup);
        let failed_publication = restore_local_copy(
            fixture.path(),
            &source,
            "Photos".into(),
            &CancellationToken::new(),
            |_, _| async {
                Err(Error::new(
                    eyre!("database unavailable"),
                    ErrorKind::Database,
                ))
            },
        )
        .await;
        assert_eq!(failed_publication.unwrap_err().kind, ErrorKind::Database);
        assert_eq!(
            std::fs::read_dir(fixture.path().join("shared-volumes"))
                .unwrap()
                .count(),
            0
        );
        assert_eq!(
            std::fs::read(source.join("sentinel")).unwrap(),
            b"backup data"
        );
    }

    #[tokio::test]
    async fn source_open_failure_is_an_item_error_and_does_not_stop_the_next_item() {
        let (failed, report) = measure_backup("Offline".into(), async {
            Err(Error::new(
                eyre!("source unavailable"),
                ErrorKind::Filesystem,
            ))
        })
        .await;
        assert!(failed.is_none());
        assert_eq!(report.name, "Offline");
        assert!(report.result.error.is_some());
        let expected = Guid::new().to_string();
        let (success, report) =
            measure_backup("Photos".into(), async { Ok(info(expected.clone())) }).await;
        assert_eq!(success.unwrap().generation, expected);
        assert!(report.result.error.is_none());
    }
}
