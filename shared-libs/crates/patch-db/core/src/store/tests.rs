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
            &serde_cbor::to_vec(&FORMAT_2).unwrap(),
            &serde_cbor::to_vec(&Header {
                lineage: store.lineage,
                id: dump.id,
                value: &dump.value,
            })
            .unwrap(),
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

fn format_1(revision: u64, value: &Value, patches: &[DiffPatch]) -> Vec<u8> {
    let mut file = serde_cbor::to_vec(&revision).unwrap();
    file.extend(serde_cbor::to_vec(value).unwrap());
    for patch in patches {
        file.extend(serde_cbor::to_vec(patch).unwrap());
    }
    file
}

#[test]
fn a_log_read_error_is_not_a_recoverable_tail() {
    struct UnreadableTail;
    impl Read for UnreadableTail {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("log read failed"))
        }
    }

    let mut file = serde_cbor::to_vec(&FORMAT_2).unwrap();
    file.extend(
        serde_cbor::to_vec(&Header {
            lineage: Lineage::new(),
            id: 7,
            value: imbl_value::json!(1),
        })
        .unwrap(),
    );
    file.extend(serde_cbor::to_vec(&diff(&imbl_value::json!(1), &imbl_value::json!(2))).unwrap());
    let prefix = &file[..file.len() - 1];
    assert!(matches!(
        Loaded::read(prefix.chain(UnreadableTail), Path::new("unused.db"), false),
        Err(Error::CBOR(error)) if error.is_io()
    ));
}

async fn starts_with_format_2(path: &str) -> bool {
    let file = tokio::fs::read(path).await.unwrap();
    file.starts_with(&serde_cbor::to_vec(&FORMAT_2).unwrap())
}

#[tokio::test]
async fn format_2_files_reopen_with_their_lineage_base_and_log() {
    let path = unique_db_path("format-2-reopen");
    cleanup_db(&path).await;
    let db = crate::PatchDb::open(&path).await.unwrap();
    db.put(&ROOT, &imbl_value::json!({ "list": [1, 2, 3] }))
        .await
        .unwrap();
    let lineage = db.lineage().await;
    let (base, _, _) = db.window_and_sub().await.unwrap();
    for list in [imbl_value::json!([1]), imbl_value::json!([1, 4])] {
        db.put(&"/list".parse::<JsonPointer>().unwrap(), &list)
            .await
            .unwrap();
    }
    let tip = db.dump(&ROOT).await;
    drop(db);

    for _ in 0..2 {
        let db = crate::PatchDb::open(&path).await.unwrap();
        assert!(starts_with_format_2(&path).await);
        assert_eq!(db.lineage().await, lineage);
        let (reopened, revisions, _) = db.window_and_sub().await.unwrap();
        assert_eq!((reopened.id, &reopened.value), (base.id, &base.value));
        assert_eq!(
            revisions.iter().map(|rev| rev.id).collect::<Vec<_>>(),
            [base.id + 1, base.id + 2, base.id + 3]
        );
        let mut value = reopened.value;
        for revision in revisions {
            json_patch::patch(&mut value, &revision.patch).unwrap();
        }
        assert_eq!((db.sequence().await, value), (tip.id, tip.value.clone()));
    }
    cleanup_db(&path).await;
}

#[tokio::test]
async fn format_1_files_convert_under_a_new_lineage() {
    let path = unique_db_path("format-1-convert");
    cleanup_db(&path).await;
    let patch = diff(
        &imbl_value::json!({ "n": 1 }),
        &imbl_value::json!({ "n": 2 }),
    );
    tokio::fs::write(&path, format_1(7, &imbl_value::json!({ "n": 1 }), &[patch]))
        .await
        .unwrap();
    let db = crate::PatchDb::open(&path).await.unwrap();
    assert!(starts_with_format_2(&path).await);
    assert_eq!(db.sequence().await, 8);
    assert_eq!(db.dump(&ROOT).await.value, imbl_value::json!({ "n": 2 }));
    assert_eq!(db.window().await, (8, 8));
    let lineage = db.lineage().await;
    drop(db);
    assert_eq!(
        crate::PatchDb::open(&path).await.unwrap().lineage().await,
        lineage
    );
    cleanup_db(&path).await;
}

