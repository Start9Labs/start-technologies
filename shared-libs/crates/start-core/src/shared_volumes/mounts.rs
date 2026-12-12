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
#[cfg(target_os = "linux")]
const PACKAGE_DATA_STAGES: &str = "package-data";

struct AttachedMount {
    mount: OwnedFd,
    namespace: Arc<MountNamespace>,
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
        let mount = namespace.run(|| detached.attach_to_fd(destination.as_fd()))?;
        Ok(Self { mount, namespace })
    }

    fn bind_in_namespace(
        source: BorrowedFd,
        destination: BorrowedFd,
        readonly: bool,
        recursive: bool,
        namespace: Arc<MountNamespace>,
    ) -> Result<Self, Error> {
        let mount = clone_in_namespace(source, readonly, recursive, &namespace, |detached| {
            detached.attach_to_fd(destination)
        })?;
        Ok(Self { mount, namespace })
    }

    /// Inserts a bind beneath the top mount, which still covers it.
    fn bind_beneath_in_namespace(
        source: BorrowedFd,
        top: &Self,
        readonly: bool,
        recursive: bool,
    ) -> Result<Self, Error> {
        let mount = clone_in_namespace(source, readonly, recursive, &top.namespace, |detached| {
            detached.attach_beneath_fd(top.mount.as_fd())
        })?;
        Ok(Self {
            mount,
            namespace: top.namespace.clone(),
        })
    }

    fn detach(&self) -> Result<(), Error> {
        self.namespace.run(|| unmount_fd(self.mount.as_fd()))
    }
}

impl Drop for AttachedMount {
    fn drop(&mut self) {
        self.detach().log_err();
    }
}

