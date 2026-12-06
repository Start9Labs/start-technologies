use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use confined_fs::Dir;
use futures::FutureExt;
use futures::future::{BoxFuture, Shared, WeakShared};
use tokio_util::sync::CancellationToken;

use crate::disk::mount::guard::GenericMountGuard;
use crate::prelude::*;
use crate::rpc_continuations::Guid;
use crate::util::io::{blocking_fs, blocking_fs_at};
use crate::util::sync::SyncMutex;

/// Holds discarded backups until a sweep reclaims their space.
pub const TRASH_DIR_NAME: &str = ".startos-trash";

#[cfg(test)]
mod tests;

pub fn trash_dir(backup_root: impl AsRef<Path>) -> PathBuf {
    backup_root.as_ref().join(TRASH_DIR_NAME)
}

pub async fn has_trash(backup_root: impl AsRef<Path>) -> bool {
    blocking_fs_at(backup_root.as_ref(), |root| root.try_exists(TRASH_DIR_NAME))
        .await
        .unwrap_or(false)
}

/// Atomically moves an entry beneath the target root into its trash for
/// background deletion.
pub async fn move_to_trash(root: &Dir, rel: impl AsRef<Path>) -> Result<(), Error> {
    let root = root.try_clone()?;
    let rel = rel.as_ref().to_owned();
    blocking_fs(move || {
        match root.create_dir(TRASH_DIR_NAME) {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            result => result?,
        }
        root.rename(&rel, Path::new(TRASH_DIR_NAME).join(Guid::new().as_ref()))
    })
    .await
}

type SweepFuture = BoxFuture<'static, Result<(), Arc<Error>>>;

lazy_static::lazy_static! {
    static ref SWEEPS: SyncMutex<BTreeMap<(u64, u64), WeakShared<SweepFuture>>> =
        SyncMutex::new(BTreeMap::new());
}

/// Unlinks all trash on the target, including entries added during a sweep.
pub async fn sweep_until_clear<G: GenericMountGuard + Clone>(guard: &G) -> Result<(), Error> {
    while has_trash(guard.path()).await {
        ensure_sweep(guard.clone())
            .await?
            .await
            .map_err(|e| Error::new(eyre!("{e}"), e.kind))?;
    }
    Ok(())
}

async fn ensure_sweep<G: GenericMountGuard>(guard: G) -> Result<Shared<SweepFuture>, Error> {
    let key = crate::util::io::file_identity(guard.path()).await?;
    Ok(SWEEPS.mutate(|sweeps| {
        sweeps.retain(|_, sweep| sweep.upgrade().is_some());
        if let Some(sweep) = sweeps.get(&key).and_then(WeakShared::upgrade) {
            if sweep.peek().is_none() {
                return sweep;
            }
        }
        let sweep = sweep(guard)
            .map(|res| res.map_err(Arc::new))
            .boxed()
            .shared();
        sweeps.insert(key, sweep.downgrade().unwrap());
        sweep
    }))
}

/// Losing the last waiter stops traversal; teardown still joins in-flight I/O.
async fn sweep<G: GenericMountGuard>(guard: G) -> Result<(), Error> {
    let trash = trash_dir(guard.path());
    let cancelled = CancellationToken::new();
    let _cancel_on_drop = cancelled.clone().drop_guard();
    blocking_fs_at(guard.path(), move |root| {
        let result = root.remove_dir_all_checked(TRASH_DIR_NAME, || {
            if cancelled.is_cancelled() {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            Ok(())
        });
        match result {
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    || e.raw_os_error() == Some(libc::ENOTEMPTY) => {}
            result => result?,
        }
        if !cancelled.is_cancelled() {
            let _ = root.remove_dir(crate::disk::LEGACY_BACKUP_DIR_NAME);
        }
        Ok(())
    })
    .await
    .with_ctx(|_| (ErrorKind::Filesystem, lazy_format!("rm -rf {trash:?}")))
}
