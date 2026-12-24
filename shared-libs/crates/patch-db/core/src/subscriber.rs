use std::collections::btree_map::Entry as BTreeMapEntry;
use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, VecDeque};
use std::hash::{BuildHasher, Hasher};
use std::marker::PhantomData;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::task::{ready, Poll};

use futures::Stream;
use imbl_value::{InternedString, Value};
use json_patch::patch;
use json_ptr::JsonPointer;
use serde::de::DeserializeOwned;
use tokio::sync::{broadcast, mpsc};

use crate::{shifted_arrays, Dump, Error, HasModel, ModelExt, Projection, Revision};

#[cfg(test)]
mod tests;

pub type Subscriber = mpsc::UnboundedReceiver<Revision>;

/// What a subscription with a changeable projection receives, in order.
#[derive(Clone, Debug)]
pub enum Update {
    /// A revision, projected.
    Revision(Revision),
    /// What the latest projection change added, current as of its id; one per change.
    Extend(Revision),
}

/// A subscription whose projection [`PatchDb::reproject`](crate::PatchDb::reproject) changes.
#[derive(Debug)]
pub struct ProjectedSubscriber {
    pub id: u64,
    pub receiver: mpsc::UnboundedReceiver<Update>,
}

type JsonRevision = Result<Value, Arc<serde_json::Error>>;

/// A bounded JSON revision stream. Overflow permanently closes the subscription.
///
/// Capacity is measured in revisions and may be rounded up by Tokio. After
/// `recv` returns `None`, consumers must obtain a fresh dump and subscription.
#[derive(Debug)]
pub struct JsonSubscriber {
    receiver: Option<broadcast::Receiver<JsonRevision>>,
}
impl JsonSubscriber {
    /// Returns a revision whose compact JSON every subscriber of its pointer shares through
    /// [`Value::shared_json`], or `None` after closure or overflow.
    /// An encoding error also terminates the subscription.
    pub async fn recv(&mut self) -> Result<Option<Value>, Error> {
        let Some(receiver) = &mut self.receiver else {
            return Ok(None);
        };
        match receiver.recv().await {
            Ok(Ok(json)) => Ok(Some(json)),
            Ok(Err(error)) => {
                self.receiver = None;
                Err(error.into())
            }
            Err(_) => {
                self.receiver = None;
                Ok(None)
            }
        }
    }
}

#[derive(Debug, Default)]
struct ScopedBroadcast {
    unbounded: Vec<mpsc::UnboundedSender<Revision>>,
    projected: BTreeMap<u64, mpsc::UnboundedSender<Update>>,
    json: BTreeMap<NonZeroUsize, broadcast::Sender<JsonRevision>>,
}
impl ScopedBroadcast {
    fn prune_unbounded(&mut self) {
        self.unbounded.retain(|sender| !sender.is_closed());
        self.projected.retain(|_, sender| !sender.is_closed());
    }

    fn is_empty(&self) -> bool {
        self.unbounded.is_empty() && self.projected.is_empty() && self.json.is_empty()
    }
}

/// Retained revisions; a store compacts at least this often, so the window reaches its base.
pub(crate) const HISTORY_LEN: u64 = 4096;

const JSON_HISTORY_BYTES: usize = 64 << 20;

/// A snapshot and shared replay from the same database revision.
#[derive(Debug)]
pub struct JsonReplay {
    pub dump: Dump,
    pub revisions: Vec<Value>,
    /// Compact JSON array size, including brackets and separators.
    pub encoded_len: usize,
}

#[derive(Debug)]
struct Retained {
    revision: Arc<Revision>,
    shifted: Vec<JsonPointer>,
    json: BTreeMap<JsonPointer, (Value, usize)>,
}

impl Retained {
    fn remember_json(
        &mut self,
        ptr: &JsonPointer,
        value: &Value,
        remaining: &mut usize,
    ) -> Option<()> {
        let BTreeMapEntry::Vacant(entry) = self.json.entry(ptr.clone()) else {
            return Some(());
        };
        let bytes = value.shared_json().get().len()
            + std::mem::size_of::<(JsonPointer, Value, usize)>()
            + ptr
                .iter()
                .map(|part| part.len() + std::mem::size_of::<json_ptr::PtrSegment>())
                .sum::<usize>();
        *remaining = remaining.checked_sub(bytes)?;
        entry.insert((value.clone(), bytes));
        Some(())
    }
}

fn encoded(scoped: &Revision) -> Result<Value, imbl_value::Error> {
    let value = imbl_value::to_value(scoped)?;
    value.shared_json();
    Ok(value)
}

