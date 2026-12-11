use std::sync::Arc;

use super::blocking_fs_at;
use crate::util::cleanup::{FILESYSTEM_CLEANUP_TEST_LOCK, wait_for_filesystem_cleanup};

#[test]
fn queued_confined_work_keeps_its_root_after_caller_loss() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(async {
            let _serial = FILESYSTEM_CLEANUP_TEST_LOCK.lock().await;
            wait_for_filesystem_cleanup().await;
            let directory = tempfile::tempdir().unwrap();
            std::fs::write(directory.path().join("marker"), b"original").unwrap();
            let source = Arc::new(confined_fs::Dir::open(directory.path()).unwrap());
            let original = Arc::downgrade(&source);
            let (started, running) = tokio::sync::oneshot::channel();
            let (release, released) = std::sync::mpsc::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                released.recv().unwrap();
            });
            running.await.unwrap();
            let (queued, accepted) = tokio::sync::oneshot::channel();
            let (observed, observation) = tokio::sync::oneshot::channel();
            let caller = tokio::spawn(async move {
                let path = source.pinned_path();
                let work = blocking_fs_at(&path, move |root| {
                    observed.send(root.read("marker")).unwrap();
                    Ok(())
                });
                tokio::pin!(work);
                assert!(futures::poll!(&mut work).is_pending());
                queued.send(()).unwrap();
                work.await.unwrap();
            });
            accepted.await.unwrap();
            caller.abort();
            assert!(caller.await.unwrap_err().is_cancelled());
            assert!(original.upgrade().is_none());
            let drain = wait_for_filesystem_cleanup();
            tokio::pin!(drain);
            assert!(futures::poll!(&mut drain).is_pending());
            release.send(()).unwrap();
            blocker.await.unwrap();
            drain.await;
            assert_eq!(observation.await.unwrap().unwrap(), b"original");
        });
}
