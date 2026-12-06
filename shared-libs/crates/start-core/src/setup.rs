use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::Parser;
use color_eyre::eyre::eyre;
use const_format::formatcp;
use itertools::Itertools;
use josekit::jwk::Jwk;
use patch_db::ModelExt;
use patch_db::json_ptr::ROOT;
use rpc_toolkit::yajrc::RpcError;
use rpc_toolkit::{Context, Empty, HandlerArgs, HandlerExt, ParentHandler, from_fn_async};
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::try_join;
use tracing::instrument;

use crate::account::AccountInfo;
use crate::auth::{PasswordType, write_shadow};
use crate::backup::restore::recover_full_server;
use crate::backup::target::BackupTargetFS;
use crate::bins::set_locale;
use crate::context::rpc::InitRpcContextPhases;
use crate::context::setup::SetupResult;
use crate::context::{CliContext, RpcContext, SetupContext};
use crate::db::model::{Database, DatabaseModel};
use crate::disk::REPAIR_DISK_PATH;
use crate::disk::fsck::RepairStrategy;
use crate::disk::main::{DEFAULT_PASSWORD, ImportMode};
use crate::disk::mount::filesystem::ReadWrite;
use crate::disk::mount::filesystem::cifs::Cifs;
use crate::disk::mount::guard::{GenericMountGuard, TmpMountGuard};
use crate::disk::util::{DiskInfo, StartOsRecoveryInfo, pvscan, recovery_info};
use crate::hostname::{ServerHostname, repair_hostname};
use crate::init::{InitPhases, InitResult, init};
use crate::net::ssl::root_ca_start_time;
use crate::prelude::*;
use crate::progress::{FullProgress, PhaseProgressTrackerHandle, ProgressUnits};
use crate::rpc_continuations::Guid;
use crate::shutdown::Shutdown;
use crate::system::{KeyboardOptions, SetLanguageParams, save_language, sync_kiosk};
use crate::util::Invoke;
use crate::util::io::{
    Counter, TmpDir, copy_file, dir_copy_excluding, dir_size, dir_size_excluding, open_file,
    read_file_to_string, rename,
};
use crate::util::serde::{HandlerExtSerde, IoFormat, Pem};
use crate::{DATA_DIR, Error, ErrorKind, MAIN_DATA, PACKAGE_DATA, PLATFORM, ResultExt};

pub fn setup<C: Context>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "status",
            from_fn_async(status)
                .with_metadata("authenticated", Value::Bool(false))
                .with_display_serializable()
                .with_about("about.setup-status")
                .with_call_remote::<CliContext>(),
        )
        .subcommand("disk", disk::<C>())
        .subcommand("attach", from_fn_async(attach).no_cli())
        .subcommand(
            "attach",
            from_fn_async(cli_attach)
                .no_ts()
                .no_display()
                .with_about("about.setup-attach"),
        )
        .subcommand(
            "install-os",
            from_fn_async(crate::os_install::install_os).no_cli(),
        )
        .subcommand(
            "install-os",
            from_fn_async(cli_install_os)
                .no_ts()
                .no_display()
                .with_about("about.setup-install-os"),
        )
        .subcommand("execute", from_fn_async(execute).no_cli())
        .subcommand(
            "execute",
            from_fn_async(cli_execute)
                .no_ts()
                .no_display()
                .with_about("about.setup-execute"),
        )
        .subcommand("cifs", cifs::<C>())
        .subcommand(
            "complete",
            from_fn_async(complete)
                .with_display_serializable()
                .with_about("about.setup-complete")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "get-pubkey",
            from_fn_async(get_pubkey)
                .with_metadata("authenticated", Value::Bool(false))
                .with_display_serializable()
                .with_about("about.get-pubkey-from-server")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "exit",
            from_fn_async(exit)
                .no_display()
                .with_about("about.setup-exit")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "logs",
            crate::system::logs::<SetupContext>(crate::rpc_continuations::WebSocketPolicy::Public),
        )
        .subcommand(
            "logs",
            from_fn_async(crate::logs::cli_logs::<SetupContext, Empty>)
                .no_ts()
                .no_display()
                .with_about("about.display-os-logs"),
        )
        .subcommand(
            "restart",
            from_fn_async(restart)
                .no_display()
                .with_about("about.setup-restart")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "shutdown",
            from_fn_async(shutdown)
                .no_display()
                .with_about("about.setup-shutdown")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "set-language",
            from_fn_async(set_language)
                .no_display()
                .with_about("about.set-language")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "set-keyboard",
            from_fn_async(set_keyboard)
                .no_display()
                .with_about("about.set-keyboard")
                .with_call_remote::<CliContext>(),
        )
}

pub fn disk<C: Context>() -> ParentHandler<C> {
    ParentHandler::new().subcommand(
        "list",
        from_fn_async(list_disks)
            .with_metadata("authenticated", Value::Bool(false))
            .with_display_serializable()
            .with_about("about.setup-disk-list")
            .with_call_remote::<CliContext>(),
    )
}

pub async fn list_disks(_ctx: SetupContext) -> Result<Vec<DiskInfo>, Error> {
    crate::os_install::installable_disks(
        &crate::disk::OsPartitionInfo::from_fstab()
            .await
            .unwrap_or_default(),
    )
    .await
}

