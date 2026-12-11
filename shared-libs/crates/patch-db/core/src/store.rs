use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::marker::PhantomData;
use std::num::NonZeroUsize;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::panic::UnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use fd_lock_rs::FdLock;
use futures::{Future, FutureExt};
use imbl::Vector;
use imbl_value::{InOMap, InternedString, Value};
use json_ptr::{JsonPointer, SegList, ROOT};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
#[cfg(test)]
use tokio::sync::oneshot;
use tokio::sync::{OwnedRwLockWriteGuard, RwLock};

use crate::patch::{diff, Catchup, DiffPatch, Dump, JsonCatchup, Revision};
use crate::subscriber::Broadcast;
use crate::{
    DbWatch, Error, HasModel, JsonSubscriber, ProjectedSubscriber, Projection, Subscriber,
};

const STORE_FILE_MODE: u32 = 0o600;
const COMPACTION_INTERVAL: u64 = 4096;

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fault {
    AppendSync,
    Truncate,
    TruncateSync,
    SnapshotRename,
    DirectorySync,
}

#[cfg(test)]
type CompactionPause = (oneshot::Sender<()>, oneshot::Receiver<()>);

struct FileStorage {
    path: PathBuf,
    file: FdLock<File>,
    file_cursor: u64,
    // Appends require a durable directory entry for the locked inode.
    rename_pending: bool,
    #[cfg(test)]
    faults: Vec<Fault>,
    #[cfg(test)]
    compaction_pause: Option<CompactionPause>,
}
impl FileStorage {
    fn lock(file: File) -> Result<FdLock<File>, Error> {
        Ok(FdLock::lock(file, fd_lock_rs::LockType::Exclusive, false)?)
    }

    fn lock_current(path: &Path, file: File) -> Result<FdLock<File>, Error> {
        let file = Self::lock(file)?;
        let locked = file.metadata()?;
        let current = fs::metadata(path)?;
        if (locked.dev(), locked.ino()) != (current.dev(), current.ino()) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "database was replaced while opening",
            )
            .into());
        }
        Ok(file)
    }

    #[cfg(test)]
    fn inject(&mut self, fault: Fault) -> Result<(), Error> {
        match self.faults.iter().position(|f| *f == fault) {
            Some(idx) => {
                self.faults.remove(idx);
                Err(io::Error::other(format!("injected {fault:?}")).into())
            }
            None => Ok(()),
        }
    }

    fn append(&mut self, patch_bin: &[u8]) -> Result<(), Error> {
        self.file.write_all_at(patch_bin, self.file_cursor)?;
        #[cfg(test)]
        self.inject(Fault::AppendSync)?;
        self.file.sync_all()?;
        self.file_cursor += patch_bin.len() as u64;
        Ok(())
    }

    fn truncate_failed_append(&mut self) -> Result<(), Error> {
        #[cfg(test)]
        self.inject(Fault::Truncate)?;
        self.file.set_len(self.file_cursor)?;
        #[cfg(test)]
        self.inject(Fault::TruncateSync)?;
        Ok(self.file.sync_all()?)
    }

    fn rollback_append(&mut self, revision: u64, value: &Value, append_error: &Error) {
        let Err(truncate_error) = self.truncate_failed_append() else {
            return;
        };
        if let Err(restore_error) = self.compact(revision, value) {
            let _ = writeln!(
                io::stderr().lock(),
                "patch-db: cannot confirm rollback of {} ({append_error}); truncation: {truncate_error}; snapshot: {restore_error}",
                self.path.display(),
            );
            std::process::exit(1);
        }
    }

    fn directory(&self) -> &Path {
        self.path
            .parent()
            .expect("canonical store path has a parent")
    }

    /// Keeps the inode named by the store path locked across replacement.
    fn install(&mut self, replacement_path: &Path, replacement: FdLock<File>) -> Result<(), Error> {
        let file_cursor = replacement.metadata()?.len();
        #[cfg(test)]
        self.inject(Fault::SnapshotRename)?;
        fs::rename(replacement_path, &self.path)?;
        self.file = replacement;
        self.file_cursor = file_cursor;
        self.rename_pending = true;
        #[cfg(test)]
        self.inject(Fault::DirectorySync)?;
        File::open(self.directory())?.sync_all()?;
        self.rename_pending = false;
        Ok(())
    }

    fn compact(&mut self, revision: u64, persistent: &Value) -> Result<(), Error> {
        #[cfg(test)]
        if let Some((started, resume)) = self.compaction_pause.take() {
            let _ = started.send(());
            let _ = resume.blocking_recv();
        }

        let mut snapshot = serde_cbor::to_vec(&revision)?;
        serde_cbor::to_writer(&mut snapshot, persistent)?;
        let staged = NamedTempFile::new_in(self.directory())?;
        let mut replacement = Self::lock(staged.reopen()?)?;
        replacement.write_all(&snapshot)?;
        replacement.sync_all()?;
        self.install(staged.path(), replacement)
    }
}

