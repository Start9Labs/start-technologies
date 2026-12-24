use std::collections::{BTreeSet, HashMap};
use std::fs::OpenOptions;
use std::io::{BufReader, Read, SeekFrom, Write};
use std::marker::PhantomData;
use std::num::NonZeroUsize;
use std::os::unix::fs::OpenOptionsExt;
use std::panic::UnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Arc;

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

use crate::patch::{diff, Catchup, DiffPatch, Dump, Revision};
use crate::subscriber::Broadcast;
use crate::{
    DbWatch, Error, HasModel, JsonReplay, JsonSubscriber, ProjectedSubscriber, Projection,
    Subscriber,
};

const STORE_FILE_MODE: u32 = 0o600;

/// Leads a format-2 file. It exceeds every revision a format-1 file, which leads with its
/// revision, could hold.
const FORMAT_2: u64 = u64::from_be_bytes([0xFF, b'P', b'D', b'B', 0, 0, 0, 2]);

/// The first item a format-1 file can never hold.
const FIRST_FORMAT_TAG: u64 = 1 << 63;

/// Identifies one sequence of database contents. Opening a file that needed recovery, or
/// one in another format, starts a new lineage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Lineage([u8; 16]);

impl Lineage {
    fn new() -> Self {
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};
        let mut bytes = [0; 16];
        for half in bytes.chunks_mut(8) {
            let mut hasher = RandomState::new().build_hasher();
            hasher.write_u128(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |since| since.as_nanos()),
            );
            half.copy_from_slice(&hasher.finish().to_be_bytes());
        }
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

impl std::fmt::Display for Lineage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{:02x}", byte))
    }
}

impl Serialize for Lineage {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(&self.0)
    }
}

impl<'de> Deserialize<'de> for Lineage {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Lineage;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("16 bytes")
            }
            fn visit_bytes<E: serde::de::Error>(self, bytes: &[u8]) -> Result<Lineage, E> {
                let mut lineage = [0; 16];
                if bytes.len() != lineage.len() {
                    return Err(E::invalid_length(bytes.len(), &self));
                }
                lineage.copy_from_slice(bytes);
                Ok(Lineage(lineage))
            }
        }
        deserializer.deserialize_bytes(Visitor)
    }
}

/// The base of a format-2 file, after [`FORMAT_2`] and before its patches.
///
/// `lineage` is a byte string and comes first: a format-1 reader, decoding this as its
/// snapshot `Value`, fails on it before changing the file. Readers ignore unknown fields.
#[derive(Deserialize, Serialize)]
struct Header<T> {
    lineage: Lineage,
    id: u64,
    value: T,
}

struct Loaded {
    persistent: Value,
    revision: u64,
    /// Absent when the file needs rewriting under a new lineage.
    lineage: Option<Lineage>,
    broadcast: Broadcast,
}

