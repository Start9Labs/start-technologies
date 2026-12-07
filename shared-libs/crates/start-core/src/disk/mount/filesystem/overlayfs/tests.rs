use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::*;
use crate::util::GeneralBoxedGuard;
use crate::util::cleanup::{FILESYSTEM_CLEANUP_TEST_LOCK, wait_for_filesystem_cleanup};

#[tokio::test]
async fn cancelled_overlay_construction_retains_its_attempt_and_backing() {
    const CHILD: &str = "STARTOS_OVERLAY_CONSTRUCTION_TEST";
    let Some(root) = std::env::var_os(CHILD).map(PathBuf::from) else {
        let fixture = tempfile::tempdir().unwrap();
        let bin = fixture.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        for (command, script) in [
            (
                "mount",
                "#!/bin/sh\nset -e\n: > \"$STARTOS_OVERLAY_CONSTRUCTION_TEST/started\"\nwhile [ ! -e \"$STARTOS_OVERLAY_CONSTRUCTION_TEST/release\" ]; do sleep 0.01; done\n: > \"$STARTOS_OVERLAY_CONSTRUCTION_TEST/finished\"\n",
            ),
            (
                "sync",
                "#!/bin/sh\n: > \"$STARTOS_OVERLAY_CONSTRUCTION_TEST/synced\"\n",
            ),
            (
                "umount",
                "#!/bin/sh\nset -e\ntest -e \"$STARTOS_OVERLAY_CONSTRUCTION_TEST/finished\"\n: > \"$STARTOS_OVERLAY_CONSTRUCTION_TEST/unmounted\"\n",
            ),
        ] {
            let file = bin.join(command);
            std::fs::write(&file, script).unwrap();
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = std::env::join_paths(
            [bin]
                .into_iter()
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let output = tokio::time::timeout(
            Duration::from_secs(10),
            tokio::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "disk::mount::filesystem::overlayfs::tests::cancelled_overlay_construction_retains_its_attempt_and_backing", "--nocapture"])
                .env(CHILD, fixture.path())
                .env("PATH", path)
                .kill_on_drop(true)
                .output(),
        ).await.unwrap().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    };

    #[derive(Debug)]
    struct Directory {
        path: PathBuf,
        dropped: Arc<AtomicBool>,
    }
    impl Drop for Directory {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }
    impl GenericMountGuard for Directory {
        fn path(&self) -> &Path {
            &self.path
        }
        async fn unmount(self) -> Result<(), Error> {
            Ok(())
        }
    }

    let _serial = FILESYSTEM_CLEANUP_TEST_LOCK.lock().await;
    wait_for_filesystem_cleanup().await;
    let release = root.join("release");
    let _release_on_exit = GeneralBoxedGuard::new(move || {
        let _ = std::fs::write(release, b"");
    });
    let dropped = Arc::new(AtomicBool::new(false));
    let lower = Directory {
        path: root.join("lower"),
        dropped: dropped.clone(),
    };
    let target = root.join("overlay");
    let caller = tokio::spawn(async move { OverlayGuard::mount(lower, target).await });
    tokio::time::timeout(Duration::from_secs(3), async {
        while !root.join("started").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    let retained = !dropped.load(Ordering::SeqCst);
    let drain = wait_for_filesystem_cleanup();
    tokio::pin!(drain);
    let waiting = futures::poll!(&mut drain).is_pending();
    std::fs::write(root.join("release"), b"").unwrap();
    tokio::time::timeout(Duration::from_secs(3), &mut drain)
        .await
        .unwrap();
    assert!(retained, "mount attempt lost its backing guard");
    assert!(waiting, "cleanup did not join the mount attempt");
    assert!(dropped.load(Ordering::SeqCst));
    for marker in ["finished", "synced", "unmounted"] {
        assert!(root.join(marker).exists(), "missing {marker}");
    }
}

#[test]
fn cancelled_pinned_overlay_construction_joins_queued_work_and_releases_claims() {
    #[derive(Debug)]
    struct Directory {
        path: PathBuf,
        dropped: Option<tokio::sync::oneshot::Sender<()>>,
    }
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = self.dropped.take().unwrap().send(());
        }
    }
    impl GenericMountGuard for Directory {
        fn path(&self) -> &Path {
            &self.path
        }
        async fn unmount(self) -> Result<(), Error> {
            Ok(())
        }
    }
    #[derive(Debug)]
    struct Claim(Arc<AtomicBool>);
    impl Drop for Claim {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let _serial = FILESYSTEM_CLEANUP_TEST_LOCK.lock().await;
        wait_for_filesystem_cleanup().await;
        let root = tempfile::tempdir().unwrap();
        let upper = std::fs::File::open(root.path()).unwrap();
        let work = upper.try_clone().unwrap();
        let (started, waiting) = tokio::sync::oneshot::channel();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || {
            started.send(()).unwrap();
            let _ = held.recv();
        });
        waiting.await.unwrap();
        let release_on_exit = GeneralBoxedGuard::new(move || drop(release));
        let (dropped, backing_released) = tokio::sync::oneshot::channel();
        let claim_released = Arc::new(AtomicBool::new(false));
        let lower = Directory {
            path: root.path().join("absent-lower"),
            dropped: Some(dropped),
        };
        let lease: MountLease = Arc::new(Claim(claim_released.clone()));
        let target = root.path().join("overlay");
        let mut caller = Box::pin(OverlayGuard::mount_pinned_layers::<&Path>(
            Vec::new(),
            lower,
            &[],
            Some(PersistentOverlayUpper {
                upper: upper.into(),
                work: work.into(),
                creator_id: 0,
            }),
            lease,
            &target,
        ));
        assert!(futures::poll!(&mut caller).is_pending());
        drop(caller);
        let drain = wait_for_filesystem_cleanup();
        tokio::pin!(drain);
        let retained = futures::poll!(&mut drain).is_pending();
        assert!(!claim_released.load(Ordering::SeqCst));
        drop(release_on_exit);
        blocker.await.unwrap();
        if retained {
            tokio::time::timeout(Duration::from_secs(3), &mut drain)
                .await
                .unwrap();
        }
        tokio::time::timeout(Duration::from_secs(3), backing_released)
            .await
            .unwrap()
            .unwrap();
        assert!(retained, "cleanup did not join pinned overlay construction");
        assert!(claim_released.load(Ordering::SeqCst));
        assert!(!target.exists());
    });
}
