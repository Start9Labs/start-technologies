use std::sync::atomic::{AtomicBool, Ordering};

use futures::poll;
use tokio::sync::Barrier;

use super::*;
use crate::shutdown::{Shutdown, channel, send_shutdown};
use crate::util::GeneralBoxedGuard;
use crate::util::cleanup::drain_cleanup;

fn power(restart: bool) -> Option<Shutdown> {
    Some(Shutdown {
        disk_guid: None,
        restart,
    })
}

#[tokio::test]
async fn caller_loss_keeps_the_flash_owned_and_power_requests_rejected() {
    let (shutdown, mut requests) = channel();
    let cleanup = CleanupTasks::new(Vec::new());
    let (started, running) = oneshot::channel();
    let (release, released) = oneshot::channel();
    let finished = Arc::new(AtomicBool::new(false));
    let completed = finished.clone();
    let completion = start_manual_update(&shutdown, &cleanup, async move {
        started.send(()).unwrap();
        released.await.unwrap();
        completed.store(true, Ordering::SeqCst);
        Ok(())
    })
    .unwrap();
    drop(completion);
    running.await.unwrap();

    for restart in [false, true] {
        let error = send_shutdown(&shutdown, power(restart)).unwrap_err();
        assert_eq!(error.kind, ErrorKind::InvalidRequest);
        assert_eq!(error.source.to_string(), t!("firmware.update-in-progress"));
    }
    assert!(matches!(
        requests.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    assert!(
        start_manual_update(&shutdown, &cleanup, async {
            panic!("second flash started")
        })
        .is_err()
    );
    assert!(!finished.load(Ordering::SeqCst));

    release.send(()).unwrap();
    drain_cleanup(&cleanup).await;

    assert!(finished.load(Ordering::SeqCst));
    send_shutdown(&shutdown, power(true)).unwrap();
    assert!(requests.await.unwrap().unwrap().restart);
}

#[tokio::test]
async fn caller_loss_does_not_drop_a_kill_on_drop_child() {
    use std::process::Stdio;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let finished = Arc::new(AtomicBool::new(false));
    let completed = finished.clone();
    let (shutdown, requests) = channel();
    let cleanup = CleanupTasks::new(Vec::new());
    let (started, running) = oneshot::channel();
    let completion = start_manual_update(&shutdown, &cleanup, async move {
        let mut child = Command::new("sh")
            .args(["-c", "printf ready; read line; printf done"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        let mut ready = [0; 5];
        output.read_exact(&mut ready).await?;
        assert_eq!(&ready, b"ready");
        started.send(input).unwrap();
        let mut result = Vec::new();
        output.read_to_end(&mut result).await?;
        assert!(child.wait().await?.success());
        assert_eq!(&result, b"done");
        completed.store(true, Ordering::SeqCst);
        Ok(())
    })
    .unwrap();
    let mut input = tokio::time::timeout(std::time::Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap();
    drop(completion);

    assert!(send_shutdown(&shutdown, power(false)).is_err());
    input.write_all(b"finish\n").await.unwrap();
    drop(input);
    tokio::time::timeout(std::time::Duration::from_secs(5), drain_cleanup(&cleanup))
        .await
        .unwrap();
    assert!(finished.load(Ordering::SeqCst));
    send_shutdown(&shutdown, power(false)).unwrap();
    assert!(!requests.await.unwrap().unwrap().restart);
}

#[tokio::test]
async fn accepted_shutdown_or_exit_refuses_a_new_flash_without_polling_it() {
    for request in [power(false), power(true), None] {
        let (shutdown, requests) = channel();
        let cleanup = CleanupTasks::new(Vec::new());
        send_shutdown(&shutdown, request).unwrap();
        let disposed = Arc::new(AtomicBool::new(false));
        let observer = disposed.clone();
        let guard = GeneralBoxedGuard::new(move || observer.store(true, Ordering::SeqCst));

        let result = start_manual_update(&shutdown, &cleanup, async move {
            let _guard = guard;
            panic!("flash started after shutdown admission");
        });

        assert!(result.is_err());
        assert!(disposed.load(Ordering::SeqCst));
        assert!(cleanup.peek(Vec::is_empty));
        let _ = requests.await.unwrap();
    }
}

#[tokio::test]
async fn failure_releases_power_admission_before_the_result_is_observed() {
    let (shutdown, requests) = channel();
    let cleanup = CleanupTasks::new(Vec::new());
    let completion = start_manual_update(&shutdown, &cleanup, async {
        Err(Error::new(
            eyre!("controlled flash failure"),
            ErrorKind::Firmware,
        ))
    })
    .unwrap();

    assert_eq!(
        completion.await.unwrap().unwrap_err().kind,
        ErrorKind::Firmware
    );
    send_shutdown(&shutdown, power(false)).unwrap();
    assert!(!requests.await.unwrap().unwrap().restart);
    drain_cleanup(&cleanup).await;
}

#[tokio::test]
async fn a_panicked_flash_releases_its_reservation() {
    let (shutdown, requests) = channel();
    let cleanup = CleanupTasks::new(Vec::new());
    let completion = start_manual_update(&shutdown, &cleanup, async {
        panic!("controlled flash panic");
    })
    .unwrap();

    assert!(completion.await.is_err());
    send_shutdown(&shutdown, power(false)).unwrap();
    assert!(!requests.await.unwrap().unwrap().restart);
    drain_cleanup(&cleanup).await;
}

#[tokio::test]
async fn daemon_exit_still_joins_an_accepted_flash() {
    let (shutdown, requests) = channel();
    let cleanup = CleanupTasks::new(Vec::new());
    let (release, released) = oneshot::channel();
    let completion = start_manual_update(&shutdown, &cleanup, async move {
        released.await.unwrap();
        Ok(())
    })
    .unwrap();
    send_shutdown(&shutdown, None).unwrap();
    assert!(requests.await.unwrap().is_none());
    let mut drain = Box::pin(drain_cleanup(&cleanup));

    assert!(poll!(drain.as_mut()).is_pending());
    assert!(send_shutdown(&shutdown, power(true)).is_err());
    release.send(()).unwrap();
    drain.await;
    completion.await.unwrap().unwrap();
}

#[tokio::test]
async fn flash_and_power_admission_have_exactly_one_winner() {
    for restart in [false, true] {
        let (shutdown, mut requests) = channel();
        let cleanup = Arc::new(CleanupTasks::new(Vec::new()));
        let barrier = Arc::new(Barrier::new(3));
        let (release, released) = oneshot::channel();
        let flashing = {
            let shutdown = shutdown.clone();
            let cleanup = cleanup.clone();
            let barrier = barrier.clone();
            tokio::spawn(async move {
                barrier.wait().await;
                start_manual_update(&shutdown, &cleanup, async move {
                    released.await.unwrap();
                    Ok(())
                })
            })
        };
        let powering = {
            let shutdown = shutdown.clone();
            let barrier = barrier.clone();
            tokio::spawn(async move {
                barrier.wait().await;
                send_shutdown(&shutdown, power(restart))
            })
        };
        barrier.wait().await;
        let flash = flashing.await.unwrap();
        let power = powering.await.unwrap();

        assert_ne!(flash.is_ok(), power.is_ok());
        if let Ok(completion) = flash {
            assert!(matches!(
                requests.try_recv(),
                Err(oneshot::error::TryRecvError::Empty)
            ));
            release.send(()).unwrap();
            completion.await.unwrap().unwrap();
        } else {
            assert_eq!(requests.await.unwrap().unwrap().restart, restart);
        }
        drain_cleanup(&cleanup).await;
    }
}
