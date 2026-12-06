use tokio::io::AsyncWriteExt;

use super::*;
use crate::util::io::{AtomicFile, TmpDir, blocking_fs};

#[test]
fn closed_runtime_cleanup_registration_drops_work_outside_the_registry_lock() {
    let (finished, completed) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let handle = runtime.handle().clone();
        drop(runtime);
        let _entered = handle.enter();
        let tasks = std::sync::Arc::new(CleanupTasks::new(Vec::new()));
        let cleanup_owner = tasks.clone();
        let dropped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let dropped_in_callback = dropped.clone();
        let guard = crate::util::GeneralBoxedGuard::new(move || {
            let _ = spawn_cleanup(&cleanup_owner, async {});
            dropped_in_callback.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let _ = spawn_cleanup(&tasks, async move {
            let _guard = guard;
            std::future::pending::<()>().await;
        });
        assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
        finished.send(()).unwrap();
    });
    completed
        .recv_timeout(std::time::Duration::from_secs(1))
        .expect("cleanup destructor re-entered a held registry lock");
    worker.join().unwrap();
}

#[tokio::test]
async fn blocking_filesystem_work_retains_resources_after_its_caller_is_cancelled() {
    use futures::FutureExt;

    let _serial = FILESYSTEM_CLEANUP_TEST_LOCK.lock().await;
    wait_for_filesystem_cleanup().await;
    assert_eq!(run_filesystem_blocking(|| 42).await.unwrap(), 42);
    for (poll_caller, confined) in [(false, false), (true, false), (true, true)] {
        let (started, running) = oneshot::channel();
        let (release, released) = std::sync::mpsc::channel();
        let (cleanup_started, cleanup_running) = oneshot::channel();
        let (finish_cleanup, cleanup_finished) = oneshot::channel();
        let (destroyed, destruction) = oneshot::channel();
        let guard = crate::util::GeneralBoxedGuard::new(move || {
            let _ = spawn_filesystem_cleanup(async move {
                cleanup_started.send(()).unwrap();
                cleanup_finished.await.unwrap();
                destroyed.send(()).unwrap();
            });
        });
        let callback = move || {
            started.send(()).unwrap();
            released.recv().unwrap();
            guard
        };
        let work: std::pin::Pin<Box<dyn std::future::Future<Output = _> + Send>> = if confined {
            Box::pin(async move { blocking_fs(move || Ok(callback())).await.unwrap() })
        } else {
            let work = run_filesystem_blocking(callback);
            Box::pin(async move { work.await.unwrap() })
        };
        if poll_caller {
            let caller = tokio::spawn(work);
            tokio::time::timeout(std::time::Duration::from_secs(3), running)
                .await
                .unwrap()
                .unwrap();
            caller.abort();
            assert!(caller.await.err().unwrap().is_cancelled());
        } else {
            drop(work);
            tokio::time::timeout(std::time::Duration::from_secs(3), running)
                .await
                .unwrap()
                .unwrap();
        }
        let drain = wait_for_filesystem_cleanup();
        tokio::pin!(drain);
        assert!(futures::poll!(&mut drain).is_pending());
        release.send(()).unwrap();
        cleanup_running.await.unwrap();
        assert!(futures::poll!(&mut drain).is_pending());
        finish_cleanup.send(()).unwrap();
        drain.await;
        assert!(destruction.now_or_never().unwrap().is_ok());
    }
}

