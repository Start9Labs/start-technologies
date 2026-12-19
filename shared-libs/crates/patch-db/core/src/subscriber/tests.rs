use std::num::NonZeroUsize;

use imbl_value::json;
use json_ptr::ROOT;

use crate::{Dump, PatchDb};

#[test]
fn idle_subscriptions_reclaim_dropped_listeners_without_a_revision() {
    let mut broadcast = super::Broadcast::new();
    for i in 0..100 {
        drop(broadcast.subscribe(format!("/dropped/{i}").parse().unwrap()));
    }
    let _live = broadcast.subscribe(ROOT.to_owned());
    assert_eq!(broadcast.listeners.len(), 1);
    assert_eq!(
        broadcast.listeners[&(ROOT.to_owned(), crate::Projection::default())]
            .unbounded
            .len(),
        1
    );

    let capacity = NonZeroUsize::new(1).unwrap();
    for _ in 0..100 {
        drop(broadcast.subscribe_json_revisions(ROOT.to_owned(), capacity));
    }
    let _live_json = broadcast.subscribe_json_revisions(ROOT.to_owned(), capacity);
    let listeners = &broadcast.listeners[&(ROOT.to_owned(), crate::Projection::default())];
    assert_eq!(listeners.unbounded.len(), 1);
    assert_eq!(listeners.json.len(), 1);
    assert_eq!(listeners.json[&capacity].receiver_count(), 1);
}

#[test]
fn idle_mutable_subscriptions_reclaim_senders_and_old_projection_entries() {
    let mut broadcast = super::Broadcast::new();
    for i in 0..100 {
        let projection =
            crate::Projection::new(None, vec![format!("/value{i}").parse().unwrap()], vec![]);
        drop(broadcast.subscribe_mutable(ROOT.to_owned(), projection));
    }
    let mut live = broadcast.subscribe_mutable(ROOT.to_owned(), crate::Projection::default());
    assert_eq!(broadcast.listeners.len(), 1);
    assert_eq!(broadcast.projected.len(), 1);
    for i in 0..100 {
        let projection =
            crate::Projection::new(None, vec![format!("/next{i}").parse().unwrap()], vec![]);
        assert!(broadcast.reproject(live.id, projection, &json!({}), 0));
        assert!(live.receiver.try_recv().is_ok());
        assert_eq!(broadcast.listeners.len(), 1);
        assert_eq!(broadcast.projected.len(), 1);
    }
    drop(live);
    for _ in 0..100 {
        drop(broadcast.subscribe_mutable(ROOT.to_owned(), crate::Projection::default()));
    }
    let _live = broadcast.subscribe_mutable(ROOT.to_owned(), crate::Projection::default());
    assert_eq!(broadcast.listeners.len(), 1);
    assert_eq!(
        broadcast.listeners.values().next().unwrap().projected.len(),
        1
    );
    assert_eq!(broadcast.projected.len(), 1);
}

#[tokio::test]
async fn json_subscribers_share_dumps_and_scoped_revisions_across_capacities() {
    let db = PatchDb::in_memory();
    db.put(&ROOT, &json!({ "visible": 1, "secret": 7 }))
        .await
        .unwrap();
    let pointer: json_ptr::JsonPointer = "/visible".parse().unwrap();
    let (first_dump, mut first) = db
        .dump_and_sub_json(pointer.clone(), NonZeroUsize::new(1).unwrap())
        .await;
    let (second_dump, mut second) = db
        .dump_and_sub_json(pointer.clone(), NonZeroUsize::new(2).unwrap())
        .await;
    for dump in [&first_dump, &second_dump] {
        assert_eq!((dump.id, &dump.value), (1, &json!(1)));
    }
    let (_, mut raw) = db.dump_and_sub(pointer.clone()).await;

    db.put(&pointer, &2).await.unwrap();
    let first_json = first.recv().await.unwrap().unwrap().shared_json();
    let second_json = second.recv().await.unwrap().unwrap().shared_json();
    assert!(std::sync::Arc::ptr_eq(&first_json, &second_json));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(first_json.get()).unwrap(),
        serde_json::json!({
            "id": 2, "patch": [{ "op": "replace", "path": "", "value": 2 }]
        })
    );
    assert_eq!(
        first_json.get(),
        serde_json::to_string(&raw.recv().await.unwrap()).unwrap()
    );

    db.put(&"/secret".parse::<json_ptr::JsonPointer>().unwrap(), &8)
        .await
        .unwrap();
    assert!(futures::poll!(std::pin::pin!(first.recv())).is_pending());
    assert!(futures::poll!(std::pin::pin!(second.recv())).is_pending());
    let (dump, _) = db
        .dump_and_sub_json(pointer, NonZeroUsize::new(1).unwrap())
        .await;
    assert_eq!(dump.id, 3);
    assert_eq!(dump.value, json!(2));
}

