use std::path::{Path, PathBuf};
use std::str::FromStr;

use clap::builder::ValueParserFactory;
use digest::Digest;
use imbl_value::InternedString;
use sha2::Sha256;
use tokio::process::Command;

use crate::disk::mount::filesystem::overlayfs::OverlayGuard;
use crate::disk::mount::guard::GenericMountGuard;
use crate::rpc_continuations::Guid;
use crate::service::effects::prelude::*;
use crate::service::persistent_container::{PersistentContainer, Subcontainer};
use crate::shared_volumes::mounts::{PinnedDirectory, confined_relative};
use crate::shared_volumes::source::create_directory_beneath;
use crate::util::io::write_file_owned_atomic;
use crate::util::{FromStrParser, Invoke};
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
    let overlay = context
        .seed
        .persistent_container
        .subcontainers
        .lock()
        .await
        .remove(&guid);
    if let Some(overlay) = overlay {
        #[cfg(target_os = "linux")]
        {
            let container_init = context
                .seed
                .persistent_container
                .lxc_container
                .get()
                .or_not_found("lxc container")?
                .pid()
                .await?;
            let overlay_path = overlay.overlay.path().to_owned();
            tokio::task::spawn_blocking(move || {
                let owner = std::fs::File::open(format!("/proc/{container_init}/ns/pid"))
                    .with_ctx(|_| (ErrorKind::Filesystem, "open container pid namespace"))?;
                sync::kill_init(std::os::fd::AsFd::as_fd(&owner), &overlay_path)
            })
            .await
            .with_kind(ErrorKind::Unknown)??;
        }
        context
            .seed
            .persistent_container
            .shared_volumes
            .lock()
            .await
            .remove_subcontainer(&guid)
            .await?;
        overlay.overlay.unmount(true).await?;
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
    let unmapped = data_dir(DATA_DIR, &container.s9pk.as_manifest().id, &layer.volume_id);
    create_directory_beneath(&unmapped, &relative)?;
    create_directory_beneath(&unmapped, &work)?;
    let root = layer.volume_root(container)?;
    Ok((
        PinnedDirectory::open(root, &relative)?,
        PinnedDirectory::open(root, &work)?,
    ))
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
        let rootfs_dir = lxc_container.rootfs_dir();
        let mountpoint = rootfs_dir
            .join("media/startos/subcontainers")
            .join(guid.as_ref());
        tokio::fs::create_dir_all(&mountpoint).await?;
        let container_mountpoint = Path::new("/").join(
            mountpoint
                .strip_prefix(rootfs_dir)
                .with_kind(ErrorKind::Incoherent)?,
        );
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
            let is_debian = tokio::fs::metadata(image.path().join("etc/debian_version"))
                .await
                .is_ok();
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
        let subcontainer_wrapper = Subcontainer {
            overlay,
            name: name
                .unwrap_or_else(|| InternedString::intern(format!("subcontainer-{}", image_id))),
            image_id: image_id.clone(),
        };

        Command::new("chown")
            .arg(format!("{0}:{0}", crate::lxc::BASE_IDMAP.to_id))
            .arg(&mountpoint)
            .invoke(ErrorKind::Filesystem)
            .await?;
        let etc = mountpoint.join("etc");
        match tokio::fs::create_dir(&etc).await {
            Ok(()) => {
                Command::new("chown")
                    .arg(format!("{0}:{0}", crate::lxc::BASE_IDMAP.to_id))
                    .arg(&etc)
                    .invoke(ErrorKind::Filesystem)
                    .await?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => {
                return Err(e).with_ctx(|_| (ErrorKind::Filesystem, format!("mkdir {etc:?}")));
            }
        }
        write_file_owned_atomic(
            mountpoint.join("etc/hostname"),
            format!("{container_guid}\n"),
            crate::lxc::BASE_IDMAP.to_id,
            crate::lxc::BASE_IDMAP.to_id,
        )
        .await?;
        write_file_owned_atomic(
            mountpoint.join("etc/hosts"),
            format!("127.0.0.1\tlocalhost\n127.0.1.1\t{container_guid}\n::1\tlocalhost ip6-localhost ip6-loopback\n"),
            crate::lxc::BASE_IDMAP.to_id,
            crate::lxc::BASE_IDMAP.to_id,
        )
        .await?;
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
mod tests {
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
