use std::collections::BTreeMap;
use std::ops::{Deref, DerefMut};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use futures::future::BoxFuture;
use tokio::sync::{Mutex, OwnedMutexGuard, oneshot};

use crate::prelude::*;
use crate::rpc_continuations::Guid;
use crate::util::io::ReplacementWatch;

/// A subcontainer, or the service container root, and a normalized mountpoint.
pub(crate) type MountKey = (Option<Guid>, PathBuf);

/// The source path of a file mount and the (device, inode) it shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlacedFile {
    pub(crate) path: PathBuf,
    pub(crate) inode: (u64, u64),
}

/// Re-places the current attachment, yielding the file it then shows.
pub(crate) type Place =
    Box<dyn FnMut() -> BoxFuture<'static, Result<Option<PlacedFile>, Error>> + Send>;

/// The current attachment at one mountpoint.
#[derive(Default)]
pub(crate) struct Attachment {
    generation: u64,
    /// Whether a package-data bind is the mountpoint's top layer.
    pub(crate) package_data: bool,
    pub(crate) file: Option<PlacedFile>,
    stop: Option<oneshot::Sender<()>>,
}

impl Attachment {
    fn supersede(&mut self) {
        self.generation += 1;
        self.file = None;
        self.stop = None;
    }
}

/// Serializes explicit mounts and source refreshes per mountpoint.
/// A refresh never runs after a later explicit mount of its mountpoint.
#[derive(Default)]
pub(crate) struct Mountpoints(std::sync::Mutex<BTreeMap<MountKey, Arc<Mutex<Attachment>>>>);

impl Mountpoints {
    /// Waits for earlier work at the mountpoint and retires its source watch.
    pub(crate) async fn supersede(&self, key: MountKey) -> Superseding {
        let entry = self.0.lock().unwrap().entry(key).or_default().clone();
        let mut attachment = entry.clone().lock_owned().await;
        attachment.supersede();
        Superseding {
            attachment,
            entry: Arc::downgrade(&entry),
        }
    }

    pub(crate) async fn remove_subcontainer(&self, guid: &Guid) {
        let removed = {
            let mut entries = self.0.lock().unwrap();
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
        let removed = std::mem::take(&mut *self.0.lock().unwrap());
        retire(removed.into_values().collect()).await
    }
}

async fn retire(entries: Vec<Arc<Mutex<Attachment>>>) {
    for entry in entries {
        entry.lock().await.supersede();
    }
}

/// Exclusive access to a mountpoint for one explicit mount.
pub(crate) struct Superseding {
    attachment: OwnedMutexGuard<Attachment>,
    entry: Weak<Mutex<Attachment>>,
}

impl Deref for Superseding {
    type Target = Attachment;
    fn deref(&self) -> &Attachment {
        &self.attachment
    }
}

impl DerefMut for Superseding {
    fn deref_mut(&mut self) -> &mut Attachment {
        &mut self.attachment
    }
}

impl Superseding {
    /// Arms a watch on the placed file's source and reconciles it before returning.
    /// The watch re-places the attachment on every replacement until superseded.
    pub(crate) async fn follow(&mut self, mut place: Place) -> Result<(), Error> {
        if self.file.is_none() {
            return Ok(());
        }
        let mut watch = ReplacementWatch::new()?;
        let reconciled = reconcile(&mut self.attachment, &mut watch, &mut place).await;
        if self.file.is_some() {
            let (stop, stopped) = oneshot::channel();
            self.attachment.stop = Some(stop);
            tokio::spawn(follow(
                self.entry.clone(),
                self.generation,
                watch,
                stopped,
                place,
            ));
        }
        reconciled
    }
}

/// The attachment, unless a later explicit mount superseded the generation.
async fn current(
    entry: &Weak<Mutex<Attachment>>,
    generation: u64,
) -> Option<OwnedMutexGuard<Attachment>> {
    let attachment = entry.upgrade()?.lock_owned().await;
    (attachment.generation == generation).then_some(attachment)
}

async fn follow(
    entry: Weak<Mutex<Attachment>>,
    generation: u64,
    mut watch: ReplacementWatch,
    mut stopped: oneshot::Receiver<()>,
    mut place: Place,
) {
    loop {
        tokio::select! {
            replaced = watch.replaced() => if let Err(error) = replaced {
                tracing::warn!("{error}");
                return;
            },
            _ = &mut stopped => return,
        }
        let Some(mut attachment) = current(&entry, generation).await else {
            return;
        };
        if let Err(error) = reconcile(&mut attachment, &mut watch, &mut place).await {
            tracing::warn!("{error}");
        }
        if attachment.file.is_none() {
            return;
        }
    }
}

/// Re-places until the placed file is the one at its source path.
/// A missing source leaves the last file mounted.
async fn reconcile(
    attachment: &mut Attachment,
    watch: &mut ReplacementWatch,
    place: &mut Place,
) -> Result<(), Error> {
    while let Some(file) = &attachment.file {
        watch.arm(&file.path)?;
        match file_inode(&file.path).await? {
            Some(inode) if inode != file.inode => attachment.file = place().await?,
            _ => return Ok(()),
        }
    }
    Ok(())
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