fn setup_hostname(existing: ServerHostname, requested: Option<ServerHostname>) -> ServerHostname {
    requested.unwrap_or_else(|| repair_hostname(existing.as_ref()))
}

#[instrument(skip_all)]
async fn setup_init(
    ctx: &SetupContext,
    disk_guid: &str,
    password: Option<String>,
    kiosk: bool,
    hostname: Option<ServerHostname>,
    init_phases: InitPhases,
) -> Result<(AccountInfo, InitResult), Error> {
    let init_result = init(
        &ctx.webserver,
        ctx.dns.clone(),
        &ctx.config.peek(|c| c.clone()),
        disk_guid,
        init_phases,
    )
    .await?;
    let language = ctx.language.peek(|a| a.clone());
    let keyboard = ctx.keyboard.peek(|a| a.clone());

    let account = init_result
        .net_ctrl
        .db
        .mutate(|m| {
            let mut account = AccountInfo::load(m)?;
            if let Some(password) = &password {
                account.set_password(password)?;
            }
            account.hostname = setup_hostname(account.hostname, hostname);
            account.save(m)?;
            let info = m.as_public_mut().as_server_info_mut();
            info.as_kiosk_mut()
                .ser(&Some(kiosk).filter(|_| &*PLATFORM != "raspberrypi"))?;
            if let Some(language) = language.clone() {
                info.as_language_mut().ser(&Some(language))?;
            }
            if let Some(keyboard) = keyboard.clone() {
                info.as_keyboard_mut().ser(&Some(keyboard))?;
            }

            Ok(account)
        })
        .await
        .result?;

    sync_kiosk(kiosk).await?;

    if let Some(language) = language {
        save_language(&*language).await?;
    }
    if let Some(keyboard) = keyboard {
        keyboard.save().await?;
    }

    if let Some(password) = &password {
        write_shadow(&password).await?;
    }

    Ok((account, init_result))
}

#[derive(Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct AttachParams {
    pub password: Option<PasswordType>,
    pub guid: InternedString,
    pub kiosk: bool,
}

rpc_toolkit::reflect_ts!(AttachParams);
rpc_toolkit::ts_export!(AttachParams, namespaces = [""]);

/// CLI-only flags for `setup attach`. The password is read from the
/// PASSWORD environment variable (matching `start-cli auth login`),
/// or prompted on a TTY — never accepted as a CLI argument so it
/// can't leak via `ps` or shell history.
#[derive(Deserialize, Serialize, Parser)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct SetupAttachCliParams {
    /// Disk GUID of the existing data drive to attach
    #[arg(long)]
    pub guid: InternedString,
    /// Enable kiosk mode
    #[arg(long)]
    pub kiosk: bool,
    /// Treat an unset PASSWORD env var as "no password" (only valid for
    /// drives whose GUID ends in `_UNENC`). Without this, missing
    /// PASSWORD falls back to a TTY prompt.
    #[arg(long)]
    pub no_password: bool,
}

#[instrument(skip_all)]
pub async fn attach(
    ctx: SetupContext,
    AttachParams {
        password,
        guid: disk_guid,
        kiosk,
    }: AttachParams,
) -> Result<SetupProgress, Error> {
    let password = password
        .map(|password| password.decrypt_in_session(&ctx, &ctx))
        .transpose()?;
    let setup_ctx = ctx.clone();
    ctx.run_setup(move || async move {
        let progress = &setup_ctx.progress;
        let mut disk_phase = progress.add_phase(t!("setup.opening-data-drive").into(), Some(10));
        let init_phases = InitPhases::new(&progress);
        let rpc_ctx_phases = InitRpcContextPhases::new(&progress);

        disk_phase.start();
        let requires_reboot = crate::disk::main::import(
            &*disk_guid,
            DATA_DIR,
            ImportMode::ReadWrite(if tokio::fs::metadata(REPAIR_DISK_PATH).await.is_ok() {
                RepairStrategy::Aggressive
            } else {
                RepairStrategy::Preen
            }),
            if disk_guid.ends_with("_UNENC") {
                None
            } else {
                Some(DEFAULT_PASSWORD)
            },
            Some(&*progress),
        )
        .await?;
        let _ = setup_ctx.disk_guid.set(disk_guid.clone());
        if tokio::fs::metadata(REPAIR_DISK_PATH).await.is_ok() {
            tokio::fs::remove_file(REPAIR_DISK_PATH)
                .await
                .with_ctx(|_| (ErrorKind::Filesystem, REPAIR_DISK_PATH))?;
        }
        if requires_reboot.0 {
            crate::disk::main::export(&*disk_guid, DATA_DIR).await?;
            return Err(Error::new(
                eyre!("{}", t!("setup.disk-errors-corrected-restart-required")),
                ErrorKind::DiskManagement,
            ));
        }
        disk_phase.complete();

        let (account, net_ctrl) =
            setup_init(&setup_ctx, &disk_guid, password, kiosk, None, init_phases).await?;

        let rpc_ctx = RpcContext::init(
            &setup_ctx.webserver,
            setup_ctx.dns.clone(),
            &setup_ctx.config.peek(|c| c.clone()),
            disk_guid,
            Some(net_ctrl),
            rpc_ctx_phases,
        )
        .await?;

        Ok((
            SetupResult {
                hostname: account.hostname,
                root_ca: Pem(account.root_ca_cert),
                needs_restart: setup_ctx.install_rootfs.peek(|a| a.is_some()),
            },
            rpc_ctx,
        ))
    })?;

    Ok(ctx.progress(None).await)
}

