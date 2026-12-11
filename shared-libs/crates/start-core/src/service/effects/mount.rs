use std::path::{Path, PathBuf};

use rust_i18n::t;

use crate::disk::mount::filesystem::bind::FileType;
use crate::disk::mount::filesystem::idmapped::IdMap;
use crate::disk::mount::filesystem::syscall::userns_fd_from_idmap;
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

/// Mounts a package resource into the service container, replacing any mount at the mountpoint.
/// Idmapped clones need CAP_SYS_ADMIN over the source superblock, held only by startd.
pub async fn mount(context: EffectContext, params: MountParams) -> Result<MountResult, Error> {
    tokio::spawn(async move {
        let result = mount_once(&context, &params).await?;
        watch_file_source(context, params).await?;
        Ok(result)
    })
    .await
    .with_kind(ErrorKind::Cancelled)?
}

/// Places the mount without changing the mountpoint's file watch.
pub(super) async fn mount_once(
    context: &EffectContext,
    params: &MountParams,
) -> Result<MountResult, Error> {
    confined_relative(&params.mountpoint)?;
    if let Some(subpath) = &params.subpath {
        confined_relative(subpath)?;
    }
    match &params.source {
        MountSource::SharedVolume { id } => super::shared_volumes::mount(context, id, params).await,
        _ => {
            mount_package_data(context, params).await?;
            Ok(MountResult::Mounted)
        }
    }
}

