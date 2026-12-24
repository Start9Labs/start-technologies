use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use color_eyre::eyre::eyre;
use exver::VersionRange;
use futures::future::{BoxFuture, Fuse};
use futures::{Future, FutureExt, StreamExt, TryFutureExt, stream};
use imbl::OrdMap;
use tokio::io::AsyncSeekExt;
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock, oneshot};
use tracing::instrument;
use url::Url;

use crate::DATA_DIR;
use crate::context::RpcContext;
use crate::db::model::Database;
use crate::db::model::package::{
    InstalledState, InstallingInfo, InstallingState, PackageDataEntry, PackageState, RemovingState,
    UpdatingState,
};
use crate::disk::mount::guard::GenericMountGuard;
use crate::error::ErrorData;
use crate::install::PKG_ARCHIVE_DIR;
use crate::notifications::{NotificationLevel, notify};
use crate::prelude::*;
use crate::progress::{FullProgressTracker, PhaseProgressTrackerHandle, ProgressTrackerWriter};
use crate::s9pk::S9pk;
use crate::s9pk::manifest::{Manifest, PackageId};
use crate::s9pk::merkle_archive::source::{DynFileSource, FileSource};
use crate::service::force_stop::RecoveryRequests;
use crate::service::rpc::{ExitParams, InitKind};
use crate::service::{LoadDisposition, Service, ServiceRef, get_data_version};
use crate::sign::commitment::merkle_archive::MerkleArchiveCommitment;
use crate::status::StatusInfo;
use crate::util::future::NonDetachingJoinHandle;
use crate::util::serde::{Base32, Der64};
use crate::util::sync::SyncMutex;

struct ServiceForceStop<'a> {
    ctx: &'a RpcContext,
    id: &'a PackageId,
    service: &'a mut Option<ServiceRef>,
}

impl super::force_stop::ForceStopTarget for ServiceForceStop<'_> {
    async fn kill_subcontainers(&mut self) -> Result<(), Error> {
        self.service
            .as_ref()
            .unwrap()
            .seed
            .persistent_container
            .force_stop()
            .await
    }

    async fn wait_stopped(&mut self) -> Result<(), Error> {
        self.service.as_ref().unwrap().wait_stopped().await
    }

    async fn drain_effects(&mut self) -> Result<(), Error> {
        self.service.as_ref().unwrap().drain_effects().await
    }

    async fn kill_container(&mut self) -> Result<(), Error> {
        self.service.as_ref().unwrap().kill_container().await
    }

    async fn replace_stopped(&mut self) -> Result<(), Error> {
        let outgoing = self.service.take().unwrap();
        let s9pk = outgoing.seed.persistent_container.s9pk.clone();
        let backup = outgoing.seed.backup.replace(None);
        let backup_phase = outgoing.seed.backup_phase.clone();
        let quiescing = outgoing.seed.persistent_container.state.borrow().quiescing;
        let (ctx, id) = (self.ctx, self.id);
        let result = async {
            outgoing.hard_shutdown().await?;
            ctx.db
                .mutate(|db| {
                    db.as_public_mut()
                        .as_package_data_mut()
                        .as_idx_mut(id)
                        .or_not_found(id)?
                        .as_status_info_mut()
                        .stopped()
                })
                .await
                .result?;
            Service::recover_stopped(ctx.clone(), s9pk, backup, backup_phase, quiescing)
                .await
                .map(Some)
        }
        .await;
        ServiceMap::store_loaded(&ctx.db, id, self.service, result).await
    }
}

struct UpdateCleanupClaims<'a> {
    ctx: &'a RpcContext,
    id: &'a PackageId,
    container: &'a super::persistent_container::PersistentContainer,
}

impl super::force_stop::CleanupClaims for UpdateCleanupClaims<'_> {
    async fn accept(&mut self, claim: &super::force_stop::RecoveryClaim) -> Result<(), Error> {
        ServiceEntry::claim_request(self.ctx, self.id, self.container, claim).await
    }
}

#[derive(Default)]
struct ServiceEntry {
    service: Arc<RwLock<Option<ServiceRef>>>,
    /// Delivery remains available while an operation owns the service slot.
    recovery: RecoveryRequests,
}

impl ServiceEntry {
    /// Waiting work must not retain the replaceable runtime.
    async fn recover_with_progress<T>(
        recovery: impl Future<Output = Result<OwnedRwLockWriteGuard<Option<ServiceRef>>, Error>>,
        operation: impl Future<Output = Result<T, Error>>,
    ) -> Result<
        (
            OwnedRwLockWriteGuard<Option<ServiceRef>>,
            Option<Result<T, Error>>,
        ),
        Error,
    > {
        tokio::pin!(recovery);
        tokio::pin!(operation);
        tokio::select! {
            biased;
            service = &mut recovery => Ok((service?, None)),
            result = &mut operation => Ok((recovery.await?, Some(result))),
        }
    }

    async fn while_recoverable<T>(
        &self,
        ctx: &RpcContext,
        id: &PackageId,
        mut service: OwnedRwLockWriteGuard<Option<ServiceRef>>,
        operation: impl Future<Output = Result<T, Error>>,
    ) -> Result<(OwnedRwLockWriteGuard<Option<ServiceRef>>, T), Error> {
        tokio::pin!(operation);
        loop {
            tokio::select! {
                biased;
                result = &mut operation => return Ok((service, result?)),
                request = self.recovery.next() => {
                    let (recovered, result) = Self::recover_with_progress(
                        Self::recover_owned(ctx, id, service, request),
                        &mut operation,
                    ).await?;
                    service = recovered;
                    if let Some(result) = result {
                        return Ok((service, result?));
                    }
                }
            }
        }
    }