#[derive(Debug, Deserialize, Serialize, VisitVariants)]
#[serde(rename_all = "kebab-case")]
#[serde(tag = "status")]
pub enum SetupStatusRes {
    NeedsInstall,
    Incomplete(SetupInfo),
    Running(SetupProgress),
    Complete(SetupResult),
}

rpc_toolkit::reflect_ts!(SetupStatusRes);
rpc_toolkit::ts_export!(SetupStatusRes, namespaces = [""]);

#[derive(Default, Debug, Clone, Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct SetupInfo {
    pub guid: Option<InternedString>,
    pub attach: bool,
    pub mok_enrolled: bool,
    /// The whole disk the OS is installed on, recorded by whatever installed it
    /// (os_install, or init_resize for a pre-installed image). When the device
    /// is pre-installed the wizard fixes this as the OS drive and asks only for
    /// a data drive.
    #[serde(default)]
    pub os_drive: Option<PathBuf>,
}

rpc_toolkit::reflect_ts!(SetupInfo);

#[derive(Debug, Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct SetupProgress {
    pub progress: FullProgress,
    /// Present for ordinary replies; typed streams use same-ID events.
    pub guid: Option<Guid>,
}

rpc_toolkit::reflect_ts!(SetupProgress);
rpc_toolkit::ts_export!(SetupProgress, namespaces = [""]);

pub async fn status(
    HandlerArgs {
        context: ctx,
        rpc_stream,
        ..
    }: HandlerArgs<SetupContext, Empty, Empty, FullProgress>,
) -> Result<SetupStatusRes, Error> {
    let status = if let Some(res) = ctx.result.get() {
        match res {
            Ok((res, _)) => SetupStatusRes::Complete(res.clone()),
            Err(e) => return Err(e.clone_output()),
        }
    } else if ctx.setup_started() {
        return Ok(SetupStatusRes::Running(ctx.progress(rpc_stream).await));
    } else {
        let path = Path::new("/media/startos/config/setup.json");
        if tokio::fs::metadata(path).await.is_err() {
            SetupStatusRes::NeedsInstall
        } else {
            IoFormat::Json
                .from_slice(read_file_to_string(path).await?.as_bytes())
                .map(SetupStatusRes::Incomplete)?
        }
    };
    if let Some(stream) = rpc_stream {
        let _ = stream.close(Ok::<_, Error>(()));
    }
    Ok(status)
}

/// Returns the public JWE key for legacy setup clients.
pub async fn get_pubkey(ctx: SetupContext) -> Result<Jwk, RpcError> {
    let secret = AsRef::<Jwk>::as_ref(&ctx).clone();
    let pub_key = secret.to_public_key()?;
    Ok(pub_key)
}

pub fn cifs<C: Context>() -> ParentHandler<C> {
    ParentHandler::new().subcommand("verify", from_fn_async(verify_cifs).no_cli())
}

#[derive(Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct VerifyCifsParams {
    hostname: String,
    path: PathBuf,
    username: String,
    password: Option<PasswordType>,
}

rpc_toolkit::reflect_ts!(VerifyCifsParams);
rpc_toolkit::ts_export!(VerifyCifsParams, namespaces = [""]);

pub async fn verify_cifs(
    ctx: SetupContext,
    VerifyCifsParams {
        hostname,
        path,
        username,
        password,
    }: VerifyCifsParams,
) -> Result<BTreeMap<String, StartOsRecoveryInfo>, Error> {
    let password = password
        .map(|password| password.decrypt_in_session(&ctx, &ctx))
        .transpose()?;
    let guard = TmpMountGuard::mount(
        &Cifs {
            hostname,
            path,
            username,
            password,
        },
        ReadWrite,
    )
    .await?;
    let start_os = recovery_info(guard.path()).await?;
    guard.unmount().await?;
    if start_os.is_empty() {
        return Err(Error::new(
            eyre!("{}", t!("setup.no-backup-found")),
            crate::ErrorKind::NotFound,
        ));
    }
    Ok(start_os)
}

/// A migration or backup recovery source with a caller-selected backup password representation.
#[derive(Debug, Deserialize, Serialize, VisitVariants)]
#[serde(tag = "type")]
#[serde(rename_all = "camelCase")]
#[serde(rename_all_fields = "camelCase")]
pub enum RecoverySource<Password> {
    Migrate {
        guid: String,
    },
    Backup {
        target: BackupTargetFS,
        password: Password,
        server_id: String,
    },
}

rpc_toolkit::reflect_ts!(generic RecoverySource<Password>);
rpc_toolkit::ts_export!(generic RecoverySource<Password>, namespaces = [""]);

