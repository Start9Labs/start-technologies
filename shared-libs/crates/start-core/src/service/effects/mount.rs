use std::path::{Path, PathBuf};

use rust_i18n::t;

use crate::disk::mount::filesystem::bind::FileType;
use crate::disk::mount::filesystem::idmapped::IdMap;
use crate::disk::mount::filesystem::syscall::{open_beneath, userns_fd_from_idmap};
use crate::disk::mount::guard::GenericMountGuard;
use crate::lxc::service_idmap;
use crate::rpc_continuations::Guid;
use crate::service::effects::prelude::*;
use crate::shared_volumes::SharedVolumeId;
use crate::shared_volumes::mounts::confined_relative;
use crate::volume::data_dir;
use crate::{DATA_DIR, PackageId, VolumeId};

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
    Mounted,
    /// Only a shared volume's backing source can be unavailable.
    Unavailable {
        reason: MountUnavailableReason,
    },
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

/// Mounts a package resource in the service container.
/// A same-type bind replacement preserves the entry underneath.
pub async fn mount(context: EffectContext, mut params: MountParams) -> Result<MountResult, Error> {
    params.mountpoint = confined_relative(&params.mountpoint)?;
    params.subpath = params.subpath.as_deref().map(confined_relative).transpose()?;
    tokio::spawn(async move {
        let result = mount_once(&context, &params).await?;
        watch_file_source(context, params).await?;
        Ok(result)
    })
    .await
    .with_kind(ErrorKind::Cancelled)?
}

/// Places the mount without changing the mountpoint's file watch.
async fn mount_once(context: &EffectContext, params: &MountParams) -> Result<MountResult, Error> {
    match &params.source {
        MountSource::SharedVolume { id } => super::shared_volumes::mount(context, id, params).await,
        _ => {
            mount_package_data(context, params).await?;
            Ok(MountResult::Mounted)
        }
    }
}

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

async fn mount_package_data(context: &EffectContext, params: &MountParams) -> Result<(), Error> {
    let service = context.deref()?;
    let container = &service.seed.persistent_container;
    let subcontainers = container.subcontainers.lock().await;
    let target_root = match &params.subcontainer {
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
    };
    let rootfs = open_beneath(target_root, Path::new(""))?;
    let userns = userns_fd_from_idmap(&service_idmap(&params.idmap)).await?;
    let source = params.source.clone();
    let subpath = params.subpath.clone().unwrap_or_default();
    let mountpoint = params.mountpoint.clone();
    let filetype = params.filetype.clone();
    let readonly = params.readonly || matches!(source, MountSource::Assets);
    let worker_service = service.clone();
    let result = tokio::task::spawn_blocking(move || {
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsFd;

            let volume;
            let (source_root, create_source) = match &source {
                MountSource::Assets => (
                    worker_service
                        .seed
                        .persistent_container
                        .assets_root
                        .as_ref()
                        .or_not_found("assets")?
                        .as_fd(),
                    false,
                ),
                source => {
                    let path = package_volume_root(&worker_service, source)?;
                    volume = open_beneath(&path, Path::new(""))?;
                    (
                        volume.as_fd(),
                        matches!(source, MountSource::Volume { .. }) || !readonly,
                    )
                }
            };
            place::bind_replacing(
                source_root,
                &subpath,
                create_source,
                rootfs.as_fd(),
                &mountpoint,
                filetype,
                readonly,
                userns.as_fd(),
            )
        }
        #[cfg(not(target_os = "linux"))]
        Err::<(), _>(Error::new(eyre!("mounts require Linux"), ErrorKind::Filesystem))
    })
    .await
    .with_kind(ErrorKind::Unknown)?;
    drop(subcontainers);
    result
}

