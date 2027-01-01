use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::IsTerminal;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Weak};
use std::time::Duration;

use axum::extract::ws::Utf8Bytes;
use clap::Parser;
use futures::future::BoxFuture;
use futures::stream::FusedStream;
use futures::{FutureExt, SinkExt, StreamExt, TryStreamExt};
use imbl_value::{InternedString, json};
use itertools::Itertools;
use persistent_container::PersistentContainer;
use rpc_toolkit::HandlerArgs;
use serde::{Deserialize, Serialize};
use service_actor::ServiceActor;
use termion::raw::IntoRawMode;
use tokio::process::Command;
use url::Url;

use crate::context::{CliContext, RpcContext};
use crate::db::model::package::{
    InstalledState, ManifestPreference, PackageState, PackageStateMatchModelRef, UpdatingState,
};
use crate::disk::mount::filesystem::ReadOnly;
use crate::disk::mount::guard::{GenericMountGuard, MountGuard};
use crate::lxc::ContainerId;
use crate::notifications::{NotificationLevel, notify};
use crate::prelude::*;
use crate::rpc_continuations::{Guid, RpcContinuation, WebSocket, WebSocketPolicy};
use crate::s9pk::S9pk;
use crate::service::action::update_tasks;
use crate::service::rpc::{ExitParams, InitKind};
use crate::service::service_map::InstallProgressHandles;
use crate::service::uninstall::cleanup;
use crate::status::StatusInfo;
use crate::util::Never;
use crate::util::actor::concurrent::ConcurrentActor;
use crate::util::future::NonDetachingJoinHandle;
use crate::util::io::{
    AsyncReadStream, AtomicFile, TermSize, delete_file, maybe_read_file_to_string,
};
use crate::util::serde::Der64;
use crate::util::sync::SyncMutex;
use crate::util::tui::choose;
use crate::volume::{PKG_VOLUME_DIR, data_dir};
use crate::{ActionId, CAP_1_KiB, DATA_DIR, ImageId, PackageId};

pub mod action;
pub mod action_files;
#[cfg(test)]
mod attach_cli_tests;
mod attach_environment;
mod attach_input;
mod attach_output;
mod attach_stdin;
#[cfg(test)]
mod attach_tests;
pub mod cli;
pub mod effects;
pub mod exec;
mod force_stop;
pub mod persistent_container;
pub mod procedure_name;
mod rpc;
mod service_actor;
pub mod service_map;
pub mod start_stop;
mod transition;
pub mod uninstall;

pub use procedure_name::ProcedureName;
pub use service_map::ServiceMap;

pub const HEALTH_CHECK_COOLDOWN_SECONDS: u64 = 15;
pub const HEALTH_CHECK_GRACE_PERIOD_SECONDS: u64 = 5;
pub const SYNC_RETRY_COOLDOWN_SECONDS: u64 = 10;

pub type Task<'a> = BoxFuture<'a, Result<(), Error>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LoadDisposition {
    Retry,
    Undo,
}

/// Read the data version file for a service from disk.
/// Returns `Ok(None)` if the file does not exist (fresh install).
pub async fn get_data_version(id: &PackageId) -> Result<Option<String>, Error> {
    let path = Path::new(DATA_DIR)
        .join(PKG_VOLUME_DIR)
        .join(id)
        .join("data")
        .join(".version");
    let s = maybe_read_file_to_string(&path).await?;
    Ok(s.map(|s| s.trim().to_string()))
}

/// Notify and propagate: a failed rollback must stop the load, not pass for a clean revert.
async fn report_failed_rollback(
    ctx: &RpcContext,
    id: &PackageId,
    res: Result<(), Error>,
) -> Result<(), Error> {
    let Err(e) = res else {
        return Ok(());
    };
    tracing::error!("Failed to restore volumes for {id}: {e}");
    tracing::debug!("{e:?}");
    let message = e.to_string();
    ctx.db
        .mutate(|db| {
            notify(
                db,
                Some(id.clone()),
                NotificationLevel::Error,
                t!("service.mod.rollback-failed-title").to_string(),
                t!("service.mod.rollback-failed-message", error = message).to_string(),
                (),
            )
        })
        .await
        .result
        .log_err();
    Err(e)
}

struct RootCommand(pub String);

#[derive(Clone, Debug, Serialize, Deserialize, Default, VisitFields)]
pub struct MiB(pub u64);

rpc_toolkit::reflect_ts!(MiB);

impl MiB {
    pub fn new(value: u64) -> Self {
        Self(value / 1024 / 1024)
    }
    #[allow(non_snake_case)]
    fn from_MiB(value: u64) -> Self {
        Self(value)
    }
}

impl std::fmt::Display for MiB {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} MiB", self.0)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, VisitFields)]
pub struct ServiceStats {
    pub container_id: Arc<ContainerId>,
    pub memory_usage: MiB,
    pub memory_limit: MiB,
}

rpc_toolkit::reflect_ts!(ServiceStats);

pub struct ServiceRef(Arc<Service>);
impl ServiceRef {
    pub fn weak(&self) -> Weak<Service> {
        Arc::downgrade(&self.0)
    }

    fn request_quiesce(&self) {
        self.seed
            .persistent_container
            .state
            .send_modify(|state| state.quiescing = true);
    }

    /// Requests update shutdown while retaining the recorded run intent.
    pub async fn quiesce(&self) -> Result<(), Error> {
        self.request_quiesce();
        let id = self.seed.id.clone();
        let db = self.seed.ctx.db.clone();
        db.mutate(|db| {
            db.as_public_mut()
                .as_package_data_mut()
                .as_idx_mut(&id)
                .or_not_found(&id)?
                .as_status_info_mut()
                .as_desired_mut()
                .map_mutate(|s| Ok(s.updating()))?;
            Ok(())
        })
        .await
        .result
    }

