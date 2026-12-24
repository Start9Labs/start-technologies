use std::path::Path;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::Enrollment;
use crate::context::RpcContext;
use crate::db::model::{Database, DatabaseModel};
use crate::prelude::*;
use crate::util::future::complete_owned_operation;
use crate::util::mok::MokRequest;

/// Persisted setup intent, independent of firmware enrollment and effective protection.
/// Pausing precedes native withdrawal; Paused retains signing, administrator and DEFAULT authority.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SetupState {
    #[default]
    Enabling,
    Pausing,
    Paused,
}

impl Enrollment {
    pub(super) fn resume(&mut self) -> Result<bool, Error> {
        match self.state {
            SetupState::Enabling => Ok(false),
            SetupState::Pausing => Err(Error::new(
                eyre!(t!("error.invalid-request")),
                ErrorKind::InvalidRequest,
            )),
            SetupState::Paused => {
                self.state = SetupState::Enabling;
                self.approval_code = Some(crate::util::new_guid().chars().take(16).collect());
                Ok(true)
            }
        }
    }
}

pub(crate) fn pause_pending(db: &DatabaseModel) -> Result<bool, Error> {
    Ok(db
        .as_private()
        .as_fde_enrollment()
        .de()?
        .is_some_and(|enrollment| enrollment.state == SetupState::Pausing))
}

async fn request_pause(
    db: &TypedPatchDb<Database>,
    password: &str,
) -> Result<Zeroizing<String>, Error> {
    let snapshot = db.peek().await;
    crate::auth::check_password_async(&snapshot.as_private().as_password().de()?, password).await?;
    let current_hash = Zeroizing::new(
        crate::auth::with_blocking_password(password, crate::util::crypto::shadow_password_hash)
            .await?,
    );
    db.mutate(|db| {
        db.as_private_mut()
            .as_fde_enrollment_mut()
            .mutate(|enrollment| {
                if let Some(enrollment) = enrollment {
                    if enrollment.state != SetupState::Paused {
                        enrollment.state = SetupState::Pausing;
                    }
                }
                Ok(())
            })
    })
    .await
    .result?;
    Ok(current_hash)
}

/// Authenticates a pause without rolling back installed credentials or enrolled authorities.
/// Accepted work survives requester loss while the runtime remains live.
pub async fn pause(ctx: RpcContext, password: Zeroizing<String>) -> Result<(), Error> {
    complete_owned_operation(async move {
        let _exclusive = ctx.password_changes.lock().await;
        let current_hash = request_pause(&ctx.db, &password).await?;
        let request = MokRequest::acquire().await?;
        crate::account::password::recover_shadow(&ctx.db).await?;
        recover_pause(&ctx.db, &request, &current_hash).await?;
        Ok(())
    })
    .await
}

pub(super) async fn current_console_hash(root: &Path) -> Result<Zeroizing<String>, Error> {
    crate::auth::start9_password_hash(root)
        .await?
        .ok_or_else(|| {
            Error::new(
                eyre!(t!("auth.password-incorrect")),
                ErrorKind::IncorrectPassword,
            )
        })
}

/// The caller holds credential serialization and finishes console recovery first.
/// Recovery precedes managed MOK submissions that can invalidate introduction provenance.
pub(crate) async fn recover_pending_pause(
    db: &TypedPatchDb<Database>,
    root: &Path,
) -> Result<bool, Error> {
    if !pause_pending(&db.peek().await)? {
        return Ok(false);
    }
    let request = MokRequest::acquire().await?;
    recover_pause(db, &request, &current_console_hash(root).await?).await
}

/// Startup and login retain failed pause intent without blocking access or submitting MOKs.
pub(crate) async fn recover_on_access(db: &TypedPatchDb<Database>, root: &Path) -> Option<bool> {
    let shadow = crate::account::password::recover_shadow_on_access(db, root).await?;
    let paused = recover_pending_pause(db, root).await.log_err()?;
    Some(shadow || paused)
}

/// The caller hashes the freshly verified password or supplies the recovered current console hash.
pub(super) async fn recover_pause(
    db: &TypedPatchDb<Database>,
    request: &MokRequest,
    current_hash: &str,
) -> Result<bool, Error> {
    if !pause_pending(&db.peek().await)? {
        return Ok(false);
    }
    request.withdraw_setup(current_hash).await?;
    db.mutate(|db| {
        db.as_private_mut()
            .as_fde_enrollment_mut()
            .mutate(|enrollment| {
                let enrollment = enrollment.as_mut().ok_or_else(|| {
                    Error::new(
                        eyre!(t!("error.invalid-request")),
                        ErrorKind::InvalidRequest,
                    )
                })?;
                enrollment.state = SetupState::Paused;
                enrollment.approval_code = None;
                Ok(())
            })
    })
    .await
    .result?;
    Ok(true)
}

#[cfg(test)]
mod tests;