/// Re-places a file mount each time its source file is replaced, until the mountpoint is
/// mounted again or its subcontainer is destroyed. Directories and assets need no watch.
async fn watch_file_source(context: EffectContext, params: MountParams) -> Result<(), Error> {
    let service = context.deref()?;
    let key = (params.subcontainer.clone(), params.mountpoint.clone());
    let first = file_source_path(&service, &params).await?;
    let mut watches = service.seed.persistent_container.file_mounts.lock().await;
    let Some(first) = first else {
        watches.remove(&key);
        return Ok(());
    };
    watches.insert(
        key,
        tokio::spawn(async move {
            let mut source = first;
            loop {
                if let Err(error) = crate::util::io::wait_for_replacement(&source).await {
                    tracing::warn!("{error}");
                    return;
                }
                if let Err(error) = mount_once(&context, &params).await {
                    tracing::warn!("{error}");
                }
                let Ok(service) = context.deref() else {
                    return;
                };
                match file_source_path(&service, &params).await {
                    Ok(Some(next)) => source = next,
                    Ok(None) => return,
                    Err(error) => {
                        tracing::warn!("{error}");
                        return;
                    }
                }
            }
        })
        .into(),
    );
    Ok(())
}

/// The host path of a mounted source file that another writer can replace.
async fn file_source_path(
    service: &crate::service::Service,
    params: &MountParams,
) -> Result<Option<PathBuf>, Error> {
    let path = match &params.source {
        MountSource::Assets => return Ok(None),
        MountSource::SharedVolume { .. } => {
            let Some(path) = super::shared_volumes::mounted_source_path(service, params).await
            else {
                return Ok(None);
            };
            path
        }
        source => package_volume_root(service, source)?
            .join(params.subpath.as_deref().unwrap_or(Path::new(""))),
    };
    Ok(match tokio::fs::metadata(&path).await {
        Ok(metadata) if metadata.is_file() => Some(path),
        _ => None,
    })
}

#[cfg(target_os = "linux")]
pub(super) mod place {
    use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
    use std::path::Path;

    use rust_i18n::t;

    use crate::disk::mount::filesystem::bind::FileType;
    use crate::disk::mount::filesystem::syscall::{
        DetachedMount, create_beneath, open_beneath_dir, open_beneath_entry,
        open_tree_attr_idmap_fd, same_mount, unmount_fd,
    };
    use crate::prelude::*;

    fn missing(error: &Error) -> bool {
        error
            .source
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.raw_os_error() == Some(libc::ENOENT))
    }

    pub(crate) fn is_directory(fd: &OwnedFd) -> Result<bool, Error> {
        let stat = nix::sys::stat::fstat(fd).with_kind(ErrorKind::Filesystem)?;
        Ok(stat.st_mode & libc::S_IFMT == libc::S_IFDIR)
    }

    fn invalid_mount_location() -> Error {
        Error::new(
            eyre!("{}", t!("service.effects.mount.invalid-mount-location")),
            ErrorKind::InvalidRequest,
        )
    }

    fn invalid_mount_type() -> Error {
        Error::new(
            eyre!("{}", t!("service.effects.mount.invalid-mount-type")),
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

    /// Binds a pinned source entry onto a pinned location below the container root.
    /// A mount of the same kind already there is replaced without exposing the path below it.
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
        location.file_name().ok_or_else(invalid_mount_location)?;
        let target = match open_beneath_entry(rootfs, location) {
            Ok(target) => {
                require_descendant(rootfs, target.as_fd())?;
                Some(target)
            }
            Err(error) if missing(&error) => None,
            Err(error) => return Err(error),
        };
        let source = match open_beneath_entry(source_root, subpath) {
            Err(error) if missing(&error) && create_source => {
                create_beneath(source_root, subpath, !matches!(filetype, FileType::File))?
            }
            source => source?,
        };
        let directory = is_directory(&source)?;
        let target_directory = target.as_ref().map(is_directory).transpose()?;
        if matches!(filetype, FileType::File) && directory
            || matches!(filetype, FileType::Directory) && !directory
            || target_directory.is_some_and(|kind| kind != directory)
        {
            return Err(invalid_mount_type());
        }
        let detached =
            DetachedMount::from_fd(open_tree_attr_idmap_fd(source.as_fd(), userns, true)?);
        detached.configure_bind(readonly)?;
        let target = if let Some(existing) = target {
            let parent = open_beneath_dir(rootfs, location.parent().unwrap_or(Path::new("")))?;
            if !same_mount(parent.as_fd(), existing.as_fd())? {
                detached.attach_beneath_fd(existing.as_fd())?;
                return unmount_fd(existing.as_fd());
            }
            existing
        } else {
            let target = create_beneath(rootfs, location, directory)?;
            require_descendant(rootfs, target.as_fd())?;
            target
        };
        detached.attach_to_fd(target.as_fd()).map(drop)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