    fn wait_stopped(&self) -> BoxFuture<'static, Result<(), Error>> {
        let state = self.seed.persistent_container.state.subscribe();
        let db = self.seed.ctx.db.clone();
        let id = self.seed.id.clone();
        async move {
            let watch = db
                .watch(
                    format!("/public/packageData/{id}/statusInfo")
                        .parse()
                        .unwrap(),
                )
                .await
                .typed::<StatusInfo>();
            transition::wait_stopped(state, watch).await
        }
        .boxed()
    }

    pub async fn uninstall(
        self,
        uninit: ExitParams,
        force: bool,
    ) -> Result<BoxFuture<'static, Result<(), Error>>, Error> {
        let id = self.seed.persistent_container.s9pk.as_manifest().id.clone();
        let ctx = self.seed.ctx.clone();
        let uninit_res = self.shutdown(Some(uninit.clone())).await;
        if force {
            uninit_res.log_err();
        } else {
            uninit_res?;
        }

        Self::uninstall_cleanup(ctx, id, uninit).await
    }

    async fn uninstall_cleanup(
        ctx: RpcContext,
        id: PackageId,
        uninit: ExitParams,
    ) -> Result<BoxFuture<'static, Result<(), Error>>, Error> {
        let s9pk_path = ctx
            .db
            .peek()
            .await
            .into_public()
            .into_package_data()
            .into_idx(&id)
            .map(|pde| pde.into_s9pk());

        Ok(async move {
            if let Some(s9pk_path) = s9pk_path {
                delete_file(s9pk_path.de()?).await?;
            }

            if uninit.is_uninstall() {
                uninstall::cleanup(&ctx, &id, false).await?;
            }
            Ok(())
        }
        .boxed())
    }
    pub(super) async fn drain_effects(&self) -> Result<(), Error> {
        if let Some((hdl, shutdown)) = self.seed.persistent_container.rpc_server.send_replace(None)
        {
            shutdown.shutdown();
            hdl.wait_for_abort().await.ok();
        }
        Ok(())
    }

    pub(super) async fn kill_container(&self) -> Result<(), Error> {
        self.seed
            .persistent_container
            .lxc_container
            .get()
            .or_not_found("lxc container")?
            .kill()
            .await
    }

    pub(super) async fn hard_shutdown(self) -> Result<(), Error> {
        let service = Arc::try_unwrap(self.0).map_err(|_| {
            Error::new(
                eyre!("{}", t!("service.mod.service-actor-held-after-shutdown")),
                ErrorKind::Unknown,
            )
        })?;
        service
            .actor
            .shutdown(crate::util::actor::PendingMessageStrategy::CancelAll)
            .await;
        Arc::try_unwrap(service.seed)
            .map_err(|_| {
                Error::new(
                    eyre!(
                        "{}",
                        t!("service.mod.service-actor-seed-held-after-shutdown")
                    ),
                    ErrorKind::Unknown,
                )
            })?
            .persistent_container
            .hard_exit()
            .await
    }

    fn request_exit(&self, uninit: Option<ExitParams>) -> BoxFuture<'static, Result<(), Error>> {
        let client = self.seed.persistent_container.rpc_client.clone();
        let serving = self.seed.persistent_container.rpc_server.borrow().is_some();
        let target = uninit.unwrap_or_else(|| {
            ExitParams::target_version(&*self.seed.persistent_container.s9pk.as_manifest().version)
        });
        async move {
            if serving {
                client.request(rpc::Exit, target).await?;
            }
            Ok(())
        }
        .boxed()
    }

    pub async fn shutdown(self, uninit: Option<ExitParams>) -> Result<(), Error> {
        let exit = self.request_exit(uninit.clone()).await;
        let teardown = self.finish_shutdown(uninit).await;
        match exit {
            Ok(()) => teardown,
            Err(error) => {
                teardown.log_err();
                Err(error)
            }
        }
    }

    /// Exit has completed; consuming teardown must not invoke uninit again.
    async fn finish_shutdown(self, uninit: Option<ExitParams>) -> Result<(), Error> {
        if let Some((hdl, shutdown)) = self.seed.persistent_container.rpc_server.send_replace(None)
        {
            shutdown.shutdown();
            tokio::time::timeout(Duration::from_secs(30), hdl)
                .await
                .with_kind(ErrorKind::Timeout)?
                .with_kind(ErrorKind::Cancelled)?;
        }
        let service = Arc::try_unwrap(self.0).map_err(|_| {
            Error::new(
                eyre!("{}", t!("service.mod.service-actor-held-after-shutdown")),
                ErrorKind::Unknown,
            )
        })?;
        service
            .actor
            .shutdown(crate::util::actor::PendingMessageStrategy::FinishAll { timeout: None })
            .await;
        Arc::try_unwrap(service.seed)
            .map_err(|_| {
                Error::new(
                    eyre!(
                        "{}",
                        t!("service.mod.service-actor-seed-held-after-shutdown")
                    ),
                    ErrorKind::Unknown,
                )
            })?
            .persistent_container
            .exit(uninit)
            .await?;
        Ok(())
    }
}

