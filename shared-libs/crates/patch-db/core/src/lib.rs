use std::io::Error as IOError;
use std::sync::Arc;

use json_ptr::JsonPointer;
use thiserror::Error;

mod model;
mod patch;
mod projection;
mod store;
mod subscriber;

#[cfg(test)]
mod test;

pub use imbl_value as value;
pub use imbl_value::Value;
pub use json_patch;
pub use json_ptr;
pub use model::{DestructureMut, HasModel, Model, ModelExt, Pointer};
pub use patch::{diff, Catchup, DiffPatch, Dump, Revision};
pub use patch_db_macro::HasModel;
pub use projection::{shifted_arrays, Projection, Reach, Selector};
pub use store::{Lineage, MutateResult, PatchDb, Store, TypedPatchDb};
pub use subscriber::{
    DbWatch, JsonReplay, JsonSubscriber, ProjectedSubscriber, Subscriber, TypedDbWatch, Update,
};
use tokio::sync::TryLockError;

#[derive(Error, Debug)]
pub enum Error {
    #[error("IO Error: {0}")]
    IO(#[from] IOError),
    #[error("JSON (De)Serialization Error: {0}")]
    JSON(#[from] imbl_value::Error),
    #[error("JSON Encoding Error: {0}")]
    JSONEncoding(#[from] Arc<serde_json::Error>),
    #[error("CBOR (De)Serialization Error: {0}")]
    CBOR(#[from] serde_cbor::Error),
    #[error("Index Error: {0:?}")]
    Pointer(#[from] json_ptr::IndexError),
    #[error("Patch Error: {0}")]
    Patch(#[from] json_patch::PatchError),
    #[error("Join Error: {0}")]
    Join(#[from] tokio::task::JoinError),
    #[error("FD Lock Error: {0}")]
    FDLock(#[from] fd_lock_rs::Error),
    #[error("Database Cache Corrupted: {0}")]
    CacheCorrupted(Arc<Error>),
    #[error("Subscriber Error: {0:?}")]
    Subscriber(#[from] tokio::sync::mpsc::error::TryRecvError),
    #[error("Node Does Not Exist: {0}")]
    NodeDoesNotExist(JsonPointer),
    #[error("Provided Function Panicked! {0}")]
    Panic(String),
    #[error("Would Block")]
    WouldBlock(#[from] TryLockError),
    #[error("Revision {id} does not follow revision {current}")]
    RevisionOrder { id: u64, current: u64 },
    #[error("A persisted store numbers its own revisions")]
    PersistedRevision,
    #[error("Unsupported database file format {0:#x}")]
    UnsupportedFormat(u64),
}