/// Clones a tree inside the namespace, where a staged source carries its read-only lock.
fn clone_in_namespace(
    source: BorrowedFd,
    readonly: bool,
    recursive: bool,
    namespace: &MountNamespace,
    attach: impl FnOnce(DetachedMount) -> Result<OwnedFd, Error> + Send,
) -> Result<OwnedFd, Error> {
    namespace.run(|| {
        let detached = DetachedMount::from_fd(open_tree_clone_fd(source, recursive)?);
        detached.configure_bind(readonly)?;
        attach(detached)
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

struct MountSlot {
    stage: Option<StagedMount>,
    placeholder: AttachedMount,
}

impl MountSlot {
    fn top(&self) -> &AttachedMount {
        self.stage
            .as_ref()
            .map_or(&self.placeholder, |stage| &stage.target)
    }
}

struct StagedMount {
    id: SharedVolumeId,
    readonly: bool,
    target: AttachedMount,
    stage: Stage,
    source: PreparedSource,
}

impl StagedMount {
    async fn retire(self) -> Result<(), Error> {
        self.target.detach()?;
        drop(self.target);
        self.stage.retire().await?;
        self.source.unmount().await
    }
}

/// A tree attached below the host staging root, which propagates it into the service.
struct Stage {
    mount: AttachedMount,
    host_path: PathBuf,
    /// The entry's path below the service root.
    path: PathBuf,
}

impl Stage {
    fn open(&self, service_root: &Path) -> Result<OwnedFd, Error> {
        open_resolved_entry(
            open_beneath(service_root, Path::new(""))?.as_fd(),
            &self.path,
        )
    }

    async fn retire(self) -> Result<(), Error> {
        self.mount.detach()?;
        drop(self.mount);
        if tokio::fs::metadata(&self.host_path).await?.is_dir() {
            tokio::fs::remove_dir(self.host_path).await?;
        } else {
            tokio::fs::remove_file(self.host_path).await?;
        }
        Ok(())
    }
}

impl StagingRoot {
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
        )?;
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

    /// Whether a mount covers the entry.
    fn mounted(&self) -> Result<bool, Error> {
        let Some(entry) = &self.entry else {
            return Ok(false);
        };
        let parent = open_resolved_dir(
            self.root.as_fd(),
            self.location.parent().unwrap_or(Path::new("")),
        )?;
        Ok(!same_mount(parent.as_fd(), entry.as_fd())?)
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

/// Detaches the mount covering a target in the service view.
/// Unset kind accepts a target of either kind.
pub(crate) fn detach_covering(
    service_root: &Path,
    container_root: &Path,
    location: &Path,
    kind: Option<bool>,
    namespace: &MountNamespace,
) -> Result<(), Error> {
    let target = Target::open(service_root, container_root, location)?;
    target_kind(kind, target.kind()?)?;
    if target.mounted()? {
        let entry = target.entry.as_ref().or_not_found("mount target")?;
        namespace.run(|| unmount_fd(entry.as_fd()))?;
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

    /// The caller holds the management gate and subcontainer lifetime through mounting.
    /// Remounts follow the requested path after parent-directory moves.
    /// An existing slot keeps its staged data mounted.
    /// An absent target of unknown kind gets no slot.
    pub(crate) async fn prepare_target(
        &mut self,
        guid: Option<&Guid>,
        location: &Path,
        service_root: &Path,
        container_root: &Path,
        kind: Option<bool>,
        namespace: Arc<MountNamespace>,
    ) -> Result<(), Error> {
        self.check_allowed()?;
        let key = (guid.cloned(), confined_relative(location)?);
        let target = Target::open(service_root, container_root, location)?;
        let Some(directory) = target_kind(kind, target.kind()?)? else {
            return self.remove(guid, location).await;
        };
        let destination = target.into_entry(directory)?;
        if let Some(slot) = self.slots.get(&key) {
            if same_mount(slot.top().mount.as_fd(), destination.as_fd())? {
                return Ok(());
            }
        }
        self.remove(guid, location).await?;
        let root = open_beneath(service_root, Path::new(""))?;
        let source = open_resolved_entry(
            root.as_fd(),
            &Path::new(SERVICE_ROOT).join(if directory {
                "unavailable"
            } else {
                UNAVAILABLE_FILE
            }),
        )?;
        let placeholder = AttachedMount::bind_in_namespace(
            source.as_fd(),
            destination.as_fd(),
            true,
            false,
            namespace,
        )?;
        self.slots.insert(
            key,
            MountSlot {
                placeholder,
                stage: None,
            },
        );
        Ok(())
    }

    /// Cross-namespace staging supplies the read-only lock; service-owned targets remain detachable.
    /// A replaced stage stays mounted until the new one is beneath it.
    /// Returns the file a file source shows.
    pub(crate) async fn mount_source(
        &mut self,
        guid: Option<&Guid>,
        location: &Path,
        id: &SharedVolumeId,
        PreparedAttachment { detached, source }: PreparedAttachment,
        readonly: bool,
        service_root: &Path,
    ) -> Result<Option<PlacedFile>, Error> {
        self.check_allowed()?;
        let root = self
            .root
            .as_ref()
            .or_not_found("shared-volume staging root")?;
        let key = (guid.cloned(), confined_relative(location)?);
        let slot = self.slots.get_mut(&key).or_not_found("volume mountpoint")?;
        let file = source.placed_file()?;
        let stage = root
            .stage(id.as_ref(), detached, source.is_directory()?, readonly)
            .await?;
        let staged = stage.open(service_root)?;
        let target = match slot.stage.as_ref() {
            Some(top) => AttachedMount::bind_beneath_in_namespace(
                staged.as_fd(),
                &top.target,
                readonly,
                true,
            )?,
            None => AttachedMount::bind_in_namespace(
                staged.as_fd(),
                slot.placeholder.mount.as_fd(),
                readonly,
                true,
                slot.placeholder.namespace.clone(),
            )?,
        };
        let stage = StagedMount {
            id: id.clone(),
            readonly,
            target,
            stage,
            source,
        };
        if let Some(previous) = slot.stage.replace(stage) {
            previous.retire().await?;
        }
        Ok(file)
    }

    /// Attaches package data at a target through the staging root, outside backup isolation.
    /// A covering mount is replaced from beneath; one layer remains.
    /// A shared-volume slot there shows its placeholder until the package data replaces it.
    #[cfg(target_os = "linux")]
    pub(crate) async fn place_package_data(
        &mut self,
        guid: Option<&Guid>,
        location: &Path,
        detached: DetachedMount,
        directory: bool,
        readonly: bool,
        service_root: &Path,
        container_root: &Path,
        namespace: Arc<MountNamespace>,
    ) -> Result<(), Error> {
        let key = (guid.cloned(), confined_relative(location)?);
        let target = Target::open(service_root, container_root, location)?;
        target_kind(Some(directory), target.kind()?)?;
        let slot = match (self.slots.get(&key), &target.entry) {
            (Some(slot), Some(entry)) => same_mount(slot.top().mount.as_fd(), entry.as_fd())?,
            _ => false,
        };
        let mounted = target.mounted()?;
        let stage = self
            .root
            .as_ref()
            .or_not_found("staging root")?
            .stage(PACKAGE_DATA_STAGES, detached, directory, readonly)
            .await?;
        let staged = match stage.open(service_root) {
            Ok(staged) => staged,
            Err(error) => {
                stage.retire().await.log_err();
                return Err(error);
            }
        };
        if slot {
            if let Err(error) = self.retire_stages(vec![key.clone()]).await {
                stage.retire().await.log_err();
                return Err(error);
            }
        }
        let placed = (|| {
            let staged = staged.as_fd();
            if slot {
                let placeholder = &self.slots[&key].placeholder;
                clone_in_namespace(staged, readonly, true, &placeholder.namespace, |detached| {
                    detached.attach_beneath_fd(placeholder.mount.as_fd())
                })
            } else if mounted {
                let top = target.entry.as_ref().or_not_found("mount target")?;
                clone_in_namespace(staged, readonly, true, &namespace, |detached| {
                    let mount = detached.attach_beneath_fd(top.as_fd())?;
                    unmount_fd(top.as_fd())?;
                    Ok(mount)
                })
            } else {
                let entry = target.into_entry(directory)?;
                clone_in_namespace(staged, readonly, true, &namespace, |detached| {
                    detached.attach_to_fd(entry.as_fd())
                })
            }
        })();
        let retired = stage.retire().await;
        placed?;
        retired?;
        if self.slots.contains_key(&key) {
            self.remove(guid, location).await?;
        }
        Ok(())
    }

    /// Retires the staged data at a mountpoint, exposing its placeholder.
    pub(crate) async fn show_unavailable(
        &mut self,
        guid: Option<&Guid>,
        location: &Path,
    ) -> Result<(), Error> {
        let key = (guid.cloned(), confined_relative(location)?);
        self.retire_stages(vec![key]).await
    }

    /// Detaches a mountpoint's staged data and placeholder.
    pub(crate) async fn remove(
        &mut self,
        guid: Option<&Guid>,
        location: &Path,
    ) -> Result<(), Error> {
        let key = (guid.cloned(), confined_relative(location)?);
        let result = self.retire_stages(vec![key.clone()]).await;
        self.slots.remove(&key);
        result
    }

    pub async fn remove_subcontainer(&mut self, guid: &Guid) -> Result<(), Error> {
        let keys = self
            .slots
            .keys()
            .filter(|(container, _)| container.as_ref() == Some(guid))
            .cloned()
            .collect::<Vec<_>>();
        let result = self.retire_stages(keys).await;
        self.slots
            .retain(|(container, _), _| container.as_ref() != Some(guid));
        result
    }

    pub(crate) async fn reconcile_grant(
        &mut self,
        volume: &SharedVolumeId,
        grant: Option<&SharedVolumeGrant>,
    ) -> Result<(), Error> {
        let keys = self
            .slots
            .iter()
            .filter(|(_, slot)| {
                slot.stage.as_ref().is_some_and(|stage| {
                    stage.id == *volume && !grant.is_some_and(|grant| grant.allows(stage.readonly))
                })
            })
            .map(|(key, _)| key.clone())
            .collect();
        self.retire_stages(keys).await
    }

    async fn retire_stages(&mut self, keys: Vec<(Option<Guid>, PathBuf)>) -> Result<(), Error> {
        let mut errors = ErrorCollection::new();
        for key in keys {
            if let Some(stage) = self.slots.get_mut(&key).and_then(|slot| slot.stage.take()) {
                errors.handle(stage.retire().await);
            }
        }
        errors.into_result()
    }

    pub async fn clear(&mut self) -> Result<(), Error> {
        self.blocked = true;
        let result = self
            .retire_stages(self.slots.keys().cloned().collect())
            .await;
        self.slots.clear();
        result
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
