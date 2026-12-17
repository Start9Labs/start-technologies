use super::*;
use crate::test::{cleanup_db, unique_db_path};

#[tokio::test]
async fn committed_compaction_is_replayed_when_refreshing_the_primary_fails() {
    let path = unique_db_path("compaction-refresh-error");
    cleanup_db(&path).await;
    let mut initial = serde_cbor::to_vec(&4095u64).unwrap();
    initial.extend(serde_cbor::to_vec(&0u64).unwrap());
    tokio::fs::write(&path, initial).await.unwrap();
    let mut store = Store::open(&path).await.unwrap();
    let FileStorage {
        path: db_path,
        file,
        file_cursor,
        _lock,
    } = store.storage.take().unwrap();
    drop(file);
    let read_only = FdLock::lock(
        std::fs::File::open(&db_path).unwrap(),
        fd_lock_rs::LockType::Exclusive,
        false,
    )
    .unwrap()
    .map(File::from_std);
    store.storage = Some(FileStorage {
        path: db_path,
        file: read_only,
        file_cursor,
        _lock,
    });
    let mut live = store.subscribe(ROOT.to_owned());
    let epoch = store.broadcast.epoch().clone();
    let mut saved = store.dump(&ROOT);

    assert!(matches!(store.put(&ROOT, &1u64).await, Err(Error::IO(_))));
    let current = store.dump(&ROOT);
    assert_eq!(current.id, saved.id + 1);
    assert_eq!(current.value, imbl_value::json!(1));
    let (_, catchup) = store.catch_up(&ROOT, &Projection::default(), Some((&epoch, saved.id)));
    let Catchup::Replay { id, revisions } = catchup else {
        panic!("expected replay of the committed revision");
    };
    assert_eq!(id, current.id);
    for revision in revisions {
        json_patch::patch(&mut saved.value, &revision.patch).unwrap();
    }
    assert_eq!(saved.value, current.value);
    assert_eq!(live.try_recv().unwrap().id, current.id);

    drop(store);
    cleanup_db(&path).await;
}