pub async fn setup_data_drive(
    ctx: &SetupContext,
    logicalname: &Path,
) -> Result<InternedString, Error> {
    let encryption_password = if ctx.disable_encryption {
        None
    } else {
        Some(DEFAULT_PASSWORD)
    };
    let guid = crate::disk::main::create::<[&Path; 1], &Path>(
        &[logicalname],
        &pvscan().await?,
        DATA_DIR,
        encryption_password,
    )
    .await?;
    let _ = crate::disk::main::import(
        &*guid,
        DATA_DIR,
        ImportMode::ReadWrite(RepairStrategy::Preen),
        encryption_password,
        None,
    )
    .await?;
    let _ = ctx.disk_guid.set(guid.clone());
    Ok(guid)
}

#[derive(Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct SetupExecuteParams {
    guid: InternedString,
    password: Option<PasswordType>,
    recovery_source: Option<RecoverySource<PasswordType>>,
    kiosk: bool,
    hostname: Option<InternedString>,
}

rpc_toolkit::reflect_ts!(SetupExecuteParams);
rpc_toolkit::ts_export!(SetupExecuteParams, namespaces = [""]);

/// CLI-only flags for `setup execute`. The password is read from the
/// PASSWORD environment variable (matching `start-cli auth login`),
/// or prompted on a TTY — never accepted as a CLI argument so it
/// can't leak via `ps` or shell history. Recovery / migration callers
/// should hit the JSON-RPC endpoint directly.
#[derive(Deserialize, Serialize, Parser)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct SetupExecuteCliParams {
    /// Disk GUID returned by setup install-os, or an existing data drive
    #[arg(long)]
    guid: InternedString,
    /// Enable kiosk mode
    #[arg(long)]
    kiosk: bool,
    /// The server's .local hostname — up to 32 lowercase letters, numbers and
    /// hyphens, not starting or ending with a hyphen; defaults to a generated one
    #[arg(long)]
    hostname: Option<InternedString>,
}

/// CLI-only flags for `setup install-os`. Mirrors
/// `os_install::InstallOsParams` but lives here so we can keep
/// `#[group(skip)]` on `os_install::DataDrive` (manpage generation
/// requires it on every `Parser`-derived struct, and clap rejects
/// `#[command(flatten)] Option<DataDrive>` when the inner type has
/// `group(skip)`).
#[derive(Deserialize, Serialize, Parser)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct SetupInstallOsCliParams {
    /// Stable path to the OS drive
    #[arg(value_name = "OS_DRIVE", help = "help.arg.os-drive-path")]
    pub os_drive: PathBuf,
    /// Stable path to the data drive; may match <OS_DRIVE>.
    #[arg(long, help = "help.arg.data-drive-path")]
    pub data_drive: Option<PathBuf>,
    /// Wipe the data drive before use
    #[arg(long)]
    pub wipe: bool,
}

#[instrument(skip_all)]
async fn cli_install_os(
    HandlerArgs {
        context: ctx,
        parent_method,
        method,
        params:
            SetupInstallOsCliParams {
                os_drive,
                data_drive,
                wipe,
            },
        ..
    }: HandlerArgs<CliContext, SetupInstallOsCliParams>,
) -> Result<(), RpcError> {
    let body = if let Some(data_drive) = data_drive {
        imbl_value::json!({
            "osDrive": os_drive,
            "dataDrive": { "stablePath": data_drive, "wipe": wipe },
        })
    } else {
        imbl_value::json!({ "osDrive": os_drive })
    };
    let res = ctx
        .call_remote::<SetupContext>(&parent_method.into_iter().chain(method).join("."), body)
        .await?;
    print_remote_result(res)
}

/// Read a *new* password (for fresh setup): `PASSWORD` env if set,
/// otherwise prompt twice on the TTY and confirm. Mirrors
/// `cli_reset_password` in `auth.rs`.
fn read_new_password_env_or_prompt() -> Result<String, RpcError> {
    if let Ok(p) = std::env::var("PASSWORD") {
        return Ok(p);
    }
    let new_password = rpassword::prompt_password(&t!("auth.prompt-new-password"))?;
    let confirm = rpassword::prompt_password(&t!("auth.prompt-confirm"))?;
    if new_password != confirm {
        return Err(crate::Error::new(
            eyre!("{}", t!("auth.passwords-do-not-match")),
            crate::ErrorKind::IncorrectPassword,
        )
        .into());
    }
    Ok(new_password)
}

fn print_remote_result(res: imbl_value::Value) -> Result<(), RpcError> {
    match serde_json::to_string_pretty(&res) {
        Ok(s) => {
            println!("{s}");
            Ok(())
        }
        Err(e) => Err(RpcError::from(crate::Error::new(
            eyre!("{e}"),
            crate::ErrorKind::Serialization,
        ))),
    }
}

#[instrument(skip_all)]
async fn cli_attach(
    HandlerArgs {
        context: ctx,
        parent_method,
        method,
        params:
            SetupAttachCliParams {
                guid,
                kiosk,
                no_password,
            },
        ..
    }: HandlerArgs<CliContext, SetupAttachCliParams>,
) -> Result<(), RpcError> {
    let password = if no_password && std::env::var_os("PASSWORD").is_none() {
        None
    } else {
        let plaintext = crate::util::tui::read_password("PASSWORD", "Data drive password: ")?;
        Some(PasswordType::String(plaintext))
    };

    let res = ctx
        .call_remote::<SetupContext>(
            &parent_method.into_iter().chain(method).join("."),
            imbl_value::json!({
                "guid": guid,
                "password": password,
                "kiosk": kiosk,
            }),
        )
        .await?;
    print_remote_result(res)
}