impl Deref for ServiceRef {
    type Target = Service;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl From<Service> for ServiceRef {
    fn from(value: Service) -> Self {
        Self(Arc::new(value))
    }
}

pub struct Service {
    actor: ConcurrentActor<ServiceActor>,
    seed: Arc<ServiceActorSeed>,
}
impl Service {
    pub(crate) fn shared_volume_mounts(
        &self,
    ) -> &tokio::sync::Mutex<crate::shared_volumes::mounts::SharedVolumeMounts> {
        &self.seed.persistent_container.shared_volumes
    }

    pub fn is_initialized(&self) -> bool {
        self.seed.persistent_container.state.borrow().rt_initialized
    }

    /// Re-evaluate all tasks that reference this service's actions.
    /// Called after every service init to update task active state.
    #[instrument(skip_all)]
    pub async fn recheck_tasks(&self) -> Result<(), Error> {
        let service_id = &self.seed.id;
        let peek = self.seed.ctx.db.peek().await;
        let mut action_input: BTreeMap<ActionId, Value> = BTreeMap::new();
        let tasks: BTreeSet<_> = peek
            .as_public()
            .as_package_data()
            .as_entries()?
            .into_iter()
            .map(|(_, pde)| {
                Ok(pde
                    .as_tasks()
                    .as_entries()?
                    .into_iter()
                    .map(|(_, r)| {
                        let t = r.as_task();
                        Ok::<_, Error>(
                            if t.as_package_id().de()? == *service_id
                                && t.as_input().transpose_ref().is_some()
                            {
                                Some(t.as_action_id().de()?)
                            } else {
                                None
                            },
                        )
                    })
                    .filter_map_ok(|a| a))
            })
            .flatten_ok()
            .map(|a| a.and_then(|a| a))
            .try_collect()?;
        let event_id = Guid::new();
        for action_id in tasks {
            if let Some(input) = self
                .get_action_input(event_id.clone(), action_id.clone(), Value::Null, None)
                .await
                .log_err()
                .flatten()
                .and_then(|i| i.value)
            {
                action_input.insert(action_id, input);
            }
        }
        self.seed
            .ctx
            .db
            .mutate(|db| {
                for (action_id, input) in &action_input {
                    for (_, pde) in db.as_public_mut().as_package_data_mut().as_entries_mut()? {
                        pde.as_tasks_mut().mutate(|tasks| {
                            update_tasks(tasks, service_id, action_id, input, false);
                            Ok(())
                        })?;
                    }
                }
                Ok(())
            })
            .await
            .result?;
        Ok(())
    }

    #[instrument(skip_all)]
    async fn new(
        ctx: RpcContext,
        s9pk: S9pk,
        event_id: Guid,
        init_kind: Option<InitKind>,
        recovery_source: Option<impl GenericMountGuard>,
        init_progress: Option<crate::progress::PhaseProgressTrackerHandle>,
    ) -> Result<ServiceRef, Error> {
        let id = s9pk.as_manifest().id.clone();
        ctx.db
            .mutate(|db| {
                db.as_public_mut()
                    .as_package_data_mut()
                    .as_idx_mut(&id)
                    .or_not_found(&id)?
                    .as_status_info_mut()
                    .init()
            })
            .await
            .result?;
        let service =
            Self::prepare(ctx, s9pk, Arc::new(SyncMutex::new(None)), init_progress).await?;
        let service = Self::initialize(service, event_id, init_kind, recovery_source).await?;
        service
            .seed
            .persistent_container
            .state
            .send_modify(|state| state.rt_initialized = true);
        Ok(service)
    }

    async fn prepare(
        ctx: RpcContext,
        s9pk: S9pk,
        backup_phase: Arc<SyncMutex<Option<crate::progress::PhaseProgressTrackerHandle>>>,
        init_progress: Option<crate::progress::PhaseProgressTrackerHandle>,
    ) -> Result<ServiceRef, Error> {
        let id = s9pk.as_manifest().id.clone();
        let persistent_container = PersistentContainer::new(&ctx, s9pk).await?;
        let required =
            effects::dependency::required_base_dependencies(&persistent_container.s9pk).await?;
        ctx.db
            .mutate(|db| {
                db.as_public_mut()
                    .as_package_data_mut()
                    .as_idx_mut(&id)
                    .or_not_found(&id)?
                    .as_current_dependencies_mut()
                    .ser(&required)
            })
            .await
            .result?;
        Ok(Self::from_container(
            ctx,
            persistent_container,
            backup_phase,
            init_progress,
        ))
    }

    async fn initialize(
        service: ServiceRef,
        event_id: Guid,
        init_kind: Option<InitKind>,
        recovery_source: Option<impl GenericMountGuard>,
    ) -> Result<ServiceRef, Error> {
        let recovery_guard = if let Some(recovery_source) = &recovery_source {
            service.shared_volume_mounts().lock().await.block();
            Some(
                service
                    .seed
                    .persistent_container
                    .mount_backup(recovery_source.path().join("data"), ReadOnly)
                    .await?,
            )
        } else {
            None
        };
        service
            .seed
            .persistent_container
            .init(service.weak(), event_id, init_kind)
            .await?;
        service.recheck_tasks().await?;
        if let Some(recovery_guard) = recovery_guard {
            recovery_guard.unmount(true).await?;
        }
        if let Some(recovery_source) = recovery_source {
            recovery_source.unmount().await?;
            service.shared_volume_mounts().lock().await.allow();
        }
        Ok(service)
    }

