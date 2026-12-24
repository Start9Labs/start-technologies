use super::super::recovery_tests::{commit, console_hash, database, variable};
use super::*;
use crate::account::AccountInfo;
use crate::util::Invoke;
use crate::util::crypto::gen_nistp256;
use crate::util::serde::Pem;

const OLD: &str = "fixture-old";
const CURRENT: &str = "  current password\n";

async fn enrollment(db: &TypedPatchDb<Database>, certificate: Option<&Path>) -> Enrollment {
    let account = AccountInfo::load(&db.peek().await).unwrap();
    let enrollment = Enrollment {
        image_key: Pem(account.root_ca_key),
        image_certificate: Pem(match certificate {
            Some(path) => openssl::x509::X509::from_der(&std::fs::read(path).unwrap()).unwrap(),
            None => account.root_ca_cert,
        }),
        manifest_key: Pem(gen_nistp256().unwrap()),
        policy_key: Pem(gen_nistp256().unwrap()),
        approval_code: Some("retained-approval".to_owned()),
        state: SetupState::Enabling,
        administrator: Some(serde_json::from_value(serde_json::json!({
            "stage": "installed",
            "defaultSlots": {"volumes": [
                {"id": {"mapperName": "fixture_main", "uuid": "original-main"}, "slots": [0]},
                {"id": {"mapperName": "fixture_package-data", "uuid": "original-packages"}, "slots": [0]}
            ]}
        })).unwrap()),
    };
    db.mutate(|db| {
        db.as_private_mut()
            .as_fde_enrollment_mut()
            .ser(&Some(enrollment.clone()))
    })
    .await
    .result
    .unwrap();
    enrollment
}

fn authorities(enrollment: &Enrollment) -> serde_json::Value {
    let mut value = serde_json::to_value(enrollment).unwrap();
    value.as_object_mut().unwrap().remove("state");
    value.as_object_mut().unwrap().remove("approval_code");
    value
}

#[tokio::test]
async fn pause_authenticates_before_persisting_intent_and_survives_database_reopen() {
    let root = tempfile::tempdir().unwrap();
    let (db, _) = database(root.path()).await;
    let original = enrollment(&db, None).await;
    assert!(request_pause(&db, "wrong").await.is_err());
    assert!(!pause_pending(&db.peek().await).unwrap());
    let verified_hash = request_pause(&db, OLD).await.unwrap();
    crate::auth::check_shadow_password(&verified_hash, OLD).unwrap();
    drop(db);
    let db = TypedPatchDb::<Database>::load(
        PatchDb::open(root.path().join("account.db")).await.unwrap(),
    )
    .await
    .unwrap();
    assert!(pause_pending(&db.peek().await).unwrap());
    let mut persisted = db
        .peek()
        .await
        .as_private()
        .as_fde_enrollment()
        .de()
        .unwrap()
        .unwrap();
    assert_eq!(authorities(&persisted), authorities(&original));
    assert!(persisted.resume().is_err());
    assert_eq!(persisted.state, SetupState::Pausing);
}

#[tokio::test]
async fn pause_without_enrollment_never_creates_authority() {
    let root = tempfile::tempdir().unwrap();
    let (db, _) = database(root.path()).await;
    request_pause(&db, OLD).await.unwrap();
    assert!(!recover_pending_pause(&db, root.path()).await.unwrap());
    assert!(
        db.peek()
            .await
            .as_private()
            .as_fde_enrollment()
            .de()
            .unwrap()
            .is_none()
    );
    assert!(!root.path().join("reservation").exists());
}