    async fn while_stopping(
        &self,
        ctx: &RpcContext,
        id: &PackageId,
        mut service: OwnedRwLockWriteGuard<Option<ServiceRef>>,
    ) -> Result<OwnedRwLockWriteGuard<Option<ServiceRef>>, Error> {
        loop {
            let stopped = service.as_ref().or_not_found(id)?.wait_stopped();
            tokio::select! {
                biased;
                result = stopped => {
                    result?;
                    return Ok(service);
                }
                request = self.recovery.next() => {
                    service = Self::recover_owned(ctx, id, service, request).await?;
                }
            }
        }
    }

    /// A failed Stop returns its slot for consuming teardown.
    async fn retire(
        &self,
        ctx: &RpcContext,
        id: &PackageId,
        service: OwnedRwLockWriteGuard<Option<ServiceRef>>,
    ) -> (OwnedRwLockWriteGuard<Option<ServiceRef>>, Result<(), Error>) {
        let Some(runtime) = service.as_ref() else {
            return (service, Ok(()));
        };
        runtime.request_quiesce();
        match self.while_stopping(ctx, id, service).await {
            Ok(service) => (service, Ok(())),
            Err(error) => (self.service.clone().write_owned().await, Err(error)),
        }
    }

    /// Cancellation skips uninit for rollback; teardown retains exclusive runtime ownership.
    async fn uninstall_outgoing(
        self: &Arc<Self>,
        ctx: &RpcContext,
        id: &PackageId,
        mut service: OwnedRwLockWriteGuard<Option<ServiceRef>>,
        uninit: ExitParams,
    ) -> Result<
        (
            OwnedRwLockWriteGuard<Option<ServiceRef>>,
            BoxFuture<'static, Result<(), Error>>,
        ),
        Error,
    > {
        let entry = self.clone();
        let ctx = ctx.clone();
        let id = id.clone();
        let (_caller, cancelled) = oneshot::channel::<()>();
        crate::util::future::complete_on_cancel(async move {
            let delay = ctx.force_stop_delay;
            ctx.db
                .mutate(|db| {
                    db.as_public_mut()
                        .as_package_data_mut()
                        .as_idx_mut(&id)
                        .or_not_found(&id)?
                        .as_status_info_mut()
                        .mutate(|status| {
                            status.begin_update_cleanup(chrono::Utc::now(), delay);
                            Ok(())
                        })
                })
                .await
                .result?;
            let outgoing = service.as_ref().or_not_found(&id)?;
            let outcome = super::force_stop::wait_update_cleanup(
                outgoing.request_exit(Some(uninit.clone())),
                async move {
                    cancelled.await.ok();
                },
                &entry.recovery,
                UpdateCleanupClaims {
                    ctx: &ctx,
                    id: &id,
                    container: &outgoing.seed.persistent_container,
                },
            )
            .await;
            let (request, result) = match outcome {
                super::force_stop::CleanupOutcome::Skipped(request) => {
                    let result = async {
                        let outgoing = service.as_ref().or_not_found(&id)?;
                        outgoing.drain_effects().await?;
                        outgoing.kill_container().await?;
                        service.take().unwrap().hard_shutdown().await
                    }
                    .await;
                    (request, result)
                }
                super::force_stop::CleanupOutcome::Finished(exit) => {
                    let teardown = service
                        .take()
                        .unwrap()
                        .finish_shutdown(Some(uninit.clone()))
                        .await;
                    let result = match exit {
                        Ok(()) => teardown,
                        Err(error) => {
                            teardown.log_err();
                            Err(error)
                        }
                    };
                    (None, result)
                }
            };
            let ended = ctx
                .db
                .mutate(|db| {
                    db.as_public_mut()
                        .as_package_data_mut()
                        .as_idx_mut(&id)
                        .or_not_found(&id)?
                        .as_status_info_mut()
                        .mutate(|status| {
                            status.clear_force_stop();
                            Ok(())
                        })
                })
                .await
                .result;
            if let Some(runtime) = service.as_ref() {
                runtime.seed.persistent_container.set_forcing_stop(false);
            }
            let result = result.and(ended);
            if let Some(request) = request {
                let _ = request
                    .result
                    .send(result.as_ref().map(|_| ()).map_err(Error::clone_output));
            }
            result?;
            let cleanup = ServiceRef::uninstall_cleanup(ctx, id, uninit).await?;
            Ok((service, cleanup))
        })
        .await
    }

    async fn finish_backup(
        service: OwnedRwLockWriteGuard<Option<ServiceRef>>,
        completion: impl Future<Output = Result<(), Error>>,
    ) -> Result<(), Error> {
        let _service = OwnedRwLockWriteGuard::downgrade(service);
        completion.await
    }

    async fn recover_owned(
        ctx: &RpcContext,
        id: &PackageId,
        mut service: OwnedRwLockWriteGuard<Option<ServiceRef>>,
        request: super::force_stop::RecoveryRequest,
    ) -> Result<OwnedRwLockWriteGuard<Option<ServiceRef>>, Error> {
        let ctx = ctx.clone();
        let id = id.clone();
        crate::util::future::complete_on_cancel(async move {
            let result = Self::recover_request(&ctx, &id, &mut service, &request.claim).await;
            let _ = request.result.send(result);
            Ok(service)
        })
        .await
    }