    /// Preserves desired state and pending backup ownership across runtime replacement.
    async fn recover_stopped(
        ctx: RpcContext,
        s9pk: S9pk,
        backup: Option<transition::backup::PendingBackup>,
        backup_phase: Arc<SyncMutex<Option<crate::progress::PhaseProgressTrackerHandle>>>,
        quiescing: bool,
    ) -> Result<ServiceRef, Error> {
        let service = Self::prepare(ctx, s9pk, backup_phase, None).await?;
        service.seed.backup.replace(backup);
        let service = Self::initialize(service, Guid::new(), None, None::<MountGuard>).await?;
        service.seed.persistent_container.set_forcing_stop(true);
        service
            .seed
            .persistent_container
            .state
            .send_modify(|state| {
                state.stop_rpc_result = Some(Ok(()));
                state.quiescing = quiescing;
                state.rt_initialized = true;
            });
        Ok(service)
    }

    fn from_container(
        ctx: RpcContext,
        persistent_container: PersistentContainer,
        backup_phase: Arc<SyncMutex<Option<crate::progress::PhaseProgressTrackerHandle>>>,
        init_progress: Option<crate::progress::PhaseProgressTrackerHandle>,
    ) -> ServiceRef {
        let seed = Arc::new(ServiceActorSeed {
            id: persistent_container.s9pk.as_manifest().id.clone(),
            persistent_container,
            ctx,
            backup: SyncMutex::new(None),
            backup_phase,
            init_phase: SyncMutex::new(init_progress),
            action_files: Arc::new(action_files::ActionFiles::default()),
        });
        Self {
            actor: ConcurrentActor::new(ServiceActor(seed.clone())),
            seed,
        }
        .into()
    }

    pub(in crate::service) async fn isolated_backup(
        seed: &ServiceActorSeed,
        event_id: Guid,
        path: PathBuf,
    ) -> Result<(), Error> {
        let container =
            PersistentContainer::new_backup(&seed.ctx, seed.persistent_container.s9pk.clone())
                .await?;
        let backup =
            Self::from_container(seed.ctx.clone(), container, seed.backup_phase.clone(), None);
        let result = async {
            let container = &backup.seed.persistent_container;
            container
                .init_backup(backup.weak(), event_id.clone())
                .await?;
            let guard = container
                .mount_backup(path, crate::disk::mount::filesystem::ReadWrite)
                .await?;
            let result = container
                .execute::<crate::util::serde::NoOutput>(
                    event_id,
                    ProcedureName::CreateBackup,
                    Value::Null,
                    None,
                )
                .await;
            let unmount = guard.unmount(true).await;
            result?;
            unmount
        }
        .await;
        let shutdown = backup.shutdown(None).await;
        let mut errors = ErrorCollection::new();
        errors.handle(result);
        errors.handle(shutdown);
        errors.into_result()
    }