pub struct Store {
    storage: Option<FileStorage>,
    persistent: Value,
    revision: u64,
    broadcast: Broadcast,
}
impl Store {
    pub(crate) async fn open<P: AsRef<Path>>(path: P) -> Result<Self, Error> {
        let path = path.as_ref().to_owned();
        tokio::task::spawn_blocking(move || Self::open_file(&path)).await?
    }

    fn open_file(path: &Path) -> Result<Self, Error> {
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(STORE_FILE_MODE)
            .open(path)?;
        let path = fs::canonicalize(path)?;
        let file = FileStorage::lock_current(&path, file)?;
        let mut storage = FileStorage {
            path,
            file,
            file_cursor: 0,
            rename_pending: false,
            #[cfg(test)]
            faults: Vec::new(),
            #[cfg(test)]
            compaction_pause: None,
        };
        let bak = storage.path.with_extension("bak");
        match OpenOptions::new().read(true).write(true).open(&bak) {
            Ok(backup) => {
                let backup = FileStorage::lock(backup)?;
                backup.sync_all()?;
                storage.install(&bak, backup)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }

        let mut stream =
            serde_cbor::StreamDeserializer::new(serde_cbor::de::IoRead::new(&mut *storage.file));
        let mut revision: u64 = stream.next().transpose()?.unwrap_or(0);
        let mut stream = stream.change_output_type();
        let mut persistent: Value = stream.next().transpose()?.unwrap_or(Value::Null);
        for patch in stream.change_output_type() {
            let patch = match patch {
                Ok(patch) => patch,
                Err(error) if error.is_io() => return Err(error.into()),
                Err(_) => break,
            };
            if json_patch::patch(&mut persistent, &patch).is_err() {
                #[cfg(feature = "tracing")]
                tracing::error!("Error applying patch, skipping...");
                writeln!(
                    OpenOptions::new()
                        .create(true)
                        .append(true)
                        .mode(STORE_FILE_MODE)
                        .open(storage.path.with_extension("failed"))?,
                    "{}",
                    imbl_value::to_value(&patch).map_err(Error::JSON)?,
                )?;
            }
            revision += 1;
        }
        storage.compact(revision, &persistent)?;
        Ok(Self {
            storage: Some(storage),
            persistent,
            revision,
            broadcast: Broadcast::new(),
        })
    }

    pub async fn close(self) -> Result<(), Error> {
        Ok(())
    }
    pub(crate) fn exists<S: AsRef<str>, V: SegList>(&self, ptr: &JsonPointer<S, V>) -> bool {
        ptr.get(&self.persistent).unwrap_or(&Value::Null) != &Value::Null
    }
    pub(crate) fn keys<S: AsRef<str>, V: SegList>(
        &self,
        ptr: &JsonPointer<S, V>,
    ) -> BTreeSet<InternedString> {
        match ptr.get(&self.persistent).unwrap_or(&Value::Null) {
            Value::Object(o) => o.keys().cloned().collect(),
            _ => BTreeSet::new(),
        }
    }
    pub(crate) fn get_value<S: AsRef<str>, V: SegList>(&self, ptr: &JsonPointer<S, V>) -> Value {
        ptr.get(&self.persistent).unwrap_or(&Value::Null).clone()
    }
    pub(crate) fn get<T: for<'de> Deserialize<'de>, S: AsRef<str>, V: SegList>(
        &self,
        ptr: &JsonPointer<S, V>,
    ) -> Result<T, Error> {
        Ok(imbl_value::from_value(self.get_value(ptr))?)
    }
    pub(crate) fn dump<S: AsRef<str>, V: SegList>(&self, ptr: &JsonPointer<S, V>) -> Dump {
        Dump {
            id: self.revision,
            value: ptr.get(&self.persistent).cloned().unwrap_or(Value::Null),
        }
    }
    pub(crate) fn sequence(&self) -> u64 {
        self.revision
    }
    /// What a subscriber holding revision `since` of this epoch lacks.
    fn catch_up(
        &self,
        ptr: &JsonPointer,
        projection: &Projection,
        since: Option<(&str, u64)>,
    ) -> (InternedString, Catchup) {
        let epoch = self.broadcast.epoch().clone();
        let catchup = since
            .filter(|(since_epoch, _)| *since_epoch == &*epoch)
            .and_then(|(_, id)| self.broadcast.replay(ptr, projection, id, self.revision))
            .map_or_else(
                || Catchup::Dump(projection.project_dump(self.dump(ptr))),
                |revisions| Catchup::Replay {
                    id: self.revision,
                    revisions,
                },
            );
        (epoch, catchup)
    }
    pub(crate) fn subscribe(&mut self, ptr: JsonPointer) -> Subscriber {
        self.broadcast.subscribe(ptr)
    }
    fn diff_at<S: AsRef<str>, V: SegList>(
        &self,
        ptr: &JsonPointer<S, V>,
        value: &Value,
    ) -> DiffPatch {
        let mut patch = match ptr.get(&self.persistent) {
            Some(existing) => diff(existing, value),
            None => DiffPatch::add(value.clone()),
        };
        patch.prepend(ptr);
        patch
    }

    #[cfg(test)]
    pub(crate) fn inject_faults(&mut self, faults: impl IntoIterator<Item = Fault>) {
        self.storage.as_mut().unwrap().faults.extend(faults);
    }

    #[cfg(test)]
    pub(crate) fn pause_compaction(&mut self, pause: CompactionPause) {
        self.storage.as_mut().unwrap().compaction_pause = Some(pause);
    }

    /// Err preserves the prior revision, including after reopening the store.
    fn apply(&mut self, patch: DiffPatch) -> Result<Option<Arc<Revision>>, Error> {
        if (patch.0).0.is_empty() {
            return Ok(None);
        }

        let bytes = match &mut self.storage {
            Some(storage) => {
                if storage.rename_pending {
                    storage.compact(self.revision, &self.persistent)?;
                }
                Some(serde_cbor::to_vec(&patch)?)
            }
            None => None,
        };
        let undo = json_patch::patch(&mut self.persistent, &patch)?;
        if let Some((storage, bytes)) = self.storage.as_mut().zip(bytes) {
            if let Err(error) = storage.append(&bytes) {
                undo.apply(&mut self.persistent);
                storage.rollback_append(self.revision, &self.persistent, &error);
                return Err(error);
            }
        }
        drop(undo);

        self.revision += 1;
        let id = self.revision;
        if let Some(storage) = self
            .storage
            .as_mut()
            .filter(|_| id % COMPACTION_INTERVAL == 0)
        {
            if let Err(_error) = storage.compact(id, &self.persistent) {
                #[cfg(feature = "tracing")]
                tracing::error!("Error compacting store: {_error}");
            }
        }
        let revision = Arc::new(Revision { id, patch });
        self.broadcast.send(&revision, &self.persistent);
        Ok(Some(revision))
    }
}

// Iterative drop prevents stack overflow on deeply nested values.
impl Drop for Store {
    fn drop(&mut self) {
        match &self.persistent {
            Value::Array(vec) if !vec.is_empty() => {}
            Value::Object(map) if !map.is_empty() => {}
            _ => return,
        }

        fn take_children(value: &mut Value, stack: &mut Vec<Value>) {
            match value {
                Value::Array(vec) => {
                    stack.extend(std::mem::take(vec));
                }
                Value::Object(map) => {
                    let vec: Vector<(InternedString, Value)> =
                        std::mem::replace(map, InOMap::new()).into();
                    stack.extend(vec.into_iter().map(|(_, v)| v));
                }
                _ => {}
            }
        }

        let mut stack = Vec::new();
        take_children(&mut self.persistent, &mut stack);
        while let Some(mut value) = stack.pop() {
            take_children(&mut value, &mut stack);
        }
    }
}

#[must_use]
pub struct MutateResult<T, E> {
    pub result: Result<T, E>,
    pub revision: Option<Arc<Revision>>,
}
impl<T, E> MutateResult<T, E> {
    pub fn map_result<T0, E0, F: FnOnce(Result<T, E>) -> Result<T0, E0>>(
        self,
        f: F,
    ) -> MutateResult<T0, E0> {
        MutateResult {
            result: f(self.result),
            revision: self.revision,
        }
    }
    pub fn map_ok<T0, F: FnOnce(T) -> T0>(self, f: F) -> MutateResult<T0, E> {
        MutateResult {
            result: self.result.map(f),
            revision: self.revision,
        }
    }
    pub fn map_err<E0, F: FnOnce(E) -> E0>(self, f: F) -> MutateResult<T, E0> {
        MutateResult {
            result: self.result.map_err(f),
            revision: self.revision,
        }
    }
    pub fn and_then<T0, F: FnOnce(T) -> Result<T0, E>>(self, f: F) -> MutateResult<T0, E> {
        MutateResult {
            result: self.result.and_then(f),
            revision: self.revision,
        }
    }
}
impl<T, E> From<Result<(T, Option<Arc<Revision>>), E>> for MutateResult<T, E> {
    fn from(value: Result<(T, Option<Arc<Revision>>), E>) -> Self {
        match value {
            Ok((result, revision)) => Self {
                result: Ok(result),
                revision,
            },
            Err(e) => Self {
                result: Err(e),
                revision: None,
            },
        }
    }
}

/// A database shared by cloned handles.
///
/// A write that returns `Err` did not commit. File-backed writes that return `Ok`
/// are durable. Dropping the caller's future does not cancel a dispatched write.
/// If the store cannot confirm rollback of a failed append, the process stops
/// without reporting a write result.
#[derive(Clone)]
pub struct PatchDb {
    pub(crate) store: Arc<RwLock<Store>>,
}
impl PatchDb {
    /// Creates an independent database with a null root and revision zero.
    ///
    /// State is shared by cloned handles and discarded when the last handle drops.
    /// No files are created or accessed.
    pub fn in_memory() -> Self {
        Self {
            store: Arc::new(RwLock::new(Store {
                storage: None,
                persistent: Value::Null,
                revision: 0,
                broadcast: Broadcast::new(),
            })),
        }
    }