#[tokio::test]
async fn paused_resume_preserves_authorities_and_rotates_only_the_approval_code() {
    let root = tempfile::tempdir().unwrap();
    let (db, _) = database(root.path()).await;
    let mut original = enrollment(&db, None).await;
    let before = authorities(&original);
    original.state = SetupState::Paused;
    original.approval_code = None;
    assert!(original.resume().unwrap());
    assert_eq!(original.state, SetupState::Enabling);
    assert_eq!(original.approval_code.as_ref().unwrap().len(), 16);
    assert_eq!(authorities(&original), before);
    let code = original.approval_code.clone();
    assert!(!original.resume().unwrap());
    assert_eq!(original.approval_code, code);
    let mut legacy = serde_json::to_value(&original).unwrap();
    legacy.as_object_mut().unwrap().remove("state");
    assert_eq!(
        serde_json::from_value::<Enrollment>(legacy).unwrap().state,
        SetupState::Enabling
    );
}

#[tokio::test]
async fn access_keeps_failed_pause_intent_and_suppresses_console_dependent_work() {
    let root = tempfile::tempdir().unwrap();
    let (db, _) = database(root.path()).await;
    enrollment(&db, None).await;
    request_pause(&db, OLD).await.unwrap();
    std::fs::write(root.path().join("etc/shadow"), "start9:!:0:0:99999:7:::\n").unwrap();
    let request = MokRequest::in_fixture(root.path()).await.unwrap();
    assert!(current_console_hash(root.path()).await.is_err());
    assert!(!request.setup().withdrawal_pending().await.unwrap());
    drop(request);
    assert_eq!(recover_on_access(&db, root.path()).await, None);
    assert!(pause_pending(&db.peek().await).unwrap());
}