#[tokio::test]
async fn json_dumps_of_one_revision_share_one_encoding() {
    let db = PatchDb::in_memory();
    db.put(&ROOT, &json!({ "index": { "name": "registry" } }))
        .await
        .unwrap();
    let index: json_ptr::JsonPointer = "/index".parse().unwrap();
    let capacity = NonZeroUsize::new(1).unwrap();
    let (first, _) = db.dump_and_sub_json(index.clone(), capacity).await;
    let (second, _) = db.dump_and_sub_json(index.clone(), capacity).await;
    let json = first.value.shared_json();
    assert!(std::sync::Arc::ptr_eq(&json, &second.value.shared_json()));

    db.put(
        &"/index/name".parse::<json_ptr::JsonPointer>().unwrap(),
        &"renamed",
    )
    .await
    .unwrap();
    let (third, _) = db.dump_and_sub_json(index, capacity).await;
    assert_eq!(third.value.shared_json().get(), r#"{"name":"renamed"}"#);
    assert_eq!(json.get(), r#"{"name":"registry"}"#);
}

#[tokio::test]
async fn a_lagging_json_subscriber_closes_and_recovers_only_from_a_fresh_dump() {
    let db = PatchDb::in_memory();
    db.put(&ROOT, &0).await.unwrap();
    let capacity = NonZeroUsize::new(1).unwrap();
    let (initial, mut slow) = db.dump_and_sub_json(ROOT.to_owned(), capacity).await;
    let (_, mut fast) = db.dump_and_sub_json(ROOT.to_owned(), capacity).await;
    assert_eq!(initial.value, json!(0));
    for value in 1..=2 {
        db.put(&ROOT, &value).await.unwrap();
        let revision: crate::Revision =
            imbl_value::from_value(fast.recv().await.unwrap().unwrap()).unwrap();
        assert_eq!(revision.id, value + 1);
    }
    assert!(slow.recv().await.unwrap().is_none());
    let (dump, mut reconnected) = db.dump_and_sub_json(ROOT.to_owned(), capacity).await;
    assert_eq!(dump.id, 3);
    assert_eq!(dump.value, json!(2));
    db.put(&ROOT, &3).await.unwrap();
    assert!(slow.recv().await.unwrap().is_none());
    let next = reconnected.recv().await.unwrap().unwrap().shared_json();
    let shared = fast.recv().await.unwrap().unwrap().shared_json();
    assert!(std::sync::Arc::ptr_eq(&next, &shared));
}

#[tokio::test]
async fn json_dump_and_subscription_cover_changes_before_the_dump_is_read() {
    let db = PatchDb::in_memory();
    db.put(&ROOT, &json!({ "count": 0 })).await.unwrap();
    let (mut dump, mut revisions) = db
        .dump_and_sub_json(ROOT.to_owned(), NonZeroUsize::new(4).unwrap())
        .await;
    db.put(&"/count".parse::<json_ptr::JsonPointer>().unwrap(), &1)
        .await
        .unwrap();
    assert_eq!(dump.value["count"], json!(0));
    let revision: crate::Revision =
        imbl_value::from_value(revisions.recv().await.unwrap().unwrap()).unwrap();
    assert_eq!(revision.id, dump.id + 1);
    crate::json_patch::patch(&mut dump.value, &revision.patch).unwrap();
    assert_eq!(dump.value, db.dump(&ROOT).await.value);
    assert!(db.put(&ROOT, &dump.value).await.unwrap().is_none());
    assert!(futures::poll!(std::pin::pin!(revisions.recv())).is_pending());
}

#[tokio::test]
async fn dropping_the_database_closes_json_subscriptions() {
    let db = PatchDb::in_memory();
    let (_, mut revisions) = db
        .dump_and_sub_json(ROOT.to_owned(), NonZeroUsize::new(1).unwrap())
        .await;
    drop(db);
    assert!(revisions.recv().await.unwrap().is_none());
    assert!(revisions.recv().await.unwrap().is_none());
}

#[tokio::test]
async fn explicit_revision_ids_replay_across_gaps_within_a_chosen_epoch() {
    let epoch = imbl_value::InternedString::intern("view");
    let db = PatchDb::in_memory_at(json!({ "n": 0 }), 10, epoch.clone());
    db.put_at(&"/n".parse::<json_ptr::JsonPointer>().unwrap(), &1, 14)
        .await
        .unwrap();
    db.put_at(&"/n".parse::<json_ptr::JsonPointer>().unwrap(), &2, 20)
        .await
        .unwrap();
    assert!(matches!(
        db.put_at(&ROOT, &json!({ "n": 3 }), 20).await,
        Err(crate::Error::RevisionOrder {
            id: 20,
            current: 20
        })
    ));

    for since in [10, 12, 14] {
        let (got, catchup, _) = db
            .catch_up_and_sub(ROOT.to_owned(), Some((&epoch, since)))
            .await;
        assert_eq!(got, epoch);
        let crate::Catchup::Replay { id, revisions } = catchup else {
            panic!("{} should replay", since);
        };
        assert_eq!(id, 20);
        assert!(revisions.iter().all(|r| r.id > since));
        assert_eq!(revisions.last().unwrap().id, 20);
    }
    for since in [
        Some((&*epoch, 9)),
        Some(("other", 14)),
        Some((&*epoch, 21)),
        None,
    ] {
        let (_, catchup, _) = db.catch_up_and_sub(ROOT.to_owned(), since).await;
        assert!(matches!(catchup, crate::Catchup::Dump(Dump { id: 20, .. })));
    }
}

#[tokio::test]
async fn replay_reaches_back_to_the_last_dropped_revision() {
    let db = PatchDb::in_memory();
    for i in 0..super::HISTORY_LEN as u64 + 5 {
        db.put(&ROOT, &json!({ "n": i })).await.unwrap();
    }
    let (epoch, ..) = db.catch_up_and_sub(ROOT.to_owned(), None).await;
    let (_, at_floor, _) = db
        .catch_up_and_sub(ROOT.to_owned(), Some((&epoch, 5)))
        .await;
    assert!(matches!(at_floor, crate::Catchup::Replay { .. }));
    let (_, below, _) = db
        .catch_up_and_sub(ROOT.to_owned(), Some((&epoch, 4)))
        .await;
    assert!(matches!(below, crate::Catchup::Dump(_)));
}

#[tokio::test]
async fn json_replay_fits_its_complete_array_budget() {
    let epoch = imbl_value::InternedString::intern("view");
    let db = PatchDb::in_memory_at(json!(0), 0, epoch.clone());
    let ptr = ROOT.to_owned();
    for n in 1..=2 {
        db.put(&ptr, &n).await.unwrap();
    }
    let capacity = NonZeroUsize::MIN;
    let since = (&*epoch, 0);
    let (replay, _) = db
        .replay_and_sub_json(&ptr, since, capacity, usize::MAX)
        .await
        .unwrap();
    let len = serde_json::to_vec(&replay.revisions).unwrap().len();
    assert_eq!(replay.encoded_len, len);
    assert_eq!((replay.dump.id, replay.dump.value), (2, json!(2)));
    assert!(db
        .replay_and_sub_json(&ptr, since, capacity, len - 1)
        .await
        .is_none());
    assert!(db
        .replay_and_sub_json(&ptr, since, capacity, len)
        .await
        .is_some());
}

#[test]
fn only_sendable_changes_spend_the_replay_cache_budget() {
    let mut broadcast = super::Broadcast::new();
    let before = json!({ "name": "registry", "count": 0 });
    let after = json!({ "name": "registry", "count": 1 });
    let revision = std::sync::Arc::new(crate::Revision {
        id: 1,
        patch: crate::diff(&before, &after),
    });
    broadcast.record(&revision, &after);
    let space = broadcast.json_history_remaining;

    let name = "/name".parse().unwrap();
    let (replay, _) = broadcast.replay_json(&name, 0, 1, 2).unwrap();
    assert!(replay.is_empty());
    let ptr = ROOT.to_owned();
    assert!(broadcast.replay_json(&ptr, 0, 1, 2).is_none());
    assert!(broadcast.history[0].json.is_empty());
    assert_eq!(broadcast.json_history_remaining, space);

    let (replay, _) = broadcast.replay_json(&ptr, 0, 1, usize::MAX).unwrap();
    assert_eq!(replay.len(), 1);
    assert!(broadcast.json_history_remaining < space);
}

#[test]
fn advancing_the_window_advances_the_base_and_releases_encodings() {
    let mut broadcast = super::Broadcast::starting_at(0).retaining_base(json!({ "n": 0 }));
    let mut current = json!({ "n": 0 });
    for n in 1..=super::HISTORY_LEN + 2 {
        let next = json!({ "n": n });
        let revision = std::sync::Arc::new(crate::Revision {
            id: n,
            patch: crate::diff(&current, &next),
        });
        broadcast.record(&revision, &next);
        if n == 1 {
            assert!(broadcast
                .replay_json(&ROOT.to_owned(), 0, n, usize::MAX)
                .is_some());
            assert!(broadcast.json_history_remaining < super::JSON_HISTORY_BYTES);
        }
        current = next;
    }
    assert_eq!(broadcast.json_history_remaining, super::JSON_HISTORY_BYTES);
    let (base, revisions) = broadcast.window().unwrap();
    assert_eq!((base.id, base.value), (2, json!({ "n": 2 })));
    assert_eq!(revisions.len() as u64, super::HISTORY_LEN);
    assert_eq!(revisions.first().unwrap().id, 3);
    assert!(super::Broadcast::new().window().is_none());
}