impl Loaded {
    fn read(reader: impl Read, path: &Path, recovered: bool) -> Result<Self, Error> {
        let mut stream = serde_cbor::StreamDeserializer::new(serde_cbor::de::IoRead::new(reader));
        let (mut revision, mut persistent, mut lineage, patches) =
            match stream.next().transpose()? {
                Some(FORMAT_2) => {
                    let mut header = stream.change_output_type::<Header<Value>>();
                    let Header { lineage, id, value } = header
                        .next()
                        .transpose()?
                        .ok_or(Error::UnsupportedFormat(FORMAT_2))?;
                    (
                        id,
                        value,
                        (!recovered).then_some(lineage),
                        header.change_output_type::<DiffPatch>(),
                    )
                }
                Some(tag) if tag >= FIRST_FORMAT_TAG => return Err(Error::UnsupportedFormat(tag)),
                first => {
                    let mut snapshot = stream.change_output_type::<Value>();
                    let value = match first {
                        Some(_) => snapshot.next().transpose()?.unwrap_or(Value::Null),
                        None => Value::Null,
                    };
                    (
                        first.unwrap_or(0),
                        value,
                        None,
                        snapshot.change_output_type(),
                    )
                }
            };
        let mut broadcast = Broadcast::starting_at(revision).retaining_base(persistent.clone());
        for patch in patches {
            let patch = match patch {
                Ok(patch) => patch,
                Err(error) if error.is_io() => return Err(error.into()),
                Err(_) => {
                    lineage = None;
                    break;
                }
            };
            revision += 1;
            if json_patch::patch(&mut persistent, &patch).is_err() {
                #[cfg(feature = "tracing")]
                tracing::error!("Error applying patch, skipping...");
                writeln!(
                    OpenOptions::new()
                        .create(true)
                        .append(true)
                        .mode(STORE_FILE_MODE)
                        .open(path.with_extension("failed"))?,
                    "{}",
                    imbl_value::to_value(&patch).map_err(Error::JSON)?,
                )?;
                lineage = None;
            }
            if lineage.is_some() {
                broadcast.record(
                    &Arc::new(Revision {
                        id: revision,
                        patch,
                    }),
                    &persistent,
                );
            }
        }
        if lineage.is_none() {
            broadcast = Broadcast::starting_at(revision).retaining_base(persistent.clone());
        }
        Ok(Self {
            persistent,
            revision,
            lineage,
            broadcast,
        })
    }
}

lazy_static! {
    static ref OPEN_STORES: std::sync::Mutex<HashMap<PathBuf, Arc<Mutex<()>>>> =
        std::sync::Mutex::new(HashMap::new());
}

#[cfg(test)]
mod tests;

struct FileStorage {
    path: PathBuf,
    file: FdLock<File>,
    /// The primary's append offset, unavailable while recovery would prefer the backup.
    append_cursor: Option<u64>,
    _lock: OwnedMutexGuard<()>,
}

impl FileStorage {
    async fn refresh_primary(
        &mut self,
        format: &[u8],
        header: &[u8],
        retire_backup: impl Future<Output = std::io::Result<()>>,
    ) -> Result<(), Error> {
        use tokio::io::AsyncWriteExt;

        self.file.set_len(0).await?;
        self.file.seek(SeekFrom::Start(0)).await?;
        self.file.write_all(format).await?;
        self.file.write_all(header).await?;
        self.file.flush().await?;
        self.file.sync_all().await?;
        let cursor = self.file.stream_position().await?;
        let retired = match retire_backup.await {
            Ok(()) => true,
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        };
        self.append_cursor = retired.then_some(cursor);
        Ok(())
    }
}

