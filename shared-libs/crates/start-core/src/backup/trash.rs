use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use confined_fs::Dir;
use futures::FutureExt;
use futures::future::{BoxFuture, Shared};

use crate::disk::mount::guard::GenericMountGuard;
use crate::prelude::*;
use crate::rpc_continuations::Guid;
use crate::util::io::blocking_fs;
use crate::util::sync::SyncMutex;

/// Deleting a backup is an unlink per encrypted file — hours on a large backup,
/// depending on the target's filesystem — so deletion instead atomically renames
/// the backup into this hidden dir at the target root and a background sweep
/// unlinks the contents. A sweep interrupted by shutdown or an unplugged drive
/// leaves the trash in place; the next sweep of the same target (one runs before
/// any backup to it) picks it up.
pub const TRASH_DIR_NAME: &str = ".startos-trash";

#[cfg(test)]
mod tests;

pub fn trash_dir(backup_root: impl AsRef<Path>) -> PathBuf {
    backup_root.as_ref().join(TRASH_DIR_NAME)
}

pub async fn has_trash(backup_root: impl AsRef<Path>) -> bool {
    let root = backup_root.as_ref().to_owned();
    blocking_fs(move || Dir::open(root)?.try_exists(TRASH_DIR_NAME))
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

type SweepFuture = Shared<BoxFuture<'static, Result<(), Arc<Error>>>>;

lazy_static::lazy_static! {
    static ref SWEEPS: SyncMutex<BTreeMap<(u64, u64), SweepFuture>> =
        SyncMutex::new(BTreeMap::new());
}

/// Unlink everything in the target's trash, then return. A joined sweep that
/// started before the caller's dir landed in the trash may finish without having
/// seen it, so loop until the trash is actually gone. Each sweep holds its own
/// clone of the guard, keeping the target mounted for as long as it runs.
pub async fn sweep_until_clear<G: GenericMountGuard + Clone>(guard: &G) -> Result<(), Error> {
    while has_trash(guard.path()).await {
        ensure_sweep(guard.clone())
            .await?
            .await
            .map_err(|e| Error::new(eyre!("{e}"), e.kind))?;
    }
    Ok(())
}

async fn ensure_sweep<G: GenericMountGuard>(guard: G) -> Result<SweepFuture, Error> {
    let key = crate::util::io::file_identity(guard.path()).await?;
    Ok(SWEEPS.mutate(|sweeps| {
        if let Some(sweep) = sweeps.get(&key) {
            if sweep.peek().is_none() {
                return sweep.clone();
            }
        }
        let sweep = tokio::spawn(sweep(guard))
            .map(|res| {
                res.map_err(|e| Error::new(eyre!("sweep task panicked: {e}"), ErrorKind::Unknown))
                    .and_then(|res| res)
                    .map_err(Arc::new)
            })
            .boxed()
            .shared();
        sweeps.insert(key, sweep.clone());
        sweep
    }))
}

async fn sweep<G: GenericMountGuard>(guard: G) -> Result<(), Error> {
    let root = guard.path().to_owned();
    blocking_fs(move || {
        let root = Dir::open(root)?;
        match root.remove_dir_all(TRASH_DIR_NAME) {
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    || e.raw_os_error() == Some(libc::ENOTEMPTY) => {}
            result => result?,
        }
        let _ = root.remove_dir(crate::disk::LEGACY_BACKUP_DIR_NAME);
        Ok(())
    })
    .await
    .with_ctx(|_| {
        (
            ErrorKind::Filesystem,
            lazy_format!("rm -rf {:?}", trash_dir(guard.path())),
        )
    })
}
