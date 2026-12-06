use std::path::{Path, PathBuf};

use imbl_value::InternedString;

use crate::ImageId;
use crate::disk::mount::confined::ConfinedMount;
use crate::disk::mount::filesystem::ReadWrite;
use crate::disk::mount::filesystem::overlayfs::OverlayGuard;
use crate::disk::mount::guard::{GenericMountGuard, TMP_MOUNTPOINT};
use crate::rpc_continuations::Guid;
use crate::service::effects::prelude::*;
use crate::service::persistent_container::Subcontainer;
use crate::util::io::blocking_fs;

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
    let mut shared_volumes = context
        .seed
        .persistent_container
        .shared_volumes
        .lock()
        .await;
    let mut subcontainers = context.seed.persistent_container.subcontainers.lock().await;
    if let Some(subcontainer) = subcontainers.get(&guid) {
        kill_subcontainer(&context.seed.persistent_container, subcontainer).await?;
        shared_volumes.remove_subcontainer(&guid).await?;
        subcontainers.remove(&guid).unwrap().unmount().await?;
    } else {
        tracing::warn!(
            "Could not find a subcontainer fs to destroy; assumming that it already is destroyed and will be skipping"
        );
    }
    Ok(())
}

async fn kill_subcontainer(
    container: &crate::service::persistent_container::PersistentContainer,
    subcontainer: &Subcontainer,
) -> Result<(), Error> {
    #[cfg(target_os = "linux")]
    {
        let attached_path = subcontainer.attached.path().to_owned();
        let cleanup = container.subcontainer_cleanup.clone().lock_owned().await;
        let container_init = container
            .lxc_container
            .get()
            .or_not_found("lxc container")?
            .pid()
            .await?;
        tokio::task::spawn_blocking(move || {
            let _cleanup = cleanup;
            let owner = std::fs::File::open(format!("/proc/{container_init}/ns/pid"))
                .with_ctx(|_| (ErrorKind::Filesystem, "open container pid namespace"))?;
            sync::kill_init(std::os::fd::AsFd::as_fd(&owner), &attached_path)
        })
        .await
        .with_kind(ErrorKind::Unknown)??;
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (container, subcontainer);
    Ok(())
}

pub(in crate::service) async fn kill_all(
    container: &crate::service::persistent_container::PersistentContainer,
) -> Result<(), Error> {
    let subcontainers = container.subcontainers.lock().await;
    let mut errors = ErrorCollection::new();
    for subcontainer in subcontainers.values() {
        errors.handle(kill_subcontainer(container, subcontainer).await);
    }
    errors.into_result()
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
}

rpc_toolkit::reflect_ts!(CreateSubcontainerFsParams);
rpc_toolkit::ts_export!(CreateSubcontainerFsParams, namespaces = [""]);
#[instrument(skip_all)]
pub async fn create_subcontainer_fs(
    context: EffectContext,
    CreateSubcontainerFsParams { image_id, name }: CreateSubcontainerFsParams,
) -> Result<(PathBuf, Guid), Error> {
    let context = context.deref()?;
    let mut subcontainers = context.seed.persistent_container.subcontainers.lock().await;
    ensure_code!(
        !context
            .seed
            .persistent_container
            .forcing_stop
            .load(std::sync::atomic::Ordering::SeqCst),
        ErrorKind::InvalidRequest,
        "{}",
        t!("control.force-stop-in-progress")
    );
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

        let overlay = OverlayGuard::mount_layers(
            &[],
            image,
            nvidia_overlay,
            Path::new(TMP_MOUNTPOINT).join(format!("subcontainer-{guid}")),
        )
        .await?;
        {
            let root = confined_fs::Dir::open(overlay.path())?;
            let hostname = format!("{container_guid}\n");
            let hosts = format!(
                "127.0.0.1\tlocalhost\n127.0.1.1\t{container_guid}\n::1\tlocalhost ip6-localhost ip6-loopback\n"
            );
            let owner = (crate::lxc::BASE_IDMAP.to_id, crate::lxc::BASE_IDMAP.to_id);
            blocking_fs(move || write_identity(&root, owner, &hostname, &hosts)).await?;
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
        subcontainers.insert(guid.clone(), subcontainer_wrapper);
        Ok((container_mountpoint, guid))
    } else {
        Err(Error::new(
            eyre!("image {image_id} not found in s9pk"),
            ErrorKind::NotFound,
        ))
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