    async fn claim_request(
        ctx: &RpcContext,
        id: &PackageId,
        container: &super::persistent_container::PersistentContainer,
        claim: &super::force_stop::RecoveryClaim,
    ) -> Result<(), Error> {
        let forcing_stop = &container.forcing_stop;
        ctx.db
            .mutate(|db| {
                let status = db
                    .as_public()
                    .as_package_data()
                    .as_idx(id)
                    .or_not_found(id)?
                    .as_status_info()
                    .de()?;
                claim.accept(&status)?;
                forcing_stop.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            })
            .await
            .result
            .inspect_err(|_| container.set_forcing_stop(false))?;
        container.state.send_modify(|_| {});
        Ok(())
    }

    async fn recover_request(
        ctx: &RpcContext,
        id: &PackageId,
        service: &mut Option<ServiceRef>,
        claim: &super::force_stop::RecoveryClaim,
    ) -> Result<(), Error> {
        let container = &service.as_ref().or_not_found(id)?.seed.persistent_container;
        Self::claim_request(ctx, id, container, claim).await?;
        let result =
            super::force_stop::force_stop(&mut ServiceForceStop { ctx, id, service }).await;
        if let Some(service) = service.as_ref() {
            service.seed.persistent_container.set_forcing_stop(false);
        }
        result
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;

    #[tokio::test]
    async fn a_lost_runtime_publishes_its_failure_and_revokes_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let raw = patch_db::PatchDb::open(dir.path().join("db"))
            .await
            .unwrap();
        let id: PackageId = "service".parse().unwrap();
        let deadline = chrono::Utc::now();
        for (kind, detail) in [
            (ErrorKind::Filesystem, "teardown failed"),
            (ErrorKind::Uninitialized, "initialization failed"),
        ] {
            for cleanup in [false, true] {
                let status = StatusInfo {
                    desired: crate::status::DesiredStatus::Running,
                    force_stop_at: Some(deadline),
                    force_stop_skip_uninit: cleanup,
                    ..Default::default()
                };
                raw.put(
                    &patch_db::json_ptr::ROOT,
                    &serde_json::json!({
                        "public": { "packageData": { "service": { "statusInfo": status } } }
                    }),
                )
                .await
                .unwrap();
                let db = TypedPatchDb::<Database>::load_unchecked(raw.clone());
                let mut service = None;
                let result = ServiceMap::store_loaded(
                    &db,
                    &id,
                    &mut service,
                    Err(Error::new(eyre!(detail), kind)),
                )
                .await;
                assert_eq!(result.unwrap_err().kind, kind);
                assert!(service.is_none());
                let status = db
                    .peek()
                    .await
                    .as_public()
                    .as_package_data()
                    .as_idx(&id)
                    .unwrap()
                    .as_status_info()
                    .de()
                    .unwrap();
                assert!(status.error.as_ref().unwrap().details.contains(detail));
                assert!(status.force_stop_at.is_none());
                assert!(!status.force_stop_skip_uninit);
                assert_eq!(status.desired, crate::status::DesiredStatus::Running);
                assert!(!status.can_force_stop(deadline, chrono::Utc::now()));
            }
        }
    }

    #[tokio::test]
    async fn recovery_requests_reach_the_owner_holding_the_service_slot() {
        let entry = ServiceEntry::default();
        let slot = entry.service.clone().write_owned().await;
        let deadline = chrono::Utc::now();
        let response = entry.recovery.request(deadline, false).unwrap();
        let request = entry.recovery.next().await;
        assert_eq!(request.claim.deadline, deadline);
        assert!(entry.service.try_write().is_err());
        request.result.send(Ok(())).unwrap();
        response.wait(std::future::pending()).await.unwrap();
        drop(slot);
        assert!(entry.service.try_write().is_ok());
    }

    #[tokio::test]
    async fn obsolete_confirmation_returns_while_active_work_retains_the_read_guard() {
        let entry = ServiceEntry::default();
        let active = entry.service.clone().read_owned().await;
        let deadline = chrono::Utc::now();
        let response = entry.recovery.request(deadline, false).unwrap();
        let result = response
            .wait(async { Error::new(eyre!("episode ended"), ErrorKind::InvalidRequest) })
            .await;
        assert_eq!(result.unwrap_err().kind, ErrorKind::InvalidRequest);
        assert!(entry.service.try_write().is_err());
        assert!(entry.recovery.request(deadline, false).is_ok());
        drop(active);
    }

    #[tokio::test]
    async fn waiting_work_progresses_during_recovery_without_losing_its_result() {
        for work_first in [false, true] {
            for fails in [false, true] {
                let entry = ServiceEntry::default();
                let slot = entry.service.clone().write_owned().await;
                let (recover, recovered) = oneshot::channel();
                let (progress, mut progressed) = oneshot::channel();
                let (complete, completed) = oneshot::channel();
                let operation = async move {
                    progress.send(()).unwrap();
                    completed.await.unwrap()
                };
                tokio::pin!(operation);
                let mut recovery = Box::pin(ServiceEntry::recover_with_progress(
                    async move {
                        recovered.await.unwrap();
                        Ok(slot)
                    },
                    &mut operation,
                ));
                assert!(futures::poll!(&mut recovery).is_pending());
                assert!(matches!(progressed.try_recv(), Ok(())));
                let result = if fails {
                    Err(Error::new(eyre!("download failed"), ErrorKind::Network))
                } else {
                    Ok(42)
                };
                let result = if work_first {
                    complete.send(result).unwrap();
                    assert!(futures::poll!(&mut recovery).is_pending());
                    assert!(entry.service.try_write().is_err());
                    recover.send(()).unwrap();
                    let (slot, result) = recovery.await.unwrap();
                    drop(slot);
                    result.unwrap()
                } else {
                    recover.send(()).unwrap();
                    let (slot, completed_result) = recovery.await.unwrap();
                    assert!(completed_result.is_none());
                    assert!(entry.service.try_write().is_err());
                    complete.send(result).unwrap();
                    let result = operation.await;
                    drop(slot);
                    result
                };
                if fails {
                    assert_eq!(result.unwrap_err().kind, ErrorKind::Network);
                } else {
                    assert_eq!(result.unwrap(), 42);
                }
                assert!(entry.service.try_write().is_ok());
            }
        }
    }

