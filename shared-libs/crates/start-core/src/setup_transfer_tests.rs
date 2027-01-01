use serde_json::{Value as JsonValue, json};

use super::*;

fn signing_record() -> JsonValue {
    json!({
        "image_key": "opaque-image-key",
        "image_certificate": "opaque-image-certificate",
        "manifest_key": "opaque-manifest-key",
        "policy_key": "opaque-policy-key",
        "approval_code": "pending-firmware-code",
        "futureField": {"preserved": true}
    })
}

fn source_database(administrator_stage: &str, credential_stage: &str) -> JsonValue {
    let slots = json!({"volumes": [
        {"id": {"mapperName": "STARTOS_SOURCE_main", "uuid": "source-main"}, "slots": [0]},
        {"id": {"mapperName": "STARTOS_SOURCE_package-data", "uuid": "source-packages"}, "slots": [0]}
    ]});
    let administrator = match administrator_stage {
        "installing" => json!({
            "stage": "installing",
            "plan": {"defaults": slots, "baseSlots": [[0], [0]], "targetSlots": [1, 1]},
            "targetHash": "uncommitted-administrator-hash"
        }),
        "installed" => json!({"stage": "installed", "defaultSlots": slots}),
        _ => unreachable!(),
    };
    let plan = json!({"admin": slots, "baseSlots": [[0], [0]], "targetSlots": [1, 1]});
    let credentials = match credential_stage {
        "stable" => json!({"stage": "stable", "admin": slots}),
        "installing" => {
            json!({"stage": "installing", "plan": plan, "targetHash": "uncommitted-password-hash"})
        }
        "retiring" => json!({"stage": "retiring", "plan": plan}),
        _ => unreachable!(),
    };
    serde_json::from_value::<crate::account::LuksCredentials>(credentials.clone()).unwrap();
    serde_json::from_value::<crate::fde::enable::AdministratorSetup>(administrator.clone())
        .unwrap();
    let mut enrollment = signing_record();
    enrollment["administrator"] = administrator;
    json!({
        "private": {
            "fdeEnrollment": enrollment,
            "luksCredentials": credentials,
            "pendingShadow": {"source": "console synchronization must not cross volumes"},
            "password": "committed-account-hash",
            "unrelated": ["account-and-package-state"]
        },
        "public": {"unchanged": true}
    })
}

fn assert_reset(value: &JsonValue) {
    assert!(value["private"]["luksCredentials"].is_null());
    assert!(value["private"]["fdeEnrollment"].is_null());
    assert!(value["private"]["pendingShadow"].is_null());
    assert_eq!(value["private"]["password"], "committed-account-hash");
    assert_eq!(
        value["private"]["unrelated"],
        json!(["account-and-package-state"])
    );
    assert_eq!(value["public"], json!({"unchanged": true}));
}

#[test]
fn transferred_authority_reset_discards_every_slot_stage_and_signing_record() {
    for administrator in ["installing", "installed"] {
        for credentials in ["stable", "installing", "retiring"] {
            let source = source_database(administrator, credentials);
            let mut model = DatabaseModel::from(to_value(&source).unwrap());
            reset_transferred_authorities(&mut model).unwrap();
            assert_reset(&serde_json::to_value(&model).unwrap());
            reset_transferred_authorities(&mut model).unwrap();
            assert_reset(&serde_json::to_value(&model).unwrap());
            assert!(!source["private"]["luksCredentials"].is_null());
            assert!(!source["private"]["fdeEnrollment"]["administrator"].is_null());
        }
    }
}

#[test]
fn ordinary_transfer_reset_does_not_create_enrollment() {
    for enrollment in [None, Some(JsonValue::Null)] {
        let mut value = json!({"private": {"password": "ordinary-account-hash"}});
        if let Some(enrollment) = enrollment {
            value["private"]["fdeEnrollment"] = enrollment;
        }
        let mut model = DatabaseModel::from(to_value(&value).unwrap());
        reset_transferred_authorities(&mut model).unwrap();
        let actual = serde_json::to_value(model).unwrap();
        assert!(actual["private"]["fdeEnrollment"].is_null());
        assert!(actual["private"]["luksCredentials"].is_null());
        assert_eq!(actual["private"]["password"], "ordinary-account-hash");
    }
}

