use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use color_eyre::eyre::eyre;
use confined_fs::Dir;
use futures::FutureExt;
use tokio::io::AsyncWriteExt;
use tracing::instrument;
use zeroize::Zeroizing;

use super::guard::{GenericMountGuard, TmpMountGuard};
use super::util::sync_directory;
use crate::PackageId;
use crate::auth::check_password;
use crate::backup::target::BackupInfo;
use crate::disk::mount::filesystem::ReadWrite;
use crate::disk::mount::filesystem::backupfs::BackupFS;
use crate::disk::mount::guard::SubPath;
use crate::disk::util::BackupUnencryptedMetadata;
use crate::disk::{BACKUP_DIR_NAME, ENCRYPTED_DATA_DIR};
use crate::prelude::*;
use crate::util::cleanup::spawn_filesystem_cleanup;
use crate::util::crypto::{unwrap_backup_key, wrap_backup_key};
use crate::util::io::{AtomicFile, blocking_fs, blocking_fs_at};
use crate::util::serde::IoFormat;

const KEY_LOCK: &str = ".key.lock";
const BACKUP_INFO_FILE: &str = "metadata.json";

/// A server's backup directory beneath the target root.
fn backup_directory(server_id: &str) -> Result<PathBuf, Error> {
    let mut components = Path::new(server_id).components();
    if !matches!(components.next(), Some(Component::Normal(name)) if name == Path::new(server_id).as_os_str())
        || components.next().is_some()
    {
        return Err(Error::new(
            eyre!("{}", t!("disk.mount.backup.invalid-server-id")),
            crate::ErrorKind::InvalidRequest,
        ));
    }
    Ok(Path::new(BACKUP_DIR_NAME).join(server_id))
}

