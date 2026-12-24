use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::*;
use crate::account::AccountInfo;
use crate::db::model::Database;
use crate::util::sync::SyncRwLock;

const OLD: &str = "fixture-old";
const CURRENT: &str = "  current console password\n";

pub(super) async fn database(root: &Path) -> (TypedPatchDb<Database>, SyncRwLock<AccountInfo>) {
    let account = AccountInfo::new(OLD, SystemTime::now(), None).unwrap();
    let initial = Database::init(&account, false, None, None).unwrap();
    let db = TypedPatchDb::load_or_init(
        PatchDb::open(root.join("account.db")).await.unwrap(),
        || async { Ok(initial) },
    )
    .await
    .unwrap();
    std::fs::create_dir_all(root.join("etc")).unwrap();
    std::fs::create_dir_all(root.join("media/startos/config/overlay/etc")).unwrap();
    std::fs::write(
        root.join("etc/shadow"),
        "root:!:1:2:3:4:5:6:7\nstart9:old:0:0:99999:7:::\nkiosk:old:0:0:99999:7:::\n",
    )
    .unwrap();
    (db, SyncRwLock::new(account))
}

pub(super) async fn commit(
    db: &TypedPatchDb<Database>,
    account: &SyncRwLock<AccountInfo>,
    password: &str,
) {
    crate::account::password::commit_password(
        db,
        account,
        &AccountInfo::new(password, SystemTime::now(), None)
            .unwrap()
            .password,
        None,
        password,
    )
    .await
    .unwrap();
}

pub(super) fn console_hash(password: &str) -> Zeroizing<String> {
    Zeroizing::new(crate::util::crypto::shadow_password_hash(password).unwrap())
}

pub(super) fn variable(root: &Path, name: &str) -> PathBuf {
    root.join(format!(
        "efivars/{name}-605dab50-e046-4300-abb6-3dd810dd8b23"
    ))
}

#[tokio::test]
async fn pending_console_recovery_precedes_enrollment_without_a_withdrawal() {
    let root = tempfile::tempdir().unwrap();
    let (db, account) = database(root.path()).await;
    commit(&db, &account, CURRENT).await;
    let request = MokRequest::in_fixture(root.path()).await.unwrap();
    recover_before_enrollment(&db, &request, root.path(), &console_hash(CURRENT))
        .await
        .unwrap();
    assert!(
        db.peek()
            .await
            .as_private()
            .as_pending_shadow()
            .de()
            .unwrap()
            .is_none()
    );
    let hash = crate::auth::start9_password_hash(root.path())
        .await
        .unwrap()
        .unwrap();
    crate::auth::check_shadow_password(&hash, CURRENT).unwrap();
    assert_eq!(
        std::fs::read(root.path().join("etc/shadow")).unwrap(),
        std::fs::read(root.path().join("media/startos/config/overlay/etc/shadow")).unwrap(),
    );
    assert!(!request.setup().withdrawal_pending().await.unwrap());
}

