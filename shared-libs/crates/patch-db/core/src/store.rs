use std::collections::{BTreeSet, HashMap};
use std::fs::OpenOptions;
use std::io::{SeekFrom, Write};
use std::marker::PhantomData;
use std::num::NonZeroUsize;
use std::os::unix::fs::OpenOptionsExt;
use std::panic::UnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use bytes::Bytes;
use fd_lock_rs::FdLock;
use futures::{Future, FutureExt};
use imbl::Vector;
use imbl_value::{InOMap, InternedString, Value};
use json_patch::PatchError;
use json_ptr::{JsonPointer, SegList, ROOT};
use lazy_static::lazy_static;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::fs::File;
use tokio::io::AsyncSeekExt;
use tokio::sync::{Mutex, OwnedMutexGuard, RwLock};

use crate::patch::{diff, Catchup, DiffPatch, Dump, JsonCatchup, Revision};
use crate::subscriber::Broadcast;
use crate::{
    DbWatch, Error, HasModel, JsonSubscriber, ProjectedSubscriber, Projection, Subscriber,
};

const STORE_FILE_MODE: u32 = 0o600;

struct OpenStore {
    lock: Arc<Mutex<()>>,
    store: Weak<RwLock<Store>>,
}

lazy_static! {
    static ref OPEN_STORES: std::sync::Mutex<HashMap<PathBuf, OpenStore>> =
        std::sync::Mutex::new(HashMap::new());
}

struct OpenStoreGuard {
    path: PathBuf,
    _lock: OwnedMutexGuard<()>,
}
impl Drop for OpenStoreGuard {
    fn drop(&mut self) {
        if let Ok(mut lock) = OPEN_STORES.lock() {
            lock.remove(&self.path);
        }
    }
}

struct FileStorage {
    file: FdLock<File>,
    file_cursor: u64,
    // Drop order unlocks and closes `file` before releasing the `OPEN_STORES` guard.
    open_store: OpenStoreGuard,
}

enum Storage {
    InMemory,
    Open(FileStorage),
    Closed,
}

fn storage_closed_error() -> Error {
    std::io::Error::new(std::io::ErrorKind::BrokenPipe, "database storage is closed").into()
}