    #[instrument(skip_all)]
    pub async fn load(
        ctx: &RpcContext,
        id: &PackageId,
        disposition: LoadDisposition,
    ) -> Result<Option<ServiceRef>, Error> {
        let handle_installed = {
            let ctx = ctx.clone();
            move |s9pk: S9pk| async move {
                crate::volume::ensure_volume_root(&s9pk.as_manifest().id).await?;
                for volume_id in &s9pk.as_manifest().volumes {
                    let path = data_dir(DATA_DIR, &s9pk.as_manifest().id, volume_id);
                    if tokio::fs::metadata(&path).await.is_err() {
                        tokio::fs::create_dir_all(&path).await?;
                    }
                }
                Self::new(ctx, s9pk, Guid::new(), None, None::<MountGuard>, None)
                    .await
                    .map(Some)
            }
        };
        let Some(entry) = ctx
            .db
            .peek()
            .await
            .into_public()
            .into_package_data()
            .into_idx(id)
        else {
            return Ok(None);
        };
        let s9pk_path = entry.as_s9pk().de()?;
        let state = entry.as_state_info().as_match();
        match state {
            PackageStateMatchModelRef::Installing(_) => {
                if disposition == LoadDisposition::Retry {
                    if let Ok(s9pk) = S9pk::open(&s9pk_path, Some(id)).await.map_err(|e| {
                        tracing::error!("Error opening s9pk for install: {e}");
                        tracing::debug!("{e:?}")
                    }) {
                        let init_kind = if get_data_version(id).await.ok().flatten().is_some() {
                            InitKind::Update
                        } else {
                            InitKind::Install
                        };
                        if let Ok(service) = Self::install(
                            ctx.clone(),
                            s9pk,
                            &s9pk_path,
                            &None,
                            init_kind,
                            None::<Never>,
                            None,
                        )
                        .await
                        .map_err(|e| {
                            tracing::error!("Error installing service: {e}");
                            tracing::debug!("{e:?}")
                        }) {
                            crate::volume::InstallBackup::of(id)
                                .remove()
                                .await
                                .log_err();
                            return Ok(Some(service));
                        }
                    }
                }
                let backup = crate::volume::InstallBackup::of(id);
                backup.resolve_pending().await.log_err();
                // Data that predates the install can lack a backup.
                let keep_volumes = !backup.is_fresh().await;
                cleanup(ctx, id, keep_volumes).await.log_err();
                report_failed_rollback(ctx, id, backup.restore().await).await?;
                backup.remove().await.log_err();
                ctx.db
                    .mutate(|v| v.as_public_mut().as_package_data_mut().remove(id))
                    .await
                    .result?;
                Ok(None)
            }
            PackageStateMatchModelRef::Updating(s) => {
                let new_s9pk = s.as_s9pk().de()?;
                if disposition == LoadDisposition::Retry
                    && tokio::fs::metadata(&new_s9pk).await.is_ok()
                {
                    if let Ok(s9pk) = S9pk::open(&new_s9pk, Some(id)).await.map_err(|e| {
                        tracing::error!("Error opening s9pk for update: {e}");
                        tracing::debug!("{e:?}")
                    }) {
                        let init_kind = if get_data_version(id).await.ok().flatten().is_some() {
                            InitKind::Update
                        } else {
                            InitKind::Install
                        };
                        if let Ok(service) = Self::install(
                            ctx.clone(),
                            s9pk,
                            &s9pk_path,
                            &None,
                            init_kind,
                            None::<Never>,
                            None,
                        )
                        .await
                        .map_err(|e| {
                            tracing::error!("Error installing service: {e}");
                            tracing::debug!("{e:?}")
                        }) {
                            crate::volume::InstallBackup::of(id)
                                .remove()
                                .await
                                .log_err();
                            return Ok(Some(service));
                        }
                    }
                }
                match async {
                    let s9pk = S9pk::open(s9pk_path, Some(id)).await?;
                    ctx.db
                        .mutate({
                            |db| {
                                db.as_public_mut()
                                    .as_package_data_mut()
                                    .as_idx_mut(id)
                                    .or_not_found(id)?
                                    .as_state_info_mut()
                                    .map_mutate(|s| {
                                        if let PackageState::Updating(UpdatingState {
                                            manifest,
                                            ..
                                        }) = s
                                        {
                                            Ok(PackageState::Installed(InstalledState { manifest }))
                                        } else {
                                            Err(Error::new(
                                                eyre!(
                                                    "{}",
                                                    t!("service.mod.race-condition-detected")
                                                ),
                                                ErrorKind::Database,
                                            ))
                                        }
                                    })
                            }
                        })
                        .await
                        .result?;
                    // Roll the filesystem back before reloading the old service; a failed
                    // rollback is fatal — the old service must not start on new-version data.
                    report_failed_rollback(
                        ctx,
                        id,
                        crate::volume::InstallBackup::of(id).restore().await,
                    )
                    .await?;
                    handle_installed(s9pk).await
                }
                .await
                {
                    Ok(service) => {
                        crate::volume::InstallBackup::of(id)
                            .remove()
                            .await
                            .log_err();
                        Ok(service)
                    }
                    Err(e) => {
                        tracing::error!("Update rollback failed for {id}: {e}");
                        Err(e)
                    }
                }
            }
            PackageStateMatchModelRef::Removing(_) | PackageStateMatchModelRef::Restoring(_) => {
                if let Ok(s9pk) = S9pk::open(s9pk_path, Some(id)).await.map_err(|e| {
                    tracing::error!("Error opening s9pk for removal: {e}");
                    tracing::debug!("{e:?}")
                }) {
                    let err_state = |e: Error| async move {
                        let e = e.into();
                        ctx.db
                            .mutate(move |db| {
                                if let Some(pde) =
                                    db.as_public_mut().as_package_data_mut().as_idx_mut(&id)
                                {
                                    pde.as_state_info_mut().map_mutate(|s| {
                                        Ok(PackageState::Installed(InstalledState {
                                            manifest: s
                                                .as_manifest(ManifestPreference::Old)
                                                .clone(),
                                        }))
                                    })?;
                                    pde.as_status_info_mut().as_error_mut().ser(&Some(e))?;
                                }
                                Ok(())
                            })
                            .await
                            .result
                    };
                    match Self::new(
                        ctx.clone(),
                        s9pk,
                        Guid::new(),
                        None,
                        None::<MountGuard>,
                        None,
                    )
                    .await
                    {
                        Ok(service) => match async {
                            service
                                .uninstall(ExitParams::uninstall(), false)
                                .await?
                                .await
                        }
                        .await
                        {
                            Err(e) => {
                                tracing::error!("Error uninstalling service: {e}");
                                tracing::debug!("{e:?}");
                                err_state(e).await?;
                            }
                            Ok(()) => return Ok(None),
                        },
                        Err(e) => {
                            tracing::error!("Error loading service for removal: {e}");
                            tracing::debug!("{e:?}");
                            err_state(e).await?;
                        }
                    }
                }

                if disposition == LoadDisposition::Retry
                    || matches!(state, PackageStateMatchModelRef::Restoring(_))
                {
                    cleanup(ctx, id, false).await?;
                }

                Ok(None)
            }
            PackageStateMatchModelRef::Installed(_) => {
                handle_installed(S9pk::open(s9pk_path, Some(id)).await?).await
            }
            PackageStateMatchModelRef::Error(e) => Err(Error::new(
                eyre!(
                    "{}",
                    t!(
                        "service.mod.failed-to-parse-package-data-entry",
                        error = format!("{e:?}")
                    )
                ),
                ErrorKind::Deserialization,
            )),
        }
    }