/// `None` for a missing entry.
fn found<T>(result: std::io::Result<T>) -> std::io::Result<Option<T>> {
    match result {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}

/// Opens the target root and creates the server's backup directory beneath it.
async fn create_backup_directory(root: &Path, server_id: &str) -> Result<(Dir, Dir), Error> {
    let relative = backup_directory(server_id)?;
    blocking_fs_at(root, move |root| {
        let directory = root.create_dir_all(&relative)?;
        Ok((root, directory))
    })
    .await
}

async fn find_backup_directory(root: &Path, server_id: &str) -> Result<Option<Dir>, Error> {
    let relative = backup_directory(server_id)?;
    blocking_fs_at(root, move |root| found(root.open_dir(&relative))).await
}

async fn read_unencrypted_metadata(
    directory: &Dir,
) -> Result<Option<BackupUnencryptedMetadata>, Error> {
    let reader = directory.try_clone()?;
    blocking_fs(move || found(reader.read(BackupUnencryptedMetadata::FILE_NAME)))
        .await
        .with_ctx(|_| {
            (
                crate::ErrorKind::Filesystem,
                directory
                    .path()
                    .join(BackupUnencryptedMetadata::FILE_NAME)
                    .display()
                    .to_string(),
            )
        })?
        .map(|bytes| IoFormat::Json.from_slice(&bytes))
        .transpose()
}

/// An absent record permits reclaiming unrecorded copies.
async fn read_backup_info(root: &Path) -> Result<BackupInfo, Error> {
    let path = root.join(BACKUP_INFO_FILE);
    let bytes = found(tokio::fs::read(&path).await)
        .with_ctx(|_| (crate::ErrorKind::Filesystem, path.display().to_string()))?;
    match bytes {
        Some(bytes) => IoFormat::Json.from_slice(&bytes),
        None => Ok(BackupInfo::default()),
    }
}

/// A backup store opened beneath its target, named by a path valid while held.
#[derive(Debug)]
pub struct StoreDir {
    path: PathBuf,
    _dir: Dir,
}
impl StoreDir {
    pub(crate) fn new(dir: Dir) -> Self {
        Self {
            path: dir.pinned_path(),
            _dir: dir,
        }
    }
}
impl AsRef<Path> for StoreDir {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

fn existing_key(
    metadata: &BackupUnencryptedMetadata,
    password: &str,
) -> Result<(String, bool), Error> {
    let (Some(hash), Some(wrapped)) = (&metadata.password_hash, &metadata.wrapped_key) else {
        return Err(Error::new(
            eyre!("{}", t!("disk.mount.backup.invalid-key-metadata")),
            crate::ErrorKind::Backup,
        ));
    };
    check_password(hash, password)?;
    unwrap_backup_key(wrapped, password)
}

#[derive(Clone)]
pub struct BackupMountGuard<G: GenericMountGuard> {
    backup_disk_mount_guard: Option<G>,
    encrypted_guard: Option<TmpMountGuard>,
    enc_key: Zeroizing<String>,
    server_id: String,
    /// Closes before the backing mount is released.
    backup_directory: Option<Arc<Dir>>,
    pub unencrypted_metadata: BackupUnencryptedMetadata,
    pub metadata: BackupInfo,
}
impl<G: GenericMountGuard> BackupMountGuard<G> {
    /// Persists a new store's key before encrypted data can be written.
    #[instrument(skip_all)]
    async fn load_metadata(
        backup_disk_path: &Path,
        server_id: &str,
        password: &str,
    ) -> Result<(Dir, BackupUnencryptedMetadata, String), Error> {
        let (root, backup_dir) = create_backup_directory(backup_disk_path, server_id).await?;
        let _key_initialization =
            crate::util::FileLock::new_in(&backup_dir, KEY_LOCK, true).await?;
        let mut unencrypted_metadata = read_unencrypted_metadata(&backup_dir)
            .await?
            .unwrap_or_default();
        let (enc_key, needs_wrap) = match (
            unencrypted_metadata.password_hash.as_ref(),
            unencrypted_metadata.wrapped_key.as_ref(),
        ) {
            (Some(_), Some(_)) => existing_key(&unencrypted_metadata, password)?,
            (None, None) => {
                let exists = {
                    let backup_dir = backup_dir.try_clone()?;
                    blocking_fs(move || backup_dir.try_exists(ENCRYPTED_DATA_DIR)).await?
                };
                if exists {
                    crate::backup::trash::move_to_trash(
                        &root,
                        backup_directory(server_id)?.join(ENCRYPTED_DATA_DIR),
                    )
                    .await?;
                }
                (
                    base32::encode(
                        base32::Alphabet::Rfc4648 { padding: false },
                        &rand::random::<[u8; 32]>(),
                    ),
                    true,
                )
            }
            _ => existing_key(&unencrypted_metadata, password)?,
        };
        let new_store = unencrypted_metadata.password_hash.is_none();
        if new_store {
            unencrypted_metadata.password_hash = Some(
                argon2::hash_encoded(
                    password.as_bytes(),
                    &rand::random::<[u8; 16]>(),
                    &argon2::Config::rfc9106_low_mem(),
                )
                .with_kind(crate::ErrorKind::PasswordHashGeneration)?,
            );
        }
        if needs_wrap {
            unencrypted_metadata.wrapped_key = Some(wrap_backup_key(&enc_key, password)?);
        }
        if new_store {
            save_unencrypted_metadata(&backup_dir, &unencrypted_metadata).await?;
            super::util::sync_filesystem(backup_disk_path).await?;
        }
        Ok((backup_dir, unencrypted_metadata, enc_key))
    }

    /// Checks the password without mounting the encrypted filesystem.
    #[instrument(skip_all)]
    pub async fn validate_password(
        backup_disk_path: &Path,
        server_id: &str,
        password: &str,
    ) -> Result<(), Error> {
        let Some(backup_dir) = find_backup_directory(backup_disk_path, server_id).await? else {
            return Ok(());
        };
        if let Some(hash) = read_unencrypted_metadata(&backup_dir)
            .await?
            .and_then(|metadata| metadata.password_hash)
        {
            check_password(&hash, password)?;
        }
        Ok(())
    }

    #[instrument(skip_all)]
    pub async fn prepare_conversion(
        backup_disk_path: &Path,
        server_id: &str,
        password: &str,
    ) -> Result<(StoreDir, Zeroizing<String>), Error> {
        let no_store = || {
            Error::new(
                eyre!("{}", t!("backup.conversion.no-store")),
                crate::ErrorKind::NotFound,
            )
        };
        let Some(directory) = find_backup_directory(backup_disk_path, server_id).await? else {
            return Err(no_store());
        };
        let data = {
            let directory = directory.try_clone()?;
            blocking_fs(move || found(directory.open_dir(ENCRYPTED_DATA_DIR)))
                .await?
                .ok_or_else(no_store)?
        };
        let _key_lock = crate::util::FileLock::new_in(&directory, KEY_LOCK, true).await?;
        let mut metadata = read_unencrypted_metadata(&directory)
            .await?
            .ok_or_else(|| {
                Error::new(
                    eyre!("{}", t!("disk.mount.backup.invalid-key-metadata")),
                    crate::ErrorKind::Backup,
                )
            })?;
        let (key, needs_wrap) = existing_key(&metadata, password)?;
        let key = Zeroizing::new(key);
        if needs_wrap {
            metadata.wrapped_key = Some(wrap_backup_key(&key, password)?);
            save_unencrypted_metadata(&directory, &metadata).await?;
        }
        Ok((StoreDir::new(data), key))
    }

    #[instrument(skip_all)]
    pub async fn mount(
        backup_disk_mount_guard: G,
        server_id: &str,
        password: &str,
    ) -> Result<Self, Error> {
        let backup_disk_path = backup_disk_mount_guard.path();
        let (backup_directory, unencrypted_metadata, enc_key) =
            Self::load_metadata(backup_disk_path, server_id, password)
                .boxed()
                .await?;
        let enc_key = Zeroizing::new(enc_key);
        let store = {
            let backup_directory = backup_directory.try_clone()?;
            blocking_fs(move || backup_directory.create_dir_all(ENCRYPTED_DATA_DIR))
                .await
                .with_ctx(|_| {
                    (
                        crate::ErrorKind::Filesystem,
                        backup_disk_path
                            .join(BACKUP_DIR_NAME)
                            .join(server_id)
                            .join(ENCRYPTED_DATA_DIR)
                            .display()
                            .to_string(),
                    )
                })?
        };
        let encrypted_guard = TmpMountGuard::mount(
            &BackupFS::new(StoreDir::new(store), enc_key.as_str()),
            ReadWrite,
        )
        .await?;

        let metadata = read_backup_info(encrypted_guard.path()).await?;

        save_unencrypted_metadata(&backup_directory, &unencrypted_metadata).await?;

        Ok(Self {
            backup_disk_mount_guard: Some(backup_disk_mount_guard),
            encrypted_guard: Some(encrypted_guard),
            enc_key,
            server_id: server_id.to_owned(),
            backup_directory: Some(Arc::new(backup_directory)),
            unencrypted_metadata,
            metadata,
        })
    }

    /// Root of the backup target drive — the parent of both the legacy
    /// `StartOSBackups` folder and the current `StartOSBackupsV2` folder.
    /// (`path()` instead returns the decrypted V2 crypt mount.)
    pub fn backup_disk_path(&self) -> &Path {
        self.backup_disk_mount_guard
            .as_ref()
            .expect("backup disk mount guard present")
            .path()
    }

    pub fn encrypted_relative_path(&self) -> PathBuf {
        Path::new(BACKUP_DIR_NAME)
            .join(&self.server_id)
            .join(ENCRYPTED_DATA_DIR)
    }

    pub fn change_password(&mut self, new_password: &str) -> Result<(), Error> {
        let wrapped_key = wrap_backup_key(&self.enc_key, new_password)?;
        let password_hash = argon2::hash_encoded(
            new_password.as_bytes(),
            &rand::random::<[u8; 16]>(),
            &argon2::Config::rfc9106_low_mem(),
        )
        .with_kind(crate::ErrorKind::PasswordHashGeneration)?;
        self.unencrypted_metadata.password_hash = Some(password_hash);
        self.unencrypted_metadata.wrapped_key = Some(wrapped_key);
        Ok(())
    }

    #[instrument(skip_all)]
    pub async fn package_backup(
        self: &Arc<Self>,
        id: &PackageId,
    ) -> Result<SubPath<Arc<Self>>, Error> {
        let package_guard = SubPath::new(self.clone(), id);
        let package_path = package_guard.path();
        if tokio::fs::metadata(&package_path).await.is_err() {
            tokio::fs::create_dir_all(&package_path)
                .await
                .with_ctx(|_| {
                    (
                        crate::ErrorKind::Filesystem,
                        package_path.display().to_string(),
                    )
                })?;
        }
        Ok(package_guard)
    }

    pub fn shared_volume_data(&self, id: &crate::shared_volumes::SharedVolumeId) -> PathBuf {
        self.path()
            .join(".shared-volumes")
            .join(id.as_ref())
            .join("data")
    }

    #[instrument(skip_all)]
    pub async fn save(&self) -> Result<(), Error> {
        let metadata_path = self.path().join(BACKUP_INFO_FILE);
        let mut file = AtomicFile::new(&metadata_path, None::<PathBuf>).await?;
        file.write_all(&IoFormat::Json.to_vec(&self.metadata)?)
            .await?;
        file.save().await?;
        let directory = self
            .backup_directory
            .as_deref()
            .expect("backup directory present");
        save_unencrypted_metadata(directory, &self.unencrypted_metadata).await
    }

    #[instrument(skip_all)]
    pub async fn save_and_unmount(self) -> Result<(), Error> {
        self.save().await?;
        self.unmount().await?;
        Ok(())
    }
}
impl<G: GenericMountGuard> GenericMountGuard for BackupMountGuard<G> {
    fn path(&self) -> &Path {
        if let Some(guard) = &self.encrypted_guard {
            guard.path()
        } else {
            unreachable!()
        }
    }
    async fn unmount(mut self) -> Result<(), Error> {
        if let Some(guard) = self.encrypted_guard.take() {
            sync_directory(guard.path()).await?;
            guard.unmount().await?;
        }
        drop(self.backup_directory.take());
        if let Some(guard) = self.backup_disk_mount_guard.take() {
            guard.unmount().await?;
        }
        Ok(())
    }
}
impl<G: GenericMountGuard> Drop for BackupMountGuard<G> {
    fn drop(&mut self) {
        drop(self.backup_directory.take());
        let first = self.encrypted_guard.take();
        let second = self.backup_disk_mount_guard.take();
        if first.is_none() && second.is_none() {
            return;
        }
        let _ = spawn_filesystem_cleanup(async move {
            if let Some(guard) = first {
                sync_directory(guard.path()).await.log_err();
                guard.unmount().await.log_err();
            }
            if let Some(guard) = second {
                guard.unmount().await.log_err();
            }
        });
    }
}

/// Replaces the metadata file atomically and durably.
async fn save_unencrypted_metadata(
    directory: &Dir,
    metadata: &BackupUnencryptedMetadata,
) -> Result<(), Error> {
    let bytes = IoFormat::Json.to_vec(metadata)?;
    let directory = directory.try_clone()?;
    blocking_fs(move || directory.replace_file(BackupUnencryptedMetadata::FILE_NAME, &bytes, None))
        .await
}

impl<G: GenericMountGuard> std::fmt::Debug for BackupMountGuard<G> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackupMountGuard")
            .field("backup_disk_mount_guard", &self.backup_disk_mount_guard)
            .field("encrypted_guard", &self.encrypted_guard)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::Never;
    use crate::util::crypto::backup_key_tests::{KEY, LEGACY_PASSWORD, legacy_fixture};

    async fn save_at(path: &Path, metadata: &BackupUnencryptedMetadata) -> Result<(), Error> {
        assert_eq!(
            path.file_name().unwrap(),
            BackupUnencryptedMetadata::FILE_NAME
        );
        save_unencrypted_metadata(&Dir::open(path.parent().unwrap()).unwrap(), metadata).await
    }

    async fn legacy_metadata(path: &Path) -> BackupUnencryptedMetadata {
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .unwrap();
        let metadata = BackupUnencryptedMetadata {
            password_hash: Some(
                argon2::hash_encoded(
                    LEGACY_PASSWORD.as_bytes(),
                    &[42; 16],
                    &argon2::Config::rfc9106_low_mem(),
                )
                .unwrap(),
            ),
            wrapped_key: Some(legacy_fixture(true)),
            ..Default::default()
        };
        save_at(path, &metadata).await.unwrap();
        metadata
    }

    #[tokio::test]
    async fn dropped_backup_cleanup_joins_unmount_and_its_destructor_cleanup() {
        use tokio::sync::oneshot;

        use crate::util::cleanup::{FILESYSTEM_CLEANUP_TEST_LOCK, wait_for_filesystem_cleanup};

        #[derive(Debug)]
        struct DelayedMount {
            path: PathBuf,
            started: Option<oneshot::Sender<()>>,
            release: Option<oneshot::Receiver<()>>,
            cleanup: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
        }
        impl GenericMountGuard for DelayedMount {
            fn path(&self) -> &Path {
                &self.path
            }
            async fn unmount(mut self) -> Result<(), Error> {
                self.started.take().unwrap().send(()).unwrap();
                self.release.take().unwrap().await.unwrap();
                Ok(())
            }
        }
        impl Drop for DelayedMount {
            fn drop(&mut self) {
                if let Some((started, release)) = self.cleanup.take() {
                    let _ = spawn_filesystem_cleanup(async move {
                        started.send(()).unwrap();
                        release.await.unwrap();
                    });
                }
            }
        }

        let _serial = FILESYSTEM_CLEANUP_TEST_LOCK.lock().await;
        wait_for_filesystem_cleanup().await;
        let (started, running) = oneshot::channel();
        let (release, released) = oneshot::channel();
        let (cleanup_started, cleanup_running) = oneshot::channel();
        let (cleanup_release, cleanup_released) = oneshot::channel();
        drop(BackupMountGuard {
            backup_disk_mount_guard: Some(DelayedMount {
                path: PathBuf::from("/unused-backup"),
                started: Some(started),
                release: Some(released),
                cleanup: Some((cleanup_started, cleanup_released)),
            }),
            encrypted_guard: None,
            enc_key: Zeroizing::new(String::new()),
            server_id: String::new(),
            backup_directory: None,
            unencrypted_metadata: Default::default(),
            metadata: Default::default(),
        });
        let teardown = wait_for_filesystem_cleanup();
        tokio::pin!(teardown);
        assert!(futures::poll!(&mut teardown).is_pending());
        running.await.unwrap();

        release.send(()).unwrap();
        cleanup_running.await.unwrap();
        assert!(futures::poll!(&mut teardown).is_pending());

        cleanup_release.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), teardown)
            .await
            .expect("teardown did not join transitive mount cleanup");
    }

    #[test]
    fn server_backup_paths_reject_traversal_and_aliases() {
        for invalid in ["", ".", "..", "../other", "/absolute", "a/b", "server/"] {
            assert!(backup_directory(invalid).is_err());
        }
        assert_eq!(
            backup_directory("server-id").unwrap(),
            Path::new(BACKUP_DIR_NAME).join("server-id")
        );
    }

    #[tokio::test]
    async fn only_missing_backup_info_defaults_to_empty() {
        let directory = tempfile::tempdir().unwrap();
        let missing = read_backup_info(directory.path()).await.unwrap();
        assert!(missing.timestamp.is_none());
        assert!(missing.shared_volume_backups.is_empty());

        let not_a_directory = directory.path().join("file");
        tokio::fs::write(&not_a_directory, b"").await.unwrap();
        let error = read_backup_info(&not_a_directory).await.unwrap_err();
        assert_eq!(error.kind, crate::ErrorKind::Filesystem);
    }

    #[tokio::test]
    async fn conversion_preparation_never_initializes_or_trashes_an_existing_store() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join(BACKUP_DIR_NAME).join("server");
        let crypt = root.join("crypt");
        tokio::fs::create_dir_all(&crypt).await.unwrap();
        let marker = crypt.join("existing-backup");
        tokio::fs::write(&marker, b"retain").await.unwrap();
        assert!(
            BackupMountGuard::<Never>::prepare_conversion(directory.path(), "server", "password")
                .await
                .is_err()
        );
        assert_eq!(tokio::fs::read(&marker).await.unwrap(), b"retain");
        assert!(!root.join("unencrypted-metadata.json").exists());
        assert!(
            !directory
                .path()
                .join(crate::backup::trash::TRASH_DIR_NAME)
                .exists()
        );
    }

    #[tokio::test]
    async fn conversion_preparation_reuses_existing_keys_and_preserves_invalid_credentials() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join(BACKUP_DIR_NAME).join("server");
        let metadata = root.join("unencrypted-metadata.json");
        legacy_metadata(&metadata).await;
        tokio::fs::create_dir(root.join("crypt")).await.unwrap();
        let before = tokio::fs::read(&metadata).await.unwrap();
        assert!(
            BackupMountGuard::<Never>::prepare_conversion(
                directory.path(),
                "server",
                "wrong password"
            )
            .await
            .is_err()
        );
        assert_eq!(tokio::fs::read(&metadata).await.unwrap(), before);
        let (path, key) = BackupMountGuard::<Never>::prepare_conversion(
            directory.path(),
            "server",
            LEGACY_PASSWORD,
        )
        .await
        .unwrap();
        assert_eq!(
            crate::util::io::file_identity(path.as_ref()).await.unwrap(),
            crate::util::io::file_identity(root.join("crypt"))
                .await
                .unwrap()
        );
        assert_eq!(key.as_str(), KEY);
        assert_ne!(tokio::fs::read(&metadata).await.unwrap(), before);
    }

    #[tokio::test]
    async fn legacy_metadata_rewrap_persists_and_reopens() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory
            .path()
            .join(BACKUP_DIR_NAME)
            .join("server")
            .join("unencrypted-metadata.json");
        legacy_metadata(&path).await;
        let original = tokio::fs::read(&path).await.unwrap();
        let (_, metadata, key) =
            BackupMountGuard::<Never>::load_metadata(directory.path(), "server", LEGACY_PASSWORD)
                .await
                .unwrap();
        assert!(key == KEY);
        assert!(metadata.wrapped_key.as_ref().unwrap().starts_with("v1:"));
        assert_eq!(tokio::fs::read(&path).await.unwrap(), original);
        save_at(&path, &metadata).await.unwrap();
        let (_, reopened, key) =
            BackupMountGuard::<Never>::load_metadata(directory.path(), "server", LEGACY_PASSWORD)
                .await
                .unwrap();
        assert!(key == KEY);
        assert_eq!(reopened.wrapped_key, metadata.wrapped_key);
    }

    #[tokio::test]
    async fn failed_metadata_load_preserves_backup() {
        let directory = tempfile::tempdir().unwrap();
        let backup_dir = directory.path().join(BACKUP_DIR_NAME).join("server");
        let path = backup_dir.join("unencrypted-metadata.json");
        let mut metadata = legacy_metadata(&path).await;
        let crypt = backup_dir.join("crypt");
        tokio::fs::create_dir(&crypt).await.unwrap();
        let marker = crypt.join("existing-backup");
        tokio::fs::write(&marker, b"retain").await.unwrap();
        let original = tokio::fs::read(&path).await.unwrap();
        assert!(
            BackupMountGuard::<Never>::load_metadata(directory.path(), "server", "wrong-password")
                .await
                .is_err()
        );
        assert_eq!(tokio::fs::read(&path).await.unwrap(), original);
        metadata.wrapped_key = Some("v2:invalid".to_owned());
        save_at(&path, &metadata).await.unwrap();
        let malformed = tokio::fs::read(&path).await.unwrap();
        assert!(
            BackupMountGuard::<Never>::load_metadata(directory.path(), "server", LEGACY_PASSWORD)
                .await
                .is_err()
        );
        assert_eq!(tokio::fs::read(&path).await.unwrap(), malformed);
        metadata.wrapped_key = None;
        save_at(&path, &metadata).await.unwrap();
        assert!(
            BackupMountGuard::<Never>::load_metadata(directory.path(), "server", LEGACY_PASSWORD)
                .await
                .is_err()
        );
        assert_eq!(tokio::fs::read(&marker).await.unwrap(), b"retain");
    }

    #[tokio::test]
    async fn target_links_are_never_followed() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("target");
        let outside = directory.path().join("outside");
        tokio::fs::create_dir_all(root.join(BACKUP_DIR_NAME).join("server"))
            .await
            .unwrap();
        tokio::fs::create_dir_all(&outside).await.unwrap();
        let victim = outside.join("victim");
        tokio::fs::write(&victim, b"server file").await.unwrap();
        tokio::fs::symlink(
            &victim,
            root.join(BACKUP_DIR_NAME).join("server").join(KEY_LOCK),
        )
        .await
        .unwrap();
        assert!(
            BackupMountGuard::<Never>::load_metadata(&root, "server", "password")
                .await
                .is_err()
        );
        tokio::fs::symlink(&outside, root.join(BACKUP_DIR_NAME).join("linked"))
            .await
            .unwrap();
        assert!(
            BackupMountGuard::<Never>::load_metadata(&root, "linked", "password")
                .await
                .is_err()
        );
        assert!(
            BackupMountGuard::<Never>::prepare_conversion(&root, "linked", "password")
                .await
                .is_err()
        );
        assert_eq!(tokio::fs::read(&victim).await.unwrap(), b"server file");
        let mut entries = tokio::fs::read_dir(&outside).await.unwrap();
        assert!(entries.next_entry().await.unwrap().is_some());
        assert!(entries.next_entry().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn keyless_store_moves_to_trash() {
        let directory = tempfile::tempdir().unwrap();
        let crypt = directory
            .path()
            .join(BACKUP_DIR_NAME)
            .join("server")
            .join("crypt");
        tokio::fs::create_dir_all(&crypt).await.unwrap();
        tokio::fs::write(crypt.join("orphan"), b"unreadable")
            .await
            .unwrap();
        BackupMountGuard::<Never>::load_metadata(directory.path(), "server", "password")
            .await
            .unwrap();
        assert!(!tokio::fs::try_exists(&crypt).await.unwrap());
        let trash = crate::backup::trash::trash_dir(directory.path());
        let mut entries = tokio::fs::read_dir(trash).await.unwrap();
        let orphan = entries.next_entry().await.unwrap().unwrap();
        assert_eq!(
            tokio::fs::read(orphan.path().join("orphan")).await.unwrap(),
            b"unreadable"
        );
        assert!(entries.next_entry().await.unwrap().is_none());
        let (_, _, persisted) =
            BackupMountGuard::<Never>::load_metadata(directory.path(), "server", "password")
                .await
                .unwrap();
        assert!(!persisted.is_empty());
    }

    #[tokio::test]
    async fn concurrent_initialization_publishes_one_key() {
        let directory = tempfile::tempdir().unwrap();
        let (first, second) = tokio::join!(
            BackupMountGuard::<Never>::load_metadata(directory.path(), "server", "password"),
            BackupMountGuard::<Never>::load_metadata(directory.path(), "server", "password"),
        );
        let (_, _, first) = first.unwrap();
        let (_, _, second) = second.unwrap();
        assert_eq!(first, second);
        let (_, _, saved) =
            BackupMountGuard::<Never>::load_metadata(directory.path(), "server", "password")
                .await
                .unwrap();
        assert_eq!(saved, first);
    }

    #[tokio::test]
    async fn concurrent_metadata_writes_use_independent_temporary_files() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("unencrypted-metadata.json");
        let first = BackupUnencryptedMetadata::default();
        let mut second = first.clone();
        second.timestamp += chrono::Duration::seconds(1);
        let (a, b) = tokio::join!(save_at(&path, &first), save_at(&path, &second),);
        a.unwrap();
        b.unwrap();
        let saved: BackupUnencryptedMetadata = IoFormat::Json
            .from_slice(&tokio::fs::read(path).await.unwrap())
            .unwrap();
        assert!(saved.timestamp == first.timestamp || saved.timestamp == second.timestamp);
        let mut entries = tokio::fs::read_dir(directory.path()).await.unwrap();
        assert!(entries.next_entry().await.unwrap().is_some());
        assert!(entries.next_entry().await.unwrap().is_none());
    }

    #[derive(Debug)]
    struct CloseCheckedMount {
        path: PathBuf,
        directory: std::sync::Weak<Dir>,
        unmounted: tokio::sync::oneshot::Sender<()>,
    }

    impl GenericMountGuard for CloseCheckedMount {
        fn path(&self) -> &Path {
            &self.path
        }

        async fn unmount(self) -> Result<(), Error> {
            assert!(self.directory.upgrade().is_none());
            self.unmounted.send(()).unwrap();
            Ok(())
        }
    }

    #[tokio::test]
    async fn releases_metadata_directory_before_unmounting_the_target() {
        let root = tempfile::tempdir().unwrap();
        for explicit in [false, true] {
            let directory = Arc::new(Dir::open(root.path()).unwrap());
            let (unmounted, done) = tokio::sync::oneshot::channel();
            let backup = BackupMountGuard {
                backup_disk_mount_guard: Some(CloseCheckedMount {
                    path: root.path().to_owned(),
                    directory: Arc::downgrade(&directory),
                    unmounted,
                }),
                encrypted_guard: None,
                enc_key: Zeroizing::new(String::new()),
                server_id: "server".into(),
                backup_directory: Some(directory),
                unencrypted_metadata: Default::default(),
                metadata: Default::default(),
            };
            if explicit {
                backup.unmount().await.unwrap();
            } else {
                drop(backup);
            }
            done.await.unwrap();
        }
    }

    #[tokio::test]
    async fn new_metadata_and_password_changes_use_authenticated_wrapping() {
        let directory = tempfile::tempdir().unwrap();
        let (_, metadata, key) =
            BackupMountGuard::<Never>::load_metadata(directory.path(), "server", "first-password")
                .await
                .unwrap();
        assert!(metadata.wrapped_key.as_ref().unwrap().starts_with("v1:"));
        tokio::fs::create_dir(
            directory
                .path()
                .join(BACKUP_DIR_NAME)
                .join("server")
                .join("crypt"),
        )
        .await
        .unwrap();
        let (_, reopened, reopened_key) =
            BackupMountGuard::<Never>::load_metadata(directory.path(), "server", "first-password")
                .await
                .unwrap();
        assert!(reopened_key == key);
        assert_eq!(reopened.wrapped_key, metadata.wrapped_key);
        let mut guard = BackupMountGuard::<Never> {
            backup_disk_mount_guard: None,
            encrypted_guard: None,
            enc_key: Zeroizing::new(key.clone()),
            server_id: "server".into(),
            backup_directory: Some(Arc::new(Dir::open(directory.path()).unwrap())),
            unencrypted_metadata: metadata,
            metadata: Default::default(),
        };
        assert!(!format!("{guard:?}").contains(&key));
        guard.change_password("second-password").unwrap();
        let wrapped = guard.unencrypted_metadata.wrapped_key.as_ref().unwrap();
        assert!(wrapped.starts_with("v1:"));
        assert!(unwrap_backup_key(wrapped, "second-password").unwrap().0 == key);
        assert!(unwrap_backup_key(wrapped, "first-password").is_err());
        check_password(
            guard.unencrypted_metadata.password_hash.as_ref().unwrap(),
            "second-password",
        )
        .unwrap();
    }
}
