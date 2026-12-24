use patch_db::ModelExt;

use super::super::recovery_tests::{commit, console_hash, database, variable};
use super::*;
use crate::account::AccountInfo;
use crate::util::Invoke;
use crate::util::crypto::gen_nistp256;
use crate::util::serde::Pem;

const OLD: &str = "fixture-old";
const CURRENT: &str = "  current password\n";

pub(super) async fn enrollment(
    db: &TypedPatchDb<Database>,
    certificate: Option<&Path>,
) -> Enrollment {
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

pub(super) fn authorities(enrollment: &Enrollment) -> serde_json::Value {
    let mut value = serde_json::to_value(enrollment).unwrap();
    value.as_object_mut().unwrap().remove("state");
    value.as_object_mut().unwrap().remove("approval_code");
    value
}

#[tokio::test]
async fn public_status_keeps_setup_intent_and_memory_policy_separate_from_protection() {
    let root = tempfile::tempdir().unwrap();
    let (db, _) = database(root.path()).await;
    let status = crate::fde::api::status_intent(&db.peek().await).unwrap();
    assert!(!status.enable_requested);
    assert_eq!(status.setup_state, None);
    assert!(!status.memory_restricted);
    assert!(!status.protection_active);
    let mut record = enrollment(&db, None).await;
    for state in [
        SetupState::Enabling,
        SetupState::Pausing,
        SetupState::Paused,
    ] {
        record.state = state;
        db.mutate(|db| {
            db.as_private_mut()
                .as_fde_enrollment_mut()
                .ser(&Some(record.clone()))
        })
        .await
        .result
        .unwrap();
        let snapshot = db.peek().await;
        let status = crate::fde::api::status_intent(&snapshot).unwrap();
        assert!(status.enable_requested);
        assert_eq!(status.setup_state, Some(state));
        assert!(status.memory_restricted);
        assert!(!status.protection_active);
        assert!(status.progress.is_none());
        let wire = serde_json::to_value(status).unwrap();
        assert_eq!(wire["setupState"], serde_json::to_value(state).unwrap());
        assert_eq!(wire["protectionActive"], false);
        assert!(!wire.to_string().contains("PRIVATE KEY"));
        assert_eq!(
            serde_json::to_value(
                snapshot
                    .as_private()
                    .as_fde_enrollment()
                    .de()
                    .unwrap()
                    .unwrap()
            )
            .unwrap(),
            serde_json::to_value(&record).unwrap()
        );
    }
}

#[tokio::test]
async fn public_status_reads_intent_without_decoding_private_authorities() {
    let root = tempfile::tempdir().unwrap();
    let (db, _) = database(root.path()).await;
    enrollment(&db, None).await;
    db.mutate(|db| {
        let mut enrollment = db.as_private_mut().as_fde_enrollment_mut();
        let fields = enrollment.as_value_mut().as_object_mut().unwrap();
        for key in ["image_key", "manifest_key", "policy_key", "administrator"] {
            fields.insert(key.into(), "opaque private authority".into());
        }
        Ok(())
    })
    .await
    .result
    .unwrap();
    let snapshot = db.peek().await;
    assert!(snapshot.as_private().as_fde_enrollment().de().is_err());
    let status = crate::fde::api::status_intent(&snapshot).unwrap();
    assert_eq!(status.setup_state, Some(SetupState::Enabling));
    assert!(status.memory_restricted);
    assert!(!status.protection_active);
    assert!(
        super::super::EnrollmentObservation::read(&snapshot)
            .unwrap()
            .is_some()
    );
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
    for efi in [false, true] {
        assert!(
            !finish_pause_with(
                &db,
                efi,
                async { panic!("no credential is needed without pause intent") },
                async { panic!("no request lease is needed without pause intent") },
            )
            .await
            .unwrap()
        );
    }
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

#[test]
fn protected_boot_refuses_setup_pause() {
    use crate::fde::initramfs::BootMode;
    require_pause_mode(BootMode::Ordinary).unwrap();
    assert!(require_pause_mode(BootMode::Protected).is_err());
}

#[tokio::test]
async fn unavailable_firmware_pause_retires_only_local_request_ownership() {
    let root = tempfile::tempdir().unwrap();
    let (db, _) = database(root.path()).await;
    let original = enrollment(&db, None).await;
    request_pause(&db, OLD).await.unwrap();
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
    let firmware = root.path().join("firmware-request");
    std::fs::write(&firmware, b"unrelated firmware state").unwrap();
    drop(request);
    drop(db);
    let db = TypedPatchDb::<Database>::load(
        PatchDb::open(root.path().join("account.db")).await.unwrap(),
    )
    .await
    .unwrap();
    assert!(
        finish_pause_with(
            &db,
            false,
            async { panic!("local recovery must not request a console credential") },
            MokRequest::in_fixture(root.path()),
        )
        .await
        .unwrap()
    );
    let request = MokRequest::in_fixture(root.path()).await.unwrap();
    let paused = db
        .peek()
        .await
        .as_private()
        .as_fde_enrollment()
        .de()
        .unwrap()
        .unwrap();
    assert_eq!(paused.state, SetupState::Paused);
    assert_eq!(paused.approval_code, None);
    assert_eq!(authorities(&paused), authorities(&original));
    assert!(!journal.exists());
    assert!(!request.setup().withdrawal_pending().await.unwrap());
    assert_eq!(
        std::fs::read(firmware).unwrap(),
        b"unrelated firmware state"
    );
}

#[tokio::test]
async fn failed_local_request_recovery_keeps_pause_intent_for_retry() {
    let root = tempfile::tempdir().unwrap();
    let (db, _) = database(root.path()).await;
    enrollment(&db, None).await;
    request_pause(&db, OLD).await.unwrap();
    let request = MokRequest::in_fixture(root.path()).await.unwrap();
    let directory = root.path().join("reservation");
    std::fs::create_dir_all(&directory).unwrap();
    let journal = directory.join("withdrawal.json");
    std::fs::write(&journal, b"invalid journal").unwrap();
    drop(request);
    let result = finish_pause_with(
        &db,
        false,
        async { panic!("local recovery must not request a console credential") },
        MokRequest::in_fixture(root.path()),
    )
    .await;
    assert!(matches!(result, Err(error) if error.kind == ErrorKind::Filesystem));
    assert!(pause_pending(&db.peek().await).unwrap());
    assert_eq!(std::fs::read(&journal).unwrap(), b"invalid journal");
    std::fs::write(&journal, br#"{"stage":"handoff"}"#).unwrap();
    assert!(
        finish_pause_with(
            &db,
            false,
            async { panic!("local recovery must not request a console credential") },
            MokRequest::in_fixture(root.path()),
        )
        .await
        .unwrap()
    );
    assert!(!pause_pending(&db.peek().await).unwrap());
    assert!(!journal.exists());
}

#[tokio::test]
async fn locked_console_keeps_pause_intent_and_never_takes_the_request_lease() {
    let root = tempfile::tempdir().unwrap();
    let (db, _) = database(root.path()).await;
    enrollment(&db, None).await;
    request_pause(&db, OLD).await.unwrap();
    std::fs::write(root.path().join("etc/shadow"), "start9:!:0:0:99999:7:::\n").unwrap();
    let result = finish_pause_with(&db, true, current_console_hash(root.path()), async {
        panic!("a missing credential must fail before the request lease")
    })
    .await;
    assert!(matches!(result, Err(error) if error.kind == ErrorKind::IncorrectPassword));
    assert!(pause_pending(&db.peek().await).unwrap());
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
async fn access_keeps_failed_console_repair_and_suppresses_pause_completion() {
    let root = tempfile::tempdir().unwrap();
    let (db, account) = database(root.path()).await;
    enrollment(&db, None).await;
    request_pause(&db, OLD).await.unwrap();
    commit(&db, &account, CURRENT).await;
    std::fs::write(root.path().join("etc/shadow"), "malformed start9\n").unwrap();
    let request = MokRequest::in_fixture(root.path()).await.unwrap();
    assert!(current_console_hash(root.path()).await.is_err());
    assert!(!request.setup().withdrawal_pending().await.unwrap());
    drop(request);
    assert_eq!(recover_on_access(&db, root.path()).await, None);
    assert!(pause_pending(&db.peek().await).unwrap());
}

#[tokio::test]
#[ignore = "requires the native mokutil component fixture"]
async fn native_completed_setup_requests_lost_keys_under_a_fresh_approval_code() {
    use crate::fde::enrollment::{
        CertificatePurpose, observe_certificates, persist, request_missing,
    };

    let root = std::path::PathBuf::from(std::env::var_os("FDE_MOK_NATIVE_ROOT").unwrap());
    let (db, _) = database(&root).await;
    let mut completed = enrollment(&db, Some(&root.join("other.der"))).await;
    completed.approval_code = None;
    persist(&db, &completed).await.unwrap();
    let before = authorities(&completed);
    let required = || {
        vec![
            (CertificatePurpose::Image, root.join("other.der")),
            (CertificatePurpose::Modules, root.join("certificate.der")),
        ]
    };
    let request = MokRequest::in_fixture(&root).await.unwrap();
    let auth = variable(&root, "MokAuth");
    std::fs::remove_file(&auth).unwrap();
    std::fs::create_dir(&auth).unwrap();
    assert!(
        request_missing(&db, &request, &mut completed, &required())
            .await
            .is_err()
    );
    let code = completed.approval_code.clone().unwrap();
    assert_eq!(code.len(), 16);
    assert_eq!(authorities(&completed), before);
    assert_eq!(
        request.setup().owned_pending(&request).await.unwrap(),
        vec![root.join("reservation/enrollment.der")]
    );
    assert_eq!(
        observe_certificates(&request, Some(code.clone()), required())
            .await
            .unwrap()
            .approval_code,
        None
    );
    drop(request);
    drop(db);
    let db = TypedPatchDb::<Database>::load(PatchDb::open(root.join("account.db")).await.unwrap())
        .await
        .unwrap();
    completed = db
        .peek()
        .await
        .as_private()
        .as_fde_enrollment()
        .de()
        .unwrap()
        .unwrap();
    assert_eq!(completed.approval_code.as_deref(), Some(code.as_str()));
    std::fs::remove_dir(&auth).unwrap();
    let request = MokRequest::in_fixture(&root).await.unwrap();
    request_missing(&db, &request, &mut completed, &required())
        .await
        .unwrap();
    assert_eq!(completed.approval_code.as_deref(), Some(code.as_str()));
    assert_eq!(authorities(&completed), before);
    let progress = observe_certificates(&request, Some(code.clone()), required())
        .await
        .unwrap();
    assert_eq!(progress.approval_code.as_deref(), Some(code.as_str()));
    assert!(!progress.firmware_enrolled);
    let pending = variable(&root, "MokNew");
    std::fs::rename(&pending, variable(&root, "MokListRT")).unwrap();
    completed.approval_code = None;
    persist(&db, &completed).await.unwrap();
    let authentication = std::fs::read(&auth).unwrap();
    request_missing(&db, &request, &mut completed, &required())
        .await
        .unwrap();
    assert_eq!(completed.approval_code, None);
    assert!(!pending.exists());
    assert_eq!(std::fs::read(&auth).unwrap(), authentication);
    assert_eq!(authorities(&completed), before);
}

#[tokio::test]
#[ignore = "requires the native mokutil component fixture"]
async fn native_completed_setup_refreshes_a_preexisting_module_only_request() {
    use crate::fde::enrollment::{
        CertificatePurpose, observe_certificates, persist, request_missing,
    };

    let root = std::path::PathBuf::from(std::env::var_os("FDE_MOK_NATIVE_ROOT").unwrap());
    let (db, _) = database(&root).await;
    let mut completed = enrollment(&db, Some(&root.join("other.der"))).await;
    completed.approval_code = None;
    persist(&db, &completed).await.unwrap();
    let before = authorities(&completed);
    let request = MokRequest::in_fixture(&root).await.unwrap();
    let pending = variable(&root, "MokNew");
    let auth = variable(&root, "MokAuth");
    let module_request = std::fs::read(&pending).unwrap();
    let ordinary_authentication = std::fs::read(&auth).unwrap();
    std::fs::remove_file(&pending).unwrap();
    let hash = std::fs::read_to_string(root.join("new.hash")).unwrap();
    request
        .submit(&[root.join("other.der")], hash.trim())
        .await
        .unwrap();
    let enrolled = variable(&root, "MokListRT");
    std::fs::rename(&pending, &enrolled).unwrap();
    let image_enrollment = std::fs::read(&enrolled).unwrap();
    std::fs::write(&pending, &module_request).unwrap();
    std::fs::write(&auth, &ordinary_authentication).unwrap();
    let required = || {
        vec![
            (CertificatePurpose::Image, root.join("other.der")),
            (CertificatePurpose::Modules, root.join("certificate.der")),
        ]
    };
    request_missing(&db, &request, &mut completed, &required())
        .await
        .unwrap();
    let code = completed.approval_code.clone().unwrap();
    let progress = observe_certificates(&request, Some(code.clone()), required())
        .await
        .unwrap();
    assert_eq!(progress.approval_code.as_deref(), Some(code.as_str()));
    assert!(!progress.firmware_enrolled);
    assert_eq!(std::fs::read(&pending).unwrap(), module_request);
    assert_eq!(std::fs::read(&enrolled).unwrap(), image_enrollment);
    assert_ne!(std::fs::read(&auth).unwrap(), ordinary_authentication);
    assert!(
        request
            .setup()
            .owned_pending(&request)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(authorities(&completed), before);
    let stored = db
        .peek()
        .await
        .as_private()
        .as_fde_enrollment()
        .de()
        .unwrap()
        .unwrap();
    assert_eq!(stored.approval_code, completed.approval_code);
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
        .submit_setup(&[root.join("other.der")], hash.trim(), "approval")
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
    assert!(
        finish_pause_with(&db, true, async { Ok(authenticated_hash.clone()) }, async {
            Ok(request)
        },)
        .await
        .unwrap()
    );
    let request = MokRequest::in_fixture(&root).await.unwrap();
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
