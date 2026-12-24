use clap::Parser;
use itertools::Itertools;
use rpc_toolkit::yajrc::RpcError;
use rpc_toolkit::{Context, HandlerArgs, HandlerExt, ParentHandler, from_fn_async};
use serde::{Deserialize, Serialize};
use visit_rs::VisitFields;
use zeroize::Zeroizing;

use super::enrollment::{EnrollmentObservation, FdeEnrollmentProgress, SetupState};
use crate::auth::PasswordType;
use crate::context::{CliContext, RpcContext};
use crate::mcp::{EFFECT, Effect};
use crate::prelude::*;
use crate::util::mok::MokRequest;
use crate::util::serde::HandlerExtSerde;

#[derive(Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct BeginEnableParams {
    password: PasswordType,
    acknowledged_offline: bool,
}
rpc_toolkit::reflect_ts!(BeginEnableParams);

#[derive(Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct PauseParams {
    password: PasswordType,
}
rpc_toolkit::reflect_ts!(PauseParams);

/// Setup intent and firmware observations never imply active disk protection.
#[derive(Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct EnableStatus {
    pub supported_platform: bool,
    pub enable_requested: bool,
    pub setup_state: Option<SetupState>,
    pub memory_restricted: bool,
    pub protection_active: bool,
    /// None when no enrollment exists or its firmware observation failed.
    pub progress: Option<FdeEnrollmentProgress>,
}
rpc_toolkit::reflect_ts!(EnableStatus);

pub(crate) fn supported_platform(platform: &str) -> bool {
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../projects/start-os/build/dpkg-deps/uefi.platforms"
    ))
    .lines()
    .any(|supported| supported == platform)
}

async fn status(ctx: RpcContext) -> Result<EnableStatus, Error> {
    read_status(&ctx.db).await
}

pub(super) async fn read_status(
    db: &TypedPatchDb<crate::db::model::Database>,
) -> Result<EnableStatus, Error> {
    let status = status_intent(&db.peek().await)?;
    if !status.enable_requested {
        return Ok(status);
    }
    let Some(request) = MokRequest::acquire().await.log_err() else {
        return status_intent(&db.peek().await);
    };
    status_under_request(db, &request).await
}

/// Reads completed setup transitions under their request lease, without credential serialization.
pub(super) async fn status_under_request(
    db: &TypedPatchDb<crate::db::model::Database>,
    request: &MokRequest,
) -> Result<EnableStatus, Error> {
    let snapshot = db.peek().await;
    let mut status = status_intent(&snapshot)?;
    if let Some(enrollment) = EnrollmentObservation::read(&snapshot)? {
        status.progress = enrollment.progress(request).await.log_err();
    }
    Ok(status)
}

pub(super) fn status_intent(db: &crate::db::model::DatabaseModel) -> Result<EnableStatus, Error> {
    let enrollment = EnrollmentObservation::read(db)?;
    Ok(EnableStatus {
        supported_platform: supported_platform(&crate::PLATFORM),
        enable_requested: enrollment.is_some(),
        setup_state: enrollment.as_ref().map(|enrollment| enrollment.state),
        memory_restricted: super::memory::requires_protection(db),
        protection_active: false,
        progress: None,
    })
}

async fn begin_enable(
    ctx: RpcContext,
    params: BeginEnableParams,
) -> Result<FdeEnrollmentProgress, Error> {
    let password = Zeroizing::new(params.password.decrypt(&ctx)?);
    super::enrollment::begin(ctx, password, params.acknowledged_offline).await
}

async fn pause(ctx: RpcContext, params: PauseParams) -> Result<(), Error> {
    let password = Zeroizing::new(params.password.decrypt(&ctx)?);
    super::enrollment::pause(ctx, password).await
}

#[derive(Deserialize, Serialize, Parser)]
#[group(skip)]
pub struct BeginEnableCliParams {
    #[arg(long, help = "help.arg.fde-acknowledged-offline")]
    acknowledged_offline: bool,
}

