use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use clap::builder::ValueParserFactory;
use digest::Digest;
use imbl_value::InternedString;
use sha2::Sha256;

use crate::disk::mount::confined::ConfinedMount;
use crate::disk::mount::filesystem::ReadWrite;
use crate::disk::mount::filesystem::overlayfs::{OverlayGuard, PersistentOverlayUpper};
use crate::disk::mount::filesystem::syscall::{same_mount, with_fs_ids};
use crate::disk::mount::guard::{GenericMountGuard, MountLease, TMP_MOUNTPOINT};
use crate::rpc_continuations::Guid;
use crate::service::effects::prelude::*;
use crate::service::persistent_container::{PersistentContainer, Subcontainer};
use crate::shared_volumes::mounts::confined_relative;
use crate::util::FromStrParser;
use crate::util::io::blocking_fs;
use crate::volume::data_dir;
use crate::{DATA_DIR, ImageId, VolumeId};

pub const NVIDIA_OVERLAY_PATH: &str = "/var/tmp/startos/nvidia-overlay";
pub const NVIDIA_OVERLAY_DEBIAN: &str = "/var/tmp/startos/nvidia-overlay/debian";
pub const NVIDIA_OVERLAY_GENERIC: &str = "/var/tmp/startos/nvidia-overlay/generic";

mod layer_claims;
#[cfg(target_os = "linux")]
mod sync;

#[cfg(not(target_os = "linux"))]
mod sync_dummy;

pub(crate) use layer_claims::LayerClaims;
use layer_claims::LayerDir;
pub use sync::*;
#[cfg(not(target_os = "linux"))]
use sync_dummy as sync;

#[derive(Debug, Deserialize, Serialize, Parser, visit_rs::VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct DestroySubcontainerFsParams {
    guid: Guid,
}

rpc_toolkit::reflect_ts!(DestroySubcontainerFsParams);
rpc_toolkit::ts_export!(DestroySubcontainerFsParams, namespaces = [""]);
#[instrument(skip_all)]
pub async fn destroy_subcontainer_fs(
    context: EffectContext,
    DestroySubcontainerFsParams { guid }: DestroySubcontainerFsParams,
) -> Result<(), Error> {
    let context = context.deref()?;
    let subcontainer = context
        .seed
        .persistent_container
        .subcontainers
        .lock()
        .await
        .remove(&guid);
    if let Some(subcontainer) = subcontainer {
        #[cfg(target_os = "linux")]
        let subcontainer = {
            let container_init = context
                .seed
                .persistent_container
                .lxc_container
                .get()
                .or_not_found("lxc container")?
                .pid()
                .await?;
            tokio::task::spawn_blocking(move || {
                let owner = std::fs::File::open(format!("/proc/{container_init}/ns/pid"))
                    .with_ctx(|_| (ErrorKind::Filesystem, "open container pid namespace"))?;
                sync::kill_init(
                    std::os::fd::AsFd::as_fd(&owner),
                    subcontainer.attached.path(),
                )?;
                Ok::<_, Error>(subcontainer)
            })
            .await
            .with_kind(ErrorKind::Unknown)??
        };
        context
            .seed
            .persistent_container
            .shared_volumes
            .lock()
            .await
            .remove_subcontainer(&guid)
            .await?;
        subcontainer.unmount().await?;
    } else {
        tracing::warn!(
            "Could not find a subcontainer fs to destroy; assumming that it already is destroyed and will be skipping"
        );
    }
    Ok(())
}

const OVERLAY_WORK_DIR: &str = ".startos-overlay-work";

/// A path within one of the package's own volumes.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct VolumePath {
    pub volume_id: VolumeId,
    /// Relative to the volume root. None for the whole volume.
    pub subpath: Option<PathBuf>,
}

rpc_toolkit::reflect_ts!(VolumePath);
rpc_toolkit::ts_export!(VolumePath, namespaces = [""]);

/// Parses `<volume>:<subpath>`; an empty subpath names the whole volume.
impl FromStr for VolumePath {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (volume_id, subpath) = s.split_once(':').ok_or_else(|| {
            Error::new(
                eyre!(
                    "{}",
                    t!("service.effects.subcontainer.invalid-volume-path", path = s)
                ),
                ErrorKind::InvalidRequest,
            )
        })?;
        Ok(Self {
            volume_id: volume_id.parse()?,
            subpath: Some(subpath).filter(|p| !p.is_empty()).map(PathBuf::from),
        })
    }
}

