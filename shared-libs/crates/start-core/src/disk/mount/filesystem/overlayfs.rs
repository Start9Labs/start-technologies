use std::fmt::Display;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use digest::Digest;
use itertools::Itertools;
use sha2::Sha256;

use crate::disk::mount::filesystem::{FileSystem, MountType, ReadWrite, syscall};
use crate::disk::mount::guard::{GenericMountGuard, MountGuard, MountLease};
use crate::disk::mount::util::sync_filesystem;
use crate::prelude::*;
use crate::util::cleanup::spawn_filesystem_cleanup;
use crate::util::io::TmpDir;

#[cfg(test)]
mod tests;

pub struct OverlayFs<P0: AsRef<Path>, P1: AsRef<Path>, P2: AsRef<Path>> {
    lower: Vec<P0>,
    upper: P1,
    work: P2,
}
impl<P0: AsRef<Path>, P1: AsRef<Path>, P2: AsRef<Path>> OverlayFs<P0, P1, P2> {
    /// Lower layers are ordered top to bottom.
    pub fn new(lower: Vec<P0>, upper: P1, work: P2) -> Self {
        Self { lower, upper, work }
    }
}
impl<P0: AsRef<Path> + Send + Sync, P1: AsRef<Path> + Send + Sync, P2: AsRef<Path> + Send + Sync>
    FileSystem for OverlayFs<P0, P1, P2>
{
    fn mount_type(&self) -> Option<impl AsRef<str>> {
        Some("overlay")
    }
    async fn source(&self) -> Result<Option<impl AsRef<Path>>, Error> {
        Ok(Some("overlay"))
    }
    fn mount_options(&self) -> impl IntoIterator<Item = impl Display> {
        [
            Box::new(lazy_format!(
                "lowerdir={}",
                self.lower.iter().map(|p| p.as_ref().display()).join(":")
            )) as Box<dyn Display>,
            Box::new(lazy_format!("upperdir={}", self.upper.as_ref().display())),
            Box::new(lazy_format!("workdir={}", self.work.as_ref().display())),
        ]
    }
    async fn pre_mount(&self, mountpoint: &Path, _: MountType) -> Result<(), Error> {
        tokio::fs::create_dir_all(self.upper.as_ref()).await?;
        tokio::fs::create_dir_all(self.work.as_ref()).await?;
        tokio::fs::create_dir_all(mountpoint).await?;
        Ok(())
    }
    async fn source_hash(&self) -> Result<digest::Output<Sha256>, Error> {
        tokio::fs::create_dir_all(self.upper.as_ref()).await?;
        tokio::fs::create_dir_all(self.work.as_ref()).await?;
        let mut sha = Sha256::new();
        sha.update("OverlayFs");
        for lower in &self.lower {
            sha.update(
                tokio::fs::canonicalize(lower.as_ref())
                    .await
                    .with_ctx(|_| {
                        (
                            crate::ErrorKind::Filesystem,
                            lower.as_ref().display().to_string(),
                        )
                    })?
                    .as_os_str()
                    .as_bytes(),
            );
            sha.update(b"\0");
        }
        sha.update(
            tokio::fs::canonicalize(self.upper.as_ref())
                .await
                .with_ctx(|_| {
                    (
                        crate::ErrorKind::Filesystem,
                        self.upper.as_ref().display().to_string(),
                    )
                })?
                .as_os_str()
                .as_bytes(),
        );
        sha.update(b"\0");
        sha.update(
            tokio::fs::canonicalize(self.work.as_ref())
                .await
                .with_ctx(|_| {
                    (
                        crate::ErrorKind::Filesystem,
                        self.upper.as_ref().display().to_string(),
                    )
                })?
                .as_os_str()
                .as_bytes(),
        );
        sha.update(b"\0");
        Ok(sha.finalize())
    }
}

/// Upper and work directories that survive unmount, with a mapped filesystem ID.
pub(crate) struct PersistentOverlayUpper {
    pub(crate) upper: OwnedFd,
    pub(crate) work: OwnedFd,
    pub(crate) creator_id: u32,
}