#[test]
fn transferred_authority_reset_does_not_decode_or_reuse_incomplete_enrollment() {
    for enrollment in [
        JsonValue::Null,
        json!("opaque-unreadable-record"),
        json!(["incomplete-authority"]),
        json!({"image_key": "malformed", "approval_code": "source-code"}),
    ] {
        let mut value = source_database("installed", "stable");
        value["private"]["fdeEnrollment"] = enrollment;
        let mut model = DatabaseModel::from(to_value(&value).unwrap());
        reset_transferred_authorities(&mut model).unwrap();
        assert_reset(&serde_json::to_value(model).unwrap());
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn copied_database_reset_persists_without_changing_the_attached_source() {
    let directory = tempfile::tempdir().unwrap();
    let source_path = directory.path().join("source");
    let destination_path = directory.path().join("destination");
    tokio::fs::create_dir(&source_path).await.unwrap();
    let source_value = source_database("installed", "retiring");
    let source = PatchDb::open(source_path.join("embassy.db")).await.unwrap();
    source.put(&ROOT, &source_value).await.unwrap();
    source.close().await;

    let packages = directory.path().join("packages");
    std::fs::create_dir(&packages).unwrap();
    let progress = Counter::new(0, std::sync::atomic::Ordering::Relaxed);
    copy_transferred_data(
        &source_path,
        &packages,
        &destination_path,
        &directory.path().join("destination-packages"),
        &progress,
    )
    .await
    .unwrap();

    let destination = PatchDb::open(destination_path.join("embassy.db"))
        .await
        .unwrap();
    assert_reset(&destination.get::<JsonValue, _, _>(&ROOT).await.unwrap());
    destination.close().await;
    let source = PatchDb::open(source_path.join("embassy.db")).await.unwrap();
    assert_eq!(
        source.get::<JsonValue, _, _>(&ROOT).await.unwrap(),
        source_value
    );
    source.close().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn transfer_recovers_native_backup_without_publishing_source_bound_sidecars() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("main");
    let packages = directory.path().join("packages");
    let destination = directory.path().join("destination");
    let destination_packages = directory.path().join("destination-packages");
    std::fs::create_dir(&source).unwrap();
    std::fs::create_dir_all(packages.join("tmp/private")).unwrap();
    std::fs::write(packages.join("tmp/private/uncommitted"), b"exclude").unwrap();
    std::fs::write(packages.join("package-state"), b"package bytes").unwrap();
    std::fs::write(source.join("ordinary"), b"main bytes").unwrap();
    let database = source.join("embassy.db");
    let db = PatchDb::open(&database).await.unwrap();
    db.put(&ROOT, &source_database("installing", "stable"))
        .await
        .unwrap();
    db.close().await;
    let recovery = directory.path().join("recovery.db");
    let db = PatchDb::open(&recovery).await.unwrap();
    let mut recovered = source_database("installed", "retiring");
    recovered["public"]["recovered"] = json!(true);
    db.put(&ROOT, &recovered).await.unwrap();
    db.close().await;
    std::fs::copy(&recovery, source.join("embassy.bak")).unwrap();
    std::fs::write(source.join("embassy.bak.tmp"), b"incomplete compaction").unwrap();
    std::fs::write(source.join("embassy.failed"), b"failed patches").unwrap();
    let files = PatchDb::storage_paths(&database);
    let original: Vec<_> = files
        .iter()
        .map(|file| std::fs::read(file).unwrap())
        .collect();
    let progress = Counter::new(0, std::sync::atomic::Ordering::Relaxed);
    copy_transferred_data(
        &source,
        &packages,
        &destination,
        &destination_packages,
        &progress,
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(destination.join("ordinary")).unwrap(),
        b"main bytes"
    );
    assert_eq!(
        std::fs::read(destination_packages.join("package-state")).unwrap(),
        b"package bytes"
    );
    assert!(!destination_packages.join("tmp").exists());
    for path in ["embassy.bak", "embassy.bak.tmp", "embassy.failed"] {
        assert!(!destination.join(path).exists(), "{path}");
    }
    for (path, bytes) in files.iter().zip(original) {
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
    let db = PatchDb::open(destination.join("embassy.db")).await.unwrap();
    let actual = db.get::<JsonValue, _, _>(&ROOT).await.unwrap();
    assert!(actual["private"]["fdeEnrollment"].is_null());
    assert!(actual["private"]["luksCredentials"].is_null());
    assert_eq!(actual["public"]["recovered"], json!(true));
    assert_eq!(
        actual["private"]["password"],
        recovered["private"]["password"]
    );
    db.close().await;
    assert_eq!(std::fs::read_dir(&destination).unwrap().count(), 2);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn staged_transfer_has_no_attachable_database_before_reset_publication() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("embassy.db");
    let destination = directory.path().join("destination");
    std::fs::create_dir(&destination).unwrap();
    let db = PatchDb::open(&source).await.unwrap();
    db.put(&ROOT, &source_database("installed", "installing"))
        .await
        .unwrap();
    db.close().await;
    let progress = Counter::new(0, std::sync::atomic::Ordering::Relaxed);
    let staging =
        stage_transferred_database(&PatchDb::storage_paths(&source), &destination, &progress)
            .await
            .unwrap();
    for path in PatchDb::storage_paths(destination.join("embassy.db")) {
        assert!(!path.exists());
    }
    let staged = PatchDb::open(staging.join("embassy.db")).await.unwrap();
    assert_reset(&staged.get::<JsonValue, _, _>(&ROOT).await.unwrap());
    staged.close().await;
    let abandoned = staging.to_path_buf();
    staging.leak();
    assert!(abandoned.join("embassy.db").exists());
    assert!(!destination.join("embassy.db").exists());
}

#[tokio::test]
async fn failed_bulk_or_database_transfer_never_publishes_attachable_authority() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source");
    let packages = directory.path().join("packages");
    std::fs::create_dir(&source).unwrap();
    let db = PatchDb::open(source.join("embassy.db")).await.unwrap();
    db.put(&ROOT, &source_database("installed", "stable"))
        .await
        .unwrap();
    db.close().await;
    let progress = Counter::new(0, std::sync::atomic::Ordering::Relaxed);
    for failure in [
        "missing-packages",
        "invalid-database",
        "redirected-backup",
        "missing-database",
    ] {
        let destination = directory.path().join(failure);
        if failure != "missing-packages" {
            std::fs::create_dir_all(&packages).unwrap();
        }
        if failure == "invalid-database" {
            std::fs::write(source.join("embassy.db"), b"invalid native database").unwrap();
        } else if failure == "redirected-backup" {
            std::os::unix::fs::symlink("embassy.db", source.join("embassy.bak")).unwrap();
        } else if failure == "missing-database" {
            std::fs::remove_file(source.join("embassy.bak")).unwrap();
            std::fs::remove_file(source.join("embassy.db")).unwrap();
        }
        assert!(
            copy_transferred_data(
                &source,
                &packages,
                &destination,
                &directory.path().join(format!("{failure}-packages")),
                &progress,
            )
            .await
            .is_err(),
            "{failure}"
        );
        for path in PatchDb::storage_paths(destination.join("embassy.db")) {
            assert!(!path.exists(), "{}", path.display());
        }
    }
}