pub struct Store {
    storage: Option<FileStorage>,
    persistent: Value,
    revision: u64,
    lineage: Lineage,
    broadcast: Broadcast,
}
impl Store {
    pub(crate) async fn open<P: AsRef<Path>>(path: P) -> Result<Self, Error> {
        let (_lock, path) = {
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
            (
                if let Some(open) = lock.get(&path) {
                    open.clone().try_lock_owned()?
                } else {
                    let tex = Arc::new(Mutex::new(()));
                    lock.insert(path.clone(), tex.clone());
                    tex.try_lock_owned()?
                },
                path,
            )
        };
        let (mut res, rewrite) = tokio::task::spawn_blocking(move || {
            use std::io::Seek;
            let bak = path.with_extension("bak");
            let recovered = bak.try_exists()?;
            if recovered {
                std::fs::rename(&bak, &path)?;
            }
            let mut f = FdLock::lock(
                OpenOptions::new()
                    .create(true)
                    .read(true)
                    .write(true)
                    .truncate(false)
                    .mode(STORE_FILE_MODE)
                    .open(&path)?,
                fd_lock_rs::LockType::Exclusive,
                false,
            )?;
            let Loaded {
                persistent,
                revision,
                lineage,
                broadcast,
            } = Loaded::read(BufReader::new(&mut *f), &path, recovered)?;
            let append_cursor = Some(f.stream_position()?);
            let rewrite = lineage.is_none();

            Ok::<_, Error>((
                Store {
                    storage: Some(FileStorage {
                        path,
                        file: f.map(File::from_std),
                        append_cursor,
                        _lock,
                    }),
                    persistent,
                    revision,
                    lineage: lineage.unwrap_or_else(Lineage::new),
                    broadcast,
                },
                rewrite,
            ))
        })
        .await??;
        if rewrite {
            let mut _committed = false;
            res.compress(&mut _committed).await?;
        }
        Ok(res)
    }
    pub async fn close(mut self) -> Result<(), Error> {
        use tokio::io::AsyncWriteExt;

        if let Some(storage) = &mut self.storage {
            storage.file.flush().await?;
            storage.file.shutdown().await?;
        }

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
            .and_then(|since| self.replay(ptr, projection, since))
            .map_or_else(
                || Catchup::Dump(projection.project_dump(self.dump(ptr))),
                |revisions| Catchup::Replay {
                    id: self.revision,
                    revisions,
                },
            );
        (epoch, catchup)
    }
    fn cursor_revision(&self, (epoch, id): (&str, u64)) -> Option<u64> {
        (epoch == &**self.broadcast.epoch()).then_some(id)
    }
    fn replay(
        &self,
        ptr: &JsonPointer,
        projection: &Projection,
        since: (&str, u64),
    ) -> Option<Vec<Revision>> {
        self.broadcast
            .replay(ptr, projection, self.cursor_revision(since)?, self.revision)
    }
    fn replay_and_sub_json(
        &mut self,
        ptr: &JsonPointer,
        since: (&str, u64),
        capacity: NonZeroUsize,
        max_array_bytes: usize,
    ) -> Option<(JsonReplay, JsonSubscriber)> {
        let id = self.cursor_revision(since)?;
        let (revisions, encoded_len) =
            self.broadcast
                .replay_json(ptr, id, self.revision, max_array_bytes)?;
        let dump = self.dump(ptr);
        let sub = self
            .broadcast
            .subscribe_json_revisions(ptr.clone(), capacity);
        Some((
            JsonReplay {
                dump,
                revisions,
                encoded_len,
            },
            sub,
        ))
    }
    pub(crate) fn subscribe(&mut self, ptr: JsonPointer) -> Subscriber {
        self.broadcast.subscribe(ptr)
    }
    pub(crate) async fn put_value<S: AsRef<str>, V: SegList>(
        &mut self,
        ptr: &JsonPointer<S, V>,
        value: &Value,
    ) -> Result<Option<Arc<Revision>>, Error> {
        self.put_value_at(ptr, value, None).await
    }
    async fn put_value_at<S: AsRef<str>, V: SegList>(
        &mut self,
        ptr: &JsonPointer<S, V>,
        value: &Value,
        id: Option<u64>,
    ) -> Result<Option<Arc<Revision>>, Error> {
        let mut patch = match ptr.get(&self.persistent) {
            Some(existing) => diff(existing, value),
            None => DiffPatch::add(value.clone()),
        };
        patch.prepend(ptr);
        self.apply_at(patch, id).await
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
        let Some(storage) = &mut self.storage else {
            return Ok(());
        };
        let bak = storage.path.with_extension("bak");
        let bak_tmp = bak.with_extension("bak.tmp");
        let format = serde_cbor::to_vec(&FORMAT_2)?;
        let header = serde_cbor::to_vec(&Header {
            lineage: self.lineage,
            id: self.revision,
            value: &self.persistent,
        })?;

        let mut backup_file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(STORE_FILE_MODE)
            .open(&bak_tmp)
            .await?;
        backup_file.write_all(&format).await?;
        backup_file.write_all(&header).await?;
        backup_file.flush().await?;
        backup_file.sync_all().await?;
        tokio::fs::rename(&bak_tmp, &bak).await?;
        *committed = true;
        storage.append_cursor = None;
        storage
            .refresh_primary(&format, &header, tokio::fs::remove_file(&bak))
            .await
    }
    pub(crate) async fn apply(&mut self, patch: DiffPatch) -> Result<Option<Arc<Revision>>, Error> {
        self.apply_at(patch, None).await
    }
    /// Numbers the revision `id` when given, which must exceed the current revision.
    async fn apply_at(
        &mut self,
        patch: DiffPatch,
        id: Option<u64>,
    ) -> Result<Option<Arc<Revision>>, Error> {
        use tokio::io::AsyncWriteExt;

        if let Some(id) = id {
            if self.storage.is_some() {
                return Err(Error::PersistedRevision);
            }
            if id <= self.revision {
                return Err(Error::RevisionOrder {
                    id,
                    current: self.revision,
                });
            }
        }
        if (patch.0).0.is_empty() {
            return Ok(None);
        }

        struct TentativeUpdated<'a> {
            store: &'a mut Store,
            undo: Option<json_patch::Undo<'a>>,
            previous: u64,
        }
        impl<'a> TentativeUpdated<'a> {
            fn new(
                store: &'a mut Store,
                patch: &'a DiffPatch,
                id: Option<u64>,
            ) -> Result<Self, PatchError> {
                let undo = json_patch::patch(&mut store.persistent, &*patch)?;
                let previous = store.revision;
                store.revision = id.unwrap_or(previous + 1);
                Ok(Self {
                    store,
                    undo: Some(undo),
                    previous,
                })
            }
        }
        impl<'a> Drop for TentativeUpdated<'a> {
            fn drop(&mut self) {
                if let Some(undo) = self.undo.take() {
                    undo.apply(&mut self.store.persistent);
                    self.store.revision = self.previous;
                }
            }
        }