impl ValueParserFactory for VolumePath {
    type Parser = FromStrParser<VolumePath>;
    fn value_parser() -> Self::Parser {
        <Self::Parser>::new()
    }
}

impl VolumePath {
    fn relative(&self) -> &Path {
        self.subpath.as_deref().unwrap_or(Path::new(""))
    }

    /// The directory of a read-only layer, outside the reserved work tree.
    fn layer_dir(&self) -> Result<LayerDir, Error> {
        let path = confined_relative(self.relative())?;
        if path.starts_with(OVERLAY_WORK_DIR) {
            return Err(Error::new(
                eyre!(
                    "{}",
                    t!(
                        "service.effects.subcontainer.invalid-layer-path",
                        path = self.relative().display()
                    )
                ),
                ErrorKind::InvalidRequest,
            ));
        }
        Ok(LayerDir {
            volume_id: self.volume_id.clone(),
            path,
        })
    }

    fn persisted_layer(&self) -> Result<PersistedLayer, Error> {
        let (path, work) = persisted_layer_paths(self.relative())?;
        Ok(PersistedLayer {
            dir: LayerDir {
                volume_id: self.volume_id.clone(),
                path,
            },
            work,
        })
    }
}

impl LayerDir {
    fn pin(&self, container: &PersistentContainer) -> Result<OwnedFd, Error> {
        pin_volume_directory(
            &confined_fs::Dir::open(self.volume_root(container)?)?,
            &self.path,
        )
    }

    fn volume_root<'a>(&self, container: &'a PersistentContainer) -> Result<&'a Path, Error> {
        container
            .volumes
            .get(&self.volume_id)
            .map(|v| v.path())
            .ok_or_else(|| {
                Error::new(
                    eyre!(
                        "{}",
                        t!(
                            "service.effects.subcontainer.volume-not-found",
                            volume = self.volume_id
                        )
                    ),
                    ErrorKind::NotFound,
                )
            })
    }
}

/// The volume-relative upper and work directories of a persisted layer.
/// Each upper directory has its own work directory.
fn persisted_layer_paths(subpath: &Path) -> Result<(PathBuf, PathBuf), Error> {
    let relative = confined_relative(subpath)?;
    if relative.as_os_str().is_empty() || relative.starts_with(OVERLAY_WORK_DIR) {
        return Err(Error::new(
            eyre!(
                "{}",
                t!(
                    "service.effects.subcontainer.invalid-persist-path",
                    path = subpath.display()
                )
            ),
            ErrorKind::InvalidRequest,
        ));
    }
    let work = Path::new(OVERLAY_WORK_DIR).join(base32::encode(
        base32::Alphabet::Rfc4648Lower { padding: false },
        &Sha256::digest(relative.as_os_str().as_encoded_bytes()),
    ));
    Ok((relative, work))
}

struct PersistedLayer {
    dir: LayerDir,
    work: PathBuf,
}

impl PersistedLayer {
    fn prepare(&self, container: &PersistentContainer) -> Result<PersistentOverlayUpper, Error> {
        let view = self.dir.volume_root(container)?;
        let data = data_dir(
            DATA_DIR,
            &container.s9pk.as_manifest().id,
            &self.dir.volume_id,
        );
        let creator_id = container
            .lxc_container
            .get()
            .or_not_found("lxc container")?
            .slot()
            .host_root();
        self.prepare_on(&data, view, creator_id)
    }

    fn prepare_on(
        &self,
        volume_data: &Path,
        volume_view: &Path,
        creator_id: u32,
    ) -> Result<PersistentOverlayUpper, Error> {
        // Host root cannot create directories through the volume's idmap.
        let unmapped = confined_fs::Dir::open(volume_data)?;
        unmapped.create_dir_all(&self.dir.path)?;
        unmapped.create_dir_all(&self.work)?;
        let view = confined_fs::Dir::open(volume_view)?;
        Ok(PersistentOverlayUpper {
            upper: pin_volume_directory(&view, &self.dir.path)?,
            work: pin_volume_directory(&view, &self.work)?,
            creator_id,
        })
    }
}

