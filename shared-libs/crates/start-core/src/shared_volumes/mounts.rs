use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::collections::BTreeSet;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::disk::mount::filesystem::idmapped::IdMap;
#[cfg(target_os = "linux")]
use crate::disk::mount::filesystem::syscall::mount_id;
use crate::disk::mount::filesystem::syscall::{
    DetachedMount, MountNamespace, open_beneath, open_beneath_entry, open_tree_attr_idmap_fd,
    open_tree_clone_fd, same_mount, unmount_fd, userns_fd_from_idmap,
};
use crate::disk::mount::guard::{GenericMountGuard, TmpMountGuard};
use crate::lxc::service_idmap;
use crate::prelude::*;
use crate::rpc_continuations::Guid;
use crate::service::effects::{
    PlacedFile, create_resolved, invalid_mount_location, invalid_mount_type, missing,
    open_resolved_dir, open_resolved_entry,
};
use crate::shared_volumes::{SharedVolumeGrant, SharedVolumeId};
use crate::util::io::TmpDir;

const SERVICE_ROOT: &str = "media/startos/shared-volumes";
const UNAVAILABLE_FILE: &str = "unavailable-file";
const PACKAGE_DATA_STAGES: &str = "package-data";

struct AttachedMount {
    mount: OwnedFd,
    namespace: Arc<MountNamespace>,
    detach_on_drop: bool,
}

impl AttachedMount {
    fn bind(
        source: &impl AsFd,
        destination: &OwnedFd,
        readonly: bool,
        namespace: Arc<MountNamespace>,
    ) -> Result<Self, Error> {
        Self::attach(
            DetachedMount::from_fd(open_tree_clone_fd(source.as_fd(), false)?),
            destination,
            readonly,
            namespace,
        )
    }

    /// Preserves read-only flags already set on the source tree.
    fn attach(
        detached: DetachedMount,
        destination: &OwnedFd,
        readonly: bool,
        namespace: Arc<MountNamespace>,
    ) -> Result<Self, Error> {
        detached.set_private()?;
        if readonly {
            detached.set_readonly()?;
        }
        Self::place(detached, namespace, |detached| {
            detached.attach_to_fd(destination.as_fd())
        })
    }

    fn place(
        detached: DetachedMount,
        namespace: Arc<MountNamespace>,
        attach: impl FnOnce(DetachedMount) -> Result<OwnedFd, Error> + Send,
    ) -> Result<Self, Error> {
        let mount = namespace.run(|| attach(detached))?;
        Ok(Self {
            mount,
            namespace,
            detach_on_drop: true,
        })
    }

    fn detach(&self) -> Result<(), Error> {
        self.namespace.run(|| unmount_fd(self.mount.as_fd()))
    }

    /// Disables detachment on drop.
    fn leave(&mut self) {
        self.detach_on_drop = false;
    }
}

impl Drop for AttachedMount {
    fn drop(&mut self) {
        if self.detach_on_drop {
            self.detach().log_err();
        }
    }
}

/// Clones a tree inside the namespace, where a staged source carries its read-only lock.
fn prepare_clone(
    source: BorrowedFd,
    readonly: bool,
    recursive: bool,
    namespace: &MountNamespace,
) -> Result<DetachedMount, Error> {
    namespace.run(|| {
        let detached = DetachedMount::from_fd(open_tree_clone_fd(source, recursive)?);
        detached.configure_bind(readonly)?;
        Ok(detached)
    })
}

/// Pins entry identity without retaining mount-cache ownership.
#[derive(Debug)]
pub(crate) struct PinnedEntry {
    directory: OwnedFd,
    path: PathBuf,
}

impl PinnedEntry {
    /// Pins a directory.
    pub(crate) fn open(root: &Path, relative: &Path) -> Result<Self, Error> {
        Ok(Self::new(open_beneath(
            root,
            &confined_relative(relative)?,
        )?))
    }

    /// Pins a directory or a file.
    pub(crate) fn open_entry(root: &Path, relative: &Path) -> Result<Self, Error> {
        let root = open_beneath(root, Path::new(""))?;
        Ok(Self::new(open_beneath_entry(
            root.as_fd(),
            &confined_relative(relative)?,
        )?))
    }

    fn new(directory: OwnedFd) -> Self {
        let path = PathBuf::from(format!(
            "/proc/{}/fd/{}",
            std::process::id(),
            directory.as_raw_fd()
        ));
        Self { directory, path }
    }

    pub(crate) fn is_directory(&self) -> Result<bool, Error> {
        is_directory(self.directory.as_fd())
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl AsFd for PinnedEntry {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.directory.as_fd()
    }
}

#[derive(Debug)]
pub struct PreparedSource {
    directory: PinnedEntry,
    /// The pinned entry's path below the source mount.
    relative: PathBuf,
    guard: TmpMountGuard,
    /// The host view holds container ids; attaching applies the container's map.
    container_ids: bool,
}

/// A shared volume's source to place, with the access it is granted.
pub(crate) struct SharedData {
    pub(crate) id: SharedVolumeId,
    pub(crate) attachment: PreparedAttachment,
    pub(crate) readonly: bool,
}

pub(crate) struct PreparedAttachment {
    detached: DetachedMount,
    source: PreparedSource,
}

impl PreparedAttachment {
    pub(crate) fn is_directory(&self) -> Result<bool, Error> {
        self.source.is_directory()
    }
}

impl PreparedSource {
    pub(crate) fn mount(&self) -> &TmpMountGuard {
        &self.guard
    }

