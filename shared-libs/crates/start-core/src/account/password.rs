use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::AccountInfo;
use crate::context::RpcContext;
use crate::db::model::Database;
use crate::disk::fde::{AdminKeyslots, KeyCredential, LuksPool, PasswordChangePlan, VolumeKeys};
use crate::prelude::*;
use crate::util::future::complete_owned_operation;
use crate::util::sync::SyncRwLock;

/// Persisted slot authority and recoverable account-password intent; never volume keys.
/// `Retiring` is committed atomically with the target account hash after both slots verify.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(
    tag = "stage",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum LuksCredentials {
    Stable {
        admin: AdminKeyslots,
    },
    Installing {
        plan: PasswordChangePlan,
        target_hash: String,
    },
    Retiring {
        plan: PasswordChangePlan,
    },
}

/// Console synchronization intent bound to the committed account hash, never plaintext.
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PendingShadow {
    account_hash: String,
    update: ShadowUpdate,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(
    tag = "stage",
    content = "value",
    rename_all = "camelCase",
    deny_unknown_fields
)]
enum ShadowUpdate {
    Hash(String),
    Prepared(String),
}

impl std::fmt::Debug for PendingShadow {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PendingShadow")
            .finish_non_exhaustive()
    }
}

impl PendingShadow {
    async fn new(account_hash: String, password: &str) -> Result<Self, Error> {
        Ok(Self {
            account_hash,
            update: ShadowUpdate::Hash(
                crate::auth::with_blocking_password(
                    password,
                    crate::util::crypto::shadow_password_hash,
                )
                .await?,
            ),
        })
    }
}

pub(crate) async fn reset_password(
    ctx: RpcContext,
    password: Zeroizing<String>,
) -> Result<(), Error> {
    complete_owned_operation(async move {
        let _exclusive = ctx.password_changes.lock().await;
        let result = change_password(&ctx, &password).await;
        finish_password_change(&ctx.db, &password, result).await
    })
    .await
}

async fn committed_password_matches(
    db: &TypedPatchDb<Database>,
    password: &str,
) -> Result<bool, Error> {
    let hash = db.peek().await.as_private().as_password().de()?;
    Ok(crate::auth::check_password_async(&hash, password)
        .await
        .is_ok())
}

/// Committed passwords own shadow credentials even when slot retirement fails.
/// The original failure takes precedence over a failed shadow synchronization.
pub(crate) async fn finish_password_change(
    db: &TypedPatchDb<Database>,
    password: &str,
    result: Result<(), Error>,
) -> Result<(), Error> {
    if result.is_ok() || committed_password_matches(db, password).await.log_err() == Some(true) {
        let shadow = async {
            let snapshot = db.peek().await;
            if snapshot.as_private().as_pending_shadow().de()?.is_none() {
                let pending =
                    PendingShadow::new(snapshot.as_private().as_password().de()?, password).await?;
                db.mutate(|db| {
                    db.as_private_mut()
                        .as_pending_shadow_mut()
                        .ser(&Some(pending))
                })
                .await
                .result?;
            }
            recover_shadow(db).await?;
            crate::fde::enrollment::recover_pending_pause(db, std::path::Path::new("/")).await?;
            crate::util::mok::enroll_mok(std::path::Path::new("/"))
                .await
                .log_err();
            Ok::<_, Error>(())
        }
        .await;
        if result.is_ok() {
            return shadow;
        }
        shadow.log_err();
    }
    result
}

/// The caller holds `password_changes`, or owns startup before credential writers.
/// Recovery precedes MOK handling and never needs a previous plaintext password.
pub(crate) async fn recover_shadow(db: &TypedPatchDb<Database>) -> Result<bool, Error> {
    recover_shadow_in(db, std::path::Path::new("/")).await
}

/// Startup and login continue on failure without advancing console-dependent MOK work.
/// The caller serializes credential writers and retains the console filesystem view.
pub(crate) async fn recover_shadow_on_access(
    db: &TypedPatchDb<Database>,
    root: &std::path::Path,
) -> Option<bool> {
    recover_shadow_in(db, root).await.log_err()
}