    #[tokio::test]
    async fn active_backup_keeps_the_runtime_loaded_without_exclusive_ownership() {
        for fails in [false, true] {
            let entry = ServiceEntry::default();
            let slot = entry.service.clone().write_owned().await;
            let (complete, completed) = oneshot::channel();
            let active = ServiceEntry::finish_backup(slot, async move { completed.await.unwrap() });
            tokio::pin!(active);
            assert!(futures::poll!(&mut active).is_pending());
            assert!(entry.service.try_read().is_ok());
            assert!(entry.service.try_write().is_err());
            let result = if fails {
                Err(Error::new(eyre!("backup failed"), ErrorKind::Filesystem))
            } else {
                Ok(())
            };
            complete.send(result).unwrap();
            let result = active.await;
            if fails {
                assert_eq!(result.unwrap_err().kind, ErrorKind::Filesystem);
            } else {
                result.unwrap();
            }
            assert!(entry.service.try_write().is_ok());
        }
    }

    #[tokio::test]
    async fn recovery_queue_is_bounded_and_retains_the_original_request() {
        let entry = ServiceEntry::default();
        let deadline = chrono::Utc::now();
        let response = entry.recovery.request(deadline, false).unwrap();
        assert!(matches!(
            entry.recovery.request(deadline, false),
            Err(Error {
                kind: ErrorKind::InvalidRequest,
                ..
            })
        ));
        let request = entry.recovery.next().await;
        assert_eq!(request.claim.deadline, deadline);
        request.result.send(Ok(())).unwrap();
        response.wait(std::future::pending()).await.unwrap();
        assert!(entry.recovery.request(deadline, false).is_ok());
    }
}

const SERVICE_INIT_CONCURRENCY: usize = 4;

pub type DownloadInstallFuture = BoxFuture<'static, Result<InstallFuture, Error>>;
pub type InstallFuture = BoxFuture<'static, Result<(), Error>>;

pub struct InstallProgressHandles {
    pub finalization_progress: PhaseProgressTrackerHandle,
    pub progress: FullProgressTracker,
}

fn s9pk_download_path(commitment: &MerkleArchiveCommitment) -> PathBuf {
    Path::new(DATA_DIR)
        .join(PKG_ARCHIVE_DIR)
        .join("downloading")
        .join(Base32(commitment.root_sighash.0).to_lower_string())
        .with_extension("s9pk")
}

fn s9pk_installed_path(commitment: &MerkleArchiveCommitment) -> PathBuf {
    Path::new(DATA_DIR)
        .join(PKG_ARCHIVE_DIR)
        .join("installed")
        .join(Base32(commitment.root_sighash.0).to_lower_string())
        .with_extension("s9pk")
}

fn uninit_target(data_ver: &str, prev: &Manifest, next: &Manifest) -> Result<ExitParams, Error> {
    let next_accepts_data_ver = if let Ok(data_ver_ev) = data_ver.parse::<exver::ExtendedVersion>()
    {
        data_ver_ev.satisfies(&next.can_migrate_from)
    } else if let Ok(data_ver_range) = data_ver.parse::<VersionRange>() {
        data_ver_range.intersects(&next.can_migrate_from)
    } else {
        false
    };
    if next_accepts_data_ver {
        Ok(ExitParams::target_str(data_ver))
    } else if next.version.satisfies(&prev.can_migrate_to) {
        Ok(ExitParams::target_version(&next.version))
    } else if prev.can_migrate_to.intersects(&next.can_migrate_from) {
        Ok(ExitParams::target_range(&VersionRange::and(
            prev.can_migrate_to.clone(),
            next.can_migrate_from.clone(),
        )))
    } else {
        Err(Error::new(
            eyre!(
                "{}",
                if next.version < prev.version {
                    t!(
                        "service.service-map.no-downgrade-path",
                        from = prev.version.as_str(),
                        to = next.version.as_str()
                    )
                } else {
                    t!(
                        "service.service-map.no-migration-path",
                        from = prev.version.as_str(),
                        to = next.version.as_str()
                    )
                }
            ),
            ErrorKind::VersionIncompatible,
        ))
    }
}

#[derive(Default)]
pub struct ServiceMap(SyncMutex<OrdMap<PackageId, Arc<ServiceEntry>>>);
impl ServiceMap {
    fn entry(&self, id: &PackageId) -> Arc<ServiceEntry> {
        self.0.mutate(|lock| {
            lock.entry(id.clone())
                .or_insert_with(|| Arc::new(ServiceEntry::default()))
                .clone()
        })
    }

    #[instrument(skip_all)]
    pub fn try_get(&self, id: &PackageId) -> Option<OwnedRwLockReadGuard<Option<ServiceRef>>> {
        self.entry(id).service.clone().try_read_owned().ok()
    }

