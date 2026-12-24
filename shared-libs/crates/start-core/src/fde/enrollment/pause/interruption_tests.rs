use std::io::Write;
use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};

use super::super::recovery_tests::database;
use super::tests::{authorities, enrollment};
use super::*;

const CHILD: &str = "fde::enrollment::pause::interruption_tests::pause_persistence_child";
const READY: &str = "FDE_PAUSE_PERSISTENCE_READY";

async fn reopen(root: &Path) -> TypedPatchDb<Database> {
    TypedPatchDb::<Database>::load(PatchDb::open(root.join("account.db")).await.unwrap())
        .await
        .unwrap()
}

async fn close(db: TypedPatchDb<Database>) {
    let database = PatchDb::clone(&db);
    drop(db);
    database.close().await;
}

fn ready() {
    std::io::stdout()
        .write_all(format!("{READY}\n").as_bytes())
        .unwrap();
    std::io::stdout().flush().unwrap();
}

async fn interrupt(root: &Path, boundary: &str) {
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            CHILD,
            "--nocapture",
            "--test-threads=1",
        ])
        .env("FDE_PAUSE_PERSISTENCE_ROOT", root)
        .env("FDE_PAUSE_PERSISTENCE_BOUNDARY", boundary)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let line = output
                .next_line()
                .await
                .unwrap()
                .expect("child exited before its boundary");
            // A serial harness prints the test name first on this line.
            if line.ends_with(READY) {
                break;
            }
        }
    })
    .await
    .expect("child did not reach its persistence boundary");
    assert!(child.try_wait().unwrap().is_none());
    child.start_kill().unwrap();
    let status = tokio::time::timeout(Duration::from_secs(10), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.signal(), Some(libc::SIGKILL));
}

async fn recover_local(root: &Path, original: &Enrollment) {
    let db = reopen(root).await;
    let persisted = db
        .peek()
        .await
        .as_private()
        .as_fde_enrollment()
        .de()
        .unwrap()
        .unwrap();
    assert_eq!(persisted.state, SetupState::Pausing);
    assert_eq!(persisted.approval_code, original.approval_code);
    assert!(authorities(&persisted) == authorities(original));
    assert!(
        finish_pause_with(
            &db,
            false,
            async { panic!("local recovery must not read a console credential") },
            MokRequest::in_fixture(root),
        )
        .await
        .unwrap()
    );
    close(db).await;

    let db = reopen(root).await;
    let paused = db
        .peek()
        .await
        .as_private()
        .as_fde_enrollment()
        .de()
        .unwrap()
        .unwrap();
    assert_eq!(paused.state, SetupState::Paused);
    assert!(paused.approval_code.is_none());
    assert!(authorities(&paused) == authorities(original));
    close(db).await;
}

#[tokio::test]
async fn process_death_after_pause_intent_preserves_authority_and_recovers() {
    let root = tempfile::tempdir().unwrap();
    let (db, _) = database(root.path()).await;
    let original = enrollment(&db, None).await;
    close(db).await;

    interrupt(root.path(), "intent-committed").await;
    recover_local(root.path(), &original).await;
}

#[tokio::test]
async fn process_death_before_paused_commit_retries_completed_local_withdrawal() {
    let root = tempfile::tempdir().unwrap();
    let (db, _) = database(root.path()).await;
    let original = enrollment(&db, None).await;
    let request = MokRequest::in_fixture(root.path()).await.unwrap();
    request
        .setup()
        .reserve(
            &request,
            &original.image_certificate.to_der().unwrap(),
            None,
            Some("approval"),
        )
        .await
        .unwrap();
    let journal = root.path().join("reservation/withdrawal.json");
    std::fs::write(&journal, br#"{"stage":"handoff"}"#).unwrap();
    drop(request);
    close(db).await;

    interrupt(root.path(), "local-withdrawal-completed").await;
    assert!(!journal.exists());
    assert!(!root.path().join("reservation/enrollment.der").exists());
    recover_local(root.path(), &original).await;
}

#[tokio::test]
#[ignore = "controlled child for pause persistence interruption tests"]
async fn pause_persistence_child() {
    let root = std::path::PathBuf::from(std::env::var_os("FDE_PAUSE_PERSISTENCE_ROOT").unwrap());
    let db = reopen(&root).await;
    request_pause(&db, "fixture-old").await.unwrap();
    match std::env::var("FDE_PAUSE_PERSISTENCE_BOUNDARY")
        .unwrap()
        .as_str()
    {
        "intent-committed" => {
            ready();
            std::future::pending::<()>().await;
        }
        "local-withdrawal-completed" => {
            let request = MokRequest::in_fixture(&root).await.unwrap();
            request.forget_setup_without_firmware().await.unwrap();
            let _pause = db.pause_mutations().await;
            let completion = complete_pause(&db);
            tokio::pin!(completion);
            assert!(futures::poll!(&mut completion).is_pending());
            ready();
            completion.await.unwrap();
            panic!("completion passed held mutation admission");
        }
        boundary => panic!("unexpected persistence boundary: {boundary}"),
    }
}