    pub async fn open<P: AsRef<Path>>(path: P) -> Result<Self, Error> {
        Ok(PatchDb {
            store: Arc::new(RwLock::new(Store::open(path).await?)),
        })
    }
    pub async fn close(self) {
        if let Ok(store) = Arc::try_unwrap(self.store) {
            let _ = store.into_inner().close().await;
        }
    }
    pub async fn dump<S: AsRef<str>, V: SegList>(&self, ptr: &JsonPointer<S, V>) -> Dump {
        self.store.read().await.dump(ptr)
    }
    pub async fn dump_projected<S: AsRef<str>, V: SegList>(
        &self,
        ptr: &JsonPointer<S, V>,
        projection: &Projection,
    ) -> Dump {
        projection.project_dump(self.store.read().await.dump(ptr))
    }
    pub async fn sequence(&self) -> u64 {
        self.store.read().await.sequence()
    }
    pub async fn dump_and_sub(&self, ptr: JsonPointer) -> (Dump, Subscriber) {
        self.dump_and_sub_projected(ptr, Projection::default())
            .await
    }
    pub async fn dump_and_sub_projected(
        &self,
        ptr: JsonPointer,
        projection: Projection,
    ) -> (Dump, Subscriber) {
        let mut store = self.store.write().await;
        (
            projection.project_dump(store.dump(&ptr)),
            store.broadcast.subscribe_projected(ptr, projection),
        )
    }
    /// Atomically captures what a subscriber holding revision `since` lacks,
    /// plus a revision stream. `since` resumes only within the returned epoch;
    /// any other epoch, or a revision older than the retained history, dumps.
    pub async fn catch_up_and_sub(
        &self,
        ptr: JsonPointer,
        since: Option<(&str, u64)>,
    ) -> (InternedString, Catchup, Subscriber) {
        self.catch_up_and_sub_projected(ptr, Projection::default(), since)
            .await
    }
    /// [`catch_up_and_sub`](Self::catch_up_and_sub) restricted to a projection of the subtree.
    pub async fn catch_up_and_sub_projected(
        &self,
        ptr: JsonPointer,
        projection: Projection,
        since: Option<(&str, u64)>,
    ) -> (InternedString, Catchup, Subscriber) {
        let mut store = self.store.write().await;
        let (epoch, catchup) = store.catch_up(&ptr, &projection, since);
        (
            epoch,
            catchup,
            store.broadcast.subscribe_projected(ptr, projection),
        )
    }
    /// [`catch_up_and_sub_projected`](Self::catch_up_and_sub_projected) for a subscription
    /// whose projection [`reproject`](Self::reproject) changes.
    pub async fn catch_up_and_sub_mutable(
        &self,
        ptr: JsonPointer,
        projection: Projection,
        since: Option<(&str, u64)>,
    ) -> (InternedString, Catchup, ProjectedSubscriber) {
        let mut store = self.store.write().await;
        let (epoch, catchup) = store.catch_up(&ptr, &projection, since);
        (
            epoch,
            catchup,
            store.broadcast.subscribe_mutable(ptr, projection),
        )
    }
    /// Changes a subscription's projection, sending what it adds before any later revision.
    /// False once the subscription has closed.
    pub async fn reproject(&self, id: u64, projection: Projection) -> bool {
        let mut store = self.store.write().await;
        let Store {
            persistent,
            revision,
            broadcast,
            ..
        } = &mut *store;
        broadcast.reproject(id, projection, persistent, *revision)
    }
    /// [`catch_up_and_sub`](Self::catch_up_and_sub) with the shared JSON dump of
    /// [`dump_and_sub_json`](Self::dump_and_sub_json) when it cannot replay.
    pub async fn catch_up_and_sub_json(
        &self,
        ptr: JsonPointer,
        since: Option<(&str, u64)>,
        capacity: NonZeroUsize,
    ) -> Result<(InternedString, JsonCatchup, JsonSubscriber), Error> {
        let mut store = self.store.write().await;
        let epoch = store.broadcast.epoch().clone();
        let replay = since
            .filter(|(since_epoch, _)| *since_epoch == &*epoch)
            .and_then(|(_, id)| {
                store
                    .broadcast
                    .replay(&ptr, &Projection::default(), id, store.revision)
            });
        Ok(match replay {
            Some(revisions) => {
                let id = store.revision;
                let sub = store.broadcast.subscribe_json_revisions(ptr, capacity);
                (epoch, JsonCatchup::Replay { id, revisions }, sub)
            }
            None => {
                let dump = store.dump(&ptr);
                let (json, sub) = store.broadcast.subscribe_json(ptr, dump, capacity)?;
                (epoch, JsonCatchup::Dump(json), sub)
            }
        })
    }
    /// Atomically captures a shared JSON dump and a bounded JSON revision stream.
    ///
    /// Dumps and scoped revisions serialize once per pointer, shared across
    /// subscribers. Capacity counts revisions and may be rounded up by Tokio.
    /// Overflow closes the subscription; recovery requires a fresh call.
    ///
    /// # Panics
    ///
    /// Panics if capacity exceeds `usize::MAX / 2`, matching Tokio.
    pub async fn dump_and_sub_json(
        &self,
        ptr: JsonPointer,
        capacity: NonZeroUsize,
    ) -> Result<(Bytes, JsonSubscriber), Error> {
        let mut store = self.store.write().await;
        let dump = store.dump(&ptr);
        store.broadcast.subscribe_json(ptr, dump, capacity)
    }
    pub async fn watch(&self, ptr: JsonPointer) -> DbWatch {
        let (dump, sub) = self.dump_and_sub(ptr).await;
        DbWatch::new(dump, sub)
    }
    pub async fn subscribe(&self, ptr: JsonPointer) -> Subscriber {
        self.store.write().await.subscribe(ptr)
    }
    pub async fn exists<S: AsRef<str>, V: SegList>(&self, ptr: &JsonPointer<S, V>) -> bool {
        self.store.read().await.exists(ptr)
    }
    pub async fn keys<S: AsRef<str>, V: SegList>(
        &self,
        ptr: &JsonPointer<S, V>,
    ) -> BTreeSet<InternedString> {
        self.store.read().await.keys(ptr)
    }
    pub async fn get_value<S: AsRef<str>, V: SegList>(&self, ptr: &JsonPointer<S, V>) -> Value {
        self.store.read().await.get_value(ptr)
    }
    pub async fn get<T: for<'de> Deserialize<'de>, S: AsRef<str>, V: SegList>(
        &self,
        ptr: &JsonPointer<S, V>,
    ) -> Result<T, Error> {
        self.store.read().await.get(ptr)
    }
    /// Keeps the write lock through persistence and broadcast after caller cancellation.
    async fn apply_locked(
        mut store: OwnedRwLockWriteGuard<Store>,
        patch: DiffPatch,
    ) -> Result<Option<Arc<Revision>>, Error> {
        if store.storage.is_none() || (patch.0).0.is_empty() {
            return store.apply(patch);
        }
        match tokio::task::spawn_blocking(move || store.apply(patch)).await {
            Ok(result) => result,
            Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
            Err(error) => Err(error.into()),
        }
    }

