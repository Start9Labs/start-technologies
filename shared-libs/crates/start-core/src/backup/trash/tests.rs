use super::*;

#[derive(Debug, Clone)]
struct Directory(PathBuf);
impl GenericMountGuard for Directory {
    fn path(&self) -> &Path {
        &self.0
    }
    async fn unmount(self) -> Result<(), Error> {
        Ok(())
    }
}

#[tokio::test]
async fn the_last_sweep_waiter_releases_its_mount() {
    let root = tempfile::tempdir().unwrap();
    let guard = Arc::new(Directory(root.path().to_owned()));
    let weak = Arc::downgrade(&guard);
    let sweep = ensure_sweep(guard).await.unwrap();
    assert!(weak.upgrade().is_some());
    drop(sweep);
    assert!(weak.upgrade().is_none());
}

#[tokio::test]
async fn aliases_of_the_same_target_join_one_sweep() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("target");
    let alias = root.path().join("alias");
    tokio::fs::create_dir_all(trash_dir(&directory))
        .await
        .unwrap();
    tokio::fs::write(trash_dir(&directory).join("old-backup"), b"old")
        .await
        .unwrap();
    tokio::fs::symlink(&directory, &alias).await.unwrap();
    let first = ensure_sweep(Directory(directory.clone())).await.unwrap();
    let second = ensure_sweep(Directory(alias.clone())).await.unwrap();
    assert!(first.ptr_eq(&second));
    first.await.unwrap();
    second.await.unwrap();
    assert!(!has_trash(&directory).await);
    tokio::fs::create_dir_all(trash_dir(&directory))
        .await
        .unwrap();
    tokio::fs::write(trash_dir(&directory).join("later-backup"), b"later")
        .await
        .unwrap();
    sweep_until_clear(&Directory(alias)).await.unwrap();
    assert!(!has_trash(&directory).await);
}

#[test]
fn queued_sweep_stops_only_after_its_last_waiter_drops() {
    use crate::util::cleanup::{FILESYSTEM_CLEANUP_TEST_LOCK, wait_for_filesystem_cleanup};

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(async {
            let _serial = FILESYSTEM_CLEANUP_TEST_LOCK.lock().await;
            wait_for_filesystem_cleanup().await;
            for keep_waiter in [false, true] {
                let root = tempfile::tempdir().unwrap();
                let trash = trash_dir(root.path());
                std::fs::create_dir(&trash).unwrap();
                let entry = trash.join("abandoned-backup");
                std::fs::write(&entry, b"old").unwrap();
                let mount = Arc::new(Directory(root.path().to_owned()));
                let mount_probe = Arc::downgrade(&mount);
                let sweep = ensure_sweep(mount).await.unwrap();
                let retained = keep_waiter.then(|| sweep.clone());
                let (started, running) = tokio::sync::oneshot::channel();
                let (release, released) = std::sync::mpsc::channel();
                let blocker = tokio::task::spawn_blocking(move || {
                    started.send(()).unwrap();
                    released.recv().unwrap();
                });
                running.await.unwrap();
                let mut sweep = Box::pin(sweep);
                assert!(futures::poll!(&mut sweep).is_pending());
                drop(sweep);
                assert!(mount_probe.upgrade().is_some());
                let drain = wait_for_filesystem_cleanup();
                tokio::pin!(drain);
                assert!(futures::poll!(&mut drain).is_pending());
                release.send(()).unwrap();
                blocker.await.unwrap();
                drain.await;
                assert!(mount_probe.upgrade().is_none());
                assert_eq!(entry.exists(), !keep_waiter);
                if let Some(retained) = retained {
                    retained.await.unwrap();
                }
                sweep_until_clear(&Directory(root.path().to_owned()))
                    .await
                    .unwrap();
                assert!(!trash.exists());
            }
        });
}

#[test]
fn queued_obsolete_deletion_keeps_its_mount_until_cancelled_work_stops() {
    use crate::util::cleanup::{FILESYSTEM_CLEANUP_TEST_LOCK, wait_for_filesystem_cleanup};

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(async {
            let _serial = FILESYSTEM_CLEANUP_TEST_LOCK.lock().await;
            wait_for_filesystem_cleanup().await;
            let root = tempfile::tempdir().unwrap();
            let previous = root.path().join("luks.old");
            std::fs::create_dir(&previous).unwrap();
            let entry = previous.join("key");
            std::fs::write(&entry, b"old").unwrap();
            let mount = Arc::new(Directory(root.path().to_owned()));
            let mount_probe = Arc::downgrade(&mount);
            let (started, running) = tokio::sync::oneshot::channel();
            let (release, released) = std::sync::mpsc::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                released.recv().unwrap();
            });
            running.await.unwrap();
            let mut deletion = Box::pin(remove_obsolete_tree(mount, Path::new("luks.old")));
            assert!(futures::poll!(&mut deletion).is_pending());
            drop(deletion);
            assert!(mount_probe.upgrade().is_some());
            let drain = wait_for_filesystem_cleanup();
            tokio::pin!(drain);
            assert!(futures::poll!(&mut drain).is_pending());
            release.send(()).unwrap();
            blocker.await.unwrap();
            drain.await;
            assert!(mount_probe.upgrade().is_none());
            assert_eq!(std::fs::read(&entry).unwrap(), b"old");
            let mount =
                remove_obsolete_tree(Directory(root.path().to_owned()), Path::new("luks.old"))
                    .await
                    .unwrap();
            assert_eq!(mount.path(), root.path());
            assert!(!previous.exists());
        });
}

#[tokio::test]
async fn trash_moves_stay_on_the_target() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("target");
    let outside = root.path().join("outside");
    tokio::fs::create_dir_all(directory.join("linked-parent"))
        .await
        .unwrap();
    tokio::fs::create_dir_all(outside.join("server"))
        .await
        .unwrap();
    tokio::fs::write(outside.join("server/file"), b"server file")
        .await
        .unwrap();
    tokio::fs::symlink(&outside, directory.join("linked"))
        .await
        .unwrap();
    let target = Dir::open(&directory).unwrap();
    assert!(move_to_trash(&target, "linked/server").await.is_err());
    move_to_trash(&target, "linked").await.unwrap();
    sweep_until_clear(&Directory(directory.clone()))
        .await
        .unwrap();
    assert_eq!(
        tokio::fs::read(outside.join("server/file")).await.unwrap(),
        b"server file"
    );
    assert!(
        !tokio::fs::try_exists(directory.join("linked"))
            .await
            .unwrap()
    );
}
