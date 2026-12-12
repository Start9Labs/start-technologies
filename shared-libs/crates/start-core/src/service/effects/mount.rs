use std::collections::BTreeMap;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::FutureExt;
use rust_i18n::t;

#[cfg(target_os = "linux")]
use crate::DATA_DIR;
use crate::disk::mount::filesystem::bind::FileType;
use crate::disk::mount::filesystem::idmapped::IdMap;
#[cfg(target_os = "linux")]
use crate::disk::mount::filesystem::syscall::userns_fd_from_idmap;
use crate::disk::mount::filesystem::syscall::{
    create_literal, open_beneath, open_literal_dir, open_literal_entry,
};
use crate::disk::mount::guard::GenericMountGuard;
#[cfg(target_os = "linux")]
use crate::lxc::service_idmap;
use crate::rpc_continuations::Guid;
use crate::service::effects::prelude::*;
use crate::service::persistent_container::{PersistentContainer, Subcontainer};
use crate::shared_volumes::SharedVolumeId;
use crate::shared_volumes::mounts::confined_relative;
#[cfg(target_os = "linux")]
use crate::volume::data_dir;
use crate::{PackageId, VolumeId};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, VisitVariants)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum MountSource {
    /// A volume of the calling package.
    Volume { id: VolumeId },
    /// The calling package's static assets. Always read-only.
    Assets,
    /// A volume of another installed package.
    Dependency {
        package_id: PackageId,
        volume_id: VolumeId,
    },
    /// A shared volume granted to the calling package.
    SharedVolume { id: SharedVolumeId },
}

rpc_toolkit::reflect_ts!(MountSource);
rpc_toolkit::ts_export!(MountSource, namespaces = [""]);

#[derive(Debug, Clone, Serialize, Deserialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct MountParams {
    /// Unset places the mountpoint relative to the service container's root.
    #[serde(default)]
    pub subcontainer: Option<Guid>,
    pub mountpoint: PathBuf,
    pub source: MountSource,
    /// The path within the source to mount. Unset mounts the whole source.
    #[serde(default)]
    pub subpath: Option<PathBuf>,
    pub readonly: bool,
    #[serde(default)]
    pub filetype: FileType,
    /// Remaps on-disk ids before the container's base map. CIFS sources ignore it.
    #[serde(default)]
    pub idmap: Vec<IdMap>,
}

rpc_toolkit::reflect_ts!(MountParams);
rpc_toolkit::ts_export!(MountParams, namespaces = [""]);

#[derive(Debug, Clone, Serialize, Deserialize, VisitVariants)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum MountResult {
    Mounted {
        /// Identifies the attachment to `refresh-mount` until the mountpoint is mounted again.
        attachment: Guid,
    },
    /// Only a shared volume's backing source can be unavailable.
    Unavailable { reason: MountUnavailableReason },
}

rpc_toolkit::reflect_ts!(MountResult);
rpc_toolkit::ts_export!(MountResult, namespaces = [""]);

#[derive(Debug, Clone, Serialize, Deserialize, VisitVariants)]
#[serde(rename_all = "camelCase")]
pub enum MountUnavailableReason {
    SourceUnavailable,
    Timeout,
}

rpc_toolkit::reflect_ts!(MountUnavailableReason);

#[derive(Debug, Clone, Serialize, Deserialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct RefreshMountParams {
    #[serde(default)]
    pub subcontainer: Option<Guid>,
    pub mountpoint: PathBuf,
    /// The identity the mount returned.
    pub attachment: Guid,
}

rpc_toolkit::reflect_ts!(RefreshMountParams);
rpc_toolkit::ts_export!(RefreshMountParams, namespaces = [""]);