    pub async fn put<T: Serialize + ?Sized, S: AsRef<str>, V: SegList>(
        &self,
        ptr: &JsonPointer<S, V>,
        value: &T,
    ) -> Result<Option<Arc<Revision>>, Error> {
        let store = self.store.clone().write_owned().await;
        let patch = store.diff_at(ptr, &imbl_value::to_value(&value)?);
        Self::apply_locked(store, patch).await
    }
    pub async fn apply(&self, patch: DiffPatch) -> Result<Option<Arc<Revision>>, Error> {
        Self::apply_locked(self.store.clone().write_owned().await, patch).await
    }
    pub async fn apply_function<F, T, E>(&self, f: F) -> MutateResult<(Value, T), E>
    where
        F: FnOnce(Value) -> Result<(Value, T), E> + UnwindSafe,
        E: From<Error>,
    {
        async {
            let store = self.store.clone().write_owned().await;
            let old = store.persistent.clone();
            let (new, res) = std::panic::catch_unwind(move || f(old)).map_err(|e| {
                Error::Panic(
                    e.downcast()
                        .map(|a| *a)
                        .unwrap_or_else(|_| "UNKNOWN".to_owned()),
                )
            })??;
            let diff = diff(&store.persistent, &new);
            let rev = Self::apply_locked(store, diff).await?;
            Ok(((new, res), rev))
        }
        .await
        .into()
    }
    pub async fn run_idempotent<F, Fut, T, E>(&self, f: F) -> Result<(Value, T), E>
    where
        F: Fn(Value) -> Fut + Send + Sync + UnwindSafe,
        for<'a> &'a F: UnwindSafe,
        Fut: std::future::Future<Output = Result<(Value, T), E>> + UnwindSafe,
        E: From<Error>,
    {
        loop {
            let store = self.store.read().await;
            let old = store.persistent.clone();
            drop(store);

            let (new, res) = async { f(old.clone()).await }
                .catch_unwind()
                .await
                .map_err(|e| {
                    Error::Panic(
                        e.downcast()
                            .map(|a| *a)
                            .unwrap_or_else(|_| "UNKNOWN".to_owned()),
                    )
                })??;
            let store = self.store.clone().write_owned().await;
            if old == store.persistent {
                let diff = diff(&store.persistent, &new);
                Self::apply_locked(store, diff).await?;
                return Ok((new, res));
            }
        }
    }
}

pub struct TypedPatchDb<T: HasModel, E: From<Error> = Error> {
    db: PatchDb,
    _phantom: PhantomData<(T, E)>,
}
impl<T: HasModel, E: From<Error>> Clone for TypedPatchDb<T, E> {
    fn clone(&self) -> Self {
        Self {
            db: self.db.clone(),
            _phantom: PhantomData,
        }
    }
}
impl<T: HasModel, E: From<Error>> std::ops::Deref for TypedPatchDb<T, E> {
    type Target = PatchDb;
    fn deref(&self) -> &Self::Target {
        &self.db
    }
}
impl<T: HasModel, E: From<Error>> TypedPatchDb<T, E> {
    pub fn load_unchecked(db: PatchDb) -> Self {
        Self {
            db,
            _phantom: PhantomData,
        }
    }
    pub async fn peek(&self) -> T::Model {
        use crate::ModelExt;
        T::Model::from_value(self.db.dump(&ROOT).await.value)
    }
    pub async fn mutate<U: UnwindSafe + Send>(
        &self,
        f: impl FnOnce(&mut T::Model) -> Result<U, E> + UnwindSafe + Send,
    ) -> MutateResult<U, E> {
        use crate::ModelExt;
        self.apply_function(|mut v| {
            let model = T::Model::value_as_mut(&mut v);
            let res = f(model)?;
            Ok::<_, E>((v, res))
        })
        .await
        .map_ok(|(_, v)| v)
    }
    pub async fn map_mutate(
        &self,
        f: impl FnOnce(T::Model) -> Result<T::Model, E> + UnwindSafe + Send,
    ) -> MutateResult<T::Model, E> {
        use crate::ModelExt;
        self.apply_function(|v| f(T::Model::from_value(v)).map(|a| (T::Model::into_value(a), ())))
            .await
            .map_ok(|(v, _)| T::Model::from_value(v))
    }
}

impl<T: HasModel + DeserializeOwned + Serialize, E: From<Error>> TypedPatchDb<T, E> {
    pub async fn load(db: PatchDb) -> Result<Self, E> {
        use crate::ModelExt;
        let res = Self::load_unchecked(db);
        res.map_mutate(|db| {
            Ok(T::Model::from_value(
                imbl_value::to_value(
                    &imbl_value::from_value::<T>(db.into_value()).map_err(Error::from)?,
                )
                .map_err(Error::from)?,
            ))
        })
        .await
        .result?;
        Ok(res)
    }
    pub async fn load_or_init<F: FnOnce() -> Fut, Fut: Future<Output = Result<T, E>>>(
        db: PatchDb,
        init: F,
    ) -> Result<Self, E> {
        if db.dump(&ROOT).await.value.is_null() {
            db.put(&ROOT, &init().await?).await?;
            Ok(Self::load_unchecked(db))
        } else {
            Self::load(db).await
        }
    }
}