#[instrument(skip_all)]
async fn cli_execute(
    HandlerArgs {
        context: ctx,
        parent_method,
        method,
        params:
            SetupExecuteCliParams {
                guid,
                kiosk,
                hostname,
            },
        ..
    }: HandlerArgs<CliContext, SetupExecuteCliParams>,
) -> Result<(), RpcError> {
    let plaintext = read_new_password_env_or_prompt()?;
    let password = PasswordType::String(plaintext);

    let res = ctx
        .call_remote::<SetupContext>(
            &parent_method.into_iter().chain(method).join("."),
            imbl_value::json!({
                "guid": guid,
                "password": password,
                "kiosk": kiosk,
                "hostname": hostname,
            }),
        )
        .await?;
    print_remote_result(res)
}

#[cfg(test)]
pub(crate) mod test {
    use super::*;

    pub(crate) fn context() -> (
        SetupContext,
        crate::net::web_server::WebServer<crate::net::gateway::WildcardListener>,
    ) {
        use crate::net::web_server::{Acceptor, WebServer};
        let mut listener = crate::net::gateway::WildcardListener::new(0).unwrap();
        listener.set_ip_info(crate::util::sync::Watch::new(Default::default()));
        let server = WebServer::new(Acceptor::new(listener), axum::Router::new());
        let dns = std::sync::Arc::new(crate::net::dns::DnsController::new(
            crate::util::sync::Watch::new(Default::default()),
        ));
        let context = SetupContext::init(
            &server,
            crate::context::config::ServerConfig::default(),
            dns,
            Some(crate::context::StartupIdentity::temporary(
                crate::db::model::private::generate_server_identity_key().0,
            )),
        )
        .unwrap();
        (context, server)
    }