/// Pins a directory on the volume mount, excluding nested mounts and symlinks.
fn pin_volume_directory(volume: &confined_fs::Dir, subpath: &Path) -> Result<OwnedFd, Error> {
    let dir = volume.open_dir(subpath)?;
    if !same_mount(volume.as_fd(), dir.as_fd())? {
        return Err(Error::new(
            eyre!(
                "{}",
                t!(
                    "service.effects.subcontainer.layer-crosses-mount",
                    path = subpath.display()
                )
            ),
            ErrorKind::InvalidRequest,
        ));
    }
    Ok(dir.as_fd().try_clone_to_owned()?)
}

fn prepare_volume_layers(
    container: &PersistentContainer,
    layers: &[LayerDir],
    persist: Option<PersistedLayer>,
) -> Result<(Vec<OwnedFd>, Option<PersistentOverlayUpper>), Error> {
    let layers = layers
        .iter()
        .map(|layer| layer.pin(container))
        .collect::<Result<Vec<_>, _>>()?;
    let persist = persist.map(|layer| layer.prepare(container)).transpose()?;
    Ok((layers, persist))
}

/// Writes the subcontainer's root, `etc`, hostname and hosts as service-owned entries.
fn write_identity(
    root: &confined_fs::Dir,
    owner: (u32, u32),
    hostname: &str,
    hosts: &str,
) -> std::io::Result<()> {
    std::os::unix::fs::fchown(root, Some(owner.0), Some(owner.1))?;
    match root.create_dir("etc") {
        Ok(()) => std::os::unix::fs::fchown(&root.open_dir("etc")?, Some(owner.0), Some(owner.1))?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    root.replace_file("etc/hostname", hostname.as_bytes(), Some(owner))?;
    root.replace_file("etc/hosts", hosts.as_bytes(), Some(owner))
}

#[derive(Debug, Deserialize, Serialize, Parser, visit_rs::VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct CreateSubcontainerFsParams {
    image_id: ImageId,
    name: Option<InternedString>,
    /// Read-only layers over the image, top to bottom.
    #[arg(long = "layer", help = "help.arg.subcontainer-layer")]
    #[serde(default)]
    layers: Vec<VolumePath>,
    /// Writable top layer kept after the subcontainer is destroyed. Unset discards writes.
    #[arg(long, help = "help.arg.subcontainer-persist")]
    #[serde(default)]
    persist: Option<VolumePath>,
}