    #[instrument(skip_all)]
    pub async fn get(&self, id: &PackageId) -> OwnedRwLockReadGuard<Option<ServiceRef>> {
        self.entry(id).service.clone().read_owned().await
    }

    #[instrument(skip_all)]
    pub async fn get_mut(&self, id: &PackageId) -> OwnedRwLockWriteGuard<Option<ServiceRef>> {
        self.entry(id).service.clone().write_owned().await
    }

    #[instrument(skip_all)]
    pub async fn init(&self, ctx: &RpcContext) -> Result<(), Error> {
        let ids = ctx.db.peek().await.as_public().as_package_data().keys()?;
        stream::iter(&ids)
            .for_each_concurrent(Some(SERVICE_INIT_CONCURRENCY), |id| async move {
                if let Err(e) = self.load(ctx, id, LoadDisposition::Retry).await {
                    tracing::error!("Error loading installed package as service: {e}");
                    tracing::debug!("{e:?}");
                }
            })
            .await;
        Ok(())
    }

    /// Attempts replacement even if shutdown fails; a successful load can return a shutdown error.
    #[instrument(skip_all)]
    pub async fn load(
        &self,
        ctx: &RpcContext,
        id: &PackageId,
        disposition: LoadDisposition,
    ) -> Result<(), Error> {
        let entry = self.entry(id);
        let service = entry.service.clone().write_owned().await;
        let (mut service, mut shutdown_err) = entry.retire(ctx, id, service).await;
        if let Some(runtime) = service.take() {
            shutdown_err = shutdown_err.and(runtime.shutdown(None).await);
        }
        let load_result = Self::reload_locked(ctx, id, disposition, &mut service).await;
        shutdown_err?;
        load_result
    }

    async fn reload_locked(
        ctx: &RpcContext,
        id: &PackageId,
        disposition: LoadDisposition,
        service: &mut Option<ServiceRef>,
    ) -> Result<(), Error> {
        let result = Service::load(ctx, id, disposition).await;
        Self::store_loaded(&ctx.db, id, service, result).await
    }

    async fn store_loaded(
        db: &TypedPatchDb<Database>,
        id: &PackageId,
        service: &mut Option<ServiceRef>,
        result: Result<Option<ServiceRef>, Error>,
    ) -> Result<(), Error> {
        match result {
            Ok(s) => {
                db.mutate(|db| {
                    if let Some(pde) = db.as_public_mut().as_package_data_mut().as_idx_mut(id) {
                        pde.as_status_info_mut().as_error_mut().ser(&None)?;
                    }
                    Ok(())
                })
                .await
                .result?;
                *service = s;
            }
            Err(e) => {
                tracing::error!("Error loading service: {e}");
                tracing::debug!("{e:?}");
                let error_data = ErrorData::from(e.clone_output());
                db.mutate(|db| {
                    if let Some(pde) = db.as_public_mut().as_package_data_mut().as_idx_mut(id) {
                        pde.as_status_info_mut().mutate(|status| {
                            // No runtime is left to serve a confirmation.
                            status.clear_force_stop();
                            status.error = Some(error_data);
                            Ok(())
                        })?;
                    }
                    Ok(())
                })
                .await
                .result?;
                return Err(e);
            }
        }
        Ok(())
    }

    /// The caller must keep polling through fence reset and service replacement.
    pub async fn force_stop(
        &self,
        ctx: &RpcContext,
        id: &PackageId,
        deadline: chrono::DateTime<chrono::Utc>,
        skip_uninit: bool,
    ) -> Result<(), Error> {
        let mut watch = ctx
            .db
            .watch(
                format!("/public/packageData/{id}/statusInfo")
                    .parse()
                    .unwrap(),
            )
            .await
            .typed::<StatusInfo>();
        super::force_stop::validate_request(
            &watch.peek_and_mark_seen()?.de()?,
            deadline,
            skip_uninit,
        )?;
        let entry = self.entry(id);
        let response = entry
            .recovery
            .request(deadline, skip_uninit)?
            .wait(async move {
                loop {
                    let result =
                        watch
                            .peek_and_mark_seen()
                            .map_err(Error::from)
                            .and_then(|status| {
                                super::force_stop::validate_request(
                                    &status.de()?,
                                    deadline,
                                    skip_uninit,
                                )
                            });
                    if let Err(error) = result {
                        return error;
                    }
                    if let Err(error) = watch.changed().await {
                        return error.into();
                    }
                }
            });
        tokio::pin!(response);
        tokio::select! {
            biased;
            result = &mut response => result,
            service = entry.service.clone().write_owned() => {
                entry.while_recoverable(ctx, id, service, response).await.map(|_| ())
            }
        }
    }