/// Valid replacement files retain their unrelated accounts; prepared prefixes recover truncation.
/// The caller serializes credential writers and retains the console filesystem view.
pub(crate) async fn recover_shadow_in(
    db: &TypedPatchDb<Database>,
    root: &std::path::Path,
) -> Result<bool, Error> {
    let snapshot = db.peek().await;
    let Some(mut pending) = snapshot.as_private().as_pending_shadow().de()? else {
        return Ok(false);
    };
    let current = snapshot.as_private().as_password().de()? == pending.account_hash;
    if current {
        let prepared = match &pending.update {
            ShadowUpdate::Hash(hash) => crate::auth::prepare_shadow_hash(root, hash).await?,
            ShadowUpdate::Prepared(contents) => {
                let hash = crate::auth::start9_hash(contents).ok_or_else(|| {
                    Error::new(
                        eyre!(t!("auth.malformed-etc-shadow")),
                        ErrorKind::ParseSysInfo,
                    )
                })?;
                let active = crate::auth::read_shadow(root).await?;
                if contents.as_bytes().starts_with(&active) {
                    Zeroizing::new(contents.clone())
                } else {
                    crate::auth::prepare_shadow_contents(&active, hash)?
                }
            }
        };
        if !matches!(&pending.update, ShadowUpdate::Prepared(contents) if contents == prepared.as_str())
        {
            pending.update = ShadowUpdate::Prepared(prepared.to_string());
            db.mutate(|db| {
                db.as_private_mut()
                    .as_pending_shadow_mut()
                    .ser(&Some(pending.clone()))
            })
            .await
            .result?;
        }
        let ShadowUpdate::Prepared(contents) = &pending.update else {
            unreachable!();
        };
        crate::auth::write_prepared_shadow(root, contents).await?;
    }
    db.mutate(|db| {
        db.as_private_mut()
            .as_pending_shadow_mut()
            .ser(&None::<PendingShadow>)
    })
    .await
    .result?;
    Ok(current)
}

pub(crate) async fn commit_password(
    db: &TypedPatchDb<Database>,
    account: &SyncRwLock<AccountInfo>,
    hash: &str,
    credentials: Option<LuksCredentials>,
    password: &str,
) -> Result<(), Error> {
    let pending = PendingShadow::new(hash.to_owned(), password).await?;
    db.mutate(|db| {
        let private = db.as_private_mut();
        private.as_password_mut().ser(&hash.to_owned())?;
        private.as_luks_credentials_mut().ser(&credentials)?;
        private.as_pending_shadow_mut().ser(&Some(pending))
    })
    .await
    .result?;
    account.mutate(|account| account.password = hash.to_owned());
    Ok(())
}

async fn persist_credentials(
    db: &TypedPatchDb<Database>,
    credentials: &LuksCredentials,
) -> Result<(), Error> {
    db.mutate(|db| {
        db.as_private_mut()
            .as_luks_credentials_mut()
            .ser(&Some(credentials.clone()))
    })
    .await
    .result
}

async fn change_password(ctx: &RpcContext, password: &str) -> Result<(), Error> {
    let credentials = ctx
        .db
        .peek()
        .await
        .as_private()
        .as_luks_credentials()
        .de()?;
    let Some(_) = credentials else {
        return commit_password(
            &ctx.db,
            &ctx.account,
            &crate::auth::with_blocking_password(password, super::hash_password).await?,
            None,
            password,
        )
        .await;
    };
    let pool = LuksPool::system(&ctx.disk_guid)?;
    let memory = pool.protect_secret_handling()?;
    let keys = pool.cached_unlock_keys().await?.ok_or_else(|| {
        Error::new(
            eyre!(t!("account.volume-keys-unavailable")),
            ErrorKind::DiskManagement,
        )
    })?;
    change_encrypted_password(&ctx.db, &ctx.account, &pool, &keys, password).await?;
    memory.check()
}