/// The mountpoint's owner key. Rejects a path that leaves its root.
async fn owner_key(
    container: &PersistentContainer,
    subcontainer: Option<Guid>,
    mountpoint: &Path,
) -> Result<MountKey, Error> {
    let pid = container
        .lxc_container
        .get()
        .or_not_found("lxc container")?
        .pid()
        .await?;
    let (host, service, subcontainers) = {
        let subcontainers = container.subcontainers.lock().await;
        (
            open_beneath(
                host_target_root(container, &subcontainers, subcontainer.as_ref())?,
                Path::new(""),
            )?,
            open_beneath(
                &service_root(pid),
                service_target_root(&subcontainers, subcontainer.as_ref())?,
            )?,
            subcontainers
                .iter()
                .map(|(guid, subcontainer)| (guid.clone(), subcontainer.rel.clone()))
                .collect::<Vec<_>>(),
        )
    };
    let mountpoint = mountpoint.to_owned();
    tokio::task::spawn_blocking(move || {
        use std::os::fd::AsFd;
        mountpoints::owner_key(
            host.as_fd(),
            service.as_fd(),
            subcontainers
                .iter()
                .map(|(guid, rel)| (guid, rel.as_path())),
            subcontainer,
            &mountpoint,
        )
    })
    .await
    .with_kind(ErrorKind::Unknown)?
}

/// Mounts a package resource in the service container.
/// A same-type bind replacement preserves the entry underneath.
pub async fn mount(context: EffectContext, mut params: MountParams) -> Result<MountResult, Error> {
    params.subpath = params
        .subpath
        .as_deref()
        .map(confined_relative)
        .transpose()?;
    tokio::spawn(async move {
        let service = context.deref()?;
        let container = &service.seed.persistent_container;
        (params.subcontainer, params.mountpoint) =
            owner_key(container, params.subcontainer.take(), &params.mountpoint).await?;
        let mut attachment = container
            .mountpoints
            .lock((params.subcontainer.clone(), params.mountpoint.clone()))
            .await;
        let placed = match &params.source {
            MountSource::SharedVolume { id } => {
                super::shared_volumes::mount(&context, id, &params, &mut attachment.package_data)
                    .await?
            }
            _ => {
                let file = mount_package_data(&context, &params).await?;
                attachment.package_data = true;
                Ok(file)
            }
        };
        drop(service);
        let params = Arc::new(params);
        let id = attachment
            .replace(
                placed.as_ref().ok().cloned().flatten(),
                Box::new(move || {
                    let context = context.clone();
                    let params = params.clone();
                    async move { refresh(&context, &params).await }.boxed()
                }),
            )
            .await?;
        Ok(match placed {
            Ok(_) => MountResult::Mounted { attachment: id },
            Err(reason) => MountResult::Unavailable { reason },
        })
    })
    .await
    .with_kind(ErrorKind::Cancelled)?
}

/// Reconciles a current file mount with its source.
/// False when the identity no longer names a watched attachment.
pub async fn refresh_mount(
    context: EffectContext,
    RefreshMountParams {
        subcontainer,
        mountpoint,
        attachment,
    }: RefreshMountParams,
) -> Result<bool, Error> {
    tokio::spawn(async move {
        let service = context.deref()?;
        let container = &service.seed.persistent_container;
        let key = match owner_key(container, subcontainer, &mountpoint).await {
            Err(error) if matches!(error.kind, ErrorKind::NotFound) => return Ok(false),
            key => key?,
        };
        let mountpoints = container.mountpoints.clone();
        drop(service);
        mountpoints.refresh(&key, &attachment).await
    })
    .await
    .with_kind(ErrorKind::Cancelled)?
}

/// Places the source again, returning the file it shows.
async fn refresh(
    context: &EffectContext,
    params: &MountParams,
) -> Result<Option<PlacedFile>, Error> {
    match &params.source {
        MountSource::SharedVolume { id } => Ok(super::shared_volumes::mount(
            context, id, params, &mut false,
        )
        .await?
        .ok()
        .flatten()),
        _ => mount_package_data(context, params).await,
    }
}

