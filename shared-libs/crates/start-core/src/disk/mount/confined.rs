use std::ffi::OsString;
use std::io::ErrorKind as IoErrorKind;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};

use confined_fs::Dir;

use super::filesystem::syscall::{DetachedMount, open_beneath, open_tree_clone_fd, unmount_fd};
use super::filesystem::{FileSystem, MountType};
use super::guard::{GenericMountGuard, MountLease, TmpMountGuard, finish_retirement};
use crate::prelude::*;
use crate::util::io::blocking_fs;

/// A mount attached beneath a directory another party controls.
///
/// The mountpoint resolves without following links, and teardown unmounts the
/// attached mount itself rather than whatever its path names by then.
#[derive(Debug)]
pub struct ConfinedMount {
    mount: Option<OwnedFd>,
    parent: Dir,
    name: OsString,
    path: PathBuf,
    lease: Option<MountLease>,
}

impl ConfinedMount {
    /// Attaches a clone with independent propagation and the requested access restriction.
    pub async fn attach(
        source: &Path,
        root: &Dir,
        rel: &Path,
        mount_type: MountType,
    ) -> Result<Self, Error> {
        Self::attach_retaining(source, root, rel, mount_type, None).await
    }

    /// Keeps the lease through attachment and managed detachment, including cancellation.
    pub(crate) async fn attach_retaining(
        source: &Path,
        root: &Dir,
        rel: &Path,
        mount_type: MountType,
        lease: Option<MountLease>,
    ) -> Result<Self, Error> {
        // The pinned source closes before the lease releases.
        let source = (open_beneath(source, Path::new(""))?, lease);
        let root = root.try_clone()?;
        let rel = rel.to_owned();
        crate::util::cleanup::run_filesystem_blocking(move || {
            let source = source;
            let name = rel.file_name().or_not_found(rel.display())?.to_owned();
            let parent = root.create_dir_all(rel.parent().unwrap_or(Path::new("")))?;
            match parent.create_dir(&name) {
                Err(e) if e.kind() == IoErrorKind::AlreadyExists => (),
                result => result?,
            }
            let target = parent.open_dir(&name)?;
            let detached = DetachedMount::from_fd(open_tree_clone_fd(source.0.as_fd(), true)?);
            detached.set_private()?;
            if mount_type == MountType::ReadOnly {
                detached.set_readonly(true)?;
            }
            let mount = detached.attach_to_fd(target.as_fd())?;
            let path = PathBuf::from(format!(
                "/proc/{}/fd/{}",
                std::process::id(),
                mount.as_raw_fd()
            ));
            Ok(Self {
                mount: Some(mount),
                parent,
                name,
                path,
                lease: source.1,
            })
        })
        .await
        .with_kind(ErrorKind::Unknown)?
    }

    /// Mounts the filesystem beneath the root through a temporary staging mount.
    pub async fn mount(
        filesystem: &impl FileSystem,
        root: &Dir,
        rel: &Path,
        mount_type: MountType,
    ) -> Result<Self, Error> {
        let staging = TmpMountGuard::mount(filesystem, mount_type).await?;
        let attached = Self::attach(staging.path(), root, rel, mount_type).await;
        staging.unmount().await?;
        attached
    }

    /// Detaches the mount and optionally removes an emptied mountpoint.
    pub async fn unmount(mut self, delete_mountpoint: bool) -> Result<(), Error> {
        let Some(mount) = self.mount.as_ref() else {
            return Ok(());
        };
        unmount_fd(mount.as_fd())?;
        drop(self.mount.take());
        drop(self.lease.take());
        if delete_mountpoint {
            let parent = self.parent.try_clone()?;
            let name = self.name.clone();
            blocking_fs(move || match parent.remove_dir(&name) {
                Err(e)
                    if matches!(
                        e.kind(),
                        IoErrorKind::NotFound | IoErrorKind::DirectoryNotEmpty
                    ) =>
                {
                    Ok(())
                }
                result => result,
            })
            .await?;
        }
        Ok(())
    }
}

impl Drop for ConfinedMount {
    fn drop(&mut self) {
        if let Some(mount) = self.mount.take() {
            let detached = unmount_fd(mount.as_fd());
            drop(mount);
            finish_retirement(detached, self.lease.take());
        }
    }
}

impl GenericMountGuard for ConfinedMount {
    /// A pinned path into the mount that no later rename redirects.
    fn path(&self) -> &Path {
        &self.path
    }
    async fn unmount(self) -> Result<(), Error> {
        ConfinedMount::unmount(self, false).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires root + mount privileges"]
    async fn attaches_beneath_the_root_and_detaches_by_descriptor() {
        let tmp = tempfile::tempdir().unwrap();
        let (source, rootfs, outside) = (
            tmp.path().join("source"),
            tmp.path().join("rootfs"),
            tmp.path().join("outside"),
        );
        for dir in [&source, &rootfs, &outside] {
            std::fs::create_dir(dir).unwrap();
        }
        std::fs::write(source.join("marker"), b"mounted").unwrap();
        let root = Dir::open(&rootfs).unwrap();

        let mount = ConfinedMount::attach(
            &source,
            &root,
            Path::new("media/startos/volume"),
            MountType::ReadWrite,
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read(mount.path().join("marker")).unwrap(),
            b"mounted"
        );
        assert_eq!(
            std::fs::read(rootfs.join("media/startos/volume/marker")).unwrap(),
            b"mounted"
        );
        std::fs::rename(rootfs.join("media"), rootfs.join("moved")).unwrap();
        std::os::unix::fs::symlink(&outside, rootfs.join("media")).unwrap();
        mount.unmount(true).await.unwrap();
        assert!(!rootfs.join("moved/startos/volume").exists());
        assert_eq!(std::fs::read(source.join("marker")).unwrap(), b"mounted");

        assert!(
            ConfinedMount::attach(
                &source,
                &root,
                Path::new("media/startos/volume"),
                MountType::ReadWrite,
            )
            .await
            .is_err()
        );
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    }

    #[tokio::test]
    #[ignore = "requires root + mount privileges"]
    async fn readonly_attachment_keeps_a_writable_source_writable() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source");
        let rootfs = tmp.path().join("rootfs");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&rootfs).unwrap();
        let root = Dir::open(&rootfs).unwrap();
        let mount = ConfinedMount::attach(&source, &root, Path::new("data"), MountType::ReadOnly)
            .await
            .unwrap();
        std::fs::write(source.join("marker"), b"source is writable").unwrap();
        assert_eq!(
            std::fs::write(mount.path().join("marker"), b"write through attachment")
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EROFS)
        );
        mount.unmount(true).await.unwrap();
        assert_eq!(
            std::fs::read(source.join("marker")).unwrap(),
            b"source is writable"
        );
    }
}