    #[instrument(skip_all)]
    pub async fn install<F, Fut, S: FileSource + Clone>(
        &self,
        ctx: RpcContext,
        s9pk: F,
        registry: Option<Url>,
        recovery_source: Option<impl GenericMountGuard>,
        progress: Option<FullProgressTracker>,
    ) -> Result<DownloadInstallFuture, Error>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<S9pk<S>, Error>>,
        S: FileSource + Clone,
    {
        let progress = progress.unwrap_or_else(|| FullProgressTracker::new());
        let mut validate_progress = progress.add_phase("Validating Headers".into(), Some(1));
        let mut unpack_progress = progress.add_phase("Unpacking".into(), Some(100));

        let mut s9pk = s9pk().await?;
        validate_progress.start();
        s9pk.validate_and_filter(ctx.s9pk_arch)?;
        validate_progress.complete();
        let commitment = s9pk.as_archive().commitment().await?;
        let mut installed_path = s9pk_installed_path(&commitment);
        while tokio::fs::metadata(&installed_path).await.is_ok() {
            let prev = installed_path.file_stem().unwrap_or_default();
            installed_path.set_file_name(prev.to_string_lossy().into_owned() + "x.s9pk");
            // append an x if already exists to avoid reference counting when reinstalling same s9pk
        }
        let manifest = s9pk.as_manifest().clone();
        let id = manifest.id.clone();
        if id.is_start_os() {
            return Err(Error::new(
                eyre!(
                    "{}",
                    t!("service.service-map.reserved-package-id", id = &*id)
                ),
                ErrorKind::InvalidRequest,
            ));
        }
        let developer_key = s9pk.as_archive().signer();
        let entry = self.entry(&id);
        let service = entry.service.clone().write_owned().await;
        if recovery_source.is_some() && service.is_some() {
            return Err(Error::new(
                eyre!("{}", t!("backup.restore.package-installed", id = &*id)),
                ErrorKind::InvalidRequest,
            ));
        }
        // Fail before the download and before the service is quiesced.
        if recovery_source.is_none() {
            if let Some(prev) = &*service {
                if let Some(data_ver) = get_data_version(&id).await? {
                    uninit_target(
                        &data_ver,
                        prev.seed.persistent_container.s9pk.as_manifest(),
                        &manifest,
                    )?;
                }
            }
        }
        let size = s9pk.size();
        let updating = recovery_source.is_none() && service.is_some();
        let op_name = if recovery_source.is_some() {
            "Restoring"
        } else if updating {
            "Updating"
        } else {
            "Installing"
        };
        let mut finalization_progress = progress.add_phase(op_name.into(), Some(50));
        let restoring = recovery_source.is_some();
        if !restoring {
            crate::volume::InstallBackup::of(&id).begin().await?;
        }

        let installing_s9pk = InstallingS9pkGuard::new(&ctx, &id, s9pk.clone().into_dyn());

        let (cancel_send, cancel_recv) = oneshot::channel();
        ctx.cancellable_installs
            .mutate(|c| c.insert(id.clone(), cancel_send));

        let mut reload_guard =
            ServiceRefReloadCancelGuard::new(ctx.clone(), id.clone(), op_name, Some(cancel_recv));

        reload_guard
            .handle(async {
                ctx.db
                    .mutate({
                        let installed_path = installed_path.clone();
                        let manifest = manifest.clone();
                        let id = id.clone();
                        let install_progress = progress.snapshot();
                        let registry = registry.clone();
                        move |db| {
                            if let Some(pde) =
                                db.as_public_mut().as_package_data_mut().as_idx_mut(&id)
                            {
                                let prev = pde.as_state_info().expect_installed()?.de()?;
                                pde.as_state_info_mut().ser(&PackageState::Updating(
                                    UpdatingState {
                                        manifest: prev.manifest,
                                        s9pk: installed_path,
                                        installing_info: InstallingInfo {
                                            new_manifest: manifest,
                                            progress: install_progress,
                                        },
                                    },
                                ))?;
                            } else {
                                let installing = InstallingState {
                                    installing_info: InstallingInfo {
                                        new_manifest: manifest,
                                        progress: install_progress,
                                    },
                                };
                                db.as_public_mut().as_package_data_mut().insert(
                                    &id,
                                    &PackageDataEntry {
                                        state_info: if restoring {
                                            PackageState::Restoring(installing)
                                        } else {
                                            PackageState::Installing(installing)
                                        },
                                        s9pk: installed_path,
                                        status_info: StatusInfo::default(),
                                        registry,
                                        developer_key: Der64::new(developer_key),
                                        last_backup: None,
                                        current_dependencies: Default::default(),
                                        actions: Default::default(),
                                        tasks: Default::default(),
                                        hosts: Default::default(),
                                        store_exposed_dependents: Default::default(),
                                        outbound_gateway: None,
                                        outbound_dns: None,
                                        plugin: Default::default(),
                                    },
                                )?;
                            };
                            Ok(())
                        }
                    })
                    .await
                    .result
            })
            .await?;

        Ok(async move {
            let (mut service, sync_progress_task) = reload_guard
                .handle(entry.while_recoverable(&ctx, &id, service, async {
                    let download_path = s9pk_download_path(&commitment);

                    let deref_id = id.clone();
                    let sync_progress_task =
                        NonDetachingJoinHandle::from(tokio::spawn(progress.clone().sync_to_db(
                            ctx.db.clone(),
                            move |v| {
                                v.as_public_mut()
                                    .as_package_data_mut()
                                    .as_idx_mut(&deref_id)
                                    .and_then(|e| e.as_state_info_mut().as_installing_info_mut())
                                    .map(|i| i.as_progress_mut())
                            },
                            Some(Duration::from_millis(100)),
                        )));

                    let out = crate::util::io::create_file(&download_path).await?;
                    // `+C` before any extents exist, so fallocate lands nodatacow.
                    crate::util::writeback::set_no_cow(&download_path).await;
                    // Reserve while the phase is still indeterminate, so it shows a spinner
                    // during the reserve (which can stall on fragmented btrfs) not a frozen 0%.
                    unpack_progress.start();
                    if let Some(size) = size {
                        crate::util::writeback::preallocate(out.as_raw_fd(), size)
                            .await
                            .log_err();
                        unpack_progress.set_total(size);
                    }
                    let mut progress_writer = ProgressTrackerWriter::new(
                        crate::util::writeback::PacedWriter::new(out),
                        unpack_progress,
                    );
                    s9pk.serialize(&mut progress_writer, true).await?;
                    let (paced_writer, mut unpack_progress) = progress_writer.into_inner();
                    let mut file = paced_writer.into_inner();
                    // `size` is the pre-filter source size; free the reserved tail that
                    // arch-filtering didn't use.
                    let written = file.stream_position().await?;
                    if let Some(size) = size {
                        crate::util::writeback::release_beyond(file.as_raw_fd(), written, size)
                            .await
                            .log_err();
                    }
                    file.sync_all().await?;

                    crate::util::io::rename(&download_path, &installed_path).await?;

                    unpack_progress.complete();

                    Ok::<_, Error>(sync_progress_task)
                }))
                .await?;
            Ok(reload_guard
                .handle_last(async move {
                    finalization_progress.start();
                    let s9pk = S9pk::open(&installed_path, Some(&id)).await?;
                    let mut data_version = get_data_version(&id).await?;
                    let prev = if updating {
                        // An empty slot means recovery lost the outgoing version before its uninit.
                        let outgoing = service.as_ref().or_not_found(&id)?;
                        outgoing.quiesce().await?;
                        service = entry.while_stopping(&ctx, &id, service).await?;
                        crate::volume::InstallBackup::of(&id).snapshot().await?;
                        let outgoing = service.as_ref().unwrap();
                        // A `.const()` re-run can move the data version while the container comes down.
                        data_version = get_data_version(&id).await?;
                        let uninit = if let Some(ref data_ver) = data_version {
                            uninit_target(
                                data_ver,
                                outgoing.seed.persistent_container.s9pk.as_manifest(),
                                s9pk.as_manifest(),
                            )?
                        } else {
                            ExitParams::target_version(
                                &*outgoing
                                    .seed
                                    .persistent_container
                                    .s9pk
                                    .as_manifest()
                                    .version,
                            )
                        };
                        let (guard, cleanup) =
                            entry.uninstall_outgoing(&ctx, &id, service, uninit).await?;
                        service = guard;
                        Some(cleanup)
                    } else {
                        crate::volume::InstallBackup::of(&id).snapshot().await?;
                        None
                    };
                    let new_service = Service::install(
                        ctx,
                        s9pk,
                        &installed_path,
                        &registry,
                        if recovery_source.is_some() {
                            InitKind::Restore
                        } else if data_version.is_some() {
                            InitKind::Update
                        } else {
                            InitKind::Install
                        },
                        recovery_source,
                        Some(InstallProgressHandles {
                            finalization_progress,
                            progress,
                        }),
                    )
                    .await?;
                    *service = Some(new_service.into());
                    drop(installing_s9pk);

                    if let Some(cleanup) = prev {
                        cleanup.await?;
                    }

                    crate::volume::InstallBackup::of(&id)
                        .remove()
                        .await
                        .log_err();

                    drop(service);

                    sync_progress_task.await.map_err(|_| {
                        Error::new(eyre!("progress sync task panicked"), ErrorKind::Unknown)
                    })??;
                    Ok(())
                })
                .boxed())
        }
        .boxed())
    }

