use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use clap::builder::ValueParserFactory;
use digest::Digest;
use imbl_value::InternedString;
use sha2::Sha256;

use crate::disk::mount::confined::ConfinedMount;
use crate::disk::mount::filesystem::ReadWrite;
use crate::disk::mount::filesystem::overlayfs::OverlayGuard;
use crate::disk::mount::filesystem::syscall::{create_beneath, open_beneath, with_fs_ids};
use crate::disk::mount::guard::{GenericMountGuard, TMP_MOUNTPOINT};
use crate::rpc_continuations::Guid;
use crate::service::effects::prelude::*;
use crate::service::persistent_container::{PersistentContainer, Subcontainer};
use crate::shared_volumes::mounts::{PinnedDirectory, confined_relative};
use crate::util::FromStrParser;
use crate::util::io::blocking_fs;
use crate::volume::data_dir;
use crate::{DATA_DIR, ImageId, VolumeId};

pub const NVIDIA_OVERLAY_PATH: &str = "/var/tmp/startos/nvidia-overlay";
pub const NVIDIA_OVERLAY_DEBIAN: &str = "/var/tmp/startos/nvidia-overlay/debian";
pub const NVIDIA_OVERLAY_GENERIC: &str = "/var/tmp/startos/nvidia-overlay/generic";

#[cfg(target_os = "linux")]
mod sync;

#[cfg(not(target_os = "linux"))]
mod sync_dummy;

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

/// Holds the overlayfs work directories of persisted layers, at the root of their volume.
/// A persisted layer cannot lie beneath it.
pub const OVERLAY_WORK_DIR: &str = ".startos-overlay-work";

/// A directory in one of the package's own volumes, used as an overlay layer.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct VolumeLayer {
    pub volume_id: VolumeId,
    /// Relative to the volume root.
    pub subpath: PathBuf,
}

rpc_toolkit::reflect_ts!(VolumeLayer);
rpc_toolkit::ts_export!(VolumeLayer, namespaces = [""]);

/// Parses `<volume>:<subpath>`.
impl FromStr for VolumeLayer {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (volume_id, subpath) = s.split_once(':').ok_or_else(|| {
            Error::new(
                eyre!(
                    "{}",
                    t!(
                        "service.effects.subcontainer.invalid-volume-layer",
                        layer = s
                    )
                ),
                ErrorKind::InvalidRequest,
            )
        })?;
        Ok(Self {
            volume_id: volume_id.parse()?,
            subpath: subpath.into(),
        })
    }
}

impl ValueParserFactory for VolumeLayer {
    type Parser = FromStrParser<VolumeLayer>;
    fn value_parser() -> Self::Parser {
        <Self::Parser>::new()
    }
}

impl VolumeLayer {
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

/// The upper and work directories of a persisted layer, created if absent.
fn prepare_persisted_layer(
    container: &PersistentContainer,
    layer: &VolumeLayer,
) -> Result<(PinnedDirectory, PinnedDirectory), Error> {
    let (relative, work) = persisted_layer_paths(&layer.subpath)?;
    // Creation goes through the unmapped volume: the host root has no ID in the volume's idmap.
    let unmapped = open_beneath(
        &data_dir(DATA_DIR, &container.s9pk.as_manifest().id, &layer.volume_id),
        Path::new(""),
    )?;
    create_beneath(unmapped.as_fd(), &relative, true)?;
    create_beneath(unmapped.as_fd(), &work, true)?;
    let root = layer.volume_root(container)?;
    Ok((
        PinnedDirectory::open(root, &relative)?,
        PinnedDirectory::open(root, &work)?,
    ))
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
    layers: Vec<VolumeLayer>,
    /// Writable top layer kept after the subcontainer is destroyed. Unset discards writes.
    #[arg(long, help = "help.arg.subcontainer-persist")]
    #[serde(default)]
    persist: Option<VolumeLayer>,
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
    let layers = layers
        .iter()
        .map(|layer| PinnedDirectory::open(layer.volume_root(container)?, &layer.subpath))
        .collect::<Result<Vec<_>, _>>()?;
    let persist = persist
        .map(|layer| prepare_persisted_layer(container, &layer))
        .transpose()?;
    if let Some(image) = context
        .seed
        .persistent_container
        .images
        .get(&image_id)
        .cloned()
    {
        let guid = Guid::new();
        let lxc_container = context
            .seed
            .persistent_container
            .lxc_container
            .get()
            .ok_or_else(|| {
                Error::new(
                    eyre!("PersistentContainer has been destroyed"),
                    ErrorKind::Incoherent,
                )
            })?;
        let container_guid = &lxc_container.guid;
        let rootfs = confined_fs::Dir::open(lxc_container.rootfs_dir())?;
        let rel = Path::new("media/startos/subcontainers").join(guid.as_ref());
        let container_mountpoint = Path::new("/").join(&rel);
        tracing::info!("Mounting overlay {guid} for {image_id}");

        let nvidia_overlay: &[&str] = if context
            .seed
            .persistent_container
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

        let layers = layers.iter().map(|l| l.path()).collect::<Vec<_>>();
        let nvidia_overlay = nvidia_overlay.iter().map(Path::new).collect::<Vec<_>>();
        let mountpoint = Path::new(TMP_MOUNTPOINT).join(format!("subcontainer-{guid}"));
        let overlay = if let Some((upper, work)) = &persist {
            OverlayGuard::mount_layers_persistent(
                &layers,
                image,
                &nvidia_overlay,
                upper.path(),
                work.path(),
                crate::lxc::BASE_IDMAP.to_id,
                &mountpoint,
            )
            .await?
        } else {
            OverlayGuard::mount_layers(&layers, image, &nvidia_overlay, &mountpoint).await?
        };
        {
            let root = confined_fs::Dir::open(overlay.path())?;
            let hostname = format!("{container_guid}\n");
            let hosts = format!(
                "127.0.0.1\tlocalhost\n127.0.1.1\t{container_guid}\n::1\tlocalhost ip6-localhost ip6-loopback\n"
            );
            let id = crate::lxc::BASE_IDMAP.to_id;
            // A persisted upper layer's idmap has no host root; the container's root writes these.
            tokio::task::spawn_blocking(move || {
                with_fs_ids(id, id, move || {
                    write_identity(&root, (id, id), &hostname, &hosts)
                        .with_kind(ErrorKind::Filesystem)
                })
            })
            .await
            .with_kind(ErrorKind::Unknown)??;
        }
        let attached = ConfinedMount::attach(overlay.path(), &rootfs, &rel, ReadWrite).await?;
        let subcontainer_wrapper = Subcontainer {
            overlay,
            attached,
            rel,
            name: name
                .unwrap_or_else(|| InternedString::intern(format!("subcontainer-{}", image_id))),
            image_id: image_id.clone(),
        };
        tracing::info!("Mounted overlay {guid} for {image_id}");
        context
            .seed
            .persistent_container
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
mod volume_layer_tests {
    use super::*;

    #[test]
    fn volume_layer_parses_volume_and_subpath() {
        let layer: VolumeLayer = "main:layers/drivers".parse().unwrap();
        assert_eq!(layer.volume_id, "main".parse::<VolumeId>().unwrap());
        assert_eq!(layer.subpath, Path::new("layers/drivers"));
        assert!("main".parse::<VolumeLayer>().is_err());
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
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::os::unix::fs::MetadataExt;

    use super::write_identity;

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