    pub(crate) fn storing_container_ids(mut self) -> Self {
        self.container_ids = true;
        self
    }

    pub(crate) fn stores_container_ids(&self) -> bool {
        self.container_ids
    }

    pub(crate) fn is_directory(&self) -> Result<bool, Error> {
        self.directory.is_directory()
    }

    /// The pinned entry's host path, which follows replacements of the entry.
    pub(crate) fn host_path(&self) -> PathBuf {
        self.guard.path().join(&self.relative)
    }

    /// The pinned file and its host path. None for a directory.
    fn placed_file(&self) -> Result<Option<PlacedFile>, Error> {
        if self.is_directory()? {
            return Ok(None);
        }
        PlacedFile::opened(self.host_path(), self.directory.as_fd()).map(Some)
    }

    /// Preserves the owners of host-ID sources, including CIFS.
    pub(crate) async fn prepare_attachment(
        self,
        custom: &[IdMap],
    ) -> Result<PreparedAttachment, Error> {
        let mount = if self.stores_container_ids() {
            let userns = userns_fd_from_idmap(&service_idmap(custom)).await?;
            open_tree_attr_idmap_fd(self.directory.as_fd(), userns.as_fd(), false)?
        } else {
            open_tree_clone_fd(self.directory.as_fd(), false)?
        };
        Ok(PreparedAttachment {
            detached: DetachedMount::from_fd(mount),
            source: self,
        })
    }

    pub async fn open(guard: TmpMountGuard, subpath: Option<PathBuf>) -> Result<Self, Error> {
        tokio::task::spawn_blocking(move || {
            let relative = confined_relative(subpath.as_deref().unwrap_or(Path::new("")))?;
            let directory = PinnedEntry::open(guard.path(), &relative)?;
            Ok(Self {
                directory,
                relative,
                guard,
                container_ids: false,
            })
        })
        .await
        .with_kind(ErrorKind::Unknown)?
    }

    pub async fn into_subpath(self, subpath: Option<PathBuf>) -> Result<Self, Error> {
        let Some(subpath) = subpath else {
            return Ok(self);
        };
        tokio::task::spawn_blocking(move || {
            let directory = PinnedEntry::open_entry(self.path(), &subpath)?;
            Ok(Self {
                directory,
                relative: self.relative.join(confined_relative(&subpath)?),
                guard: self.guard,
                container_ids: self.container_ids,
            })
        })
        .await
        .with_kind(ErrorKind::Unknown)?
    }
}

impl GenericMountGuard for PreparedSource {
    fn path(&self) -> &Path {
        self.directory.path()
    }

    async fn unmount(self) -> Result<(), Error> {
        drop(self.directory);
        self.guard.unmount().await
    }
}

struct StagingRoot {
    _unavailable: AttachedMount,
    _unavailable_file: AttachedMount,
    directory: PinnedEntry,
    _mount: AttachedMount,
    _backing: TmpDir,
}

/// One managed mountpoint: a placeholder, an optional hidden layer, then the visible data layer.
/// A hidden layer is a replacement that attached beneath the visible layer and never took its place.
/// Unmounting by descriptor reaches the top mount, so a hidden layer detaches only after the layer
/// over it, which only teardown of the namespace's use of the target may do.
/// Dropping a slot ends its leases and leaves a slot holding a hidden layer attached.
struct MountSlot {
    subcontainer: Option<Guid>,
    placeholder: AttachedMount,
    hidden: Option<DataLayer>,
    data: Option<DataLayer>,
}

impl Drop for MountSlot {
    fn drop(&mut self) {
        self.end_leases();
        if self.hidden.is_some() {
            self.placeholder.leave();
            for layer in [&mut self.hidden, &mut self.data].into_iter().flatten() {
                layer.target.leave();
            }
        }
    }
}

impl MountSlot {
    fn end_leases(&self) {
        for layer in [&self.hidden, &self.data].into_iter().flatten() {
            layer.lease.end();
        }
    }

    fn top(&self) -> &AttachedMount {
        self.data
            .as_ref()
            .or(self.hidden.as_ref())
            .map_or(&self.placeholder, |layer| &layer.target)
    }