#[derive(Debug)]
pub struct Broadcast {
    listeners: BTreeMap<(JsonPointer, Projection), ScopedBroadcast>,
    /// The listener of each subscription with a changeable projection.
    projected: BTreeMap<u64, (JsonPointer, Projection)>,
    next_projected: u64,
    history: VecDeque<Retained>,
    /// Excludes encodings held by consumers.
    json_history_remaining: usize,
    /// Every revision broadcast after this one is retained.
    floor: u64,
    /// The database at `floor`, for a broadcast that hands out its whole window.
    base: Option<Value>,
    epoch: InternedString,
}
impl Default for Broadcast {
    fn default() -> Self {
        Self::starting_at(0)
    }
}
impl Broadcast {
    fn prune(&mut self) {
        self.listeners.retain(|_, listeners| {
            listeners.prune_unbounded();
            listeners
                .json
                .retain(|_, sender| sender.receiver_count() != 0);
            !listeners.is_empty()
        });
        let listeners = &self.listeners;
        self.projected.retain(|id, key| {
            listeners
                .get(key)
                .is_some_and(|l| l.projected.contains_key(id))
        });
    }

    pub fn new() -> Self {
        Default::default()
    }

    pub(crate) fn starting_at(floor: u64) -> Self {
        Self::with_epoch(
            InternedString::from_display(&format_args!(
                "{:016x}",
                RandomState::new().build_hasher().finish()
            )),
            floor,
        )
    }

    /// A broadcast whose history starts after revision `floor`, under a caller-chosen epoch.
    pub fn with_epoch(epoch: InternedString, floor: u64) -> Self {
        Self {
            listeners: BTreeMap::new(),
            projected: BTreeMap::new(),
            next_projected: 0,
            history: VecDeque::new(),
            json_history_remaining: JSON_HISTORY_BYTES,
            floor,
            base: None,
            epoch,
        }
    }

    /// Retains the database at the floor, advancing it as revisions leave the window.
    pub(crate) fn retaining_base(mut self, base: Value) -> Self {
        self.base = Some(base);
        self
    }

    /// The database at the floor and every revision after it, when the base is retained.
    pub(crate) fn window(&self) -> Option<(Dump, Vec<Arc<Revision>>)> {
        let base = self.base.clone()?;
        Some((
            Dump {
                id: self.floor,
                value: base,
            },
            self.history
                .iter()
                .map(|retained| retained.revision.clone())
                .collect(),
        ))
    }

    /// The oldest revision a cursor can resume from.
    pub(crate) fn floor(&self) -> u64 {
        self.floor
    }

    /// Adds a revision to the window, given the database after it.
    pub(crate) fn record(&mut self, value: &Arc<Revision>, after: &Value) {
        while self.history.len() as u64 >= HISTORY_LEN {
            let Some(dropped) = self.history.pop_front() else {
                break;
            };
            self.json_history_remaining += dropped
                .json
                .into_values()
                .map(|(_, bytes)| bytes)
                .sum::<usize>();
            if let Some(base) = &mut self.base {
                if patch(base, &dropped.revision.patch.0).is_err() {
                    self.base = None;
                }
            }
            self.floor = dropped.revision.id;
        }
        self.history.push_back(Retained {
            revision: value.clone(),
            shifted: shifted_arrays(&value.patch, after),
            json: BTreeMap::new(),
        });
    }

    /// Distinguishes this broadcast's revision history from any other's.
    pub fn epoch(&self) -> &InternedString {
        &self.epoch
    }

    /// Returns the revisions after `since` up to `current`, scoped to `ptr` and projected,
    /// or `None` once the retained history no longer reaches back to `since`.
    pub fn replay(
        &self,
        ptr: &JsonPointer,
        projection: &Projection,
        since: u64,
        current: u64,
    ) -> Option<Vec<Revision>> {
        let start = self.replay_start(since, current)?;
        self.history
            .range(start..)
            .map(|retained| {
                projection.project_scoped(ptr, &retained.revision, &retained.shifted, None)
            })
            .filter(|rev| rev.as_ref().map_or(true, |rev| !rev.patch.is_empty()))
            .collect()
    }

    fn replay_start(&self, since: u64, current: u64) -> Option<usize> {
        (self.floor..=current).contains(&since).then(|| {
            self.history
                .partition_point(|retained| retained.revision.id <= since)
        })
    }

