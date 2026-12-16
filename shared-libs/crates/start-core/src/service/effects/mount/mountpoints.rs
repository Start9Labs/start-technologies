use std::collections::BTreeMap;
use std::ops::{Deref, DerefMut};
use std::os::fd::BorrowedFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use futures::future::BoxFuture;
use tokio::sync::{Mutex, OwnedMutexGuard, mpsc, oneshot};

#[cfg(target_os = "linux")]
use super::place::{fd_path, resolve};
use super::{MountPlacement, MountResult, MountUnavailableReason, invalid_mount_location};
use crate::prelude::*;
use crate::rpc_continuations::Guid;
use crate::service::effects::subcontainer::SUBCONTAINERS_DIR;
use crate::shared_volumes::mounts::{
    LayerLease, Placed, SharedVolumeMounts, Unplaced, confined_relative,
};
use crate::util::io::ReplacementWatch;

/// A subcontainer, or the service container root, and a resolved mountpoint.
pub(crate) type MountKey = (Option<Guid>, PathBuf);

/// In-root aliases share a key. Subcontainer roots are not mount targets.
pub(crate) fn owner_key<'a>(
    root: BorrowedFd,
    subcontainers: impl IntoIterator<Item = (&'a Guid, &'a Path)>,
    subcontainer: Option<Guid>,
    mountpoint: &Path,
) -> Result<MountKey, Error> {
    let mountpoint = resolve(root, &confined_relative(mountpoint)?)?;
    if mountpoint.as_os_str().is_empty() {
        return Err(invalid_mount_location());
    }
    if subcontainer.is_some() {
        return Ok((subcontainer, mountpoint));
    }
    if mountpoint.parent() == Some(Path::new(SUBCONTAINERS_DIR)) {
        return Err(invalid_mount_location());
    }
    for (guid, rel) in subcontainers {
        if let Ok(inner) = mountpoint.strip_prefix(rel) {
            return Ok((Some(guid.clone()), inner.to_owned()));
        }
    }
    Ok((None, mountpoint))
}

#[cfg(not(target_os = "linux"))]
fn resolve(_: BorrowedFd, _: &Path) -> Result<PathBuf, Error> {
    Err(super::mounts_require_linux())
}

/// The source of a file mount.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlacedFile {
    /// The host path the source is looked up by.
    pub(crate) path: PathBuf,
    /// The host path of the file that lookup reached.
    pub(crate) resolved: PathBuf,
    /// The (device, inode) the mount shows.
    pub(crate) inode: (u64, u64),
}

impl PlacedFile {
    /// The file a lookup of the path opened.
    #[cfg(target_os = "linux")]
    pub(crate) fn opened(path: PathBuf, file: BorrowedFd) -> Result<Self, Error> {
        let stat = nix::sys::stat::fstat(file).with_kind(ErrorKind::Filesystem)?;
        Ok(Self {
            path,
            resolved: fd_path(file)?,
            inode: (stat.st_dev as u64, stat.st_ino as u64),
        })
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn opened(_: PathBuf, _: BorrowedFd) -> Result<Self, Error> {
        Err(super::mounts_require_linux())
    }
}

/// Re-places the current attachment, reporting backing-source unavailability separately.
/// Replaces only the layer the given lease was issued for.
pub(crate) type Place = Box<
    dyn FnMut(Option<LayerLease>) -> BoxFuture<'static, Result<MountPlacement, Unplaced>> + Send,
>;

/// The slot owner whose lock orders lease checks against placement and revocation.
type Owner = Arc<Mutex<SharedVolumeMounts>>;

/// Replies whether the attachment is still current.
type RefreshRequest = oneshot::Sender<Result<bool, Error>>;

/// The current attachment at one mountpoint.
#[derive(Default)]
pub(crate) struct Attachment {
    id: Option<Guid>,
    file: Option<PlacedFile>,
    /// Ends when the data layer the identity was issued for detaches.
    lease: Option<LayerLease>,
    /// Dropping it stops the attachment's follower.
    refresh: Option<mpsc::UnboundedSender<RefreshRequest>>,
}

impl Attachment {
    fn supersede(&mut self) {
        self.id = None;
        self.file = None;
        self.lease = None;
        self.refresh = None;
    }