    #[cfg(target_os = "linux")]
    fn is_detached(&self, mounted: &BTreeSet<u64>) -> Result<bool, Error> {
        let layers = [&self.data, &self.hidden]
            .into_iter()
            .flatten()
            .map(|layer| &layer.target);
        for mount in std::iter::once(&self.placeholder).chain(layers) {
            if mounted.contains(&mount_id(mount.mount.as_fd())?) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    #[cfg(target_os = "linux")]
    async fn release_detached(mut self, unretired: &mut Vec<Unretired>) {
        self.placeholder.leave();
        for layer in [self.data.take(), self.hidden.take()].into_iter().flatten() {
            layer.release(unretired).await;
        }
    }

    /// Detaches the visible data layer, exposing the placeholder.
    /// Refused while a hidden layer would be uncovered.
    async fn clear_data(&mut self, unretired: &mut Vec<Unretired>) -> Result<bool, Unplaced> {
        if self.hidden.is_some() {
            return Err(rejected_mount_retained().into());
        }
        let Some(layer) = self.data.take() else {
            return Ok(false);
        };
        if let Err(error) = layer.detach() {
            self.data = Some(layer);
            return Err(error.into());
        }
        layer.release(unretired).await;
        Ok(true)
    }

    /// Detaches every layer, a hidden one included, then the placeholder.
    async fn retire(mut self, unretired: &mut Vec<Unretired>) -> Result<(), (Self, Unplaced)> {
        let mut removed = false;
        while let Some(layer) = self.data.take().or_else(|| self.hidden.take()) {
            if let Err(error) = layer.detach() {
                self.data = Some(layer);
                return Err((self, Unplaced { error, removed }));
            }
            removed = true;
            layer.release(unretired).await;
        }
        match self.detach_placeholder() {
            Ok(()) => {
                self.placeholder.leave();
                Ok(())
            }
            Err(error) => Err((self, Unplaced { error, removed })),
        }
    }

    fn detach_placeholder(&self) -> Result<(), Error> {
        #[cfg(test)]
        if FAIL_PLACEHOLDER_DETACH.get() {
            return Err(Error::new(
                eyre!("placeholder detach failed"),
                ErrorKind::Filesystem,
            ));
        }
        self.placeholder.detach()
    }

    /// Replaces the visible data layer, or detaches it when there is no new one.
    /// A failed attach changes nothing. A replacement whose predecessor fails to detach stays
    /// hidden beneath it, and the switch fails.
    async fn switch(
        &mut self,
        prepared: Option<PreparedLayer>,
        namespace: Arc<MountNamespace>,
        unretired: &mut Vec<Unretired>,
    ) -> Result<(), Unplaced> {
        let Some(PreparedLayer {
            clone,
            shared,
            package_stage,
            ..
        }) = prepared
        else {
            return self.clear_data(unretired).await.map(drop);
        };
        let attached = self.attach_clone(clone, namespace);
        if let Some(stage) = package_stage {
            retire_staged(
                unretired,
                None,
                Staged {
                    stage,
                    source: None,
                },
            )
            .await;
        }
        let new = match attached {
            Ok(target) => DataLayer {
                target,
                shared,
                lease: LayerLease::default(),
            },
            Err(error) => {
                if let Some(shared) = shared {
                    shared.retire(unretired).await;
                }
                return Err(error.into());
            }
        };
        let Some(old) = self.data.take() else {
            self.data = Some(new);
            return Ok(());
        };
        match old.detach() {
            Ok(()) => {
                old.release(unretired).await;
                self.data = Some(new);
                Ok(())
            }
            Err(error) => {
                tracing::warn!("{error}");
                self.data = Some(old);
                self.hidden = Some(new);
                Err(Error::new(
                    eyre!("{}", t!("shared-volumes.replacement-not-committed")),
                    ErrorKind::Filesystem,
                )
                .into())
            }
        }
    }

    /// Mounts over the placeholder, or beneath the visible data, which still covers it.
    fn attach_clone(
        &self,
        clone: DetachedMount,
        namespace: Arc<MountNamespace>,
    ) -> Result<AttachedMount, Error> {
        #[cfg(test)]
        if FAIL_LAYER_ATTACH.get() {
            return Err(Error::new(
                eyre!("layer attach failed"),
                ErrorKind::Filesystem,
            ));
        }
        let top = self.top().mount.as_fd();
        let beneath = self.data.is_some();
        AttachedMount::place(clone, namespace, |clone| {
            if beneath {
                clone.attach_beneath_fd(top)
            } else {
                clone.attach_to_fd(top)
            }
        })
    }
}

fn rejected_mount_retained() -> Error {
    Error::new(
        eyre!("{}", t!("shared-volumes.rejected-mount-retained")),
        ErrorKind::Filesystem,
    )
}

#[cfg(test)]
thread_local! {
    static FAIL_LAYER_ATTACH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FAIL_LAYER_DETACH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FAIL_PLACEHOLDER_DETACH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a data layer is still attached, for the attachment issued for it.
#[derive(Clone, Debug, Default)]
pub(crate) struct LayerLease(Arc<std::sync::atomic::AtomicBool>);

impl LayerLease {
    fn is_attached(&self) -> bool {
        !self.0.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn end(&self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// What a placement left visible.
#[derive(Debug, Default)]
pub(crate) struct Placed {
    /// The file a file source shows.
    pub(crate) file: Option<PlacedFile>,
    /// None when only the placeholder is visible.
    pub(crate) lease: Option<LayerLease>,
}

impl From<Option<PlacedFile>> for Placed {
    fn from(file: Option<PlacedFile>) -> Self {
        Self { file, lease: None }
    }
}

/// A data layer attached over a placeholder.
struct DataLayer {
    target: AttachedMount,
    /// The shared volume and its stage. None for package data.
    shared: Option<HeldData>,
    lease: LayerLease,
}

impl DataLayer {
    /// Detaches the layer, which must be the top mount at its mountpoint.
    fn detach(&self) -> Result<(), Error> {
        #[cfg(test)]
        if FAIL_LAYER_DETACH.get() {
            return Err(Error::new(
                eyre!("layer detach failed"),
                ErrorKind::Filesystem,
            ));
        }
        self.target.detach()
    }

    /// Ends a detached layer's lease and retires its stage, tracking a failed retirement.
    async fn release(mut self, unretired: &mut Vec<Unretired>) {
        self.lease.end();
        self.target.leave();
        if let Some(shared) = self.shared {
            shared.retire(unretired).await;
        }
    }
}

/// A placement that failed. Unless `removed`, the visible mount is unchanged.
#[derive(Debug)]
pub(crate) struct Unplaced {
    pub(crate) error: Error,
    /// Whether the previous attachment is no longer current.
    pub(crate) removed: bool,
}

impl Unplaced {
    fn superseded() -> Self {
        Self {
            error: Error::new(
                eyre!("{}", t!("shared-volumes.attachment-superseded")),
                ErrorKind::InvalidRequest,
            ),
            removed: true,
        }
    }
}

impl From<Error> for Unplaced {
    fn from(error: Error) -> Self {
        Self {
            error,
            removed: false,
        }
    }
}

/// A shared volume's grant and its stage, kept while its data is attached.
struct HeldData {
    id: SharedVolumeId,
    readonly: bool,
    /// None once the stage retired.
    staged: Option<Staged>,
}

impl HeldData {
    async fn retire(self, unretired: &mut Vec<Unretired>) {
        if let Some(staged) = self.staged {
            retire_staged(unretired, Some(self.id), staged).await;
        }
    }
}

/// A stage and the source it was cloned from.
struct Staged {
    stage: Stage,
    source: Option<PreparedSource>,
}

impl Staged {
    /// Returns the stage when its bind fails to detach.
    async fn retire(self) -> Result<(), (Self, Error)> {
        if let Err((stage, error)) = self.stage.retire().await {
            return Err((
                Self {
                    stage,
                    source: self.source,
                },
                error,
            ));
        }
        if let Some(source) = self.source {
            source.unmount().await.log_err();
        }
        Ok(())
    }
}

/// A stage whose retirement failed, with the shared volume it stages.
type Unretired = (Option<SharedVolumeId>, Staged);

async fn retire_staged(
    unretired: &mut Vec<Unretired>,
    volume: Option<SharedVolumeId>,
    staged: Staged,
) {
    if let Err((staged, error)) = staged.retire().await {
        tracing::warn!("{error}");
        unretired.push((volume, staged));
    }
}

/// Retries matching retirements, keeping those that fail again.
async fn retry_unretired(
    unretired: &mut Vec<Unretired>,
    matches: impl Fn(Option<&SharedVolumeId>) -> bool,
) -> Result<(), Error> {
    let mut errors = ErrorCollection::new();
    for (volume, staged) in std::mem::take(unretired) {
        if !matches(volume.as_ref()) {
            unretired.push((volume, staged));
            continue;
        }
        if let Err((staged, error)) = staged.retire().await {
            unretired.push((volume, staged));
            errors.handle(Err::<(), _>(error));
        }
    }
    errors.into_result()
}

/// A data layer to place: shared-volume data, or package data cloned on the host.
pub(crate) enum Layer {
    Shared(SharedData),
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    PackageData {
        detached: DetachedMount,
        readonly: bool,
    },
}

/// A data layer cloned for the service and not yet attached at its target.
struct PreparedLayer {
    clone: DetachedMount,
    shared: Option<HeldData>,
    /// A package-data stage, retired once the clone is attached or discarded.
    package_stage: Option<Stage>,
    file: Option<PlacedFile>,
}

impl PreparedLayer {
    async fn discard(self, unretired: &mut Vec<Unretired>) {
        if let Some(stage) = self.package_stage {
            retire_staged(
                unretired,
                None,
                Staged {
                    stage,
                    source: None,
                },
            )
            .await;
        }
        if let Some(shared) = self.shared {
            shared.retire(unretired).await;
        }
    }
}

/// A tree attached below the host staging root, which propagates it into the service.
struct Stage {
    mount: AttachedMount,
    host_path: PathBuf,
    /// The entry's path below the service root.
    path: PathBuf,
}

#[cfg(test)]
thread_local! {
    static FAIL_STAGE_RETIREMENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl Stage {
    /// Returns the stage when its bind fails to detach.
    async fn retire(mut self) -> Result<(), (Self, Error)> {
        #[cfg(test)]
        if FAIL_STAGE_RETIREMENT.get() {
            return Err((
                self,
                Error::new(eyre!("stage retirement failed"), ErrorKind::Filesystem),
            ));
        }
        if let Err(error) = self.mount.detach() {
            return Err((self, error));
        }
        self.mount.leave();
        match tokio::fs::metadata(&self.host_path).await {
            Ok(metadata) if metadata.is_dir() => tokio::fs::remove_dir(&self.host_path).await,
            Ok(_) => tokio::fs::remove_file(&self.host_path).await,
            Err(error) => Err(error),
        }
        .log_err();
        Ok(())
    }
}

impl StagingRoot {
    /// Stages a tree and clones the service's copy of it.
    async fn prepare(
        &self,
        group: &str,
        detached: DetachedMount,
        directory: bool,
        readonly: bool,
        service_root: &Path,
        namespace: &MountNamespace,
    ) -> Result<(Stage, Result<DetachedMount, Error>), Error> {
        let stage = self.stage(group, detached, directory, readonly).await?;
        let clone = open_beneath(service_root, Path::new(""))
            .and_then(|root| open_resolved_entry(root.as_fd(), &stage.path))
            .and_then(|staged| prepare_clone(staged.as_fd(), readonly, true, namespace));
        Ok((stage, clone))
    }

    async fn stage(
        &self,
        group: &str,
        detached: DetachedMount,
        directory: bool,
        readonly: bool,
    ) -> Result<Stage, Error> {
        let relative = Path::new(group).join(Guid::new().to_string());
        let host_path = self.directory.path().join(&relative);
        if directory {
            tokio::fs::create_dir_all(&host_path).await
        } else {
            tokio::fs::create_dir_all(self.directory.path().join(group)).await?;
            tokio::fs::write(&host_path, b"").await
        }
        .with_kind(ErrorKind::Filesystem)?;
        let destination = PinnedEntry::open_entry(self.directory.path(), &relative)?.directory;
        let mount = AttachedMount::attach(
            detached,
            &destination,
            readonly,
            self._mount.namespace.clone(),
        );
        let mount = match mount {
            Ok(mount) => mount,
            Err(error) => {
                if directory {
                    tokio::fs::remove_dir(&host_path).await
                } else {
                    tokio::fs::remove_file(&host_path).await
                }
                .log_err();
                return Err(error);
            }
        };
        Ok(Stage {
            mount,
            host_path,
            path: Path::new(SERVICE_ROOT).join(relative),
        })
    }
}

/// A mount target opened through the service view.
struct Target {
    root: OwnedFd,
    location: PathBuf,
    entry: Option<OwnedFd>,
}

impl Target {
    /// Rejects the container root itself.
    fn open(service_root: &Path, container_root: &Path, location: &Path) -> Result<Self, Error> {
        let location = confined_relative(location)?;
        location.file_name().ok_or_else(invalid_mount_location)?;
        let root = open_resolved_dir(
            open_beneath(service_root, Path::new(""))?.as_fd(),
            container_root,
        )?;
        let entry = match open_resolved_entry(root.as_fd(), &location) {
            Ok(entry) => {
                require_descendant(root.as_fd(), entry.as_fd())?;
                Some(entry)
            }
            Err(error) if missing(&error) => None,
            Err(error) => return Err(error),
        };
        Ok(Self {
            root,
            location,
            entry,
        })
    }

    fn kind(&self) -> Result<Option<bool>, Error> {
        self.entry
            .as_ref()
            .map(|entry| is_directory(entry.as_fd()))
            .transpose()
    }

    /// The existing entry, or a new one of the kind.
    fn into_entry(self, directory: bool) -> Result<OwnedFd, Error> {
        if let Some(entry) = self.entry {
            return Ok(entry);
        }
        let entry = create_resolved(self.root.as_fd(), &self.location, directory)?;
        require_descendant(self.root.as_fd(), entry.as_fd())?;
        Ok(entry)
    }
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

/// Revocation detaches SDK-managed targets and stages, including manually managed subcontainers.
/// Independent aliases and open handles remain outside this best-effort boundary.
#[derive(Default)]
pub struct SharedVolumeMounts {
    blocked: bool,
    /// Keyed by the resolved service-relative target, independent of its subcontainer owner.
    slots: BTreeMap<PathBuf, MountSlot>,
    /// Stages whose bind failed to detach; retried by revocation and teardown.
    unretired: Vec<Unretired>,
    root: Option<StagingRoot>,
}

impl SharedVolumeMounts {
    /// The caller must establish this root before executing package JavaScript.
    pub(crate) async fn new(rootfs: &Path) -> Result<Self, Error> {
        let backing = TmpDir::new().await?;
        tokio::fs::set_permissions(&*backing, std::fs::Permissions::from_mode(0o755)).await?;
        std::os::unix::fs::chown(&*backing, Some(0), Some(0))?;
        let source = PinnedEntry::open(&backing, Path::new(""))?;
        let target = rootfs.join(SERVICE_ROOT);
        tokio::fs::create_dir_all(&target).await?;
        let destination = open_beneath(rootfs, Path::new(SERVICE_ROOT))?;
        let namespace = Arc::new(MountNamespace::for_process(std::process::id())?);
        let mount = AttachedMount::bind(&source, &destination, false, namespace.clone())?;
        let directory = PinnedEntry::open(&target, Path::new(""))?;
        let empty = directory.path().join("unavailable");
        tokio::fs::create_dir(&empty).await?;
        tokio::fs::set_permissions(&empty, std::fs::Permissions::from_mode(0)).await?;
        let empty = open_beneath(directory.path(), Path::new("unavailable"))?;
        let unavailable = AttachedMount::bind(&empty, &empty, true, namespace.clone())?;
        let empty_file = directory.path().join(UNAVAILABLE_FILE);
        tokio::fs::write(&empty_file, b"").await?;
        tokio::fs::set_permissions(&empty_file, std::fs::Permissions::from_mode(0)).await?;
        let empty_file = PinnedEntry::open_entry(directory.path(), Path::new(UNAVAILABLE_FILE))?;
        let unavailable_file =
            AttachedMount::bind(&empty_file, &empty_file.directory, true, namespace)?;
        Ok(Self {
            blocked: false,
            root: Some(StagingRoot {
                _unavailable: unavailable,
                _unavailable_file: unavailable_file,
                directory,
                _mount: mount,
                _backing: backing,
            }),
            slots: BTreeMap::new(),
            unretired: Vec::new(),
        })
    }

    pub fn block(&mut self) {
        self.blocked = true;
    }
    pub fn allow(&mut self) {
        self.blocked = false;
    }

    pub fn check_allowed(&self) -> Result<(), Error> {
        if self.blocked {
            return Err(Error::new(
                eyre!(t!("shared-volumes.backup-isolation")),
                ErrorKind::Authorization,
            ));
        }
        Ok(())
    }

    /// Whether the data layer a lease was issued for is still attached.
    pub(crate) fn holds(&self, lease: &LayerLease) -> bool {
        lease.is_attached()
    }

    /// Returns what the placement left visible.
    /// An absent target of unknown kind gets no placeholder.
    /// A mountpoint holding a hidden layer refuses every change until teardown.
    /// Re-placement requires the leased mount to remain at the resolved target.
    /// Callers hold the subcontainer lifetime and, for shared mounts, the management gate.
    pub(crate) async fn place(
        &mut self,
        guid: Option<&Guid>,
        location: &Path,
        service_root: &Path,
        container_root: &Path,
        kind: Option<bool>,
        namespace: Arc<MountNamespace>,
        layer: Option<Layer>,
        replacing: Option<&LayerLease>,
    ) -> Result<Placed, Unplaced> {
        if !matches!(layer, Some(Layer::PackageData { .. })) {
            self.check_allowed()?;
        }
        let key = container_root.join(confined_relative(location)?);
        if let Some(lease) = replacing {
            let current = self
                .slots
                .get(&key)
                .and_then(|slot| slot.data.as_ref())
                .is_some_and(|data| data.lease.is(lease));
            if !current || !self.holds(lease) {
                return Err(Unplaced::superseded());
            }
        }
        if self
            .slots
            .get(&key)
            .is_some_and(|slot| slot.hidden.is_some())
        {
            return Err(rejected_mount_retained().into());
        }
        let target = Target::open(service_root, container_root, location)?;
        let reuse = match (self.slots.get(&key), target.entry.as_ref()) {
            (Some(slot), Some(entry)) => same_mount(slot.top().mount.as_fd(), entry.as_fd())?,
            _ => false,
        };
        if replacing.is_some() && !reuse {
            return Err(Unplaced::superseded());
        }
        let Some(directory) = target_kind(kind, target.kind()?)? else {
            self.retire_slot(&key).await?;
            return Ok(Placed::default());
        };
        let destination = target.into_entry(directory)?;
        let placeholder = if reuse {
            None
        } else {
            let source = open_resolved_entry(
                open_beneath(service_root, Path::new(""))?.as_fd(),
                &Path::new(SERVICE_ROOT).join(if directory {
                    "unavailable"
                } else {
                    UNAVAILABLE_FILE
                }),
            )?;
            Some(prepare_clone(source.as_fd(), true, false, &namespace)?)
        };
        let prepared = match layer {
            Some(layer) => Some(
                self.prepare_layer(layer, directory, service_root, &namespace)
                    .await?,
            ),
            None => None,
        };
        let file = prepared.as_ref().and_then(|prepared| prepared.file.clone());
        let placed = match placeholder {
            None => {
                let slot = self.slots.get_mut(&key).or_not_found("volume mountpoint")?;
                slot.switch(prepared, namespace, &mut self.unretired).await
            }
            Some(placeholder) => {
                self.install(
                    key.clone(),
                    guid.cloned(),
                    destination,
                    placeholder,
                    prepared,
                    namespace,
                )
                .await
            }
        };
        if matches!(placed, Ok(()) | Err(Unplaced { removed: true, .. })) {
            self.end_nested_leases(&key);
        }
        placed?;
        let lease = self
            .slots
            .get(&key)
            .and_then(|slot| slot.data.as_ref())
            .map(|layer| layer.lease.clone());
        Ok(Placed {
            file: file.filter(|_| lease.is_some()),
            lease,
        })
    }

    async fn prepare_layer(
        &mut self,
        layer: Layer,
        directory: bool,
        service_root: &Path,
        namespace: &MountNamespace,
    ) -> Result<PreparedLayer, Error> {
        let root = self.root.as_ref().or_not_found("staging root")?;
        let (group, detached, directory, readonly, shared) = match layer {
            Layer::Shared(SharedData {
                id,
                attachment: PreparedAttachment { detached, source },
                readonly,
            }) => {
                let file = source.placed_file()?;
                let directory = source.is_directory()?;
                (
                    id.to_string(),
                    detached,
                    directory,
                    readonly,
                    Some((id, source, file)),
                )
            }
            Layer::PackageData { detached, readonly } => (
                PACKAGE_DATA_STAGES.to_owned(),
                detached,
                directory,
                readonly,
                None,
            ),
        };
        let (stage, clone) = root
            .prepare(
                &group,
                detached,
                directory,
                readonly,
                service_root,
                namespace,
            )
            .await?;
        let (shared, file) = match shared {
            Some((id, source, file)) => (Some((id, source)), file),
            None => (None, None),
        };
        let clone = match clone {
            Ok(clone) => clone,
            Err(error) => {
                let (volume, source) =
                    shared.map_or((None, None), |(id, source)| (Some(id), Some(source)));
                retire_staged(&mut self.unretired, volume, Staged { stage, source }).await;
                return Err(error);
            }
        };
        Ok(match shared {
            Some((id, source)) => PreparedLayer {
                clone,
                shared: Some(HeldData {
                    id,
                    readonly,
                    staged: Some(Staged {
                        stage,
                        source: Some(source),
                    }),
                }),
                package_stage: None,
                file,
            },
            None => PreparedLayer {
                clone,
                shared: None,
                package_stage: Some(stage),
                file: None,
            },
        })
    }

    /// Installs a new slot at the destination, retiring any stale slot for the key.
    async fn install(
        &mut self,
        key: PathBuf,
        subcontainer: Option<Guid>,
        destination: OwnedFd,
        placeholder: DetachedMount,
        prepared: Option<PreparedLayer>,
        namespace: Arc<MountNamespace>,
    ) -> Result<(), Unplaced> {
        let removed = match self.retire_slot(&key).await {
            Ok(removed) => removed,
            Err(unplaced) => {
                if let Some(prepared) = prepared {
                    prepared.discard(&mut self.unretired).await;
                }
                return Err(unplaced);
            }
        };
        let placeholder = match AttachedMount::place(placeholder, namespace.clone(), |detached| {
            detached.attach_to_fd(destination.as_fd())
        }) {
            Ok(placeholder) => placeholder,
            Err(error) => {
                if let Some(prepared) = prepared {
                    prepared.discard(&mut self.unretired).await;
                }
                return Err(Unplaced { error, removed });
            }
        };
        let mut slot = MountSlot {
            subcontainer,
            placeholder,
            hidden: None,
            data: None,
        };
        match slot.switch(prepared, namespace, &mut self.unretired).await {
            Ok(()) => {
                self.slots.insert(key, slot);
                Ok(())
            }
            Err(mut unplaced) => {
                if let Err((slot, cleanup)) = slot.retire(&mut self.unretired).await {
                    tracing::warn!("{}", cleanup.error);
                    self.slots.insert(key, slot);
                }
                unplaced.removed |= removed;
                Err(unplaced)
            }
        }
    }

    /// Retires a slot in the live namespace; one holding a hidden layer is refused.
    /// Keeps a partially detached slot for retry. False when no slot existed.
    async fn retire_slot(&mut self, key: &Path) -> Result<bool, Unplaced> {
        if self
            .slots
            .get(key)
            .is_some_and(|slot| slot.hidden.is_some())
        {
            return Err(rejected_mount_retained().into());
        }
        self.teardown_slot(key).await
    }

    /// The caller must ensure any covered slot is no longer reachable.
    async fn teardown_slot(&mut self, key: &Path) -> Result<bool, Unplaced> {
        let Some(slot) = self.slots.remove(key) else {
            return Ok(false);
        };
        let retired = slot.retire(&mut self.unretired).await;
        let removed = match &retired {
            Ok(()) => true,
            Err((_, unplaced)) => unplaced.removed,
        };
        if removed {
            self.end_nested_leases(key);
        }
        if let Err((slot, unplaced)) = retired {
            self.slots.insert(key.to_owned(), slot);
            return Err(unplaced);
        }
        Ok(true)
    }

    fn end_nested_leases(&self, mountpoint: &Path) {
        for (path, slot) in &self.slots {
            if path.as_path() != mountpoint && path.starts_with(mountpoint) {
                slot.end_leases();
            }
        }
    }

    fn subcontainer_keys(&self, guid: &Guid) -> Vec<PathBuf> {
        self.slots
            .iter()
            .filter(|(_, slot)| slot.subcontainer.as_ref() == Some(guid))
            .map(|(path, _)| path.clone())
            .collect()
    }

    /// Retires a subcontainer's slots while its root is attached, refusing covered ones.
    pub async fn remove_subcontainer(&mut self, guid: &Guid) -> Result<(), Error> {
        let mut errors = ErrorCollection::new();
        for key in self.subcontainer_keys(guid) {
            errors.handle(
                self.retire_slot(&key)
                    .await
                    .map(drop)
                    .map_err(|unplaced| unplaced.error),
            );
        }
        errors.into_result()
    }

    /// Covered stacks leave tracking only after disappearing from the service's mount table.
    #[cfg(target_os = "linux")]
    pub(crate) async fn release_subcontainer(
        &mut self,
        guid: &Guid,
        pid: u32,
    ) -> Result<(), Error> {
        let keys = self.subcontainer_keys(guid);
        if keys.is_empty() {
            return Ok(());
        }
        let mountinfo = tokio::fs::read(format!("/proc/{pid}/mountinfo")).await?;
        let mounted = String::from_utf8_lossy(&mountinfo)
            .lines()
            .map(|line| {
                line.split_ascii_whitespace()
                    .next()
                    .or_not_found("mount ID")?
                    .parse::<u64>()
                    .with_kind(ErrorKind::Filesystem)
            })
            .collect::<Result<BTreeSet<u64>, Error>>()?;
        let mut errors = ErrorCollection::new();
        for key in keys {
            if errors.handle(self.slots[&key].is_detached(&mounted)) == Some(true) {
                if let Some(slot) = self.slots.remove(&key) {
                    slot.release_detached(&mut self.unretired).await;
                }
            }
        }
        errors.handle(self.remove_subcontainer(guid).await);
        errors.into_result()
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) async fn release_subcontainer(&mut self, guid: &Guid, _: u32) -> Result<(), Error> {
        self.remove_subcontainer(guid).await
    }

    /// Success requires incompatible targets and stages to be detached.
    /// A bind that only teardown can detach stays tracked with its grant.
    pub(crate) async fn reconcile_grant(
        &mut self,
        volume: &SharedVolumeId,
        grant: Option<&SharedVolumeGrant>,
    ) -> Result<(), Error> {
        let revoked = |shared: &HeldData| {
            shared.id == *volume && !grant.is_some_and(|grant| grant.allows(shared.readonly))
        };
        let layer_revoked = |layer: &Option<DataLayer>| {
            layer
                .as_ref()
                .and_then(|layer| layer.shared.as_ref())
                .is_some_and(revoked)
        };
        let mut errors = ErrorCollection::new();
        let mut cleared = Vec::new();
        for (key, slot) in self.slots.iter_mut() {
            if !layer_revoked(&slot.hidden) && !layer_revoked(&slot.data) {
                continue;
            }
            if slot.hidden.is_none() {
                match slot.clear_data(&mut self.unretired).await {
                    Ok(true) => cleared.push(key.clone()),
                    Ok(false) => {}
                    Err(unplaced) => {
                        errors.handle(Err::<(), _>(unplaced.error));
                    }
                }
                continue;
            }
            for layer in [&mut slot.hidden, &mut slot.data].into_iter().flatten() {
                let Some(shared) = layer.shared.as_mut().filter(|shared| revoked(shared)) else {
                    continue;
                };
                if let Some(staged) = shared.staged.take() {
                    retire_staged(&mut self.unretired, Some(shared.id.clone()), staged).await;
                }
            }
            errors.handle(Err::<(), _>(rejected_mount_retained()));
        }
        for key in &cleared {
            self.end_nested_leases(key);
        }
        errors.handle(retry_unretired(&mut self.unretired, |id| id == Some(volume)).await);
        errors.into_result()
    }

    async fn teardown_slots(&mut self, keys: Vec<PathBuf>) -> Result<(), Error> {
        let mut errors = ErrorCollection::new();
        for key in keys {
            errors.handle(
                self.teardown_slot(&key)
                    .await
                    .map(drop)
                    .map_err(|unplaced| unplaced.error),
            );
        }
        errors.into_result()
    }

    /// Blocks placement and retires every slot except covered ones, which wait for `teardown`.
    pub async fn clear(&mut self) -> Result<(), Error> {
        self.blocked = true;
        let mut errors = ErrorCollection::new();
        errors.handle(
            self.teardown_slots(
                self.slots
                    .iter()
                    .filter(|(_, slot)| slot.hidden.is_none())
                    .map(|(key, _)| key.clone())
                    .collect(),
            )
            .await,
        );
        errors.handle(retry_unretired(&mut self.unretired, |_| true).await);
        errors.into_result()
    }

    /// Retires every slot, covered ones included.
    /// The caller must first stop every process in the service's mount namespace.
    pub async fn teardown(&mut self) -> Result<(), Error> {
        self.blocked = true;
        let mut errors = ErrorCollection::new();
        errors.handle(
            self.teardown_slots(self.slots.keys().cloned().collect())
                .await,
        );
        errors.handle(retry_unretired(&mut self.unretired, |_| true).await);
        errors.into_result()
    }
}

pub(crate) fn is_directory(entry: BorrowedFd) -> Result<bool, Error> {
    let stat = nix::sys::stat::fstat(entry).with_kind(ErrorKind::Filesystem)?;
    Ok(stat.st_mode & libc::S_IFMT == libc::S_IFDIR)
}

/// Whether a mount target is a directory, from the known kind and any existing target.
/// None when neither fixes it. Rejects an existing target of another kind.
pub(crate) fn target_kind(
    known: Option<bool>,
    existing: Option<bool>,
) -> Result<Option<bool>, Error> {
    match (known, existing) {
        (Some(known), Some(existing)) if known != existing => Err(invalid_mount_type()),
        (known, existing) => Ok(known.or(existing)),
    }
}

pub fn confined_relative(path: &Path) -> Result<PathBuf, Error> {
    let mut relative = PathBuf::new();
    for component in path.components() {
        match component {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(name) => relative.push(name),
            _ => {
                return Err(Error::new(
                    eyre!(t!("shared-volumes.invalid-path")),
                    ErrorKind::InvalidRequest,
                ));
            }
        }
    }
    Ok(relative)
}

#[cfg(test)]
pub(crate) mod tests;