/// The host path of a writable package-data source and whether it may be created.
fn package_data_root(
    service: &crate::service::Service,
    source: &MountSource,
) -> Result<(PathBuf, bool), Error> {
    let container = &service.seed.persistent_container;
    match source {
        MountSource::Volume { id } => {
            container
                .volumes
                .get(id)
                .ok_or_else(|| volume_missing(&service.seed.id, id))?;
            Ok((data_dir(DATA_DIR, &service.seed.id, id), true))
        }
        MountSource::Dependency {
            package_id,
            volume_id,
        } => {
            let dir = data_dir(DATA_DIR, package_id, volume_id);
            if std::fs::metadata(&dir).is_err() {
                return Err(volume_missing(package_id, volume_id));
            }
            Ok((dir, true))
        }
        MountSource::Assets => Ok((
            container
                .lxc_container
                .get()
                .or_not_found("lxc container")?
                .rootfs_dir()
                .join("media/startos/assets"),
            false,
        )),
        MountSource::SharedVolume { .. } => Err(Error::new(
            eyre!("shared volumes are not package data"),
            ErrorKind::InvalidRequest,
        )),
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
    let (source_root, creatable) = package_data_root(&service, &params.source)?;
    let readonly = params.readonly || matches!(params.source, MountSource::Assets);
    let subcontainers = service.seed.persistent_container.subcontainers.lock().await;
    let target_root = match &params.subcontainer {
        Some(guid) => subcontainers
            .get(guid)
            .or_not_found("subcontainer")?
            .rel
            .clone(),
        None => PathBuf::new(),
    };
    let rootfs = service
        .seed
        .persistent_container
        .lxc_container
        .get()
        .or_not_found("lxc container")?
        .rootfs_dir()
        .join(target_root);
    let userns = userns_fd_from_idmap(&service_idmap(&params.idmap)).await?;
    let subpath = params.subpath.clone().unwrap_or_default();
    let mountpoint = params.mountpoint.clone();
    let filetype = params.filetype.clone();
    let result = tokio::task::spawn_blocking(move || {
        #[cfg(target_os = "linux")]
        return place::bind_replacing(
            &source_root,
            &subpath,
            creatable && !readonly,
            &rootfs,
            &mountpoint,
            filetype,
            readonly,
            std::os::fd::AsFd::as_fd(&userns),
        );
        #[cfg(not(target_os = "linux"))]
        return Err::<(), _>(Error::new(
            eyre!("mounts require Linux"),
            ErrorKind::Filesystem,
        ));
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
    let root = match &params.source {
        MountSource::Assets => return Ok(None),
        MountSource::SharedVolume { .. } => {
            match super::shared_volumes::mounted_source_path(service, params).await? {
                Some(path) => path,
                None => return Ok(None),
            }
        }
        source => package_data_root(service, source)?.0,
    };
    let path = root.join(params.subpath.as_deref().unwrap_or(Path::new("")));
    Ok(match tokio::fs::metadata(&path).await {
        Ok(metadata) if metadata.is_file() => Some(path),
        _ => None,
    })
}

#[cfg(target_os = "linux")]
pub(super) mod place {
    use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
    use std::path::{Component, Path, PathBuf};

    use nix::unistd::{UnlinkatFlags, unlinkat};
    use rust_i18n::t;

    use crate::disk::mount::filesystem::bind::FileType;
    use crate::disk::mount::filesystem::syscall::{
        DetachedMount, create_beneath, open_beneath, open_beneath_dir, open_beneath_entry,
        open_tree_attr_idmap_fd, same_mount, unmount_fd,
    };
    use crate::prelude::*;

    pub(crate) fn relative_components(path: &Path) -> PathBuf {
        let mut out = PathBuf::new();
        for component in path.components() {
            match component {
                Component::Normal(_) | Component::ParentDir => out.push(component.as_os_str()),
                _ => {}
            }
        }
        out
    }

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
        source_root: &Path,
        subpath: &Path,
        create_source: bool,
        rootfs: &Path,
        location: &Path,
        filetype: FileType,
        readonly: bool,
        userns: BorrowedFd,
    ) -> Result<(), Error> {
        let subpath = relative_components(subpath);
        let location = relative_components(location);
        let name = location.file_name().ok_or_else(invalid_mount_location)?;
        let parent_path = location.parent().unwrap_or(Path::new(""));
        let source_root = open_beneath(source_root, Path::new(""))?;
        let rootfs = open_beneath(rootfs, Path::new(""))?;
        let source = match open_beneath_entry(source_root.as_fd(), &subpath) {
            Err(e) if missing(&e) && create_source => create_beneath(
                source_root.as_fd(),
                &subpath,
                !matches!(filetype, FileType::File),
            )?,
            source => source?,
        };
        let directory = match filetype {
            FileType::File => false,
            FileType::Directory => true,
            FileType::Infer => is_directory(&source)?,
        };
        let detached =
            DetachedMount::from_fd(open_tree_attr_idmap_fd(source.as_fd(), userns, true)?);
        detached.configure_bind(readonly)?;
        let target = match open_beneath_entry(rootfs.as_fd(), &location) {
            Ok(existing) => {
                require_descendant(rootfs.as_fd(), existing.as_fd())?;
                let parent = open_beneath_dir(rootfs.as_fd(), parent_path)?;
                let mounted = !same_mount(parent.as_fd(), existing.as_fd())?;
                if mounted && is_directory(&existing)? == directory {
                    detached.attach_beneath_fd(existing.as_fd())?;
                    return unmount_fd(existing.as_fd());
                }
                unmount_fd(existing.as_fd())?;
                let uncovered = open_beneath_entry(rootfs.as_fd(), &location)?;
                if is_directory(&uncovered)? == directory {
                    uncovered
                } else {
                    unlinkat(
                        &parent,
                        name,
                        if directory {
                            UnlinkatFlags::NoRemoveDir
                        } else {
                            UnlinkatFlags::RemoveDir
                        },
                    )
                    .with_kind(ErrorKind::Filesystem)?;
                    create_beneath(rootfs.as_fd(), &location, directory)?
                }
            }
            Err(e) if missing(&e) => create_beneath(rootfs.as_fd(), &location, directory)?,
            Err(e) => return Err(e),
        };
        require_descendant(rootfs.as_fd(), target.as_fd())?;
        detached.attach_to_fd(target.as_fd())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
