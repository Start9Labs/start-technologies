use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::FutureExt;

use super::*;

fn replace(path: &Path, contents: &str) {
    let next = path.with_extension("next");
    std::fs::write(&next, contents).unwrap();
    std::fs::rename(&next, path).unwrap();
}

fn placed(path: &Path) -> PlacedFile {
    use std::os::fd::AsFd;
    PlacedFile::opened(path.to_owned(), std::fs::File::open(path).unwrap().as_fd()).unwrap()
}

fn recorder(
    path: &Path,
    calls: Arc<AtomicUsize>,
    shown: Arc<std::sync::Mutex<PlacedFile>>,
    after_open: impl Fn(usize) + Send + Sync + 'static,
) -> Place {
    let path = path.to_owned();
    let after_open = Arc::new(after_open);
    Box::new(move || {
        let path = path.clone();
        let calls = calls.clone();
        let shown = shown.clone();
        let after_open = after_open.clone();
        async move {
            let file = placed(&path);
            after_open(calls.fetch_add(1, Ordering::SeqCst));
            *shown.lock().unwrap() = file.clone();
            Ok(Some(file))
        }
        .boxed()
    })
}

async fn eventually(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("condition did not hold");
}

#[tokio::test]
async fn a_refresh_after_a_newer_explicit_mount_does_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config");
    std::fs::write(&path, "first").unwrap();
    let mountpoints = Mountpoints::default();
    let key = (None, PathBuf::from("etc/config"));
    let calls = Arc::new(AtomicUsize::new(0));
    let shown = Arc::new(std::sync::Mutex::new(placed(&path)));
    let mut first = mountpoints.lock(key.clone()).await;
    first
        .replace(
            Some(placed(&path)),
            recorder(&path, calls.clone(), shown, |_| {}),
        )
        .await
        .unwrap();
    let generation = first.generation;
    let entry = first.entry.clone();
    drop(first);
    let mut second = mountpoints.lock(key).await;
    second
        .replace(None, Box::new(|| async { Ok(None) }.boxed()))
        .await
        .unwrap();
    replace(&path, "second");
    drop(second);
    assert!(current(&entry, generation).await.is_none());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_uncommitted_replacement_keeps_following_the_active_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config");
    std::fs::write(&path, "first").unwrap();
    let mountpoints = Mountpoints::default();
    let key = (None, PathBuf::from("etc/config"));
    let shown = Arc::new(std::sync::Mutex::new(placed(&path)));
    let mut attachment = mountpoints.lock(key.clone()).await;
    attachment
        .replace(
            Some(placed(&path)),
            recorder(&path, Arc::new(AtomicUsize::new(0)), shown.clone(), |_| {}),
        )
        .await
        .unwrap();
    drop(attachment);

    drop(mountpoints.lock(key).await);
    replace(&path, "second");
    eventually(|| *shown.lock().unwrap() == placed(&path)).await;
}

#[tokio::test]
async fn a_replacement_during_a_rebind_is_followed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config");
    std::fs::write(&path, "first").unwrap();
    let mountpoints = Mountpoints::default();
    let calls = Arc::new(AtomicUsize::new(0));
    let shown = Arc::new(std::sync::Mutex::new(placed(&path)));
    let mut attachment = mountpoints.lock((None, PathBuf::from("etc/config"))).await;
    let during = path.clone();
    attachment
        .replace(
            Some(placed(&path)),
            recorder(&path, calls.clone(), shown.clone(), move |call| {
                if call == 0 {
                    replace(&during, "third");
                }
            }),
        )
        .await
        .unwrap();
    drop(attachment);
    replace(&path, "second");
    eventually(|| calls.load(Ordering::SeqCst) >= 2).await;
    eventually(|| *shown.lock().unwrap() == placed(&path)).await;
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "third");
}

#[tokio::test]
async fn an_explicit_mount_reconciles_a_replacement_before_returning() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config");
    std::fs::write(&path, "first").unwrap();
    let before = placed(&path);
    replace(&path, "second");
    let mountpoints = Mountpoints::default();
    let calls = Arc::new(AtomicUsize::new(0));
    let shown = Arc::new(std::sync::Mutex::new(before.clone()));
    let mut attachment = mountpoints
        .lock((Some(Guid::new()), PathBuf::from("config")))
        .await;
    attachment
        .replace(
            Some(before),
            recorder(&path, calls.clone(), shown.clone(), |_| {}),
        )
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(attachment.file, Some(placed(&path)));
}