#[tokio::test]
#[ignore = "requires the native mokutil component fixture"]
async fn native_application_pause_recovers_before_journal_with_current_credentials() {
    let root = std::path::PathBuf::from(std::env::var_os("FDE_MOK_NATIVE_ROOT").unwrap());
    let (db, account) = database(&root).await;
    let original = enrollment(&db, Some(&root.join("other.der"))).await;
    let request = MokRequest::in_fixture(&root).await.unwrap();
    request
        .setup()
        .reserve(
            &request,
            &std::fs::read(root.join("other.der")).unwrap(),
            Some(&std::fs::read(root.join("certificate.der")).unwrap()),
            original.approval_code.as_deref(),
        )
        .await
        .unwrap();
    let hash = std::fs::read_to_string(root.join("password-hash")).unwrap();
    request
        .submit_setup(&[root.join("other.der")], hash.trim())
        .await
        .unwrap();
    let enrolled = std::fs::read(variable(&root, "MokNew")).unwrap();
    std::fs::write(variable(&root, "MokListRT"), &enrolled).unwrap();
    request_pause(&db, OLD).await.unwrap();
    assert!(!request.setup().withdrawal_pending().await.unwrap());
    drop(request);
    drop(db);
    let db = TypedPatchDb::<Database>::load(PatchDb::open(root.join("account.db")).await.unwrap())
        .await
        .unwrap();
    commit(&db, &account, CURRENT).await;
    let auth = variable(&root, "MokAuth");
    std::fs::remove_file(&auth).unwrap();
    std::fs::create_dir(&auth).unwrap();
    let request = MokRequest::in_fixture(&root).await.unwrap();
    assert!(
        super::super::recover_before_enrollment(&db, &request, &root, &console_hash(CURRENT))
            .await
            .is_err()
    );
    assert!(pause_pending(&db.peek().await).unwrap());
    assert!(
        db.peek()
            .await
            .as_private()
            .as_pending_shadow()
            .de()
            .unwrap()
            .is_none()
    );
    assert!(request.setup().withdrawal_pending().await.unwrap());
    assert!(
        !request
            .import_pending(&root.join("other.der"))
            .await
            .unwrap()
    );
    assert!(
        request
            .import_pending(&root.join("certificate.der"))
            .await
            .unwrap()
    );
    drop(request);
    drop(db);
    std::fs::remove_dir(&auth).unwrap();
    let db = TypedPatchDb::<Database>::load(PatchDb::open(root.join("account.db")).await.unwrap())
        .await
        .unwrap();
    commit(&db, &account, "latest password").await;
    crate::account::password::recover_shadow_in(&db, &root)
        .await
        .unwrap();
    let request = MokRequest::in_fixture(&root).await.unwrap();
    request
        .resume_setup_withdrawal(&current_console_hash(&root).await.unwrap())
        .await
        .unwrap();
    assert!(pause_pending(&db.peek().await).unwrap());
    assert!(!request.setup().withdrawal_pending().await.unwrap());
    drop(request);
    drop(db);
    let db = TypedPatchDb::<Database>::load(PatchDb::open(root.join("account.db")).await.unwrap())
        .await
        .unwrap();
    let request = MokRequest::in_fixture(&root).await.unwrap();
    let verified_hash = console_hash("latest password");
    let locked = "start9:!:0:0:99999:7:::\n";
    std::fs::write(root.join("etc/shadow"), locked).unwrap();
    super::super::recover_before_enrollment(&db, &request, &root, &verified_hash)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("etc/shadow")).unwrap(),
        locked
    );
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
    assert_eq!(authorities(&paused), authorities(&original));
    assert_eq!(
        db.peek().await.as_private().as_password().de().unwrap(),
        account.read().password
    );
    assert_eq!(
        std::fs::read(variable(&root, "MokListRT")).unwrap(),
        enrolled
    );
    assert!(!request.setup().withdrawal_pending().await.unwrap());
    let observed = std::fs::read(&auth).unwrap();
    crate::auth::check_shadow_password(&verified_hash, "latest password").unwrap();
    let expected = root.join("expected.hash");
    crate::util::io::write_file_private_atomic(&expected, &verified_hash)
        .await
        .unwrap();
    tokio::process::Command::new("mokutil")
        .args(["--refresh-import-auth", "--hash-file"])
        .arg(&expected)
        .invoke(ErrorKind::Bios)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&auth).unwrap(), observed);
    drop(request);
    assert_eq!(recover_on_access(&db, &root).await, Some(false));
    let authenticated_hash = request_pause(&db, "latest password").await.unwrap();
    assert!(!pause_pending(&db.peek().await).unwrap());
    let request = MokRequest::in_fixture(&root).await.unwrap();
    super::super::recover_before_enrollment(&db, &request, &root, &authenticated_hash)
        .await
        .unwrap();
    let mut resumed = db
        .peek()
        .await
        .as_private()
        .as_fde_enrollment()
        .de()
        .unwrap()
        .unwrap();
    assert!(resumed.resume().unwrap());
    assert_eq!(authorities(&resumed), authorities(&original));
    request
        .setup()
        .reserve(
            &request,
            &std::fs::read(root.join("other.der")).unwrap(),
            None,
            resumed.approval_code.as_deref(),
        )
        .await
        .unwrap();
    db.mutate(|db| {
        db.as_private_mut()
            .as_fde_enrollment_mut()
            .ser(&Some(resumed))
    })
    .await
    .result
    .unwrap();
    assert!(
        request
            .import_pending(&root.join("certificate.der"))
            .await
            .unwrap()
    );
    let authenticated_hash = request_pause(&db, "latest password").await.unwrap();
    assert!(pause_pending(&db.peek().await).unwrap());
    recover_pause(&db, &request, &authenticated_hash)
        .await
        .unwrap();
    assert!(!pause_pending(&db.peek().await).unwrap());
    assert_eq!(
        std::fs::read_to_string(root.join("etc/shadow")).unwrap(),
        locked
    );
    assert_eq!(
        std::fs::read(variable(&root, "MokListRT")).unwrap(),
        enrolled
    );
    let observed = std::fs::read(&auth).unwrap();
    crate::util::io::write_file_private_atomic(&expected, &authenticated_hash)
        .await
        .unwrap();
    tokio::process::Command::new("mokutil")
        .args(["--refresh-import-auth", "--hash-file"])
        .arg(&expected)
        .invoke(ErrorKind::Bios)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&auth).unwrap(), observed);
    let paused = db
        .peek()
        .await
        .as_private()
        .as_fde_enrollment()
        .de()
        .unwrap()
        .unwrap();
    assert_eq!(paused.state, SetupState::Paused);
    assert_eq!(authorities(&paused), authorities(&original));
}