#[tokio::test]
async fn discarded_file_lock_result_is_joined_and_releases_its_lock() {
    let _serial = FILESYSTEM_CLEANUP_TEST_LOCK.lock().await;
    wait_for_filesystem_cleanup().await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("lock");
    let first = std::fs::File::create(&path).unwrap();
    let held = fd_lock_rs::FdLock::lock(first, fd_lock_rs::LockType::Exclusive, false).unwrap();
    let waiting = std::fs::File::options()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let (started, running) = oneshot::channel();
    drop(run_filesystem_blocking(move || {
        started.send(()).unwrap();
        fd_lock_rs::FdLock::lock(waiting, fd_lock_rs::LockType::Exclusive, true)
    }));
    tokio::time::timeout(std::time::Duration::from_secs(3), running)
        .await
        .unwrap()
        .unwrap();
    let drain = wait_for_filesystem_cleanup();
    tokio::pin!(drain);
    assert!(futures::poll!(&mut drain).is_pending());
    drop(held);
    tokio::time::timeout(std::time::Duration::from_secs(3), &mut drain)
        .await
        .expect("file-lock callback escaped the drain");
    crate::util::FileLock::new(&path, false)
        .await
        .unwrap()
        .unlock()
        .await
        .unwrap();
    wait_for_filesystem_cleanup().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn file_lock_aliases_share_async_admission() {
    use crate::util::FileLock;

    let _serial = FILESYSTEM_CLEANUP_TEST_LOCK.lock().await;
    wait_for_filesystem_cleanup().await;
    let directory = tempfile::tempdir().unwrap();
    let root = confined_fs::Dir::open(directory.path()).unwrap();
    let alias = confined_fs::Dir::open(root.pinned_path()).unwrap();
    let held = FileLock::new_in(&root, "lock", true).await.unwrap();
    let busy = FileLock::new_in(&alias, "lock", false).await.err().unwrap();
    assert!(busy.source.is::<tokio::sync::TryLockError>());
    let hardlink = directory.path().join("hardlink");
    std::fs::hard_link(directory.path().join("lock"), &hardlink).unwrap();
    let busy = FileLock::new(&hardlink, false).await.err().unwrap();
    assert!(busy.source.is::<tokio::sync::TryLockError>());
    held.unlock().await.unwrap();
    FileLock::new_in(&alias, "lock", false)
        .await
        .unwrap()
        .unlock()
        .await
        .unwrap();
}

#[test]
fn dropping_a_file_lock_keeps_admission_until_kernel_unlock() {
    use crate::util::FileLock;
    use crate::util::io::file_identity;

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(async {
            let _serial = FILESYSTEM_CLEANUP_TEST_LOCK.lock().await;
            wait_for_filesystem_cleanup().await;
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("lock");
            let held = FileLock::new(&path, true).await.unwrap();
            let identity = file_identity(&path).await.unwrap();
            let (started, running) = oneshot::channel();
            let (release, released) = std::sync::mpsc::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                released.recv().unwrap();
            });
            running.await.unwrap();
            drop(held);
            let busy = FileLock::internal_lock(identity, false).await.is_err();
            release.send(()).unwrap();
            blocker.await.unwrap();
            wait_for_filesystem_cleanup().await;
            assert!(busy);
            FileLock::new(&path, false)
                .await
                .unwrap()
                .unlock()
                .await
                .unwrap();
        });
}

#[tokio::test]
async fn temporary_directory_drop_cleanup_finishes_before_teardown_returns() {
    let _serial = FILESYSTEM_CLEANUP_TEST_LOCK.lock().await;
    wait_for_filesystem_cleanup().await;
    let directory = TmpDir::new().await.unwrap();
    let path = directory.as_ref().to_owned();
    tokio::fs::write(path.join("upload"), b"unfinished upload")
        .await
        .unwrap();

    drop(directory);
    wait_for_filesystem_cleanup().await;

    assert!(!path.exists());
}

#[tokio::test]
async fn atomic_file_drop_cleanup_preserves_published_contents() {
    let _serial = FILESYSTEM_CLEANUP_TEST_LOCK.lock().await;
    wait_for_filesystem_cleanup().await;
    let directory = tempfile::tempdir().unwrap();
    let destination = directory.path().join("destination");
    let temporary = directory.path().join("temporary");
    tokio::fs::write(&destination, b"published").await.unwrap();
    let mut file = AtomicFile::new(&destination, Some(&temporary))
        .await
        .unwrap();
    file.write_all(b"unfinished replacement").await.unwrap();

    drop(file);
    wait_for_filesystem_cleanup().await;

    assert!(!temporary.exists());
    assert_eq!(std::fs::read(&destination).unwrap(), b"published");
}