#[tokio::test]
async fn removing_a_subcontainer_stops_its_watches() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config");
    std::fs::write(&path, "first").unwrap();
    let mountpoints = Mountpoints::default();
    let guid = Guid::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let shown = Arc::new(std::sync::Mutex::new(placed(&path)));
    let mut attachment = mountpoints
        .lock((Some(guid.clone()), PathBuf::from("config")))
        .await;
    attachment
        .replace(
            Some(placed(&path)),
            recorder(&path, calls.clone(), shown, |_| {}),
        )
        .await
        .unwrap();
    drop(attachment);
    mountpoints.remove_subcontainer(&guid).await;
    assert!(mountpoints.0.lock().unwrap().is_empty());
    replace(&path, "second");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_replacement_watch_queues_events_while_its_owner_is_busy() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(&path, b"old").unwrap();
    let mut watch = ReplacementWatch::new().unwrap();
    watch.arm(&[&path]).unwrap();
    std::fs::write(dir.path().join("other"), b"unrelated").unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), watch.replaced())
            .await
            .is_err()
    );
    replace(&path, "new");
    tokio::time::timeout(Duration::from_secs(5), watch.replaced())
        .await
        .unwrap()
        .unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let moved = elsewhere.path().join("config.json");
    std::fs::write(&moved, b"old").unwrap();
    watch.arm(&[&moved]).unwrap();
    replace(&path, "ignored");
    assert!(
        tokio::time::timeout(Duration::from_millis(100), watch.replaced())
            .await
            .is_err()
    );
    replace(&moved, "new");
    tokio::time::timeout(Duration::from_secs(5), watch.replaced())
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn a_refresh_reconciles_only_the_current_attachment() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config");
    std::fs::write(&path, "first").unwrap();
    let mountpoints = Mountpoints::default();
    let key = (None, PathBuf::from("etc/config"));
    let stale_calls = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let shown = Arc::new(std::sync::Mutex::new(placed(&path)));
    let stale = mountpoints
        .lock(key.clone())
        .await
        .replace(
            Some(placed(&path)),
            recorder(&path, stale_calls.clone(), shown.clone(), |_| {}),
        )
        .await
        .unwrap();
    let id = mountpoints
        .lock(key.clone())
        .await
        .replace(
            Some(placed(&path)),
            recorder(&path, calls.clone(), shown.clone(), |_| {}),
        )
        .await
        .unwrap();
    assert!(!mountpoints.refresh(&key, &stale).await.unwrap());
    assert!(
        !mountpoints
            .refresh(&(None, PathBuf::from("etc/other")), &id)
            .await
            .unwrap()
    );
    replace(&path, "second");
    assert!(mountpoints.refresh(&key, &id).await.unwrap());
    assert_eq!(*shown.lock().unwrap(), placed(&path));
    assert_eq!(stale_calls.load(Ordering::SeqCst), 0);
    assert!(calls.load(Ordering::SeqCst) >= 1);
}

#[tokio::test]
async fn a_replaced_symlink_target_is_followed() {
    let dir = tempfile::tempdir().unwrap();
    let links = dir.path().join("links");
    let targets = dir.path().join("targets");
    std::fs::create_dir(&links).unwrap();
    std::fs::create_dir(&targets).unwrap();
    let target = targets.join("config");
    std::fs::write(&target, "first").unwrap();
    let path = links.join("config");
    std::os::unix::fs::symlink("../targets/config", &path).unwrap();
    let mountpoints = Mountpoints::default();
    let calls = Arc::new(AtomicUsize::new(0));
    let shown = Arc::new(std::sync::Mutex::new(placed(&path)));
    let mut attachment = mountpoints.lock((None, PathBuf::from("etc/config"))).await;
    attachment
        .replace(
            Some(placed(&path)),
            recorder(&path, calls.clone(), shown.clone(), |_| {}),
        )
        .await
        .unwrap();
    drop(attachment);
    replace(&target, "second");
    eventually(|| calls.load(Ordering::SeqCst) >= 1).await;
    eventually(|| *shown.lock().unwrap() == placed(&path)).await;
}

#[test]
fn a_service_root_mountpoint_inside_a_subcontainer_is_owned_by_it() {
    let guid = Guid::new();
    let rel = PathBuf::from("media/startos/subcontainers").join(guid.as_ref());
    let subcontainers = [(&guid, rel.as_path())];
    assert_eq!(
        owner_key(subcontainers, None, rel.join("etc/config")),
        (Some(guid.clone()), PathBuf::from("etc/config"))
    );
    assert_eq!(
        owner_key(
            subcontainers,
            Some(guid.clone()),
            PathBuf::from("etc/config")
        ),
        (Some(guid.clone()), PathBuf::from("etc/config"))
    );
    assert_eq!(
        owner_key(subcontainers, None, rel.clone()),
        (None, rel.clone())
    );
    assert_eq!(
        owner_key(subcontainers, None, PathBuf::from("media/startos/other")),
        (None, PathBuf::from("media/startos/other"))
    );
}