    /// `None` when the replay cannot share its encoding within both byte budgets.
    pub(crate) fn replay_json(
        &mut self,
        ptr: &JsonPointer,
        since: u64,
        current: u64,
        max_array_bytes: usize,
    ) -> Option<(Vec<Value>, usize)> {
        let start = self.replay_start(since, current)?;
        let mut remaining = max_array_bytes.checked_sub(2)?;
        let mut revisions = Vec::new();
        for retained in self.history.range_mut(start..) {
            let (value, cached) = match retained.json.get(ptr) {
                Some((value, _)) => (value.clone(), true),
                None => {
                    let scoped = Projection::default().project_scoped(
                        ptr,
                        &retained.revision,
                        &retained.shifted,
                        None,
                    )?;
                    if scoped.patch.is_empty() {
                        continue;
                    }
                    (encoded(&scoped).ok()?, false)
                }
            };
            let separator = usize::from(!revisions.is_empty());
            remaining = remaining.checked_sub(value.shared_json().get().len() + separator)?;
            if !cached {
                retained.remember_json(ptr, &value, &mut self.json_history_remaining)?;
            }
            revisions.push(value);
        }
        Some((revisions, max_array_bytes - remaining))
    }

    /// Sends a revision, given the database after it, to every listener.
    pub fn send(&mut self, value: &Arc<Revision>, after: &Value) {
        self.prune();
        self.record(value, after);
        let retained = self.history.back_mut().unwrap();
        let remaining = &mut self.json_history_remaining;
        self.listeners.retain(|(ptr, projection), listeners| {
            let Some(scoped) =
                projection.project_scoped(ptr, value, &retained.shifted, Some(after))
            else {
                return true;
            };
            if !scoped.patch.is_empty() {
                listeners
                    .unbounded
                    .retain(|sender| sender.send(scoped.clone()).is_ok());
                listeners
                    .projected
                    .retain(|_, sender| sender.send(Update::Revision(scoped.clone())).is_ok());
                if !listeners.json.is_empty() {
                    let json = encoded(&scoped).map_err(|error| Arc::new(error.source));
                    if let Ok(json) = &json {
                        let _ = retained.remember_json(ptr, json, remaining);
                    }
                    for sender in listeners.json.values() {
                        let _ = sender.send(json.clone());
                    }
                }
            }
            true
        });
    }

    pub fn subscribe(&mut self, ptr: JsonPointer) -> Subscriber {
        self.subscribe_projected(ptr, Projection::default())
    }

    /// Subscribers with equal pointers and projections share one listener.
    pub fn subscribe_projected(&mut self, ptr: JsonPointer, projection: Projection) -> Subscriber {
        self.prune();
        let (send, recv) = mpsc::unbounded_channel();
        self.listeners
            .entry((ptr, projection))
            .or_default()
            .unbounded
            .push(send);
        recv
    }

    /// A subscription whose projection [`Broadcast::reproject`] changes; subscriptions holding
    /// equal projections share one listener.
    pub fn subscribe_mutable(
        &mut self,
        ptr: JsonPointer,
        projection: Projection,
    ) -> ProjectedSubscriber {
        self.prune();
        let id = self.next_projected;
        self.next_projected += 1;
        let (send, receiver) = mpsc::unbounded_channel();
        let key = (ptr, projection);
        self.listeners
            .entry(key.clone())
            .or_default()
            .projected
            .insert(id, send);
        self.projected.insert(id, key);
        ProjectedSubscriber { id, receiver }
    }

    /// Moves a subscription to another projection, first sending it the extension of the
    /// subtree value as of the revision. False once the subscription has closed.
    pub fn reproject(
        &mut self,
        id: u64,
        projection: Projection,
        root: &Value,
        revision: u64,
    ) -> bool {
        let Some((ptr, held)) = self.projected.remove(&id) else {
            return false;
        };
        let Some(sender) = self
            .listeners
            .get_mut(&(ptr.clone(), held.clone()))
            .and_then(|listeners| listeners.projected.remove(&id))
        else {
            return false;
        };
        self.prune();
        let value = ptr.get(root).unwrap_or(&Value::Null);
        let extension = Revision {
            id: revision,
            patch: held.extension(&projection, value),
        };
        if sender.send(Update::Extend(extension)).is_err() {
            return false;
        }
        let key = (ptr, projection);
        self.listeners
            .entry(key.clone())
            .or_default()
            .projected
            .insert(id, sender);
        self.projected.insert(id, key);
        true
    }

    /// A bounded JSON revision stream; revisions scoped to one pointer serialize once for all
    /// of its subscribers.
    pub fn subscribe_json_revisions(
        &mut self,
        ptr: JsonPointer,
        capacity: NonZeroUsize,
    ) -> JsonSubscriber {
        let receiver = self
            .listeners
            .entry((ptr, Projection::default()))
            .or_default()
            .json
            .entry(capacity)
            .or_insert_with(|| broadcast::channel(capacity.get()).0)
            .subscribe();
        JsonSubscriber {
            receiver: Some(receiver),
        }
    }
}