    /// This is ran during the cleanup, so when we are uninstalling the service
    #[instrument(skip_all)]
    pub async fn uninstall(
        &self,
        ctx: RpcContext,
        id: PackageId,
        soft: bool,
        force: bool,
    ) -> Result<impl Future<Output = Result<(), Error>> + Send + 'static, Error> {
        let mut guard = self.get_mut(&id).await;
        ctx.db
            .mutate(|db| {
                let entry = db
                    .as_public_mut()
                    .as_package_data_mut()
                    .as_idx_mut(&id)
                    .or_not_found(&id)?;
                entry.as_state_info_mut().map_mutate(|s| match s {
                    PackageState::Installed(InstalledState { manifest }) => {
                        Ok(PackageState::Removing(RemovingState {
                            manifest,
                            keep_data: soft,
                        }))
                    }
                    _ => Err(Error::new(
                        eyre!("Package {id} is not installed."),
                        crate::ErrorKind::NotFound,
                    )),
                })
            })
            .await
            .result?;
        Ok(async move {
            ServiceRefReloadCancelGuard::new(ctx.clone(), id.clone(), "Uninstall", None)
                .handle_last(async move {
                    if let Some(service) = guard.take() {
                        let res = service.uninstall(ExitParams::uninstall(), force).await;
                        drop(guard);
                        res?.await
                    } else {
                        if force {
                            super::uninstall::cleanup(&ctx, &id, false).await?;
                            Ok(())
                        } else {
                            Err(Error::new(
                                eyre!(
                                    "service {id} failed to initialize - cannot remove gracefully"
                                ),
                                ErrorKind::Uninitialized,
                            ))
                        }
                    }
                })
                .await?;

            Ok(())
        }
        .or_else(|e: Error| e.wait().map(Err)))
    }

    /// Recovery owns shutdown; active backup retains only shared runtime ownership.
    pub async fn backup<G: GenericMountGuard>(
        &self,
        ctx: &RpcContext,
        id: &PackageId,
        mount: impl Future<Output = Result<G, Error>>,
        mut progress: PhaseProgressTrackerHandle,
    ) -> Result<Option<()>, Error> {
        let entry = self.entry(id);
        let service = entry.service.clone().write_owned().await;
        if service.is_none() {
            progress.complete();
            return Ok(None);
        }
        let (mut service, mount) = entry.while_recoverable(ctx, id, service, mount).await?;
        let mut backup = service
            .as_ref()
            .or_not_found(id)?
            .prepare_backup(mount, progress)
            .await?;
        loop {
            tokio::select! {
                biased;
                result = &mut backup.result => return result.map(Some),
                _ = &mut backup.started => break,
                request = entry.recovery.next() => {
                    let (recovered, result) = ServiceEntry::recover_with_progress(
                        ServiceEntry::recover_owned(ctx, id, service, request),
                        &mut backup.result,
                    ).await?;
                    service = recovered;
                    if let Some(result) = result {
                        return result.map(Some);
                    }
                }
            }
        }
        ServiceEntry::finish_backup(service, backup.result).await?;
        Ok(Some(()))
    }

    pub async fn shutdown_all(&self) -> Result<(), Error> {
        let futs = self.0.mutate(|lock| {
            let mut futs = Vec::with_capacity(lock.len());
            for (id, entry) in lock.iter() {
                let (id, entry) = (id.clone(), entry.clone());
                futs.push(async move {
                    let mut service = entry.service.clone().write_owned().await;
                    if let Some(runtime) = service.as_ref() {
                        let ctx = runtime.seed.ctx.clone();
                        let (retired, stop_result) = entry.retire(&ctx, &id, service).await;
                        service = retired;
                        let mut errors = ErrorCollection::new();
                        errors.handle(stop_result);
                        if let Some(runtime) = service.take() {
                            errors.handle(runtime.shutdown(None).await);
                        }
                        errors.into_result().with_ctx(|e| (e.kind, &id))?;
                    }
                    Ok::<_, Error>(())
                });
            }
            futs
        });
        let mut errors = ErrorCollection::new();
        for res in futures::future::join_all(futs).await {
            errors.handle(res);
        }
        errors.into_result()
    }
}

