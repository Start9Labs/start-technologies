use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

use patch_db::ModelExt;

use super::*;
use crate::account::AccountInfo;
use crate::util::Invoke;
use crate::util::sync::SyncRwLock;

// The caller supplies a closed database copy and exclusively owns the fresh destination.
async fn stage_pause(
    source: &Path,
    destination: &Path,
    password: &str,
    enrollment: Enrollment,
) -> Result<(), Error> {
    std::fs::DirBuilder::new().mode(0o700).create(destination)?;
    for source in PatchDb::storage_paths(source) {
        match std::fs::symlink_metadata(&source) {
            Ok(metadata) => {
                assert!(metadata.is_file(), "fixture input must be a regular file");
                crate::util::io::copy_file(&source, destination.join(source.file_name().unwrap()))
                    .await?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    let path = destination.join(source.file_name().unwrap());
    let database = PatchDb::open(&path).await?;
    let result = async {
        let db = TypedPatchDb::<Database>::load_unchecked(database.clone());
        let snapshot = db.peek().await;
        let private = snapshot.as_private();
        assert!(private.as_fde_enrollment().de()?.is_none());
        assert!(private.as_luks_credentials().de()?.is_none());
        assert!(private.as_pending_shadow().de()?.is_none());
        let hash = private.as_password().de()?;
        crate::auth::check_password_async(&hash, password).await?;
        let account = SyncRwLock::new(AccountInfo::load(&snapshot)?);
        crate::account::password::commit_password(&db, &account, &hash, None, password).await?;
        db.mutate(|db| {
            db.as_private_mut()
                .as_fde_enrollment_mut()
                .ser(&Some(enrollment))
        })
        .await
        .result?;
        super::request_pause(&db, password).await?;
        Ok::<_, Error>(())
    }
    .await;
    database.close().await;
    result?;
    crate::util::io::open_file(&path).await?.sync_all().await?;
    crate::util::io::open_file(destination)
        .await?
        .sync_all()
        .await?;
    Ok(())
}

#[tokio::test]
async fn staged_daemon_pause_preserves_the_closed_source_and_existing_account() {
    let root = tempfile::tempdir().unwrap();
    let (db, _) = super::super::recovery_tests::database(root.path()).await;
    let mut record = super::tests::enrollment(&db, None).await;
    record.administrator = None;
    db.mutate(|db| {
        db.as_private_mut()
            .as_fde_enrollment_mut()
            .ser(&None::<Enrollment>)
    })
    .await
    .result
    .unwrap();
    let mut before = db.peek().await.as_value().clone();
    drop(db);
    let source = root.path().join("account.db");
    let original: Vec<_> = PatchDb::storage_paths(&source)
        .into_iter()
        .map(|path| std::fs::read(path).ok())
        .collect();
    let destination = root.path().join("staged");
    stage_pause(&source, &destination, "fixture-old", record.clone())
        .await
        .unwrap();
    let db = TypedPatchDb::<Database>::load(
        PatchDb::open(destination.join("account.db")).await.unwrap(),
    )
    .await
    .unwrap();
    let snapshot = db.peek().await;
    assert!(super::pause_pending(&snapshot).unwrap());
    assert!(
        snapshot
            .as_private()
            .as_pending_shadow()
            .de()
            .unwrap()
            .is_some()
    );
    let staged = snapshot
        .as_private()
        .as_fde_enrollment()
        .de()
        .unwrap()
        .unwrap();
    assert_eq!(
        super::tests::authorities(&staged),
        super::tests::authorities(&record)
    );
    let mut remaining = snapshot.as_value().clone();
    for value in [&mut remaining, &mut before] {
        let private = value
            .as_object_mut()
            .unwrap()
            .get_mut("private")
            .unwrap()
            .as_object_mut()
            .unwrap();
        for name in ["fdeEnrollment", "pendingShadow"] {
            private.remove(name);
        }
    }
    assert_eq!(remaining, before);
    for (path, bytes) in PatchDb::storage_paths(&source).into_iter().zip(original) {
        assert_eq!(std::fs::read(path).ok(), bytes);
    }
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(destination).unwrap().permissions().mode() & 0o777,
        0o700
    );
}

#[tokio::test]
#[ignore = "requires the native ukify fixture with private RAM and configuration directories"]
async fn native_daemon_pause_copy_uses_fresh_authorities_without_firmware_requests() {
    let root = tempfile::tempdir().unwrap();
    let (db, _) = super::super::recovery_tests::database(root.path()).await;
    drop(db);
    let source = root.path().join("account.db");
    let original: Vec<_> = PatchDb::storage_paths(&source)
        .into_iter()
        .map(|path| std::fs::read(path).ok())
        .collect();
    let destination = root.path().join("staged");
    let password = root.path().join("password");
    crate::util::io::write_file_private_atomic(&password, b"fixture-old")
        .await
        .unwrap();
    assert!(!Path::new("/media/startos/config/fde").exists());
    let output = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "fde::enrollment::pause::daemon_fixture::prepare_daemon_pending_pause_copy",
        ])
        .env("FDE_DAEMON_FIXTURE", "offline-copy")
        .env("FDE_DAEMON_DATABASE_COPY", &source)
        .env("FDE_DAEMON_STAGE", &destination)
        .env("FDE_DAEMON_PASSWORD_FILE", &password)
        .invoke(ErrorKind::Unknown)
        .await
        .unwrap();
    assert!(
        String::from_utf8(output)
            .unwrap()
            .contains("test result: ok. 1 passed;")
    );
    let db = TypedPatchDb::<Database>::load(
        PatchDb::open(destination.join("account.db")).await.unwrap(),
    )
    .await
    .unwrap();
    let snapshot = db.peek().await;
    let enrollment = snapshot
        .as_private()
        .as_fde_enrollment()
        .de()
        .unwrap()
        .unwrap();
    enrollment.image_key.rsa().unwrap();
    assert!(
        enrollment
            .image_key
            .public_eq(enrollment.image_certificate.public_key().unwrap().as_ref())
    );
    assert!(enrollment.administrator.is_none());
    assert!(super::pause_pending(&snapshot).unwrap());
    assert!(
        snapshot
            .as_private()
            .as_pending_shadow()
            .de()
            .unwrap()
            .is_some()
    );
    crate::account::password::recover_shadow_in(&db, root.path())
        .await
        .unwrap();
    let hash = crate::auth::start9_password_hash(root.path())
        .await
        .unwrap()
        .unwrap();
    crate::auth::check_shadow_password(&hash, "fixture-old").unwrap();
    for (path, bytes) in PatchDb::storage_paths(&source).into_iter().zip(original) {
        assert_eq!(std::fs::read(path).ok(), bytes);
    }
    assert!(!Path::new("/media/startos/config/fde").exists());
}

#[tokio::test]
#[ignore = "prepares a private offline database copy for managed daemon lifecycle verification"]
async fn prepare_daemon_pending_pause_copy() {
    assert_eq!(
        std::env::var("FDE_DAEMON_FIXTURE").as_deref(),
        Ok("offline-copy")
    );
    let source = std::path::PathBuf::from(std::env::var_os("FDE_DAEMON_DATABASE_COPY").unwrap());
    let destination = std::path::PathBuf::from(std::env::var_os("FDE_DAEMON_STAGE").unwrap());
    let password_file =
        std::path::PathBuf::from(std::env::var_os("FDE_DAEMON_PASSWORD_FILE").unwrap());
    let password = crate::util::io::read_secret_file(
        crate::util::io::open_file(&password_file).await.unwrap(),
    )
    .await
    .unwrap();
    let password = std::str::from_utf8(&password).unwrap();
    let enrollment = Enrollment::generate(Path::new("/run")).await.unwrap();
    stage_pause(&source, &destination, password, enrollment)
        .await
        .unwrap();
}