#[tokio::test]
async fn format_1_readers_fail_on_a_format_2_file_before_its_snapshot() {
    let path = unique_db_path("format-1-reader");
    cleanup_db(&path).await;
    let db = crate::PatchDb::open(&path).await.unwrap();
    db.put(&ROOT, &imbl_value::json!({ "n": 1 })).await.unwrap();
    drop(db);
    let file = tokio::fs::read(&path).await.unwrap();
    let mut stream = serde_cbor::StreamDeserializer::new(serde_cbor::de::SliceRead::new(&file));
    let revision: u64 = stream.next().unwrap().unwrap();
    assert!(revision >= FIRST_FORMAT_TAG);
    let mut snapshot = stream.change_output_type::<Value>();
    assert!(snapshot.next().unwrap().is_err());
    cleanup_db(&path).await;
}

#[tokio::test]
async fn unknown_header_fields_are_ignored() {
    #[derive(serde::Serialize)]
    struct Future<'a> {
        lineage: &'a Lineage,
        id: u64,
        value: Value,
        compression: &'a str,
    }
    let path = unique_db_path("format-2-future-field");
    cleanup_db(&path).await;
    let lineage = Lineage::new();
    let mut file = serde_cbor::to_vec(&FORMAT_2).unwrap();
    file.extend(
        serde_cbor::to_vec(&Future {
            lineage: &lineage,
            id: 3,
            value: imbl_value::json!({ "n": 1 }),
            compression: "none",
        })
        .unwrap(),
    );
    tokio::fs::write(&path, file).await.unwrap();
    let db = crate::PatchDb::open(&path).await.unwrap();
    assert_eq!(db.lineage().await, lineage);
    assert_eq!(db.sequence().await, 3);
    cleanup_db(&path).await;
}

#[tokio::test]
async fn recovery_starts_a_new_lineage() {
    let path = unique_db_path("format-2-recovery");
    for damage in ["tail", "backup", "patch"] {
        cleanup_db(&path).await;
        let db = crate::PatchDb::open(&path).await.unwrap();
        db.put(&ROOT, &imbl_value::json!({ "n": 1 })).await.unwrap();
        db.put(&ROOT, &imbl_value::json!({ "n": 2 })).await.unwrap();
        let lineage = db.lineage().await;
        drop(db);
        match damage {
            "tail" => {
                let mut file = tokio::fs::read(&path).await.unwrap();
                file.extend([0xa1, 0x61]);
                tokio::fs::write(&path, file).await.unwrap();
            }
            "backup" => {
                tokio::fs::copy(&path, Path::new(&path).with_extension("bak"))
                    .await
                    .unwrap();
            }
            _ => {
                let mut file = tokio::fs::read(&path).await.unwrap();
                file.extend(
                    serde_cbor::to_vec(&diff(
                        &imbl_value::json!({ "missing": { "n": 1 } }),
                        &imbl_value::json!({ "missing": { "n": 2 } }),
                    ))
                    .unwrap(),
                );
                tokio::fs::write(&path, file).await.unwrap();
            }
        }
        let db = crate::PatchDb::open(&path).await.unwrap();
        let recovered = db.lineage().await;
        assert_ne!(recovered, lineage, "{damage}");
        let (floor, revision) = db.window().await;
        assert_eq!(floor, revision, "{damage}");
        assert_eq!(
            db.dump(&ROOT).await.value["n"],
            imbl_value::json!(2),
            "{damage}"
        );
        drop(db);
        assert_eq!(
            crate::PatchDb::open(&path).await.unwrap().lineage().await,
            recovered,
            "{damage}"
        );
    }
    cleanup_db(&path).await;
    let _ = tokio::fs::remove_file(Path::new(&path).with_extension("failed")).await;
}