struct InstallingS9pkGuard {
    ctx: RpcContext,
    id: PackageId,
}
impl InstallingS9pkGuard {
    fn new(ctx: &RpcContext, id: &PackageId, s9pk: S9pk<DynFileSource>) -> Self {
        ctx.installing_s9pks.mutate(|s| s.insert(id.clone(), s9pk));
        Self {
            ctx: ctx.clone(),
            id: id.clone(),
        }
    }
}
impl Drop for InstallingS9pkGuard {
    fn drop(&mut self) {
        self.ctx.installing_s9pks.mutate(|s| s.remove(&self.id));
    }
}

pub struct ServiceRefReloadCancelGuard(
    Option<ServiceRefReloadInfo>,
    Option<Fuse<oneshot::Receiver<()>>>,
);
impl Drop for ServiceRefReloadCancelGuard {
    fn drop(&mut self) {
        if let Some(info) = self.0.take() {
            tokio::spawn(async move { info.reload(None).await.log_err() });
        }
    }
}
impl ServiceRefReloadCancelGuard {
    pub fn new(
        ctx: RpcContext,
        id: PackageId,
        operation: &'static str,
        cancel: Option<oneshot::Receiver<()>>,
    ) -> Self {
        Self(
            Some(ServiceRefReloadInfo { ctx, id, operation }),
            cancel.map(|c| c.fuse()),
        )
    }

    pub async fn handle<T>(
        &mut self,
        operation: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        let res = async {
            if let Some(cancel) = self.1.as_mut() {
                tokio::select! {
                    res = operation => res,
                    _ = cancel => Err(Error::new(eyre!("Operation Cancelled"), ErrorKind::Cancelled)),
                }
            } else {
                operation.await
            }
        }.await;
        match res {
            Ok(a) => Ok(a),
            Err(e) => {
                if let Some(info) = self.0.take() {
                    let task_e = e.clone_output();
                    Err(e.with_task(tokio::spawn(async move {
                        info.reload(Some(task_e)).await.log_err();
                    })))
                } else {
                    Err(e)
                }
            }
        }
    }
    pub async fn handle_last<T>(
        mut self,
        operation: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        let res = self.handle(operation).await;
        self.0.take();
        res
    }
}

struct ServiceRefReloadInfo {
    ctx: RpcContext,
    id: PackageId,
    operation: &'static str,
}
impl ServiceRefReloadInfo {
    async fn reload(self, error: Option<Error>) -> Result<(), Error> {
        if let Some(error) = error {
            // Rolling back can take minutes, so the notification goes out before it starts.
            self.notify_failure(&error).await.log_err();
        }
        self.ctx
            .services
            .load(&self.ctx, &self.id, LoadDisposition::Undo)
            .boxed()
            .await
    }

    async fn notify_failure(&self, error: &Error) -> Result<(), Error> {
        let id = self.id.clone();
        let error_string = error.to_string();
        let title = match self.operation {
            "Installing" => t!("service.service-map.installing-failed"),
            "Updating" => t!("service.service-map.updating-failed"),
            "Restoring" => t!("service.service-map.restoring-failed"),
            "Uninstall" => t!("service.service-map.uninstall-failed"),
            other => t!("service.service-map.operation-failed", operation = other),
        }
        .to_string();
        self.ctx
            .db
            .mutate(move |db| {
                notify(
                    db,
                    Some(id),
                    NotificationLevel::Error,
                    title,
                    error_string,
                    (),
                )
            })
            .await
            .result
    }
}