/// Resumes persisted intent while the caller owns `password_changes` and protects transient keys.
/// The caller passes its outcome through `finish_password_change`.
pub(crate) async fn change_encrypted_password(
    db: &TypedPatchDb<Database>,
    account: &SyncRwLock<AccountInfo>,
    pool: &LuksPool,
    keys: &VolumeKeys,
    password: &str,
) -> Result<(), Error> {
    crate::disk::fde::validate_new_password(password)?;
    let mut credentials: LuksCredentials = db
        .peek()
        .await
        .as_private()
        .as_luks_credentials()
        .de()?
        .ok_or_else(|| {
            Error::new(
                eyre!(t!("error.invalid-request")),
                ErrorKind::InvalidRequest,
            )
        })?;
    loop {
        match credentials {
            LuksCredentials::Stable { admin } => {
                if committed_password_matches(db, password).await?
                    && pool.accepts_admin_password(&admin, password).await?
                {
                    return Ok(());
                }
                credentials = LuksCredentials::Installing {
                    plan: pool.plan_password_change(&admin).await?,
                    target_hash: crate::auth::with_blocking_password(
                        password,
                        super::hash_password,
                    )
                    .await?,
                };
                persist_credentials(db, &credentials).await?;
            }
            LuksCredentials::Installing { plan, target_hash } => {
                if crate::auth::check_password_async(&target_hash, password)
                    .await
                    .is_err()
                {
                    pool.abort_password_change(&plan, keys).await?;
                    credentials = LuksCredentials::Stable {
                        admin: plan.previous_admin_slots(),
                    };
                    persist_credentials(db, &credentials).await?;
                    continue;
                }
                pool.install_password(&plan, password, KeyCredential::VolumeKeys(keys))
                    .await?;
                credentials = LuksCredentials::Retiring { plan };
                commit_password(
                    db,
                    account,
                    &target_hash,
                    Some(credentials.clone()),
                    password,
                )
                .await?;
            }
            LuksCredentials::Retiring { plan } => {
                let same_password = committed_password_matches(db, password).await?;
                if same_password {
                    pool.retire_password(&plan, password).await?;
                } else {
                    pool.retire_password_with_keys(&plan, keys).await?;
                }
                credentials = LuksCredentials::Stable {
                    admin: plan.new_admin_slots(),
                };
                persist_credentials(db, &credentials).await?;
                if same_password {
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(test)]
mod shadow_tests;

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;
    use crate::hostname::ServerHostname;

    #[tokio::test]
    async fn password_commit_preserves_concurrent_identity_update() {
        let directory = tempfile::tempdir().unwrap();
        let account = AccountInfo::new("old-account-password", SystemTime::now(), None).unwrap();
        let raw = PatchDb::open(directory.path().join("account.db"))
            .await
            .unwrap();
        let initial = Database::init(&account, false, None, None).unwrap();
        let db = TypedPatchDb::<Database>::load_or_init(raw, || async { Ok(initial) })
            .await
            .unwrap();
        let cache = SyncRwLock::new(account);
        let hostname = ServerHostname::new_from_input("concurrent-hostname".into()).unwrap();
        db.mutate(|db| hostname.save(db.as_public_mut().as_server_info_mut()))
            .await
            .result
            .unwrap();
        let hash = super::super::hash_password("new-account-password").unwrap();
        commit_password(&db, &cache, &hash, None, "new-account-password")
            .await
            .unwrap();
        let stored = db.peek().await;
        assert_eq!(
            ServerHostname::load(stored.as_public().as_server_info())
                .unwrap()
                .as_ref(),
            hostname.as_ref()
        );
        crate::auth::check_password(
            &stored.as_private().as_password().de().unwrap(),
            "new-account-password",
        )
        .unwrap();
        assert_eq!(cache.read().password, hash);
        assert!(
            committed_password_matches(&db, "new-account-password")
                .await
                .unwrap()
        );
        assert!(
            !committed_password_matches(&db, "old-account-password")
                .await
                .unwrap()
        );
        assert_eq!(
            stored
                .as_private()
                .as_key_store()
                .as_local_certs()
                .as_root_cert()
                .de()
                .unwrap()
                .0,
            cache.read().root_ca_cert
        );
    }

    #[tokio::test]
    async fn loading_legacy_account_materializes_missing_luks_state() {
        let directory = tempfile::tempdir().unwrap();
        let account = AccountInfo::new("legacy-account-password", SystemTime::now(), None).unwrap();
        let mut initial =
            serde_json::to_value(Database::init(&account, false, None, None).unwrap()).unwrap();
        initial["private"]
            .as_object_mut()
            .unwrap()
            .remove("luksCredentials");
        initial["private"]
            .as_object_mut()
            .unwrap()
            .remove("fdeEnrollment");
        initial["private"]
            .as_object_mut()
            .unwrap()
            .remove("pendingShadow");
        let raw = PatchDb::open(directory.path().join("legacy.db"))
            .await
            .unwrap();
        raw.put(&patch_db::json_ptr::ROOT, &initial).await.unwrap();
        let db = TypedPatchDb::<Database>::load(raw).await.unwrap();
        assert!(
            db.peek()
                .await
                .as_private()
                .as_luks_credentials()
                .de()
                .unwrap()
                .is_none()
        );
        assert!(
            db.peek()
                .await
                .as_private()
                .as_fde_enrollment()
                .de()
                .unwrap()
                .is_none()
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
        let value = serde_json::to_value(db.peek().await).unwrap();
        assert!(
            value["private"]
                .as_object()
                .unwrap()
                .contains_key("pendingShadow")
        );
        assert!(
            value["private"]
                .as_object()
                .unwrap()
                .contains_key("luksCredentials")
        );
        assert!(
            value["private"]
                .as_object()
                .unwrap()
                .contains_key("fdeEnrollment")
        );
    }
}