    #[tokio::test]
    async fn unwrapped_attach_and_recovery_secrets_reject_before_accepting_setup_work() {
        let (context, _server) = context();
        let error = attach(
            context.clone(),
            AttachParams {
                guid: "fixture".into(),
                password: Some(PasswordType::String("secret".into())),
                kiosk: false,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::InvalidRequest);
        assert!(!context.setup_started());
        let error = execute(
            context.clone(),
            SetupExecuteParams {
                guid: "fixture".into(),
                password: None,
                kiosk: false,
                hostname: None,
                recovery_source: Some(RecoverySource::Backup {
                    target: BackupTargetFS::Cifs(Cifs {
                        hostname: "nas.invalid".into(),
                        path: "backup".into(),
                        username: "user".into(),
                        password: None,
                    }),
                    password: PasswordType::String("backup secret".into()),
                    server_id: "server".into(),
                }),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::InvalidRequest);
        assert!(!context.setup_started());
    }

    #[tokio::test]
    async fn invalid_cifs_jwe_is_an_error_instead_of_an_anonymous_mount() {
        let (context, _server) = context();
        let other = Jwk::generate_ec_key(josekit::jwk::alg::ec::EcCurve::P256).unwrap();
        let password =
            crate::util::crypto::EncryptedWire::encrypt("secret", &other.to_public_key().unwrap())
                .unwrap();
        let error = verify_cifs(
            context,
            VerifyCifsParams {
                hostname: "nas.invalid".into(),
                path: "backup".into(),
                username: "user".into(),
                password: Some(PasswordType::EncryptedWire(password)),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unknown);
    }

    fn hostname(value: &str) -> ServerHostname {
        ServerHostname::new(InternedString::intern(value)).unwrap()
    }

    #[test]
    fn transfer_preserves_the_existing_hostname() {
        assert_eq!(
            setup_hostname(hostname("preserved-host"), None).as_ref(),
            "preserved-host"
        );
    }

    #[test]
    fn transfer_repairs_an_existing_hostname_over_the_limit() {
        assert_eq!(
            setup_hostname(hostname(&"a".repeat(50)), None).as_ref(),
            "a".repeat(32)
        );
    }

    #[test]
    fn transfer_uses_an_explicit_replacement_hostname() {
        assert_eq!(
            setup_hostname(
                hostname("preserved-host"),
                Some(hostname("replacement-host"))
            )
            .as_ref(),
            "replacement-host"
        );
    }
}

pub async fn execute(
    ctx: SetupContext,
    SetupExecuteParams {
        guid,
        password,
        recovery_source,
        kiosk,
        hostname,
    }: SetupExecuteParams,
) -> Result<SetupProgress, Error> {
    if let Some(RecoverySource::Migrate { guid: old_guid }) = &recovery_source {
        if old_guid.as_str() == <InternedString as AsRef<str>>::as_ref(&guid) {
            return Err(Error::new(
                eyre!("{}", t!("setup.transfer-source-is-destination")),
                ErrorKind::InvalidRequest,
            ));
        }
    }

    let password = password
        .map(|password| password.decrypt_in_session(&ctx, &ctx))
        .transpose()?;
    let recovery = match recovery_source {
        Some(RecoverySource::Backup {
            target,
            password,
            server_id,
        }) => Some(RecoverySource::Backup {
            target,
            password: password.decrypt_in_session(&ctx, &ctx)?,
            server_id,
        }),
        Some(RecoverySource::Migrate { guid }) => Some(RecoverySource::Migrate { guid }),
        None => None,
    };

    let hostname = ServerHostname::new_opt(hostname)?;

    let setup_ctx = ctx.clone();
    ctx.run_setup(move || execute_inner(setup_ctx, guid, password, recovery, kiosk, hostname))?;

    Ok(ctx.progress(None).await)
}

#[instrument(skip_all)]
pub async fn complete(ctx: SetupContext) -> Result<SetupResult, Error> {
    match ctx.result.get() {
        Some(Ok((res, ctx))) => {
            crate::context::startup::complete_identity(
                &ctx.account
                    .peek(|account| account.server_identity_key.clone()),
                &ctx.disk_guid,
            )
            .await?;
            Command::new("systemd-firstboot")
                .arg("--root=/media/startos/config/overlay/")
                .arg(format!("--hostname={}", res.hostname.as_ref()))
                .invoke(ErrorKind::ParseSysInfo)
                .await?;
            Command::new("sync").invoke(ErrorKind::Filesystem).await?;

            Ok(res.clone())
        }
        Some(Err(e)) => Err(e.clone_output()),
        None => Err(Error::new(
            eyre!("{}", t!("setup.execute-not-completed")),
            crate::ErrorKind::InvalidRequest,
        )),
    }
}

#[instrument(skip_all)]
pub async fn exit(ctx: SetupContext) -> Result<(), Error> {
    let shutdown = if let Some((rootfs, config)) = ctx.install_rootfs.replace(None) {
        config.unmount(false).await?;
        rootfs.unmount().await?;
        Some(Shutdown {
            disk_guid: ctx.disk_guid.get().cloned(),
            restart: true,
        })
    } else {
        None
    };

    ctx.shutdown
        .send(shutdown)
        .map_err(|e| eyre!("failed to shutdown: {e}"))
        .log_err();
    Ok(())
}

#[instrument(skip_all)]
pub async fn restart(ctx: SetupContext) -> Result<(), Error> {
    if let Some((rootfs, config)) = ctx.install_rootfs.replace(None) {
        config.unmount(false).await?;
        rootfs.unmount().await?;
    }
    ctx.shutdown
        .send(Some(Shutdown {
            disk_guid: ctx.disk_guid.get().cloned(),
            restart: true,
        }))
        .map_err(|e| eyre!("failed to shutdown: {e}"))
        .log_err();
    Ok(())
}

#[instrument(skip_all)]
pub async fn shutdown(ctx: SetupContext) -> Result<(), Error> {
    if let Some((rootfs, config)) = ctx.install_rootfs.replace(None) {
        config.unmount(false).await?;
        rootfs.unmount().await?;
    }
    ctx.shutdown
        .send(Some(Shutdown {
            disk_guid: ctx.disk_guid.get().cloned(),
            restart: false,
        }))
        .map_err(|e| eyre!("failed to shutdown: {e}"))
        .log_err();
    Ok(())
}

#[instrument(skip_all)]
pub async fn execute_inner(
    ctx: SetupContext,
    guid: InternedString,
    password: Option<String>,
    recovery_source: Option<RecoverySource<String>>,
    kiosk: bool,
    hostname: Option<ServerHostname>,
) -> Result<(SetupResult, RpcContext), Error> {
    let progress = &ctx.progress;

    if !crate::disk::mount::util::is_mountpoint(Path::new(DATA_DIR).join("main")).await? {
        let mut disk_phase = progress.add_phase(t!("setup.opening-data-drive").into(), Some(10));
        disk_phase.start();
        let requires_reboot = crate::disk::main::import(
            &*guid,
            DATA_DIR,
            ImportMode::ReadWrite(if tokio::fs::metadata(REPAIR_DISK_PATH).await.is_ok() {
                RepairStrategy::Aggressive
            } else {
                RepairStrategy::Preen
            }),
            if guid.ends_with("_UNENC") {
                None
            } else {
                Some(DEFAULT_PASSWORD)
            },
            Some(progress),
        )
        .await?;
        let _ = ctx.disk_guid.set(guid.clone());
        crate::util::io::delete_file(REPAIR_DISK_PATH).await?;
        if requires_reboot.0 {
            crate::disk::main::export(&*guid, DATA_DIR).await?;
            return Err(Error::new(
                eyre!("{}", t!("setup.disk-errors-corrected-restart-required")),
                ErrorKind::DiskManagement,
            ));
        }
        disk_phase.complete();
    }

    let restore_phase = match recovery_source.as_ref() {
        Some(RecoverySource::Backup { .. }) => {
            Some(progress.add_phase(t!("setup.restoring-backup").into(), Some(100)))
        }
        Some(RecoverySource::Migrate { .. }) => {
            Some(progress.add_phase(t!("setup.transferring-data").into(), Some(100)))
        }
        None => None,
    };
    let init_phases = InitPhases::new(&progress);
    let rpc_ctx_phases = InitRpcContextPhases::new(&progress);

    let progress = SetupExecuteProgress {
        init_phases,
        restore_phase,
        rpc_ctx_phases,
    };

    match recovery_source {
        Some(RecoverySource::Backup {
            target,
            password: recovery_password,
            server_id,
        }) => {
            recover(
                &ctx,
                guid,
                password,
                target,
                server_id,
                recovery_password,
                kiosk,
                hostname,
                progress,
            )
            .await
        }
        Some(RecoverySource::Migrate { guid: old_guid }) => {
            migrate(&ctx, guid, &old_guid, password, kiosk, hostname, progress).await
        }
        None => {
            fresh_setup(
                &ctx,
                guid,
                &password.ok_or_else(|| {
                    Error::new(
                        eyre!("{}", t!("setup.password-required")),
                        ErrorKind::InvalidRequest,
                    )
                })?,
                kiosk,
                hostname,
                progress,
            )
            .await
        }
    }
}

pub struct SetupExecuteProgress {
    pub init_phases: InitPhases,
    pub restore_phase: Option<PhaseProgressTrackerHandle>,
    pub rpc_ctx_phases: InitRpcContextPhases,
}

async fn fresh_setup(
    ctx: &SetupContext,
    guid: InternedString,
    password: &str,
    kiosk: bool,
    hostname: Option<ServerHostname>,
    SetupExecuteProgress {
        init_phases,
        rpc_ctx_phases,
        ..
    }: SetupExecuteProgress,
) -> Result<(SetupResult, RpcContext), Error> {
    let account = AccountInfo::new_with_identity(
        password,
        root_ca_start_time().await,
        hostname,
        ctx.startup_rpc.key()?,
    )?;

    let db = ctx.db().await?;
    sync_kiosk(kiosk).await?;

    let language = ctx.language.peek(|a| a.clone());
    let keyboard = ctx.keyboard.peek(|a| a.clone());

    if let Some(language) = &language {
        save_language(&**language).await?;
    }

    if let Some(keyboard) = &keyboard {
        keyboard.save().await?;
    }

    db.put(&ROOT, &Database::init(&account, kiosk, language, keyboard)?)
        .await?;
    drop(db);

    let config = ctx.config.peek(|c| c.clone());

    let init_result = init(&ctx.webserver, ctx.dns.clone(), &config, &guid, init_phases).await?;

    let rpc_ctx = RpcContext::init(
        &ctx.webserver,
        ctx.dns.clone(),
        &config,
        guid,
        Some(init_result),
        rpc_ctx_phases,
    )
    .await?;

    write_shadow(password).await?;

    Ok((
        SetupResult {
            hostname: account.hostname,
            root_ca: Pem(account.root_ca_cert),
            needs_restart: ctx.install_rootfs.peek(|a| a.is_some()),
        },
        rpc_ctx,
    ))
}

#[instrument(skip_all)]
async fn recover(
    ctx: &SetupContext,
    guid: InternedString,
    password: Option<String>,
    recovery_source: BackupTargetFS,
    server_id: String,
    recovery_password: String,
    kiosk: bool,
    hostname: Option<ServerHostname>,
    progress: SetupExecuteProgress,
) -> Result<(SetupResult, RpcContext), Error> {
    let recovery_source = TmpMountGuard::mount(&recovery_source, ReadWrite).await?;
    recover_full_server(
        ctx,
        guid.clone(),
        password,
        recovery_source,
        &server_id,
        &recovery_password,
        kiosk,
        hostname,
        progress,
    )
    .await
}

/// New-volume copies require fresh FDE signing identities, firmware enrollment and slot authority.
fn reset_transferred_authorities(db: &mut DatabaseModel) -> Result<(), Error> {
    let private = db.as_private_mut();
    private.as_luks_credentials_mut().ser(&None)?;
    private.as_fde_enrollment_mut().ser(&None)?;
    Ok(())
}

/// Keeps copied authority invisible until native recovery and durable reset finish.
async fn stage_transferred_database(
    files: &[PathBuf; 4],
    destination: &Path,
    progress: &Counter,
) -> Result<TmpDir, Error> {
    let staging = TmpDir::new_in(destination).await?;
    tokio::fs::set_permissions(&*staging, std::fs::Permissions::from_mode(0o700)).await?;
    let mut has_store = false;
    for (index, source) in files.iter().enumerate() {
        let metadata = match tokio::fs::symlink_metadata(source).await {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_ctx(|_| (ErrorKind::Filesystem, source.display()));
            }
        };
        if !metadata.is_file() {
            return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput))
                .with_ctx(|_| (ErrorKind::Filesystem, source.display()));
        }
        copy_file(source, staging.join(source.file_name().unwrap())).await?;
        progress.add(metadata.len());
        has_store |= index < 2;
    }
    if !has_store {
        return Err(Error::new(
            std::io::Error::new(std::io::ErrorKind::NotFound, files[0].display().to_string()),
            ErrorKind::Filesystem,
        ));
    }
    let path = staging.join(crate::db::DATABASE_NAME);
    let database = PatchDb::open(&path).await?;
    let reset = async {
        let db = TypedPatchDb::<Database>::load_unchecked(database.clone());
        let _secret_memory = crate::fde::memory::protect_authorities(&db.peek().await)?;
        db.mutate(reset_transferred_authorities).await.result
    }
    .await;
    database.close().await;
    reset?;
    open_file(&path).await?.sync_all().await?;
    Ok(staging)
}

