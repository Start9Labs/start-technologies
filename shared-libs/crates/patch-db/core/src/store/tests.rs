use super::*;
use crate::test::{cleanup_db, unique_db_path};

#[tokio::test]
async fn committed_compaction_survives_a_failed_primary_refresh() {
    let path = unique_db_path("compaction-refresh-error");
    cleanup_db(&path).await;
    let mut initial = serde_cbor::to_vec(&4095u64).unwrap();
    initial.extend(serde_cbor::to_vec(&0u64).unwrap());
    tokio::fs::write(&path, initial).await.unwrap();
    let mut store = Store::open(&path).await.unwrap();
    reopen_primary(&mut store, || std::fs::File::open(&path).unwrap());
    let mut live = store.subscribe(ROOT.to_owned());
    let epoch = store.broadcast.epoch().clone();
    let mut saved = store.dump(&ROOT);

    assert!(matches!(store.put(&ROOT, &1u64).await, Err(Error::IO(_))));
    let current = store.dump(&ROOT);
    assert_eq!(current.id, saved.id + 1);
    assert_eq!(current.value, imbl_value::json!(1));
    let (_, catchup) = store.catch_up(
        &ROOT.to_owned(),
        &Projection::default(),
        Some((&epoch, saved.id)),
    );
    let Catchup::Replay { id, revisions } = catchup else {
        panic!("expected replay of the committed revision");
    };
    assert_eq!(id, current.id);
    for revision in revisions {
        json_patch::patch(&mut saved.value, &revision.patch).unwrap();
    }
    assert_eq!(saved.value, current.value);
    assert_eq!(live.try_recv().unwrap().id, current.id);

    reopen_primary(&mut store, || {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap()
    });
    store.put(&ROOT, &2u64).await.unwrap();
    assert_reopens_at_tip(store, &path).await;
}

#[tokio::test]
async fn next_write_replaces_a_backup_that_could_not_be_removed() {
    let path = unique_db_path("compaction-retirement-error");
    cleanup_db(&path).await;
    let mut store = Store::open(&path).await.unwrap();
    let backup = Path::new(&path).with_extension("bak");
    tokio::fs::copy(&path, &backup).await.unwrap();
    let dump = store.dump(&ROOT);
    let storage = store.storage.as_mut().unwrap();
    storage.append_cursor = None;
    storage
        .refresh_primary(
            &serde_cbor::to_vec(&dump.id).unwrap(),
            &serde_cbor::to_vec(&dump.value).unwrap(),
            std::future::ready(Err(std::io::ErrorKind::PermissionDenied.into())),
        )
        .await
        .unwrap();
    assert!(backup.exists());

    store.put(&ROOT, &1u64).await.unwrap();
    assert_reopens_at_tip(store, &path).await;
}

async fn assert_reopens_at_tip(store: Store, path: &str) {
    let expected = store.dump(&ROOT);
    drop(store);
    let reopened = Store::open(path).await.unwrap();
    let restored = reopened.dump(&ROOT);
    assert_eq!((restored.id, restored.value), (expected.id, expected.value));

    drop(reopened);
    cleanup_db(path).await;
}

/// Replaces the primary file handle, releasing the old handle's lock first.
fn reopen_primary(store: &mut Store, open: impl FnOnce() -> std::fs::File) {
    let FileStorage {
        path,
        file,
        append_cursor,
        _lock,
    } = store.storage.take().unwrap();
    drop(file);
    let file = FdLock::lock(open(), fd_lock_rs::LockType::Exclusive, false)
        .unwrap()
        .map(File::from_std);
    store.storage = Some(FileStorage {
        path,
        file,
        append_cursor,
        _lock,
    });
}