    /// The caller must not hold the owner's lock.
    async fn identifies(&self, id: &Guid, owner: &Owner) -> bool {
        if self.id.as_ref() != Some(id) {
            return false;
        }
        match &self.lease {
            Some(lease) => owner.lock().await.holds(lease),
            None => true,
        }
    }

    fn placement_result(
        &mut self,
        placed: Result<MountPlacement, Unplaced>,
    ) -> Result<MountPlacement, Error> {
        if matches!(&placed, Ok(Err(_)) | Err(Unplaced { removed: true, .. })) {
            self.supersede();
        }
        placed.map_err(|unplaced| unplaced.error)
    }
}

/// Serializes explicit mounts and source refreshes per mountpoint.
/// A failed preparation leaves the current attachment and watch intact.
/// An attachment lock is taken before the owner's lock, never while holding it.
pub(crate) struct Mountpoints {
    entries: std::sync::Mutex<BTreeMap<MountKey, Arc<Mutex<Attachment>>>>,
    owner: Owner,
}

impl Mountpoints {
    pub(crate) fn new(owner: Owner) -> Self {
        Self {
            entries: Default::default(),
            owner,
        }
    }

    pub(crate) async fn lock(&self, key: MountKey) -> AttachmentGuard {
        let entry = self.entries.lock().unwrap().entry(key).or_default().clone();
        let attachment = entry.clone().lock_owned().await;
        AttachmentGuard {
            attachment,
            entry: Arc::downgrade(&entry),
            owner: self.owner.clone(),
        }
    }

    /// Reconciles the current watched attachment with its source.
    /// False when the identity no longer names a watched attachment.
    pub(crate) async fn refresh(&self, key: &MountKey, id: &Guid) -> Result<bool, Error> {
        let Some(entry) = self.entries.lock().unwrap().get(key).cloned() else {
            return Ok(false);
        };
        let attachment = entry.lock().await;
        if !attachment.identifies(id, &self.owner).await {
            return Ok(false);
        }
        let Some(refresh) = &attachment.refresh else {
            return Ok(false);
        };
        let (reply, replied) = oneshot::channel();
        if refresh.send(reply).is_err() {
            return Ok(false);
        }
        drop(attachment);
        replied.await.unwrap_or(Ok(false))
    }

    pub(crate) async fn remove_subcontainer(&self, guid: &Guid) {
        let removed = {
            let mut entries = self.entries.lock().unwrap();
            let keys = entries
                .keys()
                .filter(|(subcontainer, _)| subcontainer.as_ref() == Some(guid))
                .cloned()
                .collect::<Vec<_>>();
            keys.into_iter()
                .filter_map(|key| entries.remove(&key))
                .collect::<Vec<_>>()
        };
        retire(removed).await
    }

    pub(crate) async fn clear(&self) {
        let removed = std::mem::take(&mut *self.entries.lock().unwrap());
        retire(removed.into_values().collect()).await
    }
}

async fn retire(entries: Vec<Arc<Mutex<Attachment>>>) {
    for entry in entries {
        entry.lock().await.supersede();
    }
}

/// Exclusive access to a mountpoint for one explicit mount.
pub(crate) struct AttachmentGuard {
    attachment: OwnedMutexGuard<Attachment>,
    entry: Weak<Mutex<Attachment>>,
    owner: Owner,
}

impl Deref for AttachmentGuard {
    type Target = Attachment;
    fn deref(&self) -> &Attachment {
        &self.attachment
    }
}

impl DerefMut for AttachmentGuard {
    fn deref_mut(&mut self) -> &mut Attachment {
        &mut self.attachment
    }
}

impl AttachmentGuard {
    /// A placement failure keeps the previous identity unless it detached the layer.
    pub(crate) async fn settle(
        &mut self,
        placed: Result<MountPlacement, Unplaced>,
        place: Place,
    ) -> Result<MountResult, Error> {
        match self.attachment.placement_result(placed)? {
            Ok(placed) => self.replace(placed, place).await,
            Err(reason) => Ok(MountResult::Unavailable { reason }),
        }
    }