#[instrument(skip_all)]
async fn cli_begin_enable(
    HandlerArgs {
        context,
        parent_method,
        method,
        params,
        ..
    }: HandlerArgs<CliContext, BeginEnableCliParams>,
) -> Result<Value, RpcError> {
    super::enrollment::require_acknowledgment(params.acknowledged_offline)?;
    let password = rpassword::prompt_password(&t!("fde.cli.current-password"))?;
    context
        .call_remote::<RpcContext>(
            &parent_method.into_iter().chain(method).join("."),
            to_value(&BeginEnableParams {
                password: PasswordType::String(password),
                acknowledged_offline: params.acknowledged_offline,
            })?,
        )
        .await
        .map_err(Into::into)
}

#[instrument(skip_all)]
async fn cli_pause(
    HandlerArgs {
        context,
        parent_method,
        method,
        ..
    }: HandlerArgs<CliContext>,
) -> Result<(), RpcError> {
    let password = rpassword::prompt_password(&t!("fde.cli.current-password"))?;
    context
        .call_remote::<RpcContext>(
            &parent_method.into_iter().chain(method).join("."),
            to_value(&PauseParams {
                password: PasswordType::String(password),
            })?,
        )
        .await?;
    Ok(())
}

pub fn api<C: Context>() -> ParentHandler<C> {
    let mut api = ParentHandler::new()
        .subcommand(
            "status",
            from_fn_async(status)
                .with_metadata(EFFECT, Effect::Read.into())
                .with_display_serializable()
                .with_about("about.fde-status")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "pause",
            from_fn_async(pause)
                .with_metadata(EFFECT, Effect::Destructive.into())
                .with_metadata("sync_db", Value::Bool(true))
                .with_metadata(crate::mcp::MCP, Value::Bool(false))
                .no_cli(),
        )
        .subcommand(
            "pause",
            from_fn_async(cli_pause)
                .no_ts()
                .no_display()
                .with_about("about.fde-pause"),
        );
    for name in ["begin-enable", "resume"] {
        api = api
            .subcommand(
                name,
                from_fn_async(begin_enable)
                    .with_metadata(EFFECT, Effect::Destructive.into())
                    .with_metadata("sync_db", Value::Bool(true))
                    .with_metadata(crate::mcp::MCP, Value::Bool(false))
                    .no_cli(),
            )
            .subcommand(
                name,
                from_fn_async(cli_begin_enable)
                    .no_ts()
                    .with_display_serializable()
                    .with_about("about.fde-begin-enable"),
            );
    }
    api
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_admission_excludes_board_and_unknown_variants() {
        for platform in [
            "x86_64",
            "x86_64-nonfree",
            "x86_64-nvidia",
            "aarch64",
            "aarch64-nonfree",
            "aarch64-nvidia",
        ] {
            assert!(supported_platform(platform), "{platform}");
        }
        for platform in [
            "raspberrypi",
            "rockchip64",
            "riscv64",
            "riscv64-nonfree",
            "aarch64-unknown",
            "x86_64-unknown",
        ] {
            assert!(!supported_platform(platform), "{platform}");
        }
    }

    #[test]
    fn enable_request_requires_explicit_acknowledgment_field() {
        assert!(
            serde_json::from_value::<BeginEnableParams>(serde_json::json!({"password":"test"}))
                .is_err()
        );
        let request: BeginEnableParams = serde_json::from_value(
            serde_json::json!({"password":"test", "acknowledgedOffline":false}),
        )
        .unwrap();
        assert!(!request.acknowledged_offline);
    }

    #[test]
    fn pause_requires_a_fresh_password() {
        assert!(serde_json::from_value::<PauseParams>(serde_json::json!({})).is_err());
        let request: PauseParams =
            serde_json::from_value(serde_json::json!({"password":"  current password  "})).unwrap();
        assert_eq!(
            serde_json::to_value(request).unwrap()["password"],
            "  current password  "
        );
    }
}