rpc_toolkit::reflect_ts!(CreateSubcontainerFsParams);
rpc_toolkit::ts_export!(CreateSubcontainerFsParams, namespaces = [""]);
#[instrument(skip_all)]
pub async fn create_subcontainer_fs(
    context: EffectContext,
    CreateSubcontainerFsParams {
        image_id,
        name,
        layers,
        persist,
    }: CreateSubcontainerFsParams,
) -> Result<(PathBuf, Guid), Error> {
    let context = context.deref()?;
    let container = &context.seed.persistent_container;
    if let Some(image) = container.images.get(&image_id).cloned() {
        let guid = Guid::new();
        let lxc_container = container.lxc_container.get().ok_or_else(|| {
            Error::new(
                eyre!("PersistentContainer has been destroyed"),
                ErrorKind::Incoherent,
            )
        })?;
        let container_guid = &lxc_container.guid;
        let host_root = lxc_container.slot().host_root();
        let rootfs = confined_fs::Dir::open(lxc_container.rootfs_dir())?;
        let rel = Path::new("media/startos/subcontainers").join(guid.as_ref());
        let container_mountpoint = Path::new("/").join(&rel);
        tracing::info!("Mounting overlay {guid} for {image_id}");

        let nvidia_overlay: &[&str] = if container
            .s9pk
            .as_manifest()
            .images
            .get(&image_id)
            .map_or(false, |i| i.nvidia_container)
        {
            let probe = image.clone();
            let is_debian = blocking_fs(move || {
                let image = confined_fs::Dir::open(probe.path())?;
                Ok(image
                    .metadata("etc/debian_version")
                    .is_ok_and(|meta| meta.kind == confined_fs::Kind::File))
            })
            .await?;
            if is_debian && tokio::fs::metadata(NVIDIA_OVERLAY_DEBIAN).await.is_ok() {
                &[NVIDIA_OVERLAY_DEBIAN]
            } else if tokio::fs::metadata(NVIDIA_OVERLAY_GENERIC).await.is_ok() {
                &[NVIDIA_OVERLAY_GENERIC]
            } else {
                &[]
            }
        } else {
            &[]
        };

        let layers = layers
            .iter()
            .map(VolumePath::layer_dir)
            .collect::<Result<Vec<_>, _>>()?;
        let persist = persist
            .as_ref()
            .map(VolumePath::persisted_layer)
            .transpose()?;
        let persistent = persist.is_some();
        let mountpoint = Path::new(TMP_MOUNTPOINT).join(format!("subcontainer-{guid}"));
        let (overlay, attachment_lease) = if layers.is_empty() && !persistent {
            (
                OverlayGuard::mount_layers(&[], image, nvidia_overlay, &mountpoint).await?,
                None,
            )
        } else {
            let lease: MountLease = context.seed.ctx.layer_claims.claim(
                &context.seed.id,
                &layers,
                persist.as_ref().map(|layer| &layer.dir),
            )?;
            let attachment_lease = lease.clone();
            let context = context.clone();
            let (layers, persist, lease) = tokio::task::spawn_blocking(move || {
                let (layers, persist) =
                    prepare_volume_layers(&context.seed.persistent_container, &layers, persist)?;
                Ok::<_, Error>((layers, persist, lease))
            })
            .await
            .with_kind(ErrorKind::Unknown)??;
            let overlay = OverlayGuard::mount_pinned_layers(
                layers,
                image,
                nvidia_overlay,
                persist,
                lease,
                &mountpoint,
            )
            .await?;
            (overlay, Some(attachment_lease))
        };
        let hostname = format!("{container_guid}\n");
        let hosts = format!(
            "127.0.0.1\tlocalhost\n127.0.1.1\t{container_guid}\n::1\tlocalhost ip6-localhost ip6-loopback\n"
        );
        let overlay = tokio::task::spawn_blocking(move || {
            let root = confined_fs::Dir::open(overlay.path())?;
            let id = host_root;
            let populate = move || {
                write_identity(&root, (id, id), &hostname, &hosts).with_kind(ErrorKind::Filesystem)
            };
            if persistent {
                with_fs_ids(id, id, populate)?;
            } else {
                populate()?;
            }
            Ok::<_, Error>(overlay)
        })
        .await
        .with_kind(ErrorKind::Unknown)??;
        let attached = ConfinedMount::attach_retaining(
            overlay.path(),
            &rootfs,
            &rel,
            ReadWrite,
            attachment_lease,
        )
        .await?;
        let subcontainer_wrapper = Subcontainer {
            overlay,
            attached,
            rel,
            name: name
                .unwrap_or_else(|| InternedString::intern(format!("subcontainer-{}", image_id))),
            image_id: image_id.clone(),
        };
        tracing::info!("Mounted overlay {guid} for {image_id}");
        container
            .subcontainers
            .lock()
            .await
            .insert(guid.clone(), subcontainer_wrapper);
        Ok((container_mountpoint, guid))
    } else {
        Err(Error::new(
            eyre!("image {image_id} not found in s9pk"),
            ErrorKind::NotFound,
        ))
    }
}

#[cfg(test)]
mod volume_path_tests {
    use super::*;

    #[test]
    fn volume_path_parses_volume_and_subpath() {
        let layer: VolumePath = "main:layers/drivers".parse().unwrap();
        assert_eq!(layer.volume_id, "main".parse::<VolumeId>().unwrap());
        assert_eq!(layer.subpath.as_deref(), Some(Path::new("layers/drivers")));
        assert_eq!("main:".parse::<VolumePath>().unwrap().subpath, None);
        assert!("main".parse::<VolumePath>().is_err());
    }

    #[test]
    fn readonly_layer_uses_normalized_paths_outside_the_work_dir() {
        let layer: VolumePath = "main:/layers//./drivers/".parse().unwrap();
        assert_eq!(layer.layer_dir().unwrap().path, Path::new("layers/drivers"));
        let reserved: VolumePath = format!("main:/{OVERLAY_WORK_DIR}/cache").parse().unwrap();
        assert!(reserved.layer_dir().is_err());
    }