#[derive(Debug)]
pub struct DbWatch {
    state: Value,
    subscriber: Subscriber,
    seen: bool,
}
impl DbWatch {
    pub fn new(dump: Dump, sub: Subscriber) -> Self {
        Self {
            state: dump.value,
            subscriber: sub,
            seen: false,
        }
    }
    pub fn typed<T>(self) -> TypedDbWatch<T> {
        TypedDbWatch {
            watch: self,
            _phantom: PhantomData,
        }
    }
    pub fn sync(&mut self) -> Result<(), Error> {
        while let Ok(rev) = self.subscriber.try_recv() {
            patch(&mut self.state, &rev.patch.0)?;
            self.seen = false;
        }
        Ok(())
    }
    pub fn peek(&mut self) -> Result<Value, Error> {
        self.sync()?;
        Ok(self.state.clone())
    }
    pub fn peek_and_mark_seen(&mut self) -> Result<Value, Error> {
        self.sync()?;
        self.seen = true;
        Ok(self.state.clone())
    }
    pub fn poll_changed(&mut self, cx: &mut std::task::Context<'_>) -> Poll<Result<(), Error>> {
        if !self.seen {
            self.seen = true;
            return Poll::Ready(Ok(()));
        }
        let rev =
            ready!(self.subscriber.poll_recv(cx)).ok_or(mpsc::error::TryRecvError::Disconnected)?;
        patch(&mut self.state, &rev.patch.0)?;
        while let Ok(rev) = self.subscriber.try_recv() {
            patch(&mut self.state, &rev.patch.0)?;
        }
        Poll::Ready(Ok(()))
    }
    pub async fn changed(&mut self) -> Result<(), Error> {
        futures::future::poll_fn(|cx| self.poll_changed(cx)).await
    }
}
impl Unpin for DbWatch {}
impl Stream for DbWatch {
    type Item = Result<Value, Error>;
    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if let Err(e) = ready!(this.poll_changed(cx)) {
            return Poll::Ready(Some(Err(e)));
        }
        Poll::Ready(Some(Ok(this.state.clone())))
    }
}

pub struct TypedDbWatch<T> {
    watch: DbWatch,
    _phantom: PhantomData<T>,
}
impl<T> AsRef<DbWatch> for TypedDbWatch<T> {
    fn as_ref(&self) -> &DbWatch {
        &self.watch
    }
}
impl<T> AsMut<DbWatch> for TypedDbWatch<T> {
    fn as_mut(&mut self) -> &mut DbWatch {
        &mut self.watch
    }
}
impl<T> TypedDbWatch<T> {
    pub fn untyped(self) -> DbWatch {
        self.watch
    }
    pub fn sync(&mut self) -> Result<(), Error> {
        self.as_mut().sync()
    }
    pub fn poll_changed(&mut self, cx: &mut std::task::Context<'_>) -> Poll<Result<(), Error>> {
        self.as_mut().poll_changed(cx)
    }
    pub async fn changed(&mut self) -> Result<(), Error> {
        self.as_mut().changed().await
    }
}
impl<T: HasModel> TypedDbWatch<T> {
    pub fn peek(&mut self) -> Result<T::Model, Error> {
        let peek = self.as_mut().peek()?;
        Ok(<T::Model as ModelExt<T>>::from_value(peek))
    }
    pub fn peek_and_mark_seen(&mut self) -> Result<T::Model, Error> {
        let peek = self.as_mut().peek_and_mark_seen()?;
        Ok(<T::Model as ModelExt<T>>::from_value(peek))
    }
}
impl<T: DeserializeOwned> TypedDbWatch<T> {
    /// Waits until `f` accepts the current value, then yields it
    pub async fn wait_for<F: FnMut(&T) -> bool>(&mut self, mut f: F) -> Result<T, Error> {
        loop {
            let value = imbl_value::from_value(self.as_mut().peek_and_mark_seen()?)?;
            if f(&value) {
                return Ok(value);
            }
            self.changed().await?;
        }
    }
}
impl<T> Unpin for TypedDbWatch<T> {}
impl<T: HasModel> Stream for TypedDbWatch<T> {
    type Item = Result<T::Model, Error>;
    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if let Err(e) = ready!(this.poll_changed(cx)) {
            return Poll::Ready(Some(Err(e)));
        }
        Poll::Ready(Some(Ok(<T::Model as ModelExt<T>>::from_value(
            this.watch.state.clone(),
        ))))
    }
}