#[derive(Debug)]
pub struct OverlayGuard<G: GenericMountGuard> {
    lower: Option<G>,
    upper: Option<TmpDir>,
    inner_guard: MountGuard,
}
impl<G: GenericMountGuard> OverlayGuard<G> {
    /// Lower layers are top to bottom: `pre`, then `guard`, then `post`.
    /// Mount construction retains its backing guards across caller cancellation.
    pub async fn mount_layers<P: AsRef<Path>>(
        pre: &[P],
        guard: G,
        post: &[P],
        mountpoint: impl AsRef<Path>,
    ) -> Result<Self, Error> {
        let pre = pre
            .iter()
            .map(|path| path.as_ref().to_owned())
            .collect::<Vec<_>>();
        let post = post
            .iter()
            .map(|path| path.as_ref().to_owned())
            .collect::<Vec<_>>();
        let mountpoint = mountpoint.as_ref().to_owned();
        spawn_filesystem_cleanup(async move {
            let upper = TmpDir::new().await?;
            let inner_guard = MountGuard::mount(
                &OverlayFs::new(
                    pre.into_iter()
                        .chain([guard.path().to_owned()])
                        .chain(post)
                        .collect(),
                    upper.as_ref().join("upper"),
                    upper.as_ref().join("work"),
                ),
                mountpoint,
                ReadWrite,
            )
            .await?;
            Ok(Self {
                lower: Some(guard),
                upper: Some(upper),
                inner_guard,
            })
        })
        .await
        .with_kind(ErrorKind::Unknown)?
    }
    /// Mounts pinned lower layers over the base and then any host layers.
    /// Construction and disposal retain backing guards and leases across caller cancellation.
    pub(crate) async fn mount_pinned_layers<P: AsRef<Path> + Sync>(
        pre: Vec<OwnedFd>,
        guard: G,
        post: &[P],
        persist: Option<PersistentOverlayUpper>,
        lease: MountLease,
        mountpoint: &Path,
    ) -> Result<Self, Error> {
        enum Upper {
            Temporary(TmpDir),
            Persistent(PersistentOverlayUpper),
        }
        let post = post
            .iter()
            .map(|p| p.as_ref().to_owned())
            .collect::<Vec<_>>();
        let mountpoint = mountpoint.to_owned();
        spawn_filesystem_cleanup(async move {
            let upper = match persist {
                Some(layer) => Upper::Persistent(layer),
                None => Upper::Temporary(TmpDir::new().await?),
            };
            let (pending, guard, upper) = tokio::task::spawn_blocking(move || {
                let pin = |p: &Path| syscall::open_beneath(p, Path::new(""));
                let base = pin(guard.path())?;
                let post = post.iter().map(|p| pin(p)).collect::<Result<Vec<_>, _>>()?;
                let lower = pre
                    .into_iter()
                    .chain([base])
                    .chain(post)
                    .collect::<Vec<_>>();
                let (mount, upper) = match upper {
                    Upper::Temporary(dir) => {
                        let (upper, work) = (dir.join("upper"), dir.join("work"));
                        std::fs::create_dir(&upper)?;
                        std::fs::create_dir(&work)?;
                        let mount = syscall::create_overlay(
                            &lower,
                            pin(&upper)?.as_fd(),
                            pin(&work)?.as_fd(),
                        )?;
                        (mount, Some(dir))
                    }
                    Upper::Persistent(PersistentOverlayUpper {
                        upper,
                        work,
                        creator_id,
                    }) => {
                        let mount = syscall::with_fs_ids(creator_id, creator_id, move || {
                            syscall::create_overlay(&lower, upper.as_fd(), work.as_fd())
                        })?;
                        (mount, None)
                    }
                };
                Ok::<_, Error>(((mount, lease), guard, upper))
            })
            .await
            .with_kind(ErrorKind::Unknown)??;
            let inner_guard = MountGuard::attach_detached(pending, &mountpoint).await?;
            Ok(Self {
                lower: Some(guard),
                upper,
                inner_guard,
            })
        })
        .await
        .with_kind(ErrorKind::Unknown)?
    }
    pub async fn mount(lower: G, mountpoint: impl AsRef<Path>) -> Result<Self, Error> {
        Self::mount_layers::<&Path>(&[], lower, &[], mountpoint).await
    }
    pub async fn unmount(mut self, delete_mountpoint: bool) -> Result<(), Error> {
        sync_filesystem(self.inner_guard.path()).await?;
        self.inner_guard.take().unmount(delete_mountpoint).await?;
        if let Some(lower) = self.lower.take() {
            lower.unmount().await?;
        }
        if let Some(upper) = self.upper.take() {
            upper.delete().await?;
        }
        Ok(())
    }
    pub fn take(&mut self) -> Self {
        Self {
            lower: self.lower.take(),
            upper: self.upper.take(),
            inner_guard: self.inner_guard.take(),
        }
    }
}
impl<G: GenericMountGuard> GenericMountGuard for OverlayGuard<G> {
    fn path(&self) -> &Path {
        self.inner_guard.path()
    }
    async fn unmount(self) -> Result<(), Error> {
        self.unmount(false).await
    }
}
impl<G: GenericMountGuard> Drop for OverlayGuard<G> {
    fn drop(&mut self) {
        let lower = self.lower.take();
        let upper = self.upper.take();
        let guard = self.inner_guard.take();
        if lower.is_some() || upper.is_some() || guard.is_mounted() {
            let _ = spawn_filesystem_cleanup(async move {
                if guard.is_mounted() {
                    sync_filesystem(guard.path()).await.log_err();
                }
                guard.unmount(false).await.log_err();
                if let Some(lower) = lower {
                    lower.unmount().await.log_err();
                }
                if let Some(upper) = upper {
                    upper.delete().await.log_err();
                }
            });
        }
    }
}
