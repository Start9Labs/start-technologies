use std::fmt::Display;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use digest::Digest;
use itertools::Itertools;
use sha2::Sha256;

use crate::disk::mount::filesystem::{
    FileSystem, MountType, ReadOnly, ReadWrite, default_mount_impl, syscall,
};
use crate::disk::mount::guard::{GenericMountGuard, MountGuard};
use crate::disk::mount::util::sync_filesystem;
use crate::prelude::*;
use crate::util::io::TmpDir;

pub struct OverlayFs<P0: AsRef<Path>, P1: AsRef<Path>, P2: AsRef<Path>> {
    lower: Vec<P0>,
    upper: P1,
    work: P2,
    creator_id: Option<u32>,
}
impl<P0: AsRef<Path>, P1: AsRef<Path>, P2: AsRef<Path>> OverlayFs<P0, P1, P2> {
    /// layers are top to bottom
    pub fn new(lower: Vec<P0>, upper: P1, work: P2) -> Self {
        Self {
            lower,
            upper,
            work,
            creator_id: None,
        }
    }
    /// Filesystem UID and GID overlayfs accesses its layers with, in place of the mounter's.
    /// An idmapped upper layer requires one its idmap maps.
    pub fn with_creator_id(mut self, id: u32) -> Self {
        self.creator_id = Some(id);
        self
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
    async fn mount<P: AsRef<Path> + Send>(
        &self,
        mountpoint: P,
        mount_type: MountType,
    ) -> Result<(), Error> {
        let Some(id) = self.creator_id else {
            return default_mount_impl(self, mountpoint, mount_type).await;
        };
        self.pre_mount(mountpoint.as_ref(), mount_type).await?;
        let options = self.mount_options().into_iter().join(",");
        let mountpoint = mountpoint.as_ref().to_owned();
        tokio::task::spawn_blocking(move || {
            syscall::mount_with_fs_ids(
                "overlay",
                &options,
                &mountpoint,
                mount_type == ReadOnly,
                id,
                id,
            )
        })
        .await
        .with_kind(ErrorKind::Unknown)?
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

#[derive(Debug)]
pub struct OverlayGuard<G: GenericMountGuard> {
    lower: Option<G>,
    upper: Option<TmpDir>,
    inner_guard: MountGuard,
}
impl<G: GenericMountGuard> OverlayGuard<G> {
    fn layers<'a, P: AsRef<Path>>(pre: &'a [P], guard: &'a G, post: &'a [P]) -> Vec<&'a Path> {
        std::iter::empty()
            .chain(pre.iter().map(|p| p.as_ref()))
            .chain([guard.path()])
            .chain(post.iter().map(|p| p.as_ref()))
            .collect()
    }
    /// Lower layers are top to bottom: `pre`, then `guard`, then `post`.
    pub async fn mount_layers<P: AsRef<Path>>(
        pre: &[P],
        guard: G,
        post: &[P],
        mountpoint: impl AsRef<Path>,
    ) -> Result<Self, Error> {
        let upper = TmpDir::new().await?;
        let inner_guard = MountGuard::mount(
            &OverlayFs::new(
                Self::layers(pre, &guard, post),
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
    }
    /// Mounts over a caller-owned upper layer, which outlives the mount.
    /// Layer access uses `creator_id` as its filesystem UID and GID.
    pub async fn mount_layers_persistent<P: AsRef<Path>>(
        pre: &[P],
        guard: G,
        post: &[P],
        upper: &Path,
        work: &Path,
        creator_id: u32,
        mountpoint: impl AsRef<Path>,
    ) -> Result<Self, Error> {
        let inner_guard = MountGuard::mount(
            &OverlayFs::new(Self::layers(pre, &guard, post), upper, work)
                .with_creator_id(creator_id),
            mountpoint,
            ReadWrite,
        )
        .await?;
        Ok(Self {
            lower: Some(guard),
            upper: None,
            inner_guard,
        })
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
            tokio::spawn(async move {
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