#[cfg(target_os = "linux")]
fn package_volume_root(
    service: &crate::service::Service,
    source: &MountSource,
) -> Result<PathBuf, Error> {
    let container = &service.seed.persistent_container;
    match source {
        MountSource::Volume { id } => {
            container
                .volumes
                .get(id)
                .ok_or_else(|| volume_missing(&service.seed.id, id))?;
            Ok(data_dir(DATA_DIR, &service.seed.id, id))
        }
        MountSource::Dependency {
            package_id,
            volume_id,
        } => {
            let dir = data_dir(DATA_DIR, package_id, volume_id);
            if std::fs::metadata(&dir).is_err() {
                return Err(volume_missing(package_id, volume_id));
            }
            Ok(dir)
        }
        _ => unreachable!("only package volumes have data roots"),
    }
}

#[cfg(target_os = "linux")]
fn volume_missing(package: &PackageId, volume: &VolumeId) -> Error {
    Error::new(
        eyre!(
            "{}",
            t!(
                "service.effects.mount.volume-missing",
                package = package,
                volume = volume
            )
        ),
        ErrorKind::NotFound,
    )
}

/// The host directory below which a container's mountpoints resolve.
pub(super) fn host_target_root<'a>(
    container: &'a PersistentContainer,
    subcontainers: &'a BTreeMap<Guid, Subcontainer>,
    subcontainer: Option<&Guid>,
) -> Result<&'a Path, Error> {
    Ok(match subcontainer {
        Some(guid) => subcontainers
            .get(guid)
            .or_not_found("subcontainer")?
            .attached
            .path(),
        None => container
            .lxc_container
            .get()
            .or_not_found("lxc container")?
            .rootfs_dir(),
    })
}

/// The service container's root as its mount namespace shows it.
pub(super) fn service_root(pid: u32) -> PathBuf {
    PathBuf::from(format!("/proc/{pid}/root"))
}

/// The directory below which a container's mountpoints resolve, relative to the service root.
pub(super) fn service_target_root<'a>(
    subcontainers: &'a BTreeMap<Guid, Subcontainer>,
    subcontainer: Option<&Guid>,
) -> Result<&'a Path, Error> {
    Ok(match subcontainer {
        Some(guid) => &subcontainers.get(guid).or_not_found("subcontainer")?.rel,
        None => Path::new(""),
    })
}

fn view_mismatch() -> Error {
    Error::new(
        eyre!("{}", t!("service.effects.mount.mountpoint-view-mismatch")),
        ErrorKind::InvalidRequest,
    )
}

fn errno(error: &Error) -> Option<i32> {
    error
        .source
        .downcast_ref::<std::io::Error>()
        .and_then(|e| e.raw_os_error())
}

/// Whether the error reports an absent entry.
pub(crate) fn missing(error: &Error) -> bool {
    errno(error) == Some(libc::ENOENT)
}

fn through_no_symlink(opened: Result<OwnedFd, Error>) -> Result<OwnedFd, Error> {
    opened.map_err(|error| {
        if errno(&error) == Some(libc::ELOOP) {
            view_mismatch()
        } else {
            error
        }
    })
}

/// Pins the entry at a resolved mount path. A symlink on the path is a view mismatch.
pub(crate) fn open_resolved_entry(root: BorrowedFd, relative: &Path) -> Result<OwnedFd, Error> {
    through_no_symlink(open_literal_entry(root, relative))
}

/// Pins the directory at a resolved mount path. A symlink on the path is a view mismatch.
pub(crate) fn open_resolved_dir(root: BorrowedFd, relative: &Path) -> Result<OwnedFd, Error> {
    through_no_symlink(open_literal_dir(root, relative))
}

/// Creates and pins the entry at a resolved mount path. A symlink on the path is a view mismatch.
pub(crate) fn create_resolved(
    root: BorrowedFd,
    relative: &Path,
    directory: bool,
) -> Result<OwnedFd, Error> {
    through_no_symlink(create_literal(root, relative, directory))
}

pub(crate) fn invalid_mount_type() -> Error {
    Error::new(
        eyre!("{}", t!("service.effects.mount.invalid-mount-type")),
        ErrorKind::InvalidRequest,
    )
}

