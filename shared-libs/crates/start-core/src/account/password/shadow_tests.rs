use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::*;

const OLD: &str = "old console password";
const NEW: &str = "  current console password\n";

struct Fixture {
    directory: tempfile::TempDir,
    db: TypedPatchDb<Database>,
    account: SyncRwLock<AccountInfo>,
}

impl Fixture {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let account = AccountInfo::new(OLD, SystemTime::now(), None).unwrap();
        let initial = Database::init(&account, false, None, None).unwrap();
        let db = TypedPatchDb::load_or_init(
            PatchDb::open(directory.path().join("account.db"))
                .await
                .unwrap(),
            || async { Ok(initial) },
        )
        .await
        .unwrap();
        std::fs::create_dir_all(directory.path().join("etc")).unwrap();
        std::fs::create_dir_all(directory.path().join("media/startos/config/overlay/etc")).unwrap();
        std::fs::write(directory.path().join("etc/shadow"), "root:!:1:2:3:4:5:6:7\nstart9:old:0:0:99999:7:::\nkiosk:old:0:0:99999:7:::\nother:untouched:9:8:7:6:5:4:3\n").unwrap();
        Self {
            directory,
            db,
            account: SyncRwLock::new(account),
        }
    }

    async fn reopen(self) -> Self {
        let Self {
            directory,
            db,
            account,
        } = self;
        drop(db);
        let db = TypedPatchDb::load(
            PatchDb::open(directory.path().join("account.db"))
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        Self {
            directory,
            db,
            account,
        }
    }

    fn root(&self) -> &Path {
        self.directory.path()
    }

    fn active(&self) -> PathBuf {
        self.root().join("etc/shadow")
    }

    fn saved(&self) -> PathBuf {
        self.root().join("media/startos/config/overlay/etc/shadow")
    }

    async fn commit(&self, password: &str) {
        let hash = crate::account::hash_password(password).unwrap();
        commit_password(&self.db, &self.account, &hash, None, password)
            .await
            .unwrap();
        let snapshot = self.db.peek().await;
        let pending = snapshot
            .as_private()
            .as_pending_shadow()
            .de()
            .unwrap()
            .unwrap();
        assert_eq!(pending.account_hash, hash);
        assert_eq!(snapshot.as_private().as_password().de().unwrap(), hash);
        assert!(matches!(pending.update, ShadowUpdate::Hash(_)));
        assert!(!format!("{pending:?}").contains(&hash));
    }

    fn assert_console(&self, password: &str, rejected: &str) {
        for path in [self.active(), self.saved()] {
            let contents = std::fs::read_to_string(path).unwrap();
            assert!(contents.contains("root:!:1:2:3:4:5:6:7\n"));
            assert!(contents.contains("other:untouched:9:8:7:6:5:4:3\n"));
            for user in ["start9", "kiosk"] {
                let hash = contents
                    .lines()
                    .find_map(|line| line.strip_prefix(&format!("{user}:")))
                    .unwrap()
                    .split(':')
                    .next()
                    .unwrap();
                crate::auth::check_shadow_password(hash, password).unwrap();
                assert!(crate::auth::check_shadow_password(hash, rejected).is_err());
            }
        }
    }
}