/// Publishes the database after both copies finish and copied authority resets durably.
/// Requires stable read-only sources and exclusive ownership of fresh destination trees.
async fn copy_transferred_data(
    main_source: &Path,
    package_source: &Path,
    main_destination: &Path,
    package_destination: &Path,
    progress: &Counter,
) -> Result<(), Error> {
    let database_files = PatchDb::storage_paths(main_source.join(crate::db::DATABASE_NAME));
    let excluded_package_paths = [package_source.join("tmp")];
    try_join!(
        dir_copy_excluding(
            main_source,
            main_destination,
            &database_files,
            Some(progress)
        ),
        dir_copy_excluding(
            package_source,
            package_destination,
            &excluded_package_paths,
            Some(progress),
        )
    )?;
    let staging = stage_transferred_database(&database_files, main_destination, progress).await?;
    rename(
        staging.join(crate::db::DATABASE_NAME),
        main_destination.join(crate::db::DATABASE_NAME),
    )
    .await?;
    open_file(main_destination).await?.sync_all().await?;
    staging.delete().await?;
    Ok(())
}

#[instrument(skip_all)]
async fn migrate(
    ctx: &SetupContext,
    guid: InternedString,
    old_guid: &str,
    password: Option<String>,
    kiosk: bool,
    hostname: Option<ServerHostname>,
    SetupExecuteProgress {
        init_phases,
        restore_phase,
        rpc_ctx_phases,
    }: SetupExecuteProgress,
) -> Result<(SetupResult, RpcContext), Error> {
    let mut restore_phase = restore_phase.or_not_found("restore progress")?;

    restore_phase.start();
    restore_phase.set_units(Some(ProgressUnits::Bytes));

    let transfer_result = async {
        let requires_reboot = crate::disk::main::import(
            old_guid,
            "/media/startos/migrate",
            ImportMode::ReadOnly,
            None,
            Some(&ctx.progress),
        )
        .await?;
        if requires_reboot.0 {
            return Err(Error::new(
                eyre!("{}", t!("setup.disk-errors-corrected-restart-required")),
                ErrorKind::DiskManagement,
            ));
        }

        let main_transfer_args = ("/media/startos/migrate/main/", formatcp!("{MAIN_DATA}/"));
        let package_data_transfer_args = (
            "/media/startos/migrate/package-data/",
            formatcp!("{PACKAGE_DATA}/"),
        );
        let package_data_tmp = Path::new(package_data_transfer_args.0).join("tmp");
        let ordering = std::sync::atomic::Ordering::Relaxed;
        let transfer_size = Counter::new(0, ordering);

        let size = tokio::select! {
            res = async {
                let (main_size, package_data_size) = try_join!(
                    dir_size(main_transfer_args.0, Some(&transfer_size)),
                    dir_size_excluding(
                        package_data_transfer_args.0,
                        &package_data_tmp,
                        Some(&transfer_size),
                    )
                )?;
                Ok::<_, Error>(main_size + package_data_size)
            } => { res? },
            res = async {
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    restore_phase.set_total(transfer_size.load());
                }
            } => res,
        };

        restore_phase.set_total(size);

        let transfer_progress = Counter::new(0, ordering);

        tokio::select! {
            res = async {
                copy_transferred_data(
                    Path::new(main_transfer_args.0),
                    Path::new(package_data_transfer_args.0),
                    Path::new(&main_transfer_args.1),
                    Path::new(&package_data_transfer_args.1),
                    &transfer_progress,
                ).await?;
                Ok::<_, Error>(())
            } => { res? },
            res = async {
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    restore_phase.set_done(transfer_progress.load());
                }
            } => res,
        }
        Command::new("sync").invoke(ErrorKind::Filesystem).await?;
        Ok::<_, Error>(())
    }
    .await;

    let deactivate_result = crate::disk::main::deactivate(old_guid, "/media/startos/migrate").await;
    if let Err(error) = transfer_result {
        deactivate_result.log_err();
        return Err(error);
    }
    deactivate_result?;
    restore_phase.complete();

    let (account, net_ctrl) =
        setup_init(&ctx, &guid, password, kiosk, hostname, init_phases).await?;

    let rpc_ctx = RpcContext::init(
        &ctx.webserver,
        ctx.dns.clone(),
        &ctx.config.peek(|c| c.clone()),
        guid,
        Some(net_ctrl),
        rpc_ctx_phases,
    )
    .await?;

    Ok((
        SetupResult {
            hostname: account.hostname,
            root_ca: Pem(account.root_ca_cert),
            needs_restart: ctx.install_rootfs.peek(|a| a.is_some()),
        },
        rpc_ctx,
    ))
}

#[cfg(test)]
#[path = "setup_transfer_tests.rs"]
mod transfer_tests;

pub async fn set_language(ctx: SetupContext, params: SetLanguageParams) -> Result<(), Error> {
    params.validate()?;
    let SetLanguageParams { language } = params;
    set_locale(&*language);
    ctx.language.replace(Some(language));
    Ok(())
}

pub async fn set_keyboard(ctx: SetupContext, options: KeyboardOptions) -> Result<(), Error> {
    options.validate()?;
    options.apply_to_session().await?;
    ctx.keyboard.replace(Some(options));
    Ok(())
}
