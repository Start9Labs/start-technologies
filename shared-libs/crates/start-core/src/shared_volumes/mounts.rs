use std::collections::BTreeMap;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::disk::mount::filesystem::idmapped::IdMap;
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

    /// Releases the handle and leaves the mount attached.
    fn leave(mut self) {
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

/// One managed mountpoint: a placeholder, hidden layers, then at most one visible data layer.
/// A hidden layer is a replacement that attached beneath the visible layer and never took its place.
/// Unmounting by descriptor reaches the top mount, so layers detach from the top down.
struct MountSlot {
    placeholder: AttachedMount,
    /// Bottom to top, all beneath the visible layer.
    hidden: Vec<DataLayer>,
    data: Option<DataLayer>,
}

impl MountSlot {
    fn top(&self) -> &AttachedMount {
        self.data
            .as_ref()
            .or(self.hidden.last())
            .map_or(&self.placeholder, |layer| &layer.target)
    }

    /// Returns whether the previous data layer detached, including on partial failure.
    async fn clear_data(&mut self) -> Result<bool, Unplaced> {
        let mut removed = false;
        while let Some(layer) = self.data.take().or_else(|| self.hidden.pop()) {
            if let Err(error) = layer.detach() {
                self.data = Some(layer);
                return Err(Unplaced { error, removed });
            }
            removed = true;
            layer.release().await;
        }
        Ok(removed)
    }

    async fn retire(mut self) -> Result<(), (Self, Unplaced)> {
        let removed = match self.clear_data().await {
            Ok(removed) => removed,
            Err(unplaced) => return Err((self, unplaced)),
        };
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

    /// Replaces the visible data layer, or detaches every data layer when there is no new one.
    /// A failed attach changes nothing. A replacement whose predecessor fails to detach stays
    /// hidden beneath it, and the switch fails.
    async fn switch(
        &mut self,
        prepared: Option<PreparedLayer>,
        namespace: Arc<MountNamespace>,
    ) -> Result<(), Unplaced> {
        let Some(prepared) = prepared else {
            return self.clear_data().await.map(drop);
        };
        let new = prepared.attach(self, namespace).await?;
        let Some(old) = self.data.take() else {
            self.data = Some(new);
            return Ok(());
        };
        match old.detach() {
            Ok(()) => {
                old.release().await;
                self.data = Some(new);
                Ok(())
            }
            Err(error) => {
                self.data = Some(old);
                self.hidden.push(new);
                Err(replacement_not_committed(error).into())
            }
        }
    }
}

fn replacement_not_committed(error: Error) -> Error {
    tracing::warn!("{error}");
    Error::new(
        eyre!("{}", t!("shared-volumes.replacement-not-committed")),
        ErrorKind::Filesystem,
    )
}

#[cfg(test)]
thread_local! {
    static FAIL_LAYER_ATTACH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FAIL_LAYER_DETACH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FAIL_PLACEHOLDER_DETACH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A data layer attached over a placeholder.
struct DataLayer {
    target: AttachedMount,
    /// The shared volume and its stage. None for package data.
    shared: Option<HeldData>,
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

    /// Stops tracking a detached layer and retires its stage.
    async fn release(self) {
        self.target.leave();
        if let Some(shared) = self.shared {
            shared.retire().await.log_err();
        }
    }
}

/// A placement that failed. Unless `removed`, the visible mount is unchanged.
#[derive(Debug)]
pub(crate) struct Unplaced {
    pub(crate) error: Error,
    /// Whether the mount the previous attachment described was detached.
    pub(crate) removed: bool,
}

impl From<Error> for Unplaced {
    fn from(error: Error) -> Self {
        Self {
            error,
            removed: false,
        }
    }
}

/// A shared volume's stage and source, kept while its data is attached.
struct HeldData {
    id: SharedVolumeId,
    readonly: bool,
    stage: Stage,
    source: PreparedSource,
}

impl HeldData {
    async fn retire(self) -> Result<(), Error> {
        self.stage.retire().await?;
        self.source.unmount().await
    }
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
    /// Mounts over the placeholder, or beneath the current data, which still covers it.
    async fn attach(
        self,
        slot: &MountSlot,
        namespace: Arc<MountNamespace>,
    ) -> Result<DataLayer, Error> {
        let Self {
            clone,
            shared,
            package_stage,
            ..
        } = self;
        let attached = (|| {
            #[cfg(test)]
            if FAIL_LAYER_ATTACH.get() {
                return Err(Error::new(
                    eyre!("layer attach failed"),
                    ErrorKind::Filesystem,
                ));
            }
            let top = slot.top().mount.as_fd();
            AttachedMount::place(clone, namespace, |clone| {
                if slot.data.is_some() {
                    clone.attach_beneath_fd(top)
                } else {
                    clone.attach_to_fd(top)
                }
            })
        })();
        if let Some(stage) = package_stage {
            stage.retire().await.log_err();
        }
        match attached {
            Ok(target) => Ok(DataLayer { target, shared }),
            Err(error) => {
                if let Some(shared) = shared {
                    shared.retire().await.log_err();
                }
                Err(error)
            }
        }
    }

    async fn discard(self) {
        if let Some(stage) = self.package_stage {
            stage.retire().await.log_err();
        }
        if let Some(shared) = self.shared {
            shared.retire().await.log_err();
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
    async fn retire(self) -> Result<(), Error> {
        #[cfg(test)]
        if FAIL_STAGE_RETIREMENT.get() {
            return Err(Error::new(
                eyre!("stage retirement failed"),
                ErrorKind::Filesystem,
            ));
        }
        self.mount.detach()?;
        self.mount.leave();
        if tokio::fs::metadata(&self.host_path).await?.is_dir() {
            tokio::fs::remove_dir(self.host_path).await?;
        } else {
            tokio::fs::remove_file(self.host_path).await?;
        }
        Ok(())
    }
}

impl StagingRoot {
    /// Stages a tree and clones the service's copy of it, retiring the stage on failure.
    async fn prepare(
        &self,
        group: &str,
        detached: DetachedMount,
        directory: bool,
        readonly: bool,
        service_root: &Path,
        namespace: &MountNamespace,
    ) -> Result<(Stage, DetachedMount), Error> {
        let stage = self.stage(group, detached, directory, readonly).await?;
        let clone = open_beneath(service_root, Path::new(""))
            .and_then(|root| open_resolved_entry(root.as_fd(), &stage.path))
            .and_then(|staged| prepare_clone(staged.as_fd(), readonly, true, namespace));
        match clone {
            Ok(clone) => Ok((stage, clone)),
            Err(error) => {
                stage.retire().await.log_err();
                Err(error)
            }
        }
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
    slots: BTreeMap<(Option<Guid>, PathBuf), MountSlot>,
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

    /// Returns the visible file for a shared file source.
    /// An absent target of unknown kind gets no placeholder.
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
    ) -> Result<Option<PlacedFile>, Unplaced> {
        if !matches!(layer, Some(Layer::PackageData { .. })) {
            self.check_allowed()?;
        }
        let key = (guid.cloned(), confined_relative(location)?);
        let target = Target::open(service_root, container_root, location)?;
        let Some(directory) = target_kind(kind, target.kind()?)? else {
            self.retire_slot(&key).await?;
            return Ok(None);
        };
        let destination = target.into_entry(directory)?;
        let reuse = match self.slots.get(&key) {
            Some(slot) => same_mount(slot.top().mount.as_fd(), destination.as_fd())?,
            None => false,
        };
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
        match placeholder {
            None => {
                self.slots
                    .get_mut(&key)
                    .or_not_found("volume mountpoint")?
                    .switch(prepared, namespace)
                    .await?
            }
            Some(placeholder) => {
                self.install(key, destination, placeholder, prepared, namespace)
                    .await?
            }
        }
        Ok(file)
    }

    async fn prepare_layer(
        &self,
        layer: Layer,
        directory: bool,
        service_root: &Path,
        namespace: &MountNamespace,
    ) -> Result<PreparedLayer, Error> {
        let root = self.root.as_ref().or_not_found("staging root")?;
        match layer {
            Layer::Shared(SharedData {
                id,
                attachment: PreparedAttachment { detached, source },
                readonly,
            }) => {
                let file = source.placed_file()?;
                let (stage, clone) = root
                    .prepare(
                        id.as_ref(),
                        detached,
                        source.is_directory()?,
                        readonly,
                        service_root,
                        namespace,
                    )
                    .await?;
                Ok(PreparedLayer {
                    clone,
                    shared: Some(HeldData {
                        id,
                        readonly,
                        stage,
                        source,
                    }),
                    package_stage: None,
                    file,
                })
            }
            Layer::PackageData { detached, readonly } => {
                let (stage, clone) = root
                    .prepare(
                        PACKAGE_DATA_STAGES,
                        detached,
                        directory,
                        readonly,
                        service_root,
                        namespace,
                    )
                    .await?;
                Ok(PreparedLayer {
                    clone,
                    shared: None,
                    package_stage: Some(stage),
                    file: None,
                })
            }
        }
    }

    /// Installs a new slot at the destination, retiring any stale slot for the key.
    async fn install(
        &mut self,
        key: (Option<Guid>, PathBuf),
        destination: OwnedFd,
        placeholder: DetachedMount,
        prepared: Option<PreparedLayer>,
        namespace: Arc<MountNamespace>,
    ) -> Result<(), Unplaced> {
        let removed = match self.retire_slot(&key).await {
            Ok(removed) => removed,
            Err(unplaced) => {
                if let Some(prepared) = prepared {
                    prepared.discard().await;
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
                    prepared.discard().await;
                }
                return Err(Unplaced { error, removed });
            }
        };
        let mut slot = MountSlot {
            placeholder,
            hidden: Vec::new(),
            data: None,
        };
        match slot.switch(prepared, namespace).await {
            Ok(()) => {
                self.slots.insert(key, slot);
                Ok(())
            }
            Err(mut unplaced) => {
                if let Err((slot, cleanup)) = slot.retire().await {
                    tracing::warn!("{}", cleanup.error);
                    self.slots.insert(key, slot);
                }
                unplaced.removed |= removed;
                Err(unplaced)
            }
        }
    }

    /// Keeps a partially detached slot for retry. False when no slot existed.
    async fn retire_slot(&mut self, key: &(Option<Guid>, PathBuf)) -> Result<bool, Unplaced> {
        let Some(slot) = self.slots.remove(key) else {
            return Ok(false);
        };
        if let Err((slot, unplaced)) = slot.retire().await {
            self.slots.insert(key.clone(), slot);
            return Err(unplaced);
        }
        Ok(true)
    }

    pub async fn remove_subcontainer(&mut self, guid: &Guid) -> Result<(), Error> {
        let keys = self
            .slots
            .keys()
            .filter(|(container, _)| container.as_ref() == Some(guid))
            .cloned()
            .collect();
        self.retire_slots(keys).await
    }

    pub(crate) async fn reconcile_grant(
        &mut self,
        volume: &SharedVolumeId,
        grant: Option<&SharedVolumeGrant>,
    ) -> Result<(), Error> {
        let revoked = |layer: &DataLayer| {
            layer.shared.as_ref().is_some_and(|shared| {
                shared.id == *volume && !grant.is_some_and(|grant| grant.allows(shared.readonly))
            })
        };
        let mut errors = ErrorCollection::new();
        for slot in self.slots.values_mut() {
            if slot.data.as_ref().is_some_and(revoked) {
                errors.handle(slot.clear_data().await.map_err(|unplaced| unplaced.error));
            }
            for layer in slot.hidden.iter_mut().filter(|layer| revoked(layer)) {
                if let Some(shared) = layer.shared.take() {
                    errors.handle(shared.retire().await);
                }
            }
        }
        errors.into_result()
    }

    async fn retire_slots(&mut self, keys: Vec<(Option<Guid>, PathBuf)>) -> Result<(), Error> {
        let mut errors = ErrorCollection::new();
        for key in keys {
            errors.handle(
                self.retire_slot(&key)
                    .await
                    .map_err(|unplaced| unplaced.error),
            );
        }
        errors.into_result()
    }

    pub async fn clear(&mut self) -> Result<(), Error> {
        self.blocked = true;
        self.retire_slots(self.slots.keys().cloned().collect())
            .await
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