/// Unset accepts a target of either kind.
pub(super) fn detach_package_data(
    target_root: &Path,
    mountpoint: &Path,
    directory: Option<bool>,
) -> Result<(), Error> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsFd;
        place::detach(
            open_beneath(target_root, Path::new(""))?.as_fd(),
            mountpoint,
            directory,
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (target_root, mountpoint, directory);
        Err(mounts_require_linux())
    }
}

/// Prepares the detached bind before retiring a shared-volume mountpoint.
#[cfg(target_os = "linux")]
async fn mount_package_data(
    context: &EffectContext,
    params: &MountParams,
) -> Result<Option<PlacedFile>, Error> {
    use std::os::fd::AsFd;

    let service = context.deref()?;
    let container = &service.seed.persistent_container;
    let rootfs = {
        let subcontainers = container.subcontainers.lock().await;
        open_beneath(
            host_target_root(container, &subcontainers, params.subcontainer.as_ref())?,
            Path::new(""),
        )?
    };
    let userns = userns_fd_from_idmap(&service_idmap(&params.idmap)).await?;
    let source = params.source.clone();
    let subpath = params.subpath.clone().unwrap_or_default();
    let mountpoint = params.mountpoint.clone();
    let filetype = params.filetype.clone();
    let readonly = params.readonly || matches!(source, MountSource::Assets);
    let worker_service = service.clone();
    let (prepared, file) = tokio::task::spawn_blocking(move || {
        let volume;
        let (source_root, create_source, path) = match &source {
            MountSource::Assets => (
                worker_service
                    .seed
                    .persistent_container
                    .assets_root
                    .as_ref()
                    .or_not_found("assets")?
                    .as_fd(),
                false,
                None,
            ),
            source => {
                let path = package_volume_root(&worker_service, source)?;
                volume = open_beneath(&path, Path::new(""))?;
                (
                    volume.as_fd(),
                    matches!(source, MountSource::Volume { .. }) || !readonly,
                    Some(path.join(&subpath)),
                )
            }
        };
        let prepared = place::prepare_bind(
            source_root,
            &subpath,
            create_source,
            rootfs,
            mountpoint,
            filetype,
            readonly,
            userns.as_fd(),
        )?;
        let file = path
            .zip(prepared.file())
            .map(|(path, file)| PlacedFile::opened(path, file))
            .transpose()?;
        Ok::<_, Error>((prepared, file))
    })
    .await
    .with_kind(ErrorKind::Unknown)??;
    let mut mounts = container.shared_volumes.lock().await;
    let subcontainers = container.subcontainers.lock().await;
    host_target_root(container, &subcontainers, params.subcontainer.as_ref())?;
    mounts
        .remove(params.subcontainer.as_ref(), &params.mountpoint)
        .await?;
    drop(mounts);
    tokio::task::spawn_blocking(move || prepared.attach())
        .await
        .with_kind(ErrorKind::Unknown)??;
    drop(subcontainers);
    Ok(file)
}

#[cfg(not(target_os = "linux"))]
async fn mount_package_data(
    _: &EffectContext,
    _: &MountParams,
) -> Result<Option<PlacedFile>, Error> {
    Err(mounts_require_linux())
}

#[cfg(not(target_os = "linux"))]
fn mounts_require_linux() -> Error {
    Error::new(eyre!("mounts require Linux"), ErrorKind::Filesystem)
}

#[cfg(target_os = "linux")]
pub(super) mod place {
    use std::ffi::OsString;
    use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
    use std::path::{Path, PathBuf};

    use rust_i18n::t;

    use super::{
        create_resolved, invalid_mount_type, missing, open_resolved_dir, open_resolved_entry,
    };
    use crate::disk::mount::filesystem::bind::FileType;
    use crate::disk::mount::filesystem::syscall::{
        DetachedMount, create_beneath, open_beneath_entry, open_in_root_entry,
        open_tree_attr_idmap_fd, same_mount, unmount_fd,
    };
    use crate::prelude::*;
    use crate::shared_volumes::mounts::is_directory;

