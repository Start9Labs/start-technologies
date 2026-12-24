use std::path::Path;

use serde::{Deserialize, Serialize};
use visit_rs::VisitVariants;
use zeroize::Zeroizing;

use super::Enrollment;
use crate::context::RpcContext;
use crate::db::model::{Database, DatabaseModel};
use crate::prelude::*;
use crate::util::future::complete_owned_operation;
use crate::util::mok::MokRequest;

/// Persisted setup intent, independent of firmware enrollment and effective protection.
/// Pausing precedes native withdrawal; Paused retains signing, administrator and DEFAULT authority.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, VisitVariants)]
#[serde(rename_all = "camelCase")]
pub enum SetupState {
    #[default]
    Enabling,
    Pausing,
    Paused,
}
rpc_toolkit::reflect_ts!(SetupState);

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
                self.approval_code = Some(super::new_approval_code());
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
    let current_hash = crate::auth::shadow_hash(password).await?;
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
        require_pause_mode(super::super::initramfs::BootMode::current().await?)?;
        let current_hash = request_pause(&ctx.db, &password).await?;
        crate::account::password::recover_shadow(&ctx.db).await?;
        finish_pause(&ctx.db, async { Ok(current_hash) }).await?;
        crate::util::mok::enroll_mok(Path::new("/")).await.log_err();
        Ok(())
    })
    .await
}

fn require_pause_mode(mode: super::super::initramfs::BootMode) -> Result<(), Error> {
    if mode != super::super::initramfs::BootMode::Ordinary {
        return Err(Error::new(
            eyre!(t!("error.invalid-request")),
            ErrorKind::InvalidRequest,
        ));
    }
    Ok(())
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
async fn finish_pause(
    db: &TypedPatchDb<Database>,
    current_hash: impl Future<Output = Result<Zeroizing<String>, Error>>,
) -> Result<bool, Error> {
    finish_pause_with(
        db,
        crate::util::mok::efi_available().await,
        current_hash,
        MokRequest::acquire(),
    )
    .await
}

/// Without EFI runtime services, local completion needs no console credential.
/// With them, a missing credential fails before the request lease.
async fn finish_pause_with(
    db: &TypedPatchDb<Database>,
    efi: bool,
    current_hash: impl Future<Output = Result<Zeroizing<String>, Error>>,
    request: impl Future<Output = Result<MokRequest, Error>>,
) -> Result<bool, Error> {
    if !pause_pending(&db.peek().await)? {
        return Ok(false);
    }
    if !efi {
        pause_without_firmware(db, &request.await?).await?;
        return Ok(true);
    }
    let current_hash = current_hash.await?;
    let request = request.await?;
    recover_pause(db, &request, &current_hash).await
}

/// Unattended startup retains failed pause intent without blocking access or submitting MOKs.
pub(crate) async fn recover_on_access(db: &TypedPatchDb<Database>, root: &Path) -> Option<bool> {
    let shadow = crate::account::password::recover_shadow_on_access(db, root).await?;
    let paused = finish_pause(db, current_console_hash(root))
        .await
        .log_err()?;
    Some(shadow || paused)
}

/// Failed firmware recovery preserves intent without failing the verified login or password change.
/// The caller holds credential serialization and finishes console recovery first.
pub(crate) async fn recover_with_password(db: &TypedPatchDb<Database>, password: &str) {
    if finish_pause(db, crate::auth::shadow_hash(password))
        .await
        .log_err()
        .is_some()
    {
        crate::util::mok::enroll_mok(Path::new("/")).await.log_err();
    }
}

/// No EFI runtime services can own a pending firmware request in this boot.
async fn pause_without_firmware(
    db: &TypedPatchDb<Database>,
    request: &MokRequest,
) -> Result<(), Error> {
    request.forget_setup_without_firmware().await?;
    complete_pause(db).await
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
    complete_pause(db).await?;
    Ok(true)
}

async fn complete_pause(db: &TypedPatchDb<Database>) -> Result<(), Error> {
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
    .result
}

#[cfg(test)]
mod daemon_fixture;
#[cfg(test)]
mod interruption_tests;
#[cfg(test)]
mod tests;
