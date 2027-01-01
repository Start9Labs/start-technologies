use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::FutureExt;

use super::*;
use crate::disk::mount::filesystem::syscall::open_beneath;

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
    Box::new(move |_| {
        let path = path.clone();
        let calls = calls.clone();
        let shown = shown.clone();
        let after_open = after_open.clone();
        async move {
            let file = placed(&path);
            after_open(calls.fetch_add(1, Ordering::SeqCst));
            *shown.lock().unwrap() = file.clone();
            Ok(Ok(Some(file).into()))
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
    let mountpoints = Mountpoints::new(Default::default());
    let key = (None, PathBuf::from("etc/config"));
    let calls = Arc::new(AtomicUsize::new(0));
    let shown = Arc::new(std::sync::Mutex::new(placed(&path)));
    let mut first = mountpoints.lock(key.clone()).await;
    let first_id = first
        .replace(
            Some(placed(&path)),
            recorder(&path, calls.clone(), shown, |_| {}),
        )
        .await
        .unwrap()
        .mounted_attachment();
    let entry = first.entry.clone();
    drop(first);
    let second_id = mountpoints
        .lock(key.clone())
        .await
        .replace(
            None,
            Box::new(|_| async { Ok(Ok(Placed::default())) }.boxed()),
        )
        .await
        .unwrap()
        .mounted_attachment();
    replace(&path, "second");
    assert!(
        current(&entry, &mountpoints.owner, &first_id)
            .await
            .is_none()
    );
    assert!(!mountpoints.refresh(&key, &first_id).await.unwrap());
    assert!(!mountpoints.refresh(&key, &second_id).await.unwrap());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_uncommitted_replacement_keeps_following_the_active_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config");
    std::fs::write(&path, "first").unwrap();
    let mountpoints = Mountpoints::new(Default::default());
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
    let mountpoints = Mountpoints::new(Default::default());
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
    let mountpoints = Mountpoints::new(Default::default());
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
    let mountpoints = Mountpoints::new(Default::default());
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
    assert!(mountpoints.entries.lock().unwrap().is_empty());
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
    let mountpoints = Mountpoints::new(Default::default());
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
        .unwrap()
        .mounted_attachment();
    let id = mountpoints
        .lock(key.clone())
        .await
        .replace(
            Some(placed(&path)),
            recorder(&path, calls.clone(), shown.clone(), |_| {}),
        )
        .await
        .unwrap()
        .mounted_attachment();
    assert!(!mountpoints.refresh(&key, &stale).await.unwrap());
    assert!(
        !mountpoints
            .refresh(&(None, PathBuf::from("etc/other")), &id)
            .await
            .unwrap()
    );
    replace(&path, "second");
    assert!(mountpoints.refresh(&key, &id).await.unwrap());
    let latest = placed(&path);
    assert_eq!(*shown.lock().unwrap(), latest);
    std::fs::remove_file(&path).unwrap();
    assert!(mountpoints.refresh(&key, &id).await.unwrap());
    assert_eq!(*shown.lock().unwrap(), latest);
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
    let mountpoints = Mountpoints::new(Default::default());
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

fn aliased_root(rootfs: &Path) -> std::os::fd::OwnedFd {
    std::fs::create_dir_all(rootfs.join("etc")).unwrap();
    std::fs::create_dir_all(rootfs.join("opt/app")).unwrap();
    std::fs::write(rootfs.join("opt/conf"), "").unwrap();
    std::os::unix::fs::symlink("../opt/app", rootfs.join("etc/app")).unwrap();
    std::os::unix::fs::symlink("../opt/conf", rootfs.join("etc/conf")).unwrap();
    open_beneath(rootfs, Path::new("")).unwrap()
}

fn key(root: &std::os::fd::OwnedFd, mountpoint: &str) -> MountKey {
    use std::os::fd::AsFd;
    owner_key(root.as_fd(), [], None, Path::new(mountpoint)).unwrap()
}

#[tokio::test]
async fn a_mount_at_an_alias_is_superseded_at_its_real_name() {
    let dir = tempfile::tempdir().unwrap();
    let root = aliased_root(&dir.path().join("rootfs"));
    let path = dir.path().join("config");
    std::fs::write(&path, "first").unwrap();
    let mountpoints = Mountpoints::new(Default::default());
    let alias = key(&root, "/etc/app/config");
    let direct = key(&root, "/opt/app/config");
    let stale_calls = Arc::new(AtomicUsize::new(0));
    let shown = Arc::new(std::sync::Mutex::new(placed(&path)));
    let mut first = mountpoints.lock(alias.clone()).await;
    let stale = first
        .replace(
            Some(placed(&path)),
            recorder(&path, stale_calls.clone(), shown.clone(), |_| {}),
        )
        .await
        .unwrap()
        .mounted_attachment();
    let entry = first.entry.clone();
    drop(first);
    let id = mountpoints
        .lock(direct.clone())
        .await
        .replace(
            Some(placed(&path)),
            recorder(&path, Arc::new(AtomicUsize::new(0)), shown, |_| {}),
        )
        .await
        .unwrap()
        .mounted_attachment();
    assert!(current(&entry, &mountpoints.owner, &stale).await.is_none());
    replace(&path, "second");
    assert!(!mountpoints.refresh(&alias, &stale).await.unwrap());
    assert!(mountpoints.refresh(&direct, &id).await.unwrap());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(stale_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn an_alias_and_its_real_name_share_a_key() {
    let dir = tempfile::tempdir().unwrap();
    let root = aliased_root(dir.path());
    for (alias, direct) in [
        ("/etc/app/config", "opt/app/config"),
        ("etc/app/missing/config", "opt/app/missing/config"),
        ("etc/app", "opt/app"),
        ("etc/conf", "opt/conf"),
    ] {
        assert_eq!(key(&root, alias), (None, PathBuf::from(direct)), "{alias}");
        assert_eq!(key(&root, direct), key(&root, alias), "{direct}");
    }
    assert!(
        owner_key(
            std::os::fd::AsFd::as_fd(&root),
            [],
            None,
            Path::new("etc/../opt")
        )
        .is_err()
    );
}

#[test]
fn a_service_root_mountpoint_inside_a_subcontainer_is_owned_by_it() {
    use std::os::fd::AsFd;
    let dir = tempfile::tempdir().unwrap();
    let guid = Guid::new();
    let rel = Path::new(SUBCONTAINERS_DIR).join(guid.as_ref());
    let subroot = aliased_root(&dir.path().join(&rel));
    let root = open_beneath(dir.path(), Path::new("")).unwrap();
    let subcontainers = [(&guid, rel.as_path())];
    let expected = (Some(guid.clone()), PathBuf::from("opt/app/config"));
    for mountpoint in [rel.join("etc/app/config"), rel.join("opt/app/config")] {
        assert_eq!(
            owner_key(root.as_fd(), subcontainers, None, &mountpoint).unwrap(),
            expected
        );
    }
    assert_eq!(
        owner_key(
            subroot.as_fd(),
            subcontainers,
            Some(guid.clone()),
            Path::new("etc/app/config")
        )
        .unwrap(),
        expected
    );
    std::os::unix::fs::symlink(&rel, dir.path().join("alias")).unwrap();
    for mountpoint in [rel.as_path(), Path::new("alias")] {
        assert!(owner_key(root.as_fd(), subcontainers, None, mountpoint).is_err());
        assert!(owner_key(root.as_fd(), [], None, mountpoint).is_err());
    }
    assert!(
        owner_key(
            subroot.as_fd(),
            subcontainers,
            Some(guid.clone()),
            Path::new("/")
        )
        .is_err()
    );
    assert_eq!(
        owner_key(
            root.as_fd(),
            subcontainers,
            None,
            Path::new("media/startos/other")
        )
        .unwrap(),
        (None, PathBuf::from("media/startos/other"))
    );
}

#[tokio::test]
async fn a_refresh_that_leaves_only_the_placeholder_ends_the_attachment() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config");
    std::fs::write(&path, "first").unwrap();
    let mountpoints = Mountpoints::new(Default::default());
    let key = (None, PathBuf::from("etc/config"));
    let id = mountpoints
        .lock(key.clone())
        .await
        .replace(
            Some(placed(&path)),
            Box::new(|_| async { Ok(Err(MountUnavailableReason::SourceUnavailable)) }.boxed()),
        )
        .await
        .unwrap()
        .mounted_attachment();
    replace(&path, "second");
    assert!(!mountpoints.refresh(&key, &id).await.unwrap());
    assert!(!mountpoints.refresh(&key, &id).await.unwrap());
}

#[tokio::test]
async fn an_explicit_mount_reports_unavailability_during_its_initial_reconciliation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config");
    std::fs::write(&path, "first").unwrap();
    let first = placed(&path);
    replace(&path, "second");
    let mountpoints = Mountpoints::new(Default::default());
    let mut attachment = mountpoints.lock((None, PathBuf::from("config"))).await;
    let outcome = attachment
        .settle(
            Ok(Ok(Some(first).into())),
            Box::new(|_| async { Ok(Err(MountUnavailableReason::Timeout)) }.boxed()),
        )
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        MountResult::Unavailable {
            reason: MountUnavailableReason::Timeout
        }
    ));
}

#[tokio::test]
async fn a_refresh_whose_replacement_was_superseded_reports_false() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config");
    std::fs::write(&path, "first").unwrap();
    let mountpoints = Mountpoints::new(Default::default());
    let key = (None, PathBuf::from("etc/config"));
    let id = mountpoints
        .lock(key.clone())
        .await
        .replace(
            Some(placed(&path)),
            Box::new(|_| {
                async {
                    Err(Unplaced {
                        error: Error::new(eyre!("superseded"), ErrorKind::InvalidRequest),
                        removed: true,
                    })
                }
                .boxed()
            }),
        )
        .await
        .unwrap()
        .mounted_attachment();
    replace(&path, "second");
    assert!(!mountpoints.refresh(&key, &id).await.unwrap());
    assert!(!mountpoints.refresh(&key, &id).await.unwrap());
}

#[tokio::test]
async fn a_refresh_commits_under_the_slot_owner_lock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config");
    std::fs::write(&path, "first").unwrap();
    let owner: Owner = Default::default();
    let mountpoints = Arc::new(Mountpoints::new(owner.clone()));
    let key = (None, PathBuf::from("etc/config"));
    let shown = Arc::new(std::sync::Mutex::new(placed(&path)));
    let id = mountpoints
        .lock(key.clone())
        .await
        .replace(
            Placed {
                file: Some(placed(&path)),
                lease: Some(LayerLease::default()),
            },
            recorder(&path, Arc::new(AtomicUsize::new(0)), shown, |_| {}),
        )
        .await
        .unwrap()
        .mounted_attachment();
    let held = owner.lock().await;
    let refresh = tokio::spawn({
        let mountpoints = mountpoints.clone();
        async move { mountpoints.refresh(&key, &id).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!refresh.is_finished());
    drop(held);
    assert!(refresh.await.unwrap().unwrap());
}