    #[instrument(skip_all)]
    pub async fn install(
        ctx: RpcContext,
        s9pk: S9pk,
        s9pk_path: &PathBuf,
        registry: &Option<Url>,
        kind: InitKind,
        recovery_source: Option<impl GenericMountGuard>,
        progress: Option<InstallProgressHandles>,
    ) -> Result<ServiceRef, Error> {
        let manifest = s9pk.as_manifest().clone();
        crate::volume::ensure_volume_root(&manifest.id).await?;
        let developer_key = s9pk.as_archive().signer();
        let event_id = Guid::new();
        let (finalization_progress, overall_progress) = match progress {
            Some(InstallProgressHandles {
                finalization_progress,
                progress,
            }) => (Some(finalization_progress), Some(progress)),
            None => (None, None),
        };
        let service = Self::new(
            ctx.clone(),
            s9pk,
            event_id.clone(),
            Some(kind),
            recovery_source,
            finalization_progress,
        )
        .await?;

        ctx.db
            .mutate(|db| {
                let entry = db
                    .as_public_mut()
                    .as_package_data_mut()
                    .as_idx_mut(&manifest.id)
                    .or_not_found(&manifest.id)?;
                let actions = entry.as_actions().keys()?;
                entry.as_tasks_mut().mutate(|t| {
                    t.retain(|id, v| {
                        v.task.package_id != manifest.id
                            || if actions.contains(&v.task.action_id) {
                                true
                            } else {
                                tracing::warn!(
                                    "{}",
                                    t!(
                                        "service.mod.deleting-task-action-no-longer-exists",
                                        id = id
                                    )
                                );
                                false
                            }
                    });
                    Ok(())
                })?;
                entry
                    .as_state_info_mut()
                    .ser(&PackageState::Installed(InstalledState { manifest }))?;
                entry.as_s9pk_mut().ser(s9pk_path)?;
                entry
                    .as_developer_key_mut()
                    .ser(&Der64::new(developer_key))?;
                entry.as_registry_mut().ser(registry)?;
                entry.as_status_info_mut().as_error_mut().ser(&None)?;

                Ok(())
            })
            .await
            .result?;

        if let Some(mut finalization_progress) = service.seed.init_phase.replace(None) {
            finalization_progress.complete();
        }
        if let Some(overall_progress) = overall_progress {
            overall_progress.complete();
            tokio::task::yield_now().await;
        }

        Ok(service)
    }

    #[instrument(skip_all)]
    async fn prepare_backup(
        &self,
        guard: impl GenericMountGuard,
        progress: crate::progress::PhaseProgressTrackerHandle,
    ) -> Result<transition::backup::BackupResponse, Error> {
        let id = &self.seed.id;
        // Publish pending work before the actor observes BackingUp.
        let backup = self
            .actor
            .send(
                Guid::new(),
                transition::backup::Backup {
                    path: guard.path().join("data"),
                    progress,
                },
            )
            .await??;
        self.seed
            .ctx
            .db
            .mutate(|db| {
                db.as_public_mut()
                    .as_package_data_mut()
                    .as_idx_mut(id)
                    .or_not_found(id)?
                    .as_status_info_mut()
                    .as_desired_mut()
                    .map_mutate(|s| Ok(s.backing_up()))
            })
            .await
            .result?;
        let path = guard.path().join(id).with_extension("s9pk");
        let mut s9pk = self.seed.persistent_container.s9pk.clone();
        let archive = async move {
            let mut file = AtomicFile::new(path, None::<&str>).await?;
            s9pk.serialize(&mut *file, true).await?;
            file.save().await
        };
        Ok(transition::backup::BackupResponse {
            started: backup.started,
            result: transition::backup::finish_backup(
                guard,
                archive,
                backup.result,
                self.seed.backup_phase.clone(),
            )
            .boxed(),
        })
    }

    pub fn container_id(&self) -> Result<ContainerId, Error> {
        let id = &self.seed.id;
        let container_id = (*self
            .seed
            .persistent_container
            .lxc_container
            .get()
            .or_not_found(format!("container for {id}"))?
            .guid)
            .clone();
        Ok(container_id)
    }
    #[instrument(skip_all)]
    pub async fn stats(&self) -> Result<ServiceStats, Error> {
        let container = &self.seed.persistent_container;
        let lxc_container = container.lxc_container.get().or_not_found("container")?;
        let (total, used) = lxc_container
            .command(&["free", "-m"])
            .await?
            .split("\n")
            .map(|x| x.split_whitespace().collect::<Vec<_>>())
            .skip(1)
            .filter_map(|x| {
                Some((
                    x.get(1)?.parse::<u64>().ok()?,
                    x.get(2)?.parse::<u64>().ok()?,
                ))
            })
            .fold((0, 0), |acc, (total, used)| (acc.0 + total, acc.1 + used));
        Ok(ServiceStats {
            container_id: lxc_container.guid.clone(),
            memory_limit: MiB::from_MiB(total),
            memory_usage: MiB::from_MiB(used),
        })
    }
}

struct ServiceActorSeed {
    action_files: Arc<action_files::ActionFiles>,
    ctx: RpcContext,
    id: PackageId,
    persistent_container: PersistentContainer,
    backup: SyncMutex<Option<transition::backup::PendingBackup>>,
    /// Set while a backup procedure is running so the service container can
    /// stream progress updates back via the `setBackupProgress` effect.
    backup_phase: Arc<SyncMutex<Option<crate::progress::PhaseProgressTrackerHandle>>>,
    /// Set while the init procedure is running so the service container can
    /// stream progress updates back via the `setInitProgress` effect. Routed
    /// to the install/update finalization phase of the install progress.
    init_phase: SyncMutex<Option<crate::progress::PhaseProgressTrackerHandle>>,
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
pub struct RebuildParams {
    #[arg(help = "help.arg.package-id")]
    pub id: PackageId,
}

rpc_toolkit::reflect_ts!(RebuildParams);
rpc_toolkit::ts_export!(RebuildParams, namespaces = [""]);
pub async fn rebuild(ctx: RpcContext, RebuildParams { id }: RebuildParams) -> Result<(), Error> {
    ctx.services.load(&ctx, &id, LoadDisposition::Retry).await?;
    Ok(())
}

#[derive(Debug, Deserialize, Serialize)]
pub struct SubcontainerInfo {
    pub id: Guid,
    pub name: InternedString,
    pub image_id: ImageId,
}
impl std::fmt::Display for SubcontainerInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let SubcontainerInfo { id, name, image_id } = self;
        write!(f, "{id} => Name: {name}; Image: {image_id}")
    }
}

