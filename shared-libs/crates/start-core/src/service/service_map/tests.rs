use super::*;
use crate::util::cleanup::drain_cleanup;

#[tokio::test]
async fn cancelled_uninstall_worker_leaves_finalization_and_package_lock_owned() {
    let directory = tempfile::tempdir().unwrap();
    let volume = directory.path().join("volume");
    std::fs::create_dir(&volume).unwrap();
    std::fs::write(volume.join("data"), b"uninstalled service data").unwrap();
    let services = ServiceMap::default();
    let id = "service".parse().unwrap();
    let package_lock = services.get_mut(&id).await;
    let tasks = Arc::new(CleanupTasks::new(Vec::new()));
    let (started, finalizing) = oneshot::channel();
    let (release, complete) = oneshot::channel();
    let worker = {
        let tasks = tasks.clone();
        let volume = volume.clone();
        tokio::spawn(async move {
            finish_uninstall(
                &tasks,
                package_lock,
                async move {
                    started.send(()).unwrap();
                    complete.await.unwrap();
                    crate::util::io::delete_dir(volume).await
                }
                .boxed(),
            )
            .await
        })
    };
    finalizing.await.unwrap();
    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());

    let teardown = drain_cleanup(&tasks);
    tokio::pin!(teardown);
    assert!(futures::poll!(teardown.as_mut()).is_pending());
    assert!(services.try_get(&id).is_none());
    release.send(()).unwrap();
    teardown.await;
    assert!(!volume.exists());
    assert!(services.try_get(&id).is_some());
}