    /// Reports unavailability if it happens during the initial file reconciliation.
    pub(crate) async fn replace(
        &mut self,
        placed: impl Into<Placed>,
        mut place: Place,
    ) -> Result<MountResult, Error> {
        let Placed { file, lease } = placed.into();
        self.attachment.supersede();
        let id = Guid::new();
        self.attachment.id = Some(id.clone());
        self.attachment.file = file;
        self.attachment.lease = lease;
        if self.attachment.file.is_none() {
            return Ok(MountResult::Mounted { attachment: id });
        }
        let mut watch = ReplacementWatch::new()?;
        let reconciled = reconcile(&mut self.attachment, &mut watch, &mut place).await;
        if self.file.is_some() {
            let (refresh, requests) = mpsc::unbounded_channel();
            self.attachment.refresh = Some(refresh);
            tokio::spawn(follow(
                self.entry.clone(),
                self.owner.clone(),
                id.clone(),
                watch,
                requests,
                place,
            ));
        }
        reconciled.map(|unavailable| match unavailable {
            Some(reason) => MountResult::Unavailable { reason },
            None => MountResult::Mounted { attachment: id },
        })
    }
}

async fn current(
    entry: &Weak<Mutex<Attachment>>,
    owner: &Owner,
    id: &Guid,
) -> Option<OwnedMutexGuard<Attachment>> {
    let attachment = entry.upgrade()?.lock_owned().await;
    attachment.identifies(id, owner).await.then_some(attachment)
}

/// Reconciles on each replacement and refresh request until superseded.
/// A refresh replies true only while the owner still holds the attachment's lease.
async fn follow(
    entry: Weak<Mutex<Attachment>>,
    owner: Owner,
    id: Guid,
    mut watch: ReplacementWatch,
    mut requests: mpsc::UnboundedReceiver<RefreshRequest>,
    mut place: Place,
) {
    let mut watching = true;
    loop {
        let reply = tokio::select! {
            replaced = watch.replaced(), if watching => {
                if let Err(error) = replaced {
                    tracing::warn!("{error}");
                    watching = false;
                    continue;
                }
                None
            }
            request = requests.recv() => match request {
                Some(reply) => Some(reply),
                None => return,
            },
        };
        let Some(mut attachment) = current(&entry, &owner, &id).await else {
            return;
        };
        let reconciled = reconcile(&mut attachment, &mut watch, &mut place).await;
        let held = attachment.file.is_some() && attachment.identifies(&id, &owner).await;
        let reconciled = match reconciled {
            Err(error) if !held => {
                tracing::warn!("{error}");
                Ok(false)
            }
            reconciled => reconciled.map(|_| held),
        };
        watching &= attachment.file.is_some();
        match reply {
            Some(reply) => {
                reply.send(reconciled).ok();
            }
            None => {
                if let Err(error) = reconciled {
                    tracing::warn!("{error}");
                }
            }
        }
    }
}

/// Re-places until the source inode agrees or the backing source becomes unavailable.
/// An absent source entry leaves the last file mounted.
async fn reconcile(
    attachment: &mut Attachment,
    watch: &mut ReplacementWatch,
    place: &mut Place,
) -> Result<Option<MountUnavailableReason>, Error> {
    while let Some(file) = &attachment.file {
        watch.arm(&[&file.path, &file.resolved])?;
        let inode = file_inode(&file.path).await?;
        if inode.is_none_or(|inode| inode == file.inode) {
            break;
        }
        match attachment.placement_result(place(attachment.lease.clone()).await)? {
            Ok(Placed { file, lease }) => {
                attachment.file = file;
                attachment.lease = lease;
                if attachment.file.is_none() {
                    attachment.refresh = None;
                }
            }
            Err(reason) => return Ok(Some(reason)),
        }
    }
    Ok(None)
}

async fn file_inode(path: &Path) -> Result<Option<(u64, u64)>, Error> {
    match tokio::fs::metadata(path).await {
        Ok(metadata) if metadata.is_file() => Ok(Some((metadata.dev(), metadata.ino()))),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