#[tokio::test]
async fn committed_console_intent_reopens_without_plaintext_and_recovery_is_idempotent() {
    let fixture = Fixture::new().await;
    fixture.commit(NEW).await;
    let old = std::fs::read(fixture.active()).unwrap();
    assert!(
        fixture
            .db
            .peek()
            .await
            .as_private()
            .as_pending_shadow()
            .de()
            .unwrap()
            .is_some()
    );
    let fixture = fixture.reopen().await;
    assert_eq!(std::fs::read(fixture.active()).unwrap(), old);
    assert!(
        recover_shadow_in(&fixture.db, fixture.root())
            .await
            .unwrap()
    );
    fixture.assert_console(NEW, OLD);
    assert!(
        !recover_shadow_in(&fixture.db, fixture.root())
            .await
            .unwrap()
    );
    assert!(
        fixture
            .db
            .peek()
            .await
            .as_private()
            .as_pending_shadow()
            .de()
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn prepared_console_intent_repairs_partial_files_after_failed_write_and_reopen() {
    let fixture = Fixture::new().await;
    fixture.commit(NEW).await;
    std::fs::create_dir(fixture.saved()).unwrap();
    assert!(
        recover_shadow_in(&fixture.db, fixture.root())
            .await
            .is_err()
    );
    let pending = fixture
        .db
        .peek()
        .await
        .as_private()
        .as_pending_shadow()
        .de()
        .unwrap()
        .unwrap();
    let ShadowUpdate::Prepared(prepared) = pending.update else {
        panic!()
    };
    let truncated = &prepared.as_bytes()[..prepared.find("start9:").unwrap() + 9];
    std::fs::write(fixture.active(), truncated).unwrap();
    let fixture = fixture.reopen().await;
    assert!(
        recover_shadow_in(&fixture.db, fixture.root())
            .await
            .is_err()
    );
    std::fs::remove_dir(fixture.saved()).unwrap();
    recover_shadow_in(&fixture.db, fixture.root())
        .await
        .unwrap();
    fixture.assert_console(NEW, OLD);
}

#[tokio::test]
async fn newer_password_commit_replaces_an_older_prepared_console_intent() {
    let fixture = Fixture::new().await;
    fixture.commit(OLD).await;
    std::fs::create_dir(fixture.saved()).unwrap();
    assert!(
        recover_shadow_in(&fixture.db, fixture.root())
            .await
            .is_err()
    );
    fixture.commit(NEW).await;
    std::fs::remove_dir(fixture.saved()).unwrap();
    recover_shadow_in(&fixture.db, fixture.root())
        .await
        .unwrap();
    fixture.assert_console(NEW, OLD);
    crate::auth::check_password(&fixture.account.read().password, NEW).unwrap();
}

#[tokio::test]
async fn superseded_console_intent_never_rewrites_current_files() {
    let fixture = Fixture::new().await;
    fixture.commit(NEW).await;
    let before = std::fs::read(fixture.active()).unwrap();
    let newer = crate::account::hash_password("a separately committed password").unwrap();
    fixture
        .db
        .mutate(|db| db.as_private_mut().as_password_mut().ser(&newer))
        .await
        .result
        .unwrap();
    assert!(
        !recover_shadow_in(&fixture.db, fixture.root())
            .await
            .unwrap()
    );
    assert_eq!(std::fs::read(fixture.active()).unwrap(), before);
    assert!(!fixture.saved().exists());
    assert!(
        fixture
            .db
            .peek()
            .await
            .as_private()
            .as_pending_shadow()
            .de()
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn console_recovery_preserves_projected_aliases_and_unrelated_credentials() {
    use std::os::unix::fs::MetadataExt;

    let fixture = Fixture::new().await;
    std::fs::hard_link(fixture.active(), fixture.saved()).unwrap();
    let inode = std::fs::metadata(fixture.active()).unwrap().ino();
    fixture.commit(NEW).await;
    recover_shadow_in(&fixture.db, fixture.root())
        .await
        .unwrap();
    fixture.assert_console(NEW, OLD);
    assert_eq!(std::fs::metadata(fixture.active()).unwrap().ino(), inode);
    assert_eq!(std::fs::metadata(fixture.saved()).unwrap().ino(), inode);
    std::fs::remove_file(fixture.saved()).unwrap();
    std::os::unix::fs::symlink(fixture.active(), fixture.saved()).unwrap();
    fixture.commit(OLD).await;
    recover_shadow_in(&fixture.db, fixture.root())
        .await
        .unwrap();
    fixture.assert_console(OLD, NEW);
    assert!(
        std::fs::symlink_metadata(fixture.saved())
            .unwrap()
            .is_symlink()
    );
    assert_eq!(std::fs::metadata(fixture.active()).unwrap().ino(), inode);
}

#[tokio::test]
async fn invalid_console_source_preserves_intent_and_existing_saved_bytes() {
    let fixture = Fixture::new().await;
    fixture.commit(NEW).await;
    std::fs::write(fixture.saved(), b"untouched saved credentials").unwrap();
    for source in [
        "start9:malformed\n",
        "root:!:1:2:3:4:5:6:7\n",
        "kiosk:old:0:0:99999:7:::\n",
        "",
    ] {
        std::fs::write(fixture.active(), source).unwrap();
        assert!(
            recover_shadow_in(&fixture.db, fixture.root())
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(fixture.active()).unwrap(), source.as_bytes());
        assert_eq!(
            std::fs::read(fixture.saved()).unwrap(),
            b"untouched saved credentials"
        );
        assert!(matches!(
            fixture
                .db
                .peek()
                .await
                .as_private()
                .as_pending_shadow()
                .de()
                .unwrap()
                .unwrap()
                .update,
            ShadowUpdate::Hash(_)
        ));
    }
}

#[tokio::test]
async fn access_recovery_keeps_failed_prepared_intent_and_retries_after_reopen() {
    let fixture = Fixture::new().await;
    fixture.commit(NEW).await;
    std::fs::create_dir(fixture.saved()).unwrap();
    let before = std::fs::read(fixture.active()).unwrap();
    assert_eq!(
        recover_shadow_on_access(&fixture.db, fixture.root()).await,
        None
    );
    assert_eq!(std::fs::read(fixture.active()).unwrap(), before);
    assert!(matches!(
        fixture
            .db
            .peek()
            .await
            .as_private()
            .as_pending_shadow()
            .de()
            .unwrap()
            .unwrap()
            .update,
        ShadowUpdate::Prepared(_)
    ));
    let fixture = fixture.reopen().await;
    assert_eq!(
        recover_shadow_on_access(&fixture.db, fixture.root()).await,
        None
    );
    assert!(
        recover_shadow_in(&fixture.db, fixture.root())
            .await
            .is_err()
    );
    std::fs::remove_dir(fixture.saved()).unwrap();
    assert_eq!(
        recover_shadow_on_access(&fixture.db, fixture.root()).await,
        Some(true)
    );
    fixture.assert_console(NEW, OLD);
    assert_eq!(
        recover_shadow_on_access(&fixture.db, fixture.root()).await,
        Some(false)
    );
}

#[tokio::test]
async fn access_recovery_rejects_missing_console_user_without_fallback_writes() {
    let fixture = Fixture::new().await;
    fixture.commit(NEW).await;
    std::fs::write(fixture.active(), "root:!:1:2:3:4:5:6:7\n").unwrap();
    assert_eq!(
        recover_shadow_on_access(&fixture.db, fixture.root()).await,
        None
    );
    assert!(!fixture.saved().exists());
    assert!(matches!(
        fixture
            .db
            .peek()
            .await
            .as_private()
            .as_pending_shadow()
            .de()
            .unwrap()
            .unwrap()
            .update,
        ShadowUpdate::Hash(_)
    ));
    assert!(
        recover_shadow_in(&fixture.db, fixture.root())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn prepared_console_recovery_preserves_accounts_from_a_replacement_install() {
    let fixture = Fixture::new().await;
    fixture.commit(NEW).await;
    std::fs::create_dir(fixture.saved()).unwrap();
    assert!(
        recover_shadow_in(&fixture.db, fixture.root())
            .await
            .is_err()
    );
    let replacement = "root:!:9:8:7:6:5:4:3\nstart9:replacement:1:2:3:4:5:6:7\nkiosk:replacement:1:2:3:4:5:6:7\nnew-system-user:!:0:0:99999:7:::\n";
    std::fs::write(fixture.active(), replacement).unwrap();
    assert!(
        recover_shadow_in(&fixture.db, fixture.root())
            .await
            .is_err()
    );
    let fixture = fixture.reopen().await;
    std::fs::write(fixture.active(), b"").unwrap();
    std::fs::remove_dir(fixture.saved()).unwrap();
    assert!(
        recover_shadow_in(&fixture.db, fixture.root())
            .await
            .unwrap()
    );
    for path in [fixture.active(), fixture.saved()] {
        let contents = std::fs::read_to_string(path).unwrap();
        assert!(contents.starts_with("root:!:9:8:7:6:5:4:3\n"));
        assert!(contents.ends_with("new-system-user:!:0:0:99999:7:::\n"));
        for user in ["start9", "kiosk"] {
            let line = contents
                .lines()
                .find(|line| line.starts_with(&format!("{user}:")))
                .unwrap();
            assert!(line.ends_with(":1:2:3:4:5:6:7"));
            crate::auth::check_shadow_password(line.split(':').nth(1).unwrap(), NEW).unwrap();
        }
        assert!(!contents.contains("other:untouched"));
    }
}

#[tokio::test]
async fn prepared_console_recovery_rejects_unrecognized_damage_without_overwriting_it() {
    let fixture = Fixture::new().await;
    fixture.commit(NEW).await;
    std::fs::create_dir(fixture.saved()).unwrap();
    assert!(
        recover_shadow_in(&fixture.db, fixture.root())
            .await
            .is_err()
    );
    std::fs::remove_dir(fixture.saved()).unwrap();
    std::fs::write(fixture.active(), "start9:unrecognized damage").unwrap();
    assert_eq!(
        recover_shadow_on_access(&fixture.db, fixture.root()).await,
        None
    );
    assert_eq!(
        std::fs::read_to_string(fixture.active()).unwrap(),
        "start9:unrecognized damage"
    );
    assert!(!fixture.saved().exists());
    assert!(
        fixture
            .db
            .peek()
            .await
            .as_private()
            .as_pending_shadow()
            .de()
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn absent_console_intent_needs_no_shadow_files() {
    let fixture = Fixture::new().await;
    std::fs::remove_file(fixture.active()).unwrap();
    assert!(
        !recover_shadow_in(&fixture.db, fixture.root())
            .await
            .unwrap()
    );
}