        #[cfg(feature = "tracing")]
        tracing::trace!("Attempting to apply patch: {:?}", patch);

        let mut updated = TentativeUpdated::new(self, &patch, id)?;
        let mut compaction_result = Ok(());

        if let Some(storage) = &mut updated.store.storage {
            match storage.append_cursor {
                Some(cursor) if updated.store.revision % crate::subscriber::HISTORY_LEN != 0 => {
                    let patch_bin = serde_cbor::to_vec(&*patch)?;
                    if storage.file.stream_position().await? != cursor {
                        storage.file.set_len(cursor).await?;
                        storage.file.seek(SeekFrom::Start(cursor)).await?;
                    }
                    storage.file.write_all(&patch_bin).await?;
                    storage.file.flush().await?;
                    storage.file.sync_all().await?;
                    storage.append_cursor = Some(cursor + patch_bin.len() as u64);
                }
                _ => {
                    let mut committed = false;
                    let result = updated.store.compress(&mut committed).await;
                    if committed {
                        compaction_result = result;
                    } else {
                        result?;
                    }
                }
            }
        }
        drop(updated.undo.take());
        drop(updated);

        let id = self.revision;
        let res = Arc::new(Revision { id, patch });
        self.broadcast.send(&res, &self.persistent);

        compaction_result.map(|()| Some(res))
    }
}