pub struct Store {
    storage: Storage,
    persistent: Value,
    revision: u64,
    broadcast: Broadcast,
}
impl Store {
    pub(crate) async fn open<P: AsRef<Path>>(path: P) -> Result<Arc<RwLock<Self>>, Error> {
        let open_store = {
            if !path.as_ref().exists() {
                tokio::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(false)
                    .mode(STORE_FILE_MODE)
                    .open(path.as_ref())
                    .await?;
            }
            let path = tokio::fs::canonicalize(path).await?;
            let mut lock = OPEN_STORES.lock().unwrap();
            let guard = if let Some(open) = lock.get(&path) {
                open.lock.clone().try_lock_owned()?
            } else {
                let tex = Arc::new(Mutex::new(()));
                lock.insert(
                    path.clone(),
                    OpenStore {
                        lock: tex.clone(),
                        store: Weak::new(),
                    },
                );
                tex.try_lock_owned()?
            };
            OpenStoreGuard { path, _lock: guard }
        };
        let path = open_store.path.clone();
        let mut res = tokio::task::spawn_blocking(move || {
            use std::io::Seek;
            let bak = open_store.path.with_extension("bak");
            if bak.exists() {
                std::fs::rename(&bak, &open_store.path)?;
            }
            let mut f = FdLock::lock(
                OpenOptions::new()
                    .create(true)
                    .read(true)
                    .write(true)
                    .truncate(false)
                    .mode(STORE_FILE_MODE)
                    .open(&open_store.path)?,
                fd_lock_rs::LockType::Exclusive,
                false,
            )?;
            let mut stream =
                serde_cbor::StreamDeserializer::new(serde_cbor::de::IoRead::new(&mut *f));
            let mut revision: u64 = stream.next().transpose()?.unwrap_or(0);
            let mut stream = stream.change_output_type();
            let mut persistent: Value = stream.next().transpose()?.unwrap_or(Value::Null);
            let mut stream = stream.change_output_type();
            while let Some(Ok(patch)) = stream.next() {
                if let Err(_) = json_patch::patch(&mut persistent, &patch) {
                    #[cfg(feature = "tracing")]
                    tracing::error!("Error applying patch, skipping...");
                    writeln!(
                        OpenOptions::new()
                            .create(true)
                            .append(true)
                            .mode(STORE_FILE_MODE)
                            .open(open_store.path.with_extension("failed"))?,
                        "{}",
                        imbl_value::to_value(&patch).map_err(Error::JSON)?,
                    )?;
                }
                revision += 1;
            }
            let file_cursor = f.stream_position()?;

            Ok::<_, Error>(Store {
                storage: Storage::Open(FileStorage {
                    file: f.map(File::from_std),
                    file_cursor,
                    open_store,
                }),
                persistent,
                revision,
                broadcast: Broadcast::new(),
            })
        })
        .await??;
        let mut _committed = false;
        res.compress(&mut _committed).await?;
        let res = Arc::new(RwLock::new(res));
        if let Some(open) = OPEN_STORES.lock().unwrap().get_mut(&path) {
            open.store = Arc::downgrade(&res);
        }
        Ok(res)
    }
    pub(crate) async fn close_storage(&mut self) -> Result<(), Error> {
        use tokio::io::AsyncWriteExt;

        let storage = match std::mem::replace(&mut self.storage, Storage::Closed) {
            Storage::Open(storage) => storage,
            other => {
                self.storage = other;
                return Ok(());
            }
        };
        // Drops `file` before `open_store` on unwind.
        let open_store = storage.open_store;
        let mut file = storage.file;
        let flush_res = async {
            file.flush().await?;
            file.sync_all().await?;
            Ok::<_, std::io::Error>(())
        }
        .await;
        let (mut file, unlock_err) = loop {
            match file.unlock(true) {
                Ok(file) => break (file, None),
                Err((locked, fd_lock_rs::Error::Interrupted)) => file = locked,
                Err((locked, err)) => {
                    let mut inner = None;
                    std::mem::forget(locked.map(|f| {
                        inner = Some(f);
                        -1i32
                    }));
                    break (inner.expect("FdLock held file"), Some(err));
                }
            }
        };
        let close_res = loop {
            match file.try_into_std() {
                Ok(std_file) => {
                    drop(std_file);
                    break Ok(());
                }
                Err(still_busy) => {
                    file = still_busy;
                    if let Err(err) = tokio::task::spawn_blocking(|| {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    })
                    .await
                    {
                        drop(file);
                        break Err(Error::IO(std::io::Error::new(
                            std::io::ErrorKind::Interrupted,
                            err,
                        )));
                    }
                }
            }
        };
        drop(open_store);
        flush_res?;
        if let Some(err) = unlock_err {
            return Err(Error::FDLock(err));
        }
        close_res
    }
    pub async fn close(mut self) -> Result<(), Error> {
        self.close_storage().await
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
    pub(crate) async fn put_value<S: AsRef<str>, V: SegList>(
        &mut self,
        ptr: &JsonPointer<S, V>,
        value: &Value,
    ) -> Result<Option<Arc<Revision>>, Error> {
        let mut patch = match ptr.get(&self.persistent) {
            Some(existing) => diff(existing, value),
            None => DiffPatch::add(value.clone()),
        };
        patch.prepend(ptr);
        self.apply(patch).await
    }
    pub(crate) async fn put<T: Serialize + ?Sized, S: AsRef<str>, V: SegList>(
        &mut self,
        ptr: &JsonPointer<S, V>,
        value: &T,
    ) -> Result<Option<Arc<Revision>>, Error> {
        self.put_value(ptr, &imbl_value::to_value(&value)?).await
    }
    /// Sets `*committed` once the backup rename makes rollback unsafe.
    pub(crate) async fn compress(&mut self, committed: &mut bool) -> Result<(), Error> {
        use tokio::io::AsyncWriteExt;
        let storage = match &mut self.storage {
            Storage::Open(storage) => storage,
            Storage::InMemory => return Ok(()),
            Storage::Closed => return Err(storage_closed_error()),
        };
        let bak = storage.open_store.path.with_extension("bak");
        let bak_tmp = bak.with_extension("bak.tmp");
        let revision_cbor = serde_cbor::to_vec(&self.revision)?;
        let data_cbor = serde_cbor::to_vec(&self.persistent)?;

        let mut backup_file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(STORE_FILE_MODE)
            .open(&bak_tmp)
            .await?;
        backup_file.write_all(&revision_cbor).await?;
        backup_file.write_all(&data_cbor).await?;
        backup_file.flush().await?;
        backup_file.sync_all().await?;
        tokio::fs::rename(&bak_tmp, &bak).await?;
        *committed = true;

        storage.file.set_len(0).await?;
        storage.file.seek(SeekFrom::Start(0)).await?;
        storage.file.write_all(&revision_cbor).await?;
        storage.file.write_all(&data_cbor).await?;
        storage.file.flush().await?;
        storage.file.sync_all().await?;
        storage.file_cursor = storage.file.stream_position().await?;

        // A leftover backup is recovered on open.
        let _ = tokio::fs::remove_file(&bak).await;

        Ok(())
    }
    pub(crate) async fn apply(&mut self, patch: DiffPatch) -> Result<Option<Arc<Revision>>, Error> {
        use tokio::io::AsyncWriteExt;

        if matches!(self.storage, Storage::Closed) {
            return Err(storage_closed_error());
        }
        if (patch.0).0.is_empty() {
            return Ok(None);
        }

        struct TentativeUpdated<'a> {
            store: &'a mut Store,
            undo: Option<json_patch::Undo<'a>>,
        }
        impl<'a> TentativeUpdated<'a> {
            fn new(store: &'a mut Store, patch: &'a DiffPatch) -> Result<Self, PatchError> {
                let undo = json_patch::patch(&mut store.persistent, &*patch)?;
                store.revision += 1;
                Ok(Self {
                    store,
                    undo: Some(undo),
                })
            }
        }
        impl<'a> Drop for TentativeUpdated<'a> {
            fn drop(&mut self) {
                if let Some(undo) = self.undo.take() {
                    undo.apply(&mut self.store.persistent);
                    self.store.revision -= 1;
                }
            }
        }

        #[cfg(feature = "tracing")]
        tracing::trace!("Attempting to apply patch: {:?}", patch);

        let mut updated = TentativeUpdated::new(self, &patch)?;

        if let Storage::Open(storage) = &mut updated.store.storage {
            let patch_bin = serde_cbor::to_vec(&*patch)?;
            if updated.store.revision % 4096 == 0 {
                let mut committed = false;
                let res = updated.store.compress(&mut committed).await;
                if committed {
                    updated.undo.take();
                }
                res?;
            } else {
                if storage.file.stream_position().await? != storage.file_cursor {
                    storage.file.set_len(storage.file_cursor).await?;
                    storage
                        .file
                        .seek(SeekFrom::Start(storage.file_cursor))
                        .await?;
                }
                storage.file.write_all(&patch_bin).await?;
                storage.file.flush().await?;
                storage.file.sync_all().await?;
                storage.file_cursor += patch_bin.len() as u64;
            }
        }
        drop(updated.undo.take());
        drop(updated);

        let id = self.revision;
        let res = Arc::new(Revision { id, patch });
        self.broadcast.send(&res, &self.persistent);

        Ok(Some(res))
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
                storage: Storage::InMemory,
                persistent: Value::Null,
                revision: 0,
                broadcast: Broadcast::new(),
            })),
        }
    }

    pub async fn open<P: AsRef<Path>>(path: P) -> Result<Self, Error> {
        Ok(PatchDb {
            store: Store::open(path).await?,
        })
    }
    pub async fn close(self) {
        if let Ok(store) = Arc::try_unwrap(self.store) {
            let _ = store.into_inner().close().await;
        }
    }
    /// Closes this process's database file while existing handles retain read access.
    ///
    /// Later writes through those handles fail. The caller must prevent new opens.
    /// Returns `WouldBlock` if the path is reserved but its store is unavailable.
    pub async fn close_storage_at<P: AsRef<Path>>(path: P) -> Result<(), Error> {
        let path = match tokio::fs::canonicalize(path.as_ref()).await {
            Ok(path) => path,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => path.as_ref().to_path_buf(),
            Err(err) => return Err(err.into()),
        };
        let store = OPEN_STORES
            .lock()
            .unwrap()
            .get(&path)
            .map(|open| open.store.upgrade());
        match store {
            Some(Some(store)) => PatchDb { store }.close_storage().await,
            Some(None) => Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "database storage is reserved",
            )
            .into()),
            None => Ok(()),
        }
    }
    /// Closes the backing file while other handles exist. Later writes fail.
    pub(crate) async fn close_storage(&self) -> Result<(), Error> {
        let store = self.store.clone();
        tokio::spawn(async move { store.write().await.close_storage().await })
            .await
            .map_err(|err| Error::IO(std::io::Error::new(std::io::ErrorKind::Interrupted, err)))?
    }
    #[cfg(test)]
    pub(crate) fn store_lock(&self) -> &RwLock<Store> {
        &self.store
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
    pub async fn put<T: Serialize + ?Sized, S: AsRef<str>, V: SegList>(
        &self,
        ptr: &JsonPointer<S, V>,
        value: &T,
    ) -> Result<Option<Arc<Revision>>, Error> {
        let mut store = self.store.write().await;
        let rev = store.put(ptr, value).await?;
        Ok(rev)
    }
    pub async fn apply(&self, patch: DiffPatch) -> Result<Option<Arc<Revision>>, Error> {
        let mut store = self.store.write().await;
        let rev = store.apply(patch).await?;
        Ok(rev)
    }
    pub async fn apply_function<F, T, E>(&self, f: F) -> MutateResult<(Value, T), E>
    where
        F: FnOnce(Value) -> Result<(Value, T), E> + UnwindSafe,
        E: From<Error>,
    {
        async {
            let mut store = self.store.write().await;
            let old = store.persistent.clone();
            let (new, res) = std::panic::catch_unwind(move || f(old)).map_err(|e| {
                Error::Panic(
                    e.downcast()
                        .map(|a| *a)
                        .unwrap_or_else(|_| "UNKNOWN".to_owned()),
                )
            })??;
            let diff = diff(&store.persistent, &new);
            let rev = store.apply(diff).await?;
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
            let mut store = self.store.write().await;
            if old == store.persistent {
                let diff = diff(&store.persistent, &new);
                store.apply(diff).await?;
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