#[derive(Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct AttachParams {
    pub id: PackageId,
    /// Accepts strings and legacy platform arguments without losing bytes.
    #[visit(opaque, wire = "Vec<String>", type_attributes(visit::wire))]
    #[serde(deserialize_with = "crate::util::serde::deserialize_os_strings")]
    pub command: Vec<OsString>,
    pub tty: bool,
    pub stderr_tty: bool,
    pub pty_size: Option<TermSize>,
    #[visit(ts(skip))]
    #[serde(rename = "__Auth_signer")]
    signer: Option<InternedString>,
    subcontainer: Option<InternedString>,
    name: Option<InternedString>,
    image_id: Option<ImageId>,
    user: Option<InternedString>,
}

rpc_toolkit::reflect_ts!(AttachParams);
pub async fn attach(
    ctx: RpcContext,
    AttachParams {
        id,
        command,
        tty,
        stderr_tty,
        pty_size,
        signer,
        subcontainer,
        image_id,
        name,
        user,
    }: AttachParams,
) -> Result<Guid, Error> {
    let target =
        exec::SubcontainerTarget::resolve(&ctx, &id, subcontainer, name, image_id, user).await?;
    let mut options = Vec::new();
    if tty {
        options.push("--force-tty".to_owned());
    }
    if stderr_tty {
        options.push("--force-stderr-tty".to_owned());
    }
    if let Some(pty_size) = pty_size {
        options.push(format!("--pty-size={pty_size}"));
    }
    let cmd = target.command(&options, &command)?;

    let guid = Guid::new();
    async fn handler(ws: &mut WebSocket, mut cmd: Command) -> Result<(), Error> {
        use axum::extract::ws::Message;

        let mut ws = ws.fuse();

        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let pid = nix::unistd::Pid::from_raw(child.id().or_not_found("child pid")? as i32);

        let mut stdin = Some(child.stdin.take().or_not_found("child stdin")?);

        let mut current_in: Utf8Bytes = "stdin".into();
        let mut current_out = "stdout";
        ws.send(Message::Text(current_out.into()))
            .await
            .with_kind(ErrorKind::Network)?;
        let mut stdout = AsyncReadStream::new(
            child.stdout.take().or_not_found("child stdout")?,
            4 * CAP_1_KiB,
        )
        .fuse();
        let mut stderr = AsyncReadStream::new(
            child.stderr.take().or_not_found("child stderr")?,
            4 * CAP_1_KiB,
        )
        .fuse();

        loop {
            futures::select_biased! {
                out = stdout.try_next() => {
                    if let Some(out) = out? {
                        if current_out != "stdout" {
                            ws.send(Message::Text("stdout".into()))
                                .await
                                .with_kind(ErrorKind::Network)?;
                            current_out = "stdout";
                        }
                        ws.send(Message::Binary(out.into()))
                            .await
                            .with_kind(ErrorKind::Network)?;
                    } else {
                        ws.send(Message::Text("close-stdout".into()))
                                .await
                                .with_kind(ErrorKind::Network)?;
                    }
                }
                err = stderr.try_next() => {
                    if let Some(err) = err? {
                        if current_out != "stderr" {
                            ws.send(Message::Text("stderr".into()))
                                .await
                                .with_kind(ErrorKind::Network)?;
                            current_out = "stderr";
                        }
                        ws.send(Message::Binary(err.into()))
                            .await
                            .with_kind(ErrorKind::Network)?;
                    } else {
                        ws.send(Message::Text("close-stderr".into()))
                                .await
                                .with_kind(ErrorKind::Network)?;
                    }
                }
                msg = ws.try_next() => {
                    if let Some(msg) = msg.with_kind(ErrorKind::Network)? {
                        attach_input::handle(msg, &mut current_in, &mut stdin, pid).await?;
                    } else {
                        return Ok(())
                    }
                }
            }
            if stdout.is_terminated() && stderr.is_terminated() {
                break;
            }
        }

        let code = exec::exit_code(child.wait().await?);
        ws.send(Message::Text("exit".into()))
            .await
            .with_kind(ErrorKind::Network)?;
        ws.send(Message::Binary(i32::to_be_bytes(code).to_vec().into()))
            .await
            .with_kind(ErrorKind::Network)?;

        Ok(())
    }
    ctx.rpc_continuations
        .add(
            guid.clone(),
            RpcContinuation::ws_authed(
                crate::auth::continuation_subscription(&ctx, signer).await?,
                WebSocketPolicy::Authenticated,
                move |mut ws| async move {
                    if let Err(e) = handler(&mut ws, cmd).await {
                        if !crate::util::net::is_ws_reset_without_close(&e) {
                            tracing::error!("Error in attach websocket: {e}");
                            tracing::debug!("{e:?}");
                        }
                        ws.close_result(Err::<&str, _>(e)).await.log_err();
                    } else {
                        ws.normal_close("exit").await.log_err();
                    }
                },
                Duration::from_secs(30),
            ),
        )
        .await;

    Ok(guid)
}