// Iterative drop prevents stack overflow on deeply nested values.
impl Drop for Store {
    fn drop(&mut self) {
        if let Some(storage) = &self.storage {
            if let Ok(mut lock) = OPEN_STORES.lock() {
                lock.remove(&storage.path);
            }
        }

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
                storage: None,
                persistent: Value::Null,
                revision: 0,
                lineage: Lineage::new(),
                broadcast: Broadcast::new(),
            })),
        }
    }

    /// An in-memory database holding `value` at `revision`, whose cursors carry `epoch`.
    ///
    /// Cursors from before `revision` dump. Pair with [`put_at`](Self::put_at) to number
    /// revisions after another database's.
    pub fn in_memory_at(value: Value, revision: u64, epoch: InternedString) -> Self {
        Self {
            store: Arc::new(RwLock::new(Store {
                storage: None,
                persistent: value,
                revision,
                lineage: Lineage::new(),
                broadcast: Broadcast::with_epoch(epoch, revision),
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
    /// Distinguishes this database's history from any other, across reopening its file.
    pub async fn lineage(&self) -> Lineage {
        self.store.read().await.lineage
    }
    /// The oldest revision a cursor can resume from, and the current revision.
    pub async fn window(&self) -> (u64, u64) {
        let store = self.store.read().await;
        (store.broadcast.floor(), store.revision)
    }
    /// Atomically captures the database at the oldest resumable revision, every revision since,
    /// and a subscription to the whole database. `None` for a store that keeps no base, such as an
    /// in-memory one.
    pub async fn window_and_sub(&self) -> Option<(Dump, Vec<Arc<Revision>>, Subscriber)> {
        let mut store = self.store.write().await;
        let (base, revisions) = store.broadcast.window()?;
        Some((base, revisions, store.broadcast.subscribe(ROOT.to_owned())))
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
    /// [`catch_up_and_sub`](Self::catch_up_and_sub) with the bounded JSON revision stream of
    /// [`dump_and_sub_json`](Self::dump_and_sub_json).
    pub async fn catch_up_and_sub_json(
        &self,
        ptr: JsonPointer,
        since: Option<(&str, u64)>,
        capacity: NonZeroUsize,
    ) -> (InternedString, Catchup, JsonSubscriber) {
        let mut store = self.store.write().await;
        let epoch = store.broadcast.epoch().clone();
        let replay = since.and_then(|since| store.replay(&ptr, &Projection::default(), since));
        match replay {
            Some(revisions) => {
                let id = store.revision;
                let sub = store.broadcast.subscribe_json_revisions(ptr, capacity);
                (epoch, Catchup::Replay { id, revisions }, sub)
            }
            None => {
                let dump = store.dump(&ptr);
                let sub = store.broadcast.subscribe_json_revisions(ptr, capacity);
                (epoch, Catchup::Dump(dump), sub)
            }
        }
    }
    /// Atomically captures a shared replay, its fallback snapshot, and a bounded live stream.
    /// The cursor must match the store's epoch and the same subtree. The compact replay array
    /// must fit the caller's byte budget and the retained encoding cache. A miss opens no stream.
    pub async fn replay_and_sub_json(
        &self,
        ptr: &JsonPointer,
        since: (&str, u64),
        capacity: NonZeroUsize,
        max_array_bytes: usize,
    ) -> Option<(JsonReplay, JsonSubscriber)> {
        self.store
            .write()
            .await
            .replay_and_sub_json(ptr, since, capacity, max_array_bytes)
    }
    /// Atomically captures a dump and a bounded JSON revision stream.
    ///
    /// The dump shares structure with the store. Scoped revisions serialize once per
    /// pointer, shared across subscribers. Capacity counts revisions and may be rounded up
    /// by Tokio. Overflow closes the subscription; recovery requires a fresh call.
    ///
    /// # Panics
    ///
    /// Panics if capacity exceeds `usize::MAX / 2`, matching Tokio.
    pub async fn dump_and_sub_json(
        &self,
        ptr: JsonPointer,
        capacity: NonZeroUsize,
    ) -> (Dump, JsonSubscriber) {
        let mut store = self.store.write().await;
        let dump = store.dump(&ptr);
        (
            dump,
            store.broadcast.subscribe_json_revisions(ptr, capacity),
        )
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
    /// [`put`](Self::put) numbering the revision `id`, which must exceed the current one.
    /// In-memory databases only.
    pub async fn put_at<T: Serialize + ?Sized, S: AsRef<str>, V: SegList>(
        &self,
        ptr: &JsonPointer<S, V>,
        value: &T,
        id: u64,
    ) -> Result<Option<Arc<Revision>>, Error> {
        let value = imbl_value::to_value(&value)?;
        self.store
            .write()
            .await
            .put_value_at(ptr, &value, Some(id))
            .await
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
