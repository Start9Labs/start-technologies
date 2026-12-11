use std::future::Future;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use imbl_value::{json, Value};
use json_ptr::{JsonPointer, ROOT};
use patch_db::{Catchup, DiffPatch, Error, JsonCatchup, PatchDb, Revision};
use proptest::prelude::*;
use tokio::fs;
use tokio::runtime::Builder;
use tokio::sync::oneshot;

use crate::store::Fault;
use crate::{self as patch_db};

static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn unique_db_path(prefix: &str) -> String {
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("test-{}-{}.db", prefix, id)
}

async fn init_db(db_name: String) -> PatchDb {
    cleanup_db(&db_name).await;
    let db = PatchDb::open(db_name).await.unwrap();
    db.put(
        &JsonPointer::<&'static str>::default(),
        &json!({
            "a": "test1",
            "b": {
                "a": "test2",
                "b": 1,
                "c": null,
            },
        }),
    )
    .await
    .unwrap();
    db
}

async fn cleanup_db(db_name: &str) {
    let path = Path::new(db_name);
    fs::remove_file(path).await.ok();
    fs::remove_file(path.with_extension("bak")).await.ok();
    fs::remove_file(path.with_extension("bak.tmp")).await.ok();
    fs::remove_file(path.with_extension("failed")).await.ok();
}