/// The user's shell from the passwd file beneath the root, or `/bin/sh`.
async fn get_passwd_command(root: confined_fs::Dir, passwd: PathBuf, user: &str) -> RootCommand {
    async {
        let contents =
            crate::util::io::blocking_fs(move || root.read_limited(passwd, crate::CAP_1_MiB))
                .await?;
        let contents = String::from_utf8_lossy(&contents);

        for line in contents.lines() {
            let mut fields = line.split(':');
            if fields.next() == Some(user)
                && let Some(shell) = fields.nth(5).filter(|shell| !shell.is_empty())
            {
                return Ok(shell.to_owned());
            }
        }
        Err(Error::new(
            eyre!("{}", t!("service.mod.could-not-parse-etc-passwd")),
            ErrorKind::Filesystem,
        ))
    }
    .await
    .map(RootCommand)
    .unwrap_or_else(|e| {
        tracing::error!("{}", t!("service.mod.could-not-get-etc-passwd", error = e));
        tracing::debug!("{e:?}");
        RootCommand("/bin/sh".to_string())
    })
}

#[derive(Deserialize, Serialize, Parser)]
#[group(skip)]
pub struct CliAttachParams {
    #[arg(help = "help.arg.package-id")]
    pub id: PackageId,
    #[arg(long, help = "help.arg.force-tty")]
    pub force_tty: bool,
    #[arg(trailing_var_arg = true, help = "help.arg.command-to-execute")]
    pub command: Vec<OsString>,
    #[arg(long, short, help = "help.arg.subcontainer-name")]
    subcontainer: Option<InternedString>,
    #[arg(long, short, help = "help.arg.container-name")]
    name: Option<InternedString>,
    #[arg(long, short, help = "help.arg.user-name")]
    user: Option<InternedString>,
    #[arg(long, short, help = "help.arg.image-id")]
    image_id: Option<ImageId>,
}
#[instrument[skip_all]]
pub async fn cli_attach(
    HandlerArgs {
        context,
        parent_method,
        method,
        params,
        ..
    }: HandlerArgs<CliContext, CliAttachParams>,
) -> Result<(), Error> {
    use tokio_tungstenite::tungstenite::Message;

    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let stderr = std::io::stderr();

    let tty = params.force_tty || (stdin.is_terminal() && stdout.is_terminal());

    let raw = if stdin.is_terminal() && stdout.is_terminal() {
        Some(termion::get_tty()?.into_raw_mode()?)
    } else {
        None
    };

    let method = parent_method.into_iter().chain(method).join(".");
    let mut params = json!({
        "id": params.id,
        "command": params.command,
        "tty": tty,
        "stderrTty": stderr.is_terminal(),
        "ptySize": if tty { TermSize::get_current() } else { None },
        "subcontainer": params.subcontainer,
        "imageId": params.image_id,
        "name": params.name,
        "user": params.user,
    });
    let guid: Guid = from_value(
        match context
            .call_remote::<RpcContext>(&method, params.clone())
            .await
        {
            Ok(a) => a,
            Err(e) => {
                if e.kind != ErrorKind::InvalidRequest {
                    return Err(e);
                }
                let prompt = e.to_string();
                let options: Vec<SubcontainerInfo> = from_value(e.info)?;
                let choice = choose(&prompt, &options).await?;
                params["subcontainer"] = to_value(&choice.id)?;
                context
                    .call_remote::<RpcContext>(&method, params.clone())
                    .await?
            }
        },
    )?;
    let mut ws = context.attach_continuation(guid).await?;

    print!("\r");
    let (stdin_cancel, thread_cancel) = std::os::unix::net::UnixStream::pair()?;
    let (thread_send, recv) = tokio::sync::mpsc::channel(4 * CAP_1_KiB);
    let stdin_thread: NonDetachingJoinHandle<()> = tokio::task::spawn_blocking(move || {
        if let Err(error) = attach_stdin::forward(stdin, thread_cancel, &thread_send) {
            let _ = thread_send.blocking_send(Err(error));
        }
    })
    .into();
    let mut stdin = Some(recv);

    let mut current_in = "stdin";
    let mut current_out: tokio_tungstenite::tungstenite::Utf8Bytes = "stdout".into();
    ws.send(Message::Text(current_in.into()))
        .await
        .with_kind(ErrorKind::Network)?;
    let mut stdout = Some(stdout);
    let mut stderr = Some(stderr);
    let result = loop {
        futures::select_biased! {
            input = stdin.as_mut().map_or(
                futures::future::Either::Left(futures::future::pending()),
                |s| futures::future::Either::Right(s.recv())
            ).fuse() => {
                if let (Some(input), Some(stdin)) = (input.transpose()?, &mut stdin) {
                    let mut input = vec![input];
                    while let Ok(b) = stdin.try_recv() {
                        input.push(b?);
                    }
                    if current_in != "stdin" {
                        ws.send(Message::Text("stdin".into()))
                            .await
                            .with_kind(ErrorKind::Network)?;
                        current_in = "stdin";
                    }
                    ws.send(Message::Binary(input.into()))
                        .await
                        .with_kind(ErrorKind::Network)?;
                } else {
                    ws.send(Message::Text("close-stdin".into()))
                        .await
                        .with_kind(ErrorKind::Network)?;
                    stdin.take();
                }
            }
            msg = ws.try_next().fuse() => {
                if let Some(msg) = msg.with_kind(ErrorKind::Network)? {
                    if let Some(code) = attach_output::handle(msg, &mut current_out, &mut stdout, &mut stderr)? {
                        break Ok::<_, Error>(code);
                    }
                } else {
                    break Err(crate::util::net::tungstenite::unexpected_eof());
                }
            }
        }
    };
    drop(stdin);
    drop(stdin_cancel);
    stdin_thread.wait_for_abort().await.log_err();
    drop(raw);
    std::process::exit(result?);
}