    #[test]
    fn persisted_layer_rejects_volume_root_and_work_dir() {
        for subpath in [
            "",
            "/",
            ".",
            "../x",
            OVERLAY_WORK_DIR,
            ".startos-overlay-work/a",
        ] {
            assert!(
                persisted_layer_paths(Path::new(subpath)).is_err(),
                "{subpath:?} was accepted"
            );
        }
    }

    #[test]
    fn persisted_layer_work_dir_is_per_path_and_outside_upper() {
        let (upper, work) = persisted_layer_paths(Path::new("/layers/drivers")).unwrap();
        assert_eq!(upper, Path::new("layers/drivers"));
        assert!(work.starts_with(OVERLAY_WORK_DIR));
        assert!(!work.starts_with(&upper) && !upper.starts_with(&work));
        let (_, same) = persisted_layer_paths(Path::new("layers/drivers")).unwrap();
        let (_, other) = persisted_layer_paths(Path::new("layers/tools")).unwrap();
        assert_eq!(work, same);
        assert_ne!(work, other);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn persisted_layer_refuses_linked_upper_and_work_directories() {
        use std::os::unix::fs::symlink;

        let volume = tempfile::tempdir().unwrap();
        let root = volume.path();
        std::fs::create_dir(root.join("data")).unwrap();
        std::fs::create_dir(root.join(OVERLAY_WORK_DIR)).unwrap();
        symlink(OVERLAY_WORK_DIR, root.join("alias")).unwrap();
        let resolve = |path: &str| {
            VolumePath {
                volume_id: "main".parse().unwrap(),
                subpath: Some(path.into()),
            }
            .persisted_layer()
            .unwrap()
        };
        assert!(
            resolve("alias/upper")
                .prepare_on(
                    root,
                    root,
                    crate::lxc::slot::ContainerSlot::new(0).unwrap().host_root()
                )
                .is_err()
        );
        assert_eq!(
            std::fs::read_dir(root.join(OVERLAY_WORK_DIR))
                .unwrap()
                .count(),
            0
        );

        let layer = resolve("data");
        symlink("../data", root.join(&layer.work)).unwrap();
        assert!(
            layer
                .prepare_on(
                    root,
                    root,
                    crate::lxc::slot::ContainerSlot::new(0).unwrap().host_root()
                )
                .is_err()
        );
        std::fs::remove_file(root.join(&layer.work)).unwrap();
        assert!(
            layer
                .prepare_on(
                    root,
                    root,
                    crate::lxc::slot::ContainerSlot::new(0).unwrap().host_root()
                )
                .is_ok()
        );
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::os::unix::fs::MetadataExt;
    use std::sync::Arc;

    use super::*;
    use crate::disk::mount::filesystem::ReadOnly;
    use crate::disk::mount::filesystem::bind::Bind;
    use crate::lxc::service_filesystem;
    use crate::lxc::slot::ContainerSlot;

    #[tokio::test]
    #[ignore = "requires root, a private mount namespace, BTRFS_TEST_VOLUMES_DIR and STARTOS_TEST_USERNS_HELPER"]
    async fn persisted_layer_retains_ownership_and_deletions_when_stacked() {
        let fixture = crate::util::btrfs::tests::directory();
        let root = confined_fs::Dir::open(fixture.path()).unwrap();
        let volume = fixture.path().join("volume");
        let base = fixture.path().join("image");
        std::fs::create_dir_all(volume.join("nested")).unwrap();
        std::fs::create_dir(&base).unwrap();
        std::fs::write(base.join("removed"), b"image").unwrap();

        let view = ConfinedMount::mount(
            &service_filesystem(
                Bind::new(&volume),
                ContainerSlot::new(0).unwrap().idmap(),
                &[],
            ),
            &root,
            Path::new("volume-view"),
            ReadWrite,
        )
        .await
        .unwrap();
        let image = Arc::new(
            ConfinedMount::mount(
                &service_filesystem(
                    Bind::new(&base),
                    ContainerSlot::new(0).unwrap().idmap(),
                    &[],
                ),
                &root,
                Path::new("image-view"),
                ReadOnly,
            )
            .await
            .unwrap(),
        );
        let volume_view = confined_fs::Dir::open(view.path()).unwrap();
        let nested =
            ConfinedMount::attach(image.path(), &volume_view, Path::new("nested"), ReadOnly)
                .await
                .unwrap();
        assert!(pin_volume_directory(&volume_view, Path::new("nested")).is_err());
        nested.unmount(false).await.unwrap();

        let package = "package".parse().unwrap();
        let claims = LayerClaims::default();
        let layer = VolumePath {
            volume_id: "main".parse().unwrap(),
            subpath: Some("layer".into()),
        }
        .persisted_layer()
        .unwrap();
        let upper = layer
            .prepare_on(
                &volume,
                view.path(),
                ContainerSlot::new(0).unwrap().host_root(),
            )
            .unwrap();
        let lease: MountLease = claims.claim(&package, &[], Some(&layer.dir)).unwrap();
        let writer = OverlayGuard::mount_pinned_layers::<&Path>(
            Vec::new(),
            image.clone(),
            &[],
            Some(upper),
            lease.clone(),
            &fixture.path().join("writer"),
        )
        .await
        .unwrap();
        let attachment = ConfinedMount::attach_retaining(
            writer.path(),
            &root,
            Path::new("writer-view"),
            ReadWrite,
            Some(lease),
        )
        .await
        .unwrap();
        let path = writer.path().to_owned();
        let id = ContainerSlot::new(0).unwrap().host_root();
        with_fs_ids(id, id, move || {
            write_identity(
                &confined_fs::Dir::open(&path)?,
                (id, id),
                "test\n",
                "hosts\n",
            )?;
            std::fs::write(path.join("installed"), b"volume")?;
            std::fs::remove_file(path.join("removed"))?;
            Ok(())
        })
        .unwrap();
        writer.unmount(true).await.unwrap();
        assert!(
            claims
                .claim(&package, std::slice::from_ref(&layer.dir), None)
                .is_err()
        );
        attachment.unmount(true).await.unwrap();

        let installed = std::fs::metadata(volume.join("layer/installed")).unwrap();
        assert_eq!((installed.uid(), installed.gid()), (0, 0));
        let lease = claims
            .claim(&package, std::slice::from_ref(&layer.dir), None)
            .unwrap();
        let layer = pin_volume_directory(&volume_view, &layer.dir.path).unwrap();
        let reader = OverlayGuard::mount_pinned_layers::<&Path>(
            vec![layer],
            image,
            &[],
            None,
            lease,
            &fixture.path().join("reader"),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read(reader.path().join("installed")).unwrap(),
            b"volume"
        );
        assert!(!reader.path().join("removed").try_exists().unwrap());
        assert_eq!(std::fs::read(base.join("removed")).unwrap(), b"image");
        reader.unmount(true).await.unwrap();
        view.unmount(true).await.unwrap();
    }

    #[test]
    fn identity_files_replace_image_links_instead_of_writing_through_them() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(root.join("etc")).unwrap();
        std::fs::write(&outside, b"host file").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("etc/hostname")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("etc/hosts")).unwrap();
        let meta = std::fs::metadata(&root).unwrap();
        write_identity(
            &confined_fs::Dir::open(&root).unwrap(),
            (meta.uid(), meta.gid()),
            "guid\n",
            "hosts\n",
        )
        .unwrap();
        assert_eq!(std::fs::read(&outside).unwrap(), b"host file");
        assert_eq!(std::fs::read(root.join("etc/hostname")).unwrap(), b"guid\n");
        assert_eq!(std::fs::read(root.join("etc/hosts")).unwrap(), b"hosts\n");
        assert!(
            std::fs::symlink_metadata(root.join("etc/hosts"))
                .unwrap()
                .is_file()
        );
    }

    #[test]
    fn a_linked_etc_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("etc")).unwrap();
        let meta = std::fs::metadata(&root).unwrap();
        assert!(
            write_identity(
                &confined_fs::Dir::open(&root).unwrap(),
                (meta.uid(), meta.gid()),
                "guid\n",
                "hosts\n",
            )
            .is_err()
        );
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    }
}