async fn put_string_into_root(db: &PatchDb, s: String) -> Arc<Revision> {
    db.put(&JsonPointer::<&'static str>::default(), &s)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn basic() {
    let path = unique_db_path("basic");
    let db = init_db(path.clone()).await;
    let ptr: JsonPointer = "/b/b".parse().unwrap();
    let mut get_res: Value = db.get(&ptr).await.unwrap();
    assert_eq!(get_res.as_u64(), Some(1));
    db.put(&ptr, "hello").await.unwrap();
    get_res = db.get(&ptr).await.unwrap();
    assert_eq!(get_res.as_str(), Some("hello"));
    db.close().await;
    cleanup_db(&path).await;
}

#[tokio::test]
async fn catch_up_replays_scoped_revisions_within_its_epoch() {
    let db = PatchDb::in_memory();
    db.put(
        &ROOT,
        &json!({ "public": { "a": 1 }, "private": { "b": 1 } }),
    )
    .await
    .unwrap();
    let public: JsonPointer = "/public".parse().unwrap();
    let private: JsonPointer = "/private/b".parse().unwrap();
    let (epoch, catchup, _) = db.catch_up_and_sub(public.clone(), None).await;
    let Catchup::Dump(dump) = catchup else {
        panic!("expected a dump")
    };
    assert_eq!(dump.id, 1);
    db.put(&private, &2).await.unwrap();
    db.put(&"/public/a".parse::<JsonPointer>().unwrap(), &2)
        .await
        .unwrap();
    db.put(&private, &3).await.unwrap();

    let (_, catchup, _) = db
        .catch_up_and_sub(public.clone(), Some((&epoch, dump.id)))
        .await;
    let Catchup::Replay { id, revisions } = catchup else {
        panic!("expected a replay")
    };
    assert_eq!(id, 4);
    assert_eq!(revisions.iter().map(|rev| rev.id).collect::<Vec<_>>(), [3]);
    let mut value = dump.value;
    json_patch::patch(&mut value, &revisions[0].patch).unwrap();
    assert_eq!(value, json!({ "a": 2 }));

    let (_, catchup, _) = db.catch_up_and_sub(public.clone(), Some((&epoch, 4))).await;
    assert!(matches!(catchup, Catchup::Replay { id: 4, revisions } if revisions.is_empty()));
    let other = PatchDb::in_memory()
        .catch_up_and_sub(ROOT.to_owned(), None)
        .await
        .0;
    assert_ne!(other, epoch);
    for since in [(&*other, 1), (&*epoch, 5)] {
        let (_, catchup, _) = db.catch_up_and_sub(public.clone(), Some(since)).await;
        assert!(matches!(catchup, Catchup::Dump(dump) if dump.id == 4));
    }
}

#[tokio::test]
async fn projected_subscriptions_dump_replay_and_stream_only_their_projection() {
    let db = PatchDb::in_memory();
    db.put(
        &ROOT,
        &json!({ "pkgs": { "x": { "state": 1, "icon": "big" } }, "other": 0 }),
    )
    .await
    .unwrap();
    let pkgs: JsonPointer = "/pkgs".parse().unwrap();
    let projection = patch_db::Projection::new(None, vec![], vec!["/*/icon".parse().unwrap()]);
    let (epoch, catchup, mut sub) = db
        .catch_up_and_sub_projected(pkgs.clone(), projection.clone(), None)
        .await;
    let Catchup::Dump(dump) = catchup else {
        panic!("expected a dump")
    };
    assert_eq!(dump.value, json!({ "x": { "state": 1 } }));
    assert_eq!(
        db.dump_projected(&pkgs, &projection).await.value,
        dump.value
    );
    let (_, _, mut shared) = db
        .catch_up_and_sub_projected(pkgs.clone(), projection.clone(), None)
        .await;

    db.put(&"/pkgs/x/icon".parse::<JsonPointer>().unwrap(), &"bigger")
        .await
        .unwrap();
    db.put(
        &"/pkgs/y".parse::<JsonPointer>().unwrap(),
        &json!({ "state": 2, "icon": "big" }),
    )
    .await
    .unwrap();
    let streamed = sub.recv().await.unwrap();
    assert_eq!(streamed.id, 3);
    assert_eq!(shared.recv().await.unwrap().id, 3);
    let mut value = dump.value.clone();
    json_patch::patch(&mut value, &streamed.patch).unwrap();
    assert_eq!(value, json!({ "x": { "state": 1 }, "y": { "state": 2 } }));

    let (_, catchup, _) = db
        .catch_up_and_sub_projected(pkgs, projection, Some((&epoch, dump.id)))
        .await;
    let Catchup::Replay { id, revisions } = catchup else {
        panic!("expected a replay")
    };
    assert_eq!(id, 3);
    assert_eq!(revisions.iter().map(|rev| rev.id).collect::<Vec<_>>(), [3]);
}

#[tokio::test]
async fn reprojection_sends_what_it_adds_before_later_revisions() {
    use patch_db::{Projection, Update};

    let db = PatchDb::in_memory();
    db.put(
        &ROOT,
        &json!({ "pkgs": { "x": { "state": 1, "icon": "big" } }, "other": 0 }),
    )
    .await
    .unwrap();
    let pkgs: JsonPointer = "/pkgs".parse().unwrap();
    let states = Projection::new(None, vec!["/*/state".parse().unwrap()], vec![]);
    let (_, catchup, mut sub) = db
        .catch_up_and_sub_mutable(pkgs.clone(), states.clone(), None)
        .await;
    let Catchup::Dump(dump) = catchup else {
        panic!("expected a dump")
    };
    let mut replica = dump.value;
    assert_eq!(replica, json!({ "x": { "state": 1 } }));

    db.put(&"/pkgs/x/icon".parse::<JsonPointer>().unwrap(), &"bigger")
        .await
        .unwrap();
    assert!(db.reproject(sub.id, Projection::default()).await);
    db.put(&"/pkgs/x/icon".parse::<JsonPointer>().unwrap(), &"biggest")
        .await
        .unwrap();
    let Update::Extend(extension) = sub.receiver.recv().await.unwrap() else {
        panic!("expected the extension first")
    };
    assert_eq!(extension.id, 2);
    json_patch::patch(&mut replica, &extension.patch).unwrap();
    assert_eq!(replica, json!({ "x": { "state": 1, "icon": "bigger" } }));
    let Update::Revision(revision) = sub.receiver.recv().await.unwrap() else {
        panic!("expected a revision")
    };
    assert_eq!(revision.id, 3);
    json_patch::patch(&mut replica, &revision.patch).unwrap();
    assert_eq!(replica, json!({ "x": { "state": 1, "icon": "biggest" } }));

    assert!(db.reproject(sub.id, states).await);
    let Update::Extend(narrowed) = sub.receiver.recv().await.unwrap() else {
        panic!("expected an acknowledgement")
    };
    assert!(narrowed.patch.is_empty());
    db.put(&"/pkgs/x/icon".parse::<JsonPointer>().unwrap(), &"small")
        .await
        .unwrap();
    db.put(&"/pkgs/x/state".parse::<JsonPointer>().unwrap(), &2)
        .await
        .unwrap();
    let Update::Revision(revision) = sub.receiver.recv().await.unwrap() else {
        panic!("expected a revision")
    };
    assert_eq!(revision.id, 5);

    drop(sub);
    assert!(!db.reproject(0, Projection::default()).await);
}

#[tokio::test]
async fn json_catch_up_replays_within_its_epoch_and_streams_later_revisions() {
    let db = PatchDb::in_memory();
    db.put(&ROOT, &json!({ "index": { "package": {} }, "other": 0 }))
        .await
        .unwrap();
    let index: JsonPointer = "/index".parse().unwrap();
    let capacity = NonZeroUsize::new(8).unwrap();
    let (epoch, catchup, _) = db
        .catch_up_and_sub_json(index.clone(), None, capacity)
        .await
        .unwrap();
    let JsonCatchup::Dump(json) = catchup else {
        panic!("expected a dump")
    };
    let dump: patch_db::Dump = serde_json::from_slice(&json).unwrap();
    db.put(&"/other".parse::<JsonPointer>().unwrap(), &1)
        .await
        .unwrap();
    db.put(&"/index/package/a".parse::<JsonPointer>().unwrap(), &1)
        .await
        .unwrap();

    let (_, catchup, mut sub) = db
        .catch_up_and_sub_json(index.clone(), Some((&epoch, dump.id)), capacity)
        .await
        .unwrap();
    let JsonCatchup::Replay { id, revisions } = catchup else {
        panic!("expected a replay")
    };
    assert_eq!(id, dump.id + 2);
    assert_eq!(revisions.len(), 1);
    assert_eq!(
        revisions[0]
            .patch
            .paths()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        ["/package/a"]
    );
    db.put(&"/index/package/b".parse::<JsonPointer>().unwrap(), &1)
        .await
        .unwrap();
    let next: Revision = serde_json::from_slice(&sub.recv().await.unwrap().unwrap()).unwrap();
    assert_eq!(next.id, id + 1);

    let (_, catchup, _) = db
        .catch_up_and_sub_json(index, Some(("other", dump.id)), capacity)
        .await
        .unwrap();
    assert!(matches!(catchup, JsonCatchup::Dump(_)));
}

#[tokio::test]
async fn catch_up_dumps_once_history_no_longer_reaches_back() {
    let db = PatchDb::in_memory();
    for i in 0..1100 {
        db.put(&ROOT, &i).await.unwrap();
    }
    let (epoch, _, _) = db.catch_up_and_sub(ROOT.to_owned(), None).await;
    let (_, oldest, _) = db
        .catch_up_and_sub(ROOT.to_owned(), Some((&epoch, 76)))
        .await;
    assert!(matches!(oldest, Catchup::Replay { revisions, .. } if revisions.len() == 1024));
    let (_, older, _) = db
        .catch_up_and_sub(ROOT.to_owned(), Some((&epoch, 75)))
        .await;
    assert!(matches!(older, Catchup::Dump(_)));
}

#[test]
fn in_memory_construction_needs_no_runtime() {
    drop(PatchDb::in_memory());
}

#[tokio::test]
async fn in_memory_handles_share_state_and_independent_databases_do_not() {
    let db = PatchDb::in_memory();
    let dump = db.dump(&ROOT).await;
    assert_eq!(dump.id, 0);
    assert_eq!(dump.value, Value::Null);

    let other = PatchDb::in_memory();
    let clone = db.clone();
    let mut sub = clone.subscribe(ROOT.to_owned()).await;
    db.close().await;
    clone.put(&ROOT, &json!({"count": 1})).await.unwrap();
    assert_eq!(clone.get_value(&ROOT).await, json!({"count": 1}));
    assert_eq!(sub.try_recv().unwrap().id, 1);
    assert_eq!(other.sequence().await, 0);
    assert_eq!(other.get_value(&ROOT).await, Value::Null);
    clone.close().await;
    assert!(matches!(
        sub.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
    ));

    let fresh = PatchDb::in_memory();
    assert_eq!(fresh.sequence().await, 0);
    assert_eq!(fresh.get_value(&ROOT).await, Value::Null);
}

#[tokio::test]
async fn in_memory_subscriptions_watches_and_noops() {
    let db = PatchDb::in_memory();
    db.put(&ROOT, &json!({"count": 0, "other": true}))
        .await
        .unwrap();
    let ptr: JsonPointer = "/count".parse().unwrap();
    let (dump, mut sub) = db.dump_and_sub(ptr.clone()).await;
    assert_eq!(dump.id, 1);
    assert_eq!(dump.value, json!(0));
    let mut watch = db.watch(ptr.clone()).await;
    assert_eq!(watch.peek_and_mark_seen().unwrap(), json!(0));

    let revision = db.put(&ptr, &1).await.unwrap().unwrap();
    assert_eq!(revision.id, 2);
    let scoped = sub.try_recv().unwrap();
    assert_eq!(scoped.id, 2);
    let mut scoped_value = dump.value;
    json_patch::patch(&mut scoped_value, &scoped.patch).unwrap();
    assert_eq!(scoped_value, json!(1));
    assert_eq!(watch.peek().unwrap(), json!(1));

    assert!(db.put(&ptr, &1).await.unwrap().is_none());
    assert_eq!(db.sequence().await, 2);
    assert!(matches!(
        sub.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    db.put(&"/other".parse::<JsonPointer>().unwrap(), &false)
        .await
        .unwrap();
    assert!(matches!(
        sub.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(watch.peek().unwrap(), json!(1));
    assert!(db.exists(&ptr).await);
    assert_eq!(db.get::<u64, _, _>(&ptr).await.unwrap(), 1);
    assert_eq!(db.keys(&ROOT).await.len(), 2);
}

#[tokio::test]
async fn in_memory_failed_mutations_preserve_state_and_revision() {
    let db = PatchDb::in_memory();
    let initial = json!({"count": 1});
    db.put(&ROOT, &initial).await.unwrap();
    let mut sub = db.subscribe(ROOT.to_owned()).await;
    let patch: DiffPatch = imbl_value::from_value(json!([
        {"op": "replace", "path": "/count", "value": 2},
        {"op": "remove", "path": "/missing"}
    ]))
    .unwrap();
    assert!(db.apply(patch).await.is_err());

    let failed = db
        .apply_function(|_| Err::<(Value, ()), _>(Error::NodeDoesNotExist(ROOT.to_owned())))
        .await;
    assert!(failed.result.is_err());
    assert!(failed.revision.is_none());
    let panicked = db
        .apply_function(|_| -> Result<(Value, ()), Error> { panic!("mutation panic") })
        .await;
    assert!(matches!(panicked.result, Err(Error::Panic(_))));
    assert!(panicked.revision.is_none());
    assert_eq!(db.sequence().await, 1);
    assert_eq!(db.get_value(&ROOT).await, initial);
    assert!(matches!(
        sub.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn in_memory_function_mutations() {
    let db = PatchDb::in_memory();
    let applied = db
        .apply_function(|_| Ok::<_, Error>((json!({"count": 1}), "applied")))
        .await;
    assert_eq!(applied.result.unwrap(), (json!({"count": 1}), "applied"));
    assert_eq!(applied.revision.unwrap().id, 1);
    let (value, result) = db
        .run_idempotent(|value| async move {
            assert_eq!(value, json!({"count": 1}));
            Ok::<_, Error>((json!({"count": 2}), "updated"))
        })
        .await
        .unwrap();
    assert_eq!(value, json!({"count": 2}));
    assert_eq!(result, "updated");
    assert_eq!(db.sequence().await, 2);
    assert_eq!(db.get_value(&ROOT).await, value);
}

async fn write_past_compaction_boundary(db: &PatchDb) {
    for revision in 1..=4097u64 {
        assert_eq!(
            db.put(&ROOT, &revision).await.unwrap().unwrap().id,
            revision
        );
    }
    assert_eq!(db.sequence().await, 4097);
    assert_eq!(db.get_value(&ROOT).await, json!(4097));
}

#[tokio::test]
async fn in_memory_writes_past_compaction_boundary() {
    write_past_compaction_boundary(&PatchDb::in_memory()).await;
}

#[tokio::test]
async fn file_storage_reopens_after_compaction() {
    let path = unique_db_path("compaction");
    cleanup_db(&path).await;
    let db = PatchDb::open(&path).await.unwrap();
    write_past_compaction_boundary(&db).await;
    assert!(matches!(
        PatchDb::open(&path).await,
        Err(Error::FDLock(fd_lock_rs::Error::WouldBlock))
    ));
    db.close().await;
    let reopened = PatchDb::open(&path).await.unwrap();
    assert_eq!(reopened.sequence().await, 4097);
    assert_eq!(reopened.get_value(&ROOT).await, json!(4097));
    assert_eq!(reopened.put(&ROOT, &4098).await.unwrap().unwrap().id, 4098);
    reopened.close().await;
    cleanup_db(&path).await;
}

async fn inject(db: &PatchDb, faults: impl IntoIterator<Item = Fault>) {
    db.store.write().await.inject_faults(faults);
}

async fn assert_reopens_at(path: &str, revision: u64) -> PatchDb {
    let db = PatchDb::open(path).await.unwrap();
    assert_eq!(db.sequence().await, revision);
    assert_eq!(db.get_value(&ROOT).await, json!(revision));
    db
}

async fn open_before_compaction(path: &str) -> PatchDb {
    cleanup_db(path).await;
    let db = PatchDb::open(path).await.unwrap();
    for revision in 1..4096u64 {
        db.put(&ROOT, &revision).await.unwrap();
    }
    db
}

#[tokio::test]
async fn failed_compaction_keeps_the_triggering_and_later_writes() {
    let path = unique_db_path("failed-compaction");
    let db = open_before_compaction(&path).await;
    let mut sub = db.subscribe(ROOT.to_owned()).await;
    inject(&db, [Fault::SnapshotRename]).await;
    assert_eq!(db.put(&ROOT, &4096).await.unwrap().unwrap().id, 4096);
    assert_eq!(sub.try_recv().unwrap().id, 4096);
    assert_eq!(db.put(&ROOT, &4097).await.unwrap().unwrap().id, 4097);
    assert_eq!(sub.try_recv().unwrap().id, 4097);
    db.close().await;
    assert_reopens_at(&path, 4097).await.close().await;
    cleanup_db(&path).await;
}

#[tokio::test]
async fn unsynced_replacement_blocks_appends_until_repaired() {
    let path = unique_db_path("unsynced-replacement");
    let db = open_before_compaction(&path).await;
    let mut sub = db.subscribe(ROOT.to_owned()).await;
    inject(&db, [Fault::DirectorySync, Fault::DirectorySync]).await;
    assert_eq!(db.put(&ROOT, &4096).await.unwrap().unwrap().id, 4096);
    assert_eq!(sub.try_recv().unwrap().id, 4096);
    assert!(db.put(&ROOT, &4097).await.is_err());
    assert!(sub.try_recv().is_err());
    assert_eq!(db.sequence().await, 4096);
    assert_eq!(db.get_value(&ROOT).await, json!(4096));
    assert_eq!(db.put(&ROOT, &4097).await.unwrap().unwrap().id, 4097);
    db.close().await;
    assert_reopens_at(&path, 4097).await.close().await;
    cleanup_db(&path).await;
}

#[tokio::test]
async fn cancelled_waiter_does_not_undo_a_durable_write() {
    let path = unique_db_path("cancelled-write");
    let db = open_before_compaction(&path).await;
    let mut sub = db.subscribe(ROOT.to_owned()).await;
    let (started, compaction_started) = oneshot::channel();
    let (resume, paused) = oneshot::channel();
    db.store.write().await.pause_compaction((started, paused));
    let write_db = db.clone();
    let write = tokio::spawn(async move { write_db.put(&ROOT, &4096).await });
    compaction_started.await.unwrap();
    write.abort();
    assert!(write.await.unwrap_err().is_cancelled());
    resume.send(()).unwrap();
    assert_eq!(db.get_value(&ROOT).await, json!(4096));
    assert_eq!(sub.try_recv().unwrap().id, 4096);
    db.close().await;
    assert_reopens_at(&path, 4096).await.close().await;
    cleanup_db(&path).await;
}

#[tokio::test]
async fn legacy_backup_is_recovered_before_later_appends() {
    let path = unique_db_path("legacy-backup");
    cleanup_db(&path).await;
    let db = PatchDb::open(&path).await.unwrap();
    db.put(&ROOT, &1).await.unwrap();
    db.close().await;
    let bak = Path::new(&path).with_extension("bak");
    fs::rename(&path, &bak).await.unwrap();
    fs::write(&path, b"incomplete main file").await.unwrap();

    let db = assert_reopens_at(&path, 1).await;
    assert!(!fs::try_exists(&bak).await.unwrap());
    assert_eq!(db.put(&ROOT, &2).await.unwrap().unwrap().id, 2);
    db.close().await;
    assert_reopens_at(&path, 2).await.close().await;
    cleanup_db(&path).await;
}

#[tokio::test]
async fn failed_append_does_not_commit() {
    for faults in [
        vec![Fault::AppendSync],
        vec![Fault::AppendSync, Fault::Truncate],
        vec![Fault::AppendSync, Fault::TruncateSync],
    ] {
        let path = unique_db_path("failed-append");
        cleanup_db(&path).await;
        let db = PatchDb::open(&path).await.unwrap();
        db.put(&ROOT, &1).await.unwrap();
        let mut sub = db.subscribe(ROOT.to_owned()).await;
        inject(&db, faults).await;
        assert!(db.put(&ROOT, &2).await.is_err());
        assert!(sub.try_recv().is_err());
        assert_eq!(db.sequence().await, 1);
        assert_eq!(db.get_value(&ROOT).await, json!(1));
        db.close().await;

        let db = assert_reopens_at(&path, 1).await;
        assert_eq!(db.put(&ROOT, &2).await.unwrap().unwrap().id, 2);
        db.close().await;
        assert_reopens_at(&path, 2).await.close().await;
        cleanup_db(&path).await;
    }
}

#[test]
fn failed_append_without_confirmed_rollback_stops_without_result() {
    const CHILD_DB: &str = "PATCH_DB_TEST_FAILED_ROLLBACK";
    if let Some(path) = std::env::var_os(CHILD_DB) {
        run_future("failed-rollback", async {
            let db = PatchDb::open(Path::new(&path)).await.unwrap();
            db.put(&ROOT, &1).await.unwrap();
            inject(
                &db,
                [Fault::AppendSync, Fault::Truncate, Fault::DirectorySync],
            )
            .await;
            let _ = db.put(&ROOT, &2).await;
        });
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let module = module_path!().split_once("::").unwrap().1;
    let test = format!("{module}::failed_append_without_confirmed_rollback_stops_without_result");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture"])
        .env(CHILD_DB, dir.path().join("failed.db"))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("cannot confirm rollback"), "{stderr}");
}

#[tokio::test]
async fn store_file_is_private() {
    use std::os::unix::fs::PermissionsExt;

    let path = unique_db_path("private");
    cleanup_db(&path).await;
    let db = PatchDb::open(&path).await.unwrap();
    write_past_compaction_boundary(&db).await;
    let mode = fs::metadata(&path).await.unwrap().permissions().mode();
    db.close().await;
    cleanup_db(&path).await;
    assert_eq!(mode & 0o777, 0o600);
}

fn run_future<S: Into<String>, Fut: Future<Output = ()>>(name: S, fut: Fut) {
    Builder::new_multi_thread()
        .thread_name(name)
        .build()
        .unwrap()
        .block_on(fut)
}

proptest! {
    #[test]
    fn doesnt_crash(s in "\\PC*") {
        run_future("test-doesnt-crash", async {
            let path = unique_db_path("proptest");
            let db = init_db(path.clone()).await;
            put_string_into_root(&db, s).await;
            db.close().await;
            cleanup_db(&path).await;
        });
    }
}