    /// The host path of an open descriptor.
    pub(crate) fn fd_path(file: BorrowedFd) -> Result<PathBuf, Error> {
        Ok(std::fs::read_link(format!(
            "/proc/self/fd/{}",
            file.as_raw_fd()
        ))?)
    }

    /// The deepest existing entry along a path and the missing names below it.
    fn deepest_entry(
        root: BorrowedFd,
        relative: &Path,
        open: fn(BorrowedFd, &Path) -> Result<OwnedFd, Error>,
    ) -> Result<(OwnedFd, Vec<OsString>), Error> {
        let mut existing = relative.to_owned();
        let mut absent = Vec::new();
        loop {
            match open(root, &existing) {
                Ok(entry) => {
                    absent.reverse();
                    return Ok((entry, absent));
                }
                Err(error) if missing(&error) && existing.file_name().is_some() => {
                    absent.extend(existing.file_name().map(ToOwned::to_owned));
                    existing.pop();
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// The path an entry resolves to beneath the root, relative to it.
    /// Missing trailing components keep their names.
    pub(crate) fn resolve(root: BorrowedFd, relative: &Path) -> Result<PathBuf, Error> {
        let (entry, absent) = deepest_entry(root, relative, open_in_root_entry)?;
        let mut resolved = fd_path(entry.as_fd())?
            .strip_prefix(fd_path(root)?)
            .with_kind(ErrorKind::Filesystem)?
            .to_owned();
        resolved.extend(absent);
        Ok(resolved)
    }

    /// Rejects a path that does not resolve to the resolved path beneath the root.
    pub(crate) fn require_resolution(
        root: BorrowedFd,
        relative: &Path,
        resolved: &Path,
    ) -> Result<(), Error> {
        let (entry, absent) = deepest_entry(root, relative, open_in_root_entry)?;
        let (literal, literal_absent) = deepest_entry(root, resolved, open_resolved_entry)?;
        if absent != literal_absent || !same_entry(entry.as_fd(), literal.as_fd())? {
            return Err(super::view_mismatch());
        }
        Ok(())
    }

    fn same_entry(left: BorrowedFd, right: BorrowedFd) -> Result<bool, Error> {
        let left_stat = nix::sys::stat::fstat(left).with_kind(ErrorKind::Filesystem)?;
        let right_stat = nix::sys::stat::fstat(right).with_kind(ErrorKind::Filesystem)?;
        Ok(
            (left_stat.st_dev, left_stat.st_ino) == (right_stat.st_dev, right_stat.st_ino)
                && same_mount(left, right)?,
        )
    }

    fn invalid_mount_location() -> Error {
        Error::new(
            eyre!("{}", t!("service.effects.mount.invalid-mount-location")),
            ErrorKind::InvalidRequest,
        )
    }

    /// A mount target must resolve strictly below the container root.
    pub(crate) fn require_descendant(root: BorrowedFd, target: BorrowedFd) -> Result<(), Error> {
        let root_stat = nix::sys::stat::fstat(root).with_kind(ErrorKind::Filesystem)?;
        let target_stat = nix::sys::stat::fstat(target).with_kind(ErrorKind::Filesystem)?;
        if (root_stat.st_dev, root_stat.st_ino) == (target_stat.st_dev, target_stat.st_ino)
            && same_mount(root, target)?
        {
            return Err(invalid_mount_location());
        }
        Ok(())
    }

    fn mounted(rootfs: BorrowedFd, location: &Path, target: &OwnedFd) -> Result<bool, Error> {
        let parent = open_resolved_dir(rootfs, location.parent().unwrap_or(Path::new("")))?;
        Ok(!same_mount(parent.as_fd(), target.as_fd())?)
    }

    /// Detaches the top mount at a location below the container root.
    pub(crate) fn detach(
        rootfs: BorrowedFd,
        location: &Path,
        directory: Option<bool>,
    ) -> Result<(), Error> {
        let Some(target) = target_of_kind(rootfs, location, directory)? else {
            return Ok(());
        };
        if mounted(rootfs, location, &target)? {
            unmount_fd(target.as_fd())?;
        }
        Ok(())
    }

    fn target_of_kind(
        rootfs: BorrowedFd,
        location: &Path,
        directory: Option<bool>,
    ) -> Result<Option<OwnedFd>, Error> {
        location.file_name().ok_or_else(invalid_mount_location)?;
        let target = match open_resolved_entry(rootfs, location) {
            Err(error) if missing(&error) => return Ok(None),
            target => target?,
        };
        require_descendant(rootfs, target.as_fd())?;
        if let Some(directory) = directory {
            if is_directory(target.as_fd())? != directory {
                return Err(invalid_mount_type());
            }
        }
        Ok(Some(target))
    }

    pub(crate) struct PreparedBind {
        detached: DetachedMount,
        rootfs: OwnedFd,
        location: PathBuf,
        directory: bool,
        file: Option<OwnedFd>,
    }

    /// Checks the mountpoint and prepares a bind without modifying the active mount.
    pub(crate) fn prepare_bind(
        source_root: BorrowedFd,
        subpath: &Path,
        create_source: bool,
        rootfs: OwnedFd,
        location: PathBuf,
        filetype: FileType,
        readonly: bool,
        userns: BorrowedFd,
    ) -> Result<PreparedBind, Error> {
        let source = match open_beneath_entry(source_root, subpath) {
            Err(error) if missing(&error) && create_source => {
                create_beneath(source_root, subpath, !matches!(filetype, FileType::File))?
            }
            source => source?,
        };
        let directory = is_directory(source.as_fd())?;
        if matches!(filetype, FileType::File) && directory
            || matches!(filetype, FileType::Directory) && !directory
        {
            return Err(invalid_mount_type());
        }
        target_of_kind(rootfs.as_fd(), &location, Some(directory))?;
        let detached =
            DetachedMount::from_fd(open_tree_attr_idmap_fd(source.as_fd(), userns, true)?);
        detached.configure_bind(readonly)?;
        Ok(PreparedBind {
            detached,
            rootfs,
            location,
            directory,
            file: (!directory).then_some(source),
        })
    }

    impl PreparedBind {
        /// The source when it is a file.
        pub(crate) fn file(&self) -> Option<BorrowedFd<'_>> {
            self.file.as_ref().map(|file| file.as_fd())
        }

        /// Replaces a same-type mount without exposing the entry beneath it.
        pub(crate) fn attach(self) -> Result<(), Error> {
            let rootfs = self.rootfs.as_fd();
            let location = &self.location;
            let target =
                if let Some(existing) = target_of_kind(rootfs, location, Some(self.directory))? {
                    if mounted(rootfs, location, &existing)? {
                        self.detached.attach_beneath_fd(existing.as_fd())?;
                        unmount_fd(existing.as_fd())?;
                        return Ok(());
                    }
                    existing
                } else {
                    let target = create_resolved(rootfs, location, self.directory)?;
                    require_descendant(rootfs, target.as_fd())?;
                    target
                };
            self.detached.attach_to_fd(target.as_fd())?;
            Ok(())
        }
    }

    #[cfg(test)]
    pub(crate) fn bind_replacing(
        source_root: BorrowedFd,
        subpath: &Path,
        create_source: bool,
        rootfs: BorrowedFd,
        location: &Path,
        filetype: FileType,
        readonly: bool,
        userns: BorrowedFd,
    ) -> Result<(), Error> {
        prepare_bind(
            source_root,
            subpath,
            create_source,
            rootfs.try_clone_to_owned()?,
            location.to_owned(),
            filetype,
            readonly,
            userns,
        )?
        .attach()
    }
}

pub(crate) mod mountpoints;
use mountpoints::MountKey;
pub(crate) use mountpoints::{Mountpoints, PlacedFile};

#[cfg(all(test, target_os = "linux"))]
mod tests;