#[tokio::test]
#[ignore = "requires the native mokutil component fixture"]
async fn native_enrollment_recovery_repairs_console_and_withdrawal_before_reserving() {
    let root = PathBuf::from(std::env::var_os("FDE_MOK_NATIVE_ROOT").unwrap());
    let (db, account) = database(&root).await;
    let request = MokRequest::in_fixture(&root).await.unwrap();
    let image = std::fs::read(root.join("other.der")).unwrap();
    let modules = std::fs::read(root.join("certificate.der")).unwrap();
    request
        .setup()
        .reserve(&request, &image, Some(&modules), Some("approval"))
        .await
        .unwrap();
    let old_hash = std::fs::read_to_string(root.join("password-hash")).unwrap();
    request
        .submit_setup(&[root.join("other.der")], old_hash.trim(), "approval")
        .await
        .unwrap();
    let enrolled = std::fs::read(variable(&root, "MokNew")).unwrap();
    std::fs::write(variable(&root, "MokListRT"), &enrolled).unwrap();
    let auth = variable(&root, "MokAuth");
    std::fs::remove_file(&auth).unwrap();
    std::fs::create_dir(&auth).unwrap();
    assert!(request.withdraw_setup(old_hash.trim()).await.is_err());
    assert!(request.setup().withdrawal_pending().await.unwrap());
    assert!(
        request
            .setup()
            .reserve(&request, &image, None, Some("approval"))
            .await
            .is_err()
    );
    let residual = std::fs::read(variable(&root, "MokNew")).unwrap();
    commit(&db, &account, CURRENT).await;
    assert!(
        recover_before_enrollment(&db, &request, &root, &console_hash(CURRENT))
            .await
            .is_err()
    );
    assert!(
        db.peek()
            .await
            .as_private()
            .as_pending_shadow()
            .de()
            .unwrap()
            .is_none()
    );
    let previous_hash = crate::auth::start9_password_hash(&root)
        .await
        .unwrap()
        .unwrap();
    crate::auth::check_shadow_password(&previous_hash, CURRENT).unwrap();
    assert_eq!(std::fs::read(variable(&root, "MokNew")).unwrap(), residual);
    drop(request);
    drop(db);
    std::fs::remove_dir(&auth).unwrap();
    let db = TypedPatchDb::<Database>::load(PatchDb::open(root.join("account.db")).await.unwrap())
        .await
        .unwrap();
    commit(&db, &account, "latest password").await;
    let request = MokRequest::in_fixture(&root).await.unwrap();
    let verified_hash = console_hash("latest password");
    recover_before_enrollment(&db, &request, &root, &verified_hash)
        .await
        .unwrap();
    let latest_hash = crate::auth::start9_password_hash(&root)
        .await
        .unwrap()
        .unwrap();
    crate::auth::check_shadow_password(&latest_hash, "latest password").unwrap();
    assert_ne!(previous_hash, latest_hash);
    assert!(!request.setup().withdrawal_pending().await.unwrap());
    assert_eq!(std::fs::read(variable(&root, "MokNew")).unwrap(), residual);
    assert_eq!(
        std::fs::read(variable(&root, "MokListRT")).unwrap(),
        enrolled
    );
    let observed_auth = std::fs::read(&auth).unwrap();
    let expected_hash = root.join("expected.hash");
    write_file_private_atomic(&expected_hash, &verified_hash)
        .await
        .unwrap();
    Command::new("mokutil")
        .args(["--refresh-import-auth", "--hash-file"])
        .arg(&expected_hash)
        .invoke(ErrorKind::Bios)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&auth).unwrap(), observed_auth);
    request
        .setup()
        .reserve(&request, &image, Some(&modules), Some("approval"))
        .await
        .unwrap();
    assert!(
        request
            .import_pending(&root.join("certificate.der"))
            .await
            .unwrap()
    );
    assert!(
        !request
            .import_pending(&root.join("other.der"))
            .await
            .unwrap()
    );
}

#[tokio::test]
#[ignore = "requires the native mokutil component fixture"]
async fn native_enrollment_recovery_requires_console_repair_but_not_an_unlocked_console() {
    let root = PathBuf::from(std::env::var_os("FDE_MOK_NATIVE_ROOT").unwrap());
    let (db, account) = database(&root).await;
    let request = MokRequest::in_fixture(&root).await.unwrap();
    request
        .setup()
        .reserve(
            &request,
            &std::fs::read(root.join("other.der")).unwrap(),
            None,
            Some("approval"),
        )
        .await
        .unwrap();
    let auth = variable(&root, "MokAuth");
    std::fs::remove_file(&auth).unwrap();
    std::fs::create_dir(&auth).unwrap();
    assert!(request.withdraw_setup("unused").await.is_err());
    std::fs::remove_dir(&auth).unwrap();
    commit(&db, &account, CURRENT).await;
    std::fs::write(root.join("etc/shadow"), "start9:broken\n").unwrap();
    let pending = std::fs::read(variable(&root, "MokNew")).unwrap();
    assert!(
        recover_before_enrollment(&db, &request, &root, &console_hash(CURRENT))
            .await
            .is_err()
    );
    assert!(
        db.peek()
            .await
            .as_private()
            .as_pending_shadow()
            .de()
            .unwrap()
            .is_some()
    );
    assert!(request.setup().withdrawal_pending().await.unwrap());
    assert!(!auth.exists());
    assert_eq!(std::fs::read(variable(&root, "MokNew")).unwrap(), pending);
    db.mutate(|db| {
        db.as_private_mut()
            .as_pending_shadow_mut()
            .ser(&None::<crate::account::password::PendingShadow>)
    })
    .await
    .result
    .unwrap();
    let locked = "start9:!:0:0:99999:7:::\n";
    std::fs::write(root.join("etc/shadow"), locked).unwrap();
    let verified_hash = console_hash(CURRENT);
    recover_before_enrollment(&db, &request, &root, &verified_hash)
        .await
        .unwrap();
    assert!(!request.setup().withdrawal_pending().await.unwrap());
    assert!(auth.is_file());
    assert_eq!(std::fs::read(variable(&root, "MokNew")).unwrap(), pending);
    assert_eq!(
        std::fs::read_to_string(root.join("etc/shadow")).unwrap(),
        locked
    );
    let observed = std::fs::read(&auth).unwrap();
    let expected = root.join("expected.hash");
    write_file_private_atomic(&expected, &verified_hash)
        .await
        .unwrap();
    Command::new("mokutil")
        .args(["--refresh-import-auth", "--hash-file"])
        .arg(&expected)
        .invoke(ErrorKind::Bios)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&auth).unwrap(), observed);
}
