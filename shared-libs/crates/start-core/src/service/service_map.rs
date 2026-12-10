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
use crate::service::rpc::{ExitParams, InitKind};
use crate::service::{LoadDisposition, Service, ServiceRef, get_data_version};
use crate::sign::commitment::merkle_archive::MerkleArchiveCommitment;
use crate::status::StatusInfo;
use crate::util::future::NonDetachingJoinHandle;
use crate::util::serde::{Base32, Der64};
use crate::util::sync::SyncMutex;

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
pub struct ServiceMap(SyncMutex<OrdMap<PackageId, Arc<RwLock<Option<ServiceRef>>>>>);
impl ServiceMap {
    fn entry(&self, id: &PackageId) -> Arc<RwLock<Option<ServiceRef>>> {
        self.0.mutate(|lock| {
            lock.entry(id.clone())
                .or_insert_with(|| Arc::new(RwLock::new(None)))
                .clone()
        })
    }

    #[instrument(skip_all)]
    pub fn try_get(&self, id: &PackageId) -> Option<OwnedRwLockReadGuard<Option<ServiceRef>>> {
        self.entry(id).try_read_owned().ok()
    }

    #[instrument(skip_all)]
    pub async fn get(&self, id: &PackageId) -> OwnedRwLockReadGuard<Option<ServiceRef>> {
        self.entry(id).read_owned().await
    }

    #[instrument(skip_all)]
    pub async fn get_mut(&self, id: &PackageId) -> OwnedRwLockWriteGuard<Option<ServiceRef>> {
        self.entry(id).write_owned().await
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
        let mut service = self.get_mut(id).await;
        Self::load_into(ctx, id, &mut service, disposition).await
    }

    async fn load_into(
        ctx: &RpcContext,
        id: &PackageId,
        service: &mut Option<ServiceRef>,
        disposition: LoadDisposition,
    ) -> Result<(), Error> {
        let mut shutdown_err = Ok(());
        if let Some(service) = service.take() {
            shutdown_err = service.shutdown(None).await;
        }
        match Service::load(ctx, id, disposition).await {
            Ok(s) => {
                ctx.db
                    .mutate(|db| {
                        if let Some(pde) = db.as_public_mut().as_package_data_mut().as_idx_mut(id) {
                            pde.as_status_info_mut().as_error_mut().ser(&None)?;
                        }
                        Ok(())
                    })
                    .await
                    .result?;
                *service = s.into();
            }
            Err(e) => {
                tracing::error!("Error loading service: {e}");
                tracing::debug!("{e:?}");
                let e = ErrorData::from(e);
                ctx.db
                    .mutate(|db| {
                        if let Some(pde) = db.as_public_mut().as_package_data_mut().as_idx_mut(id) {
                            pde.as_status_info_mut().as_error_mut().ser(&Some(e))?;
                        }
                        Ok(())
                    })
                    .await
                    .result?;
            }
        }
        shutdown_err?;
        Ok(())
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
        let service = self.get_mut(&id).await;
        let mut installed_path = s9pk_installed_path(&commitment);
        while tokio::fs::metadata(&installed_path).await.is_ok() {
            let prev = installed_path.file_stem().unwrap_or_default();
            installed_path.set_file_name(prev.to_string_lossy().into_owned() + "x.s9pk");
            // append an x if already exists to avoid reference counting when reinstalling same s9pk
        }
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
        let op_name = if recovery_source.is_none() {
            if service.is_none() {
                "Installing"
            } else {
                "Updating"
            }
        } else {
            "Restoring"
        };
        let mut finalization_progress = progress.add_phase(op_name.into(), Some(50));
        let restoring = recovery_source.is_some();
        if !restoring {
            crate::volume::InstallBackup::of(&id).begin().await?;
        }

        let installing_s9pk = InstallingS9pkGuard::new(&ctx, &id, s9pk.clone().into_dyn());

        let mut reload_guard =
            ServiceOperation::new(service, reload_on_failure(ctx.clone(), id.clone(), op_name))
                .cancellable_install(&ctx, &id);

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
            let sync_progress_task = reload_guard
                .handle(async {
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
                })
                .await?;
            Ok(reload_guard
                .handle_last(move |service| {
                    async move {
                        finalization_progress.start();
                        let s9pk = S9pk::open(&installed_path, Some(&id)).await?;
                        let mut data_version = get_data_version(&id).await?;
                        let prev = if let Some(service) = service.take() {
                            // Snapshot the quiesced tree: the rollback point should be the state
                            // the user had when they pressed update.
                            service.quiesce().await?;
                            crate::volume::InstallBackup::of(&id).snapshot().await?;
                            // A `.const()` re-run can move the data version while the container comes down.
                            data_version = get_data_version(&id).await?;
                            let uninit = if let Some(ref data_ver) = data_version {
                                uninit_target(
                                    data_ver,
                                    service.seed.persistent_container.s9pk.as_manifest(),
                                    s9pk.as_manifest(),
                                )?
                            } else {
                                ExitParams::target_version(
                                    &*service.seed.persistent_container.s9pk.as_manifest().version,
                                )
                            };
                            let cleanup = service.uninstall(uninit, false).await?;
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

                        sync_progress_task.await.map_err(|_| {
                            Error::new(eyre!("progress sync task panicked"), ErrorKind::Unknown)
                        })??;
                        Ok(())
                    }
                    .boxed()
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
        let guard = self.get_mut(&id).await;
        ctx.db
            .mutate(|db| {
                let entry = db
                    .as_public_mut()
                    .as_package_data_mut()
                    .as_idx_mut(&id)
                    .or_not_found(&id)?;
                let removing = |manifest| {
                    Ok(PackageState::Removing(RemovingState {
                        manifest,
                        keep_data: soft,
                    }))
                };
                entry.as_state_info_mut().map_mutate(|s| match s {
                    PackageState::Installed(InstalledState { manifest }) => removing(manifest),
                    PackageState::Removing(RemovingState { manifest, .. }) if force => {
                        removing(manifest)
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
            ServiceOperation::new(
                guard,
                reload_on_failure(ctx.clone(), id.clone(), "Uninstall"),
            )
            .handle_last(move |service| {
                async move {
                    if let Some(service) = service.take() {
                        service
                            .uninstall(ExitParams::uninstall(), force)
                            .await?
                            .await
                    } else if force {
                        super::uninstall::cleanup(&ctx, &id, false).await
                    } else {
                        Err(Error::new(
                            eyre!("service {id} failed to initialize - cannot remove gracefully"),
                            ErrorKind::Uninitialized,
                        ))
                    }
                }
                .boxed()
            })
            .await?;

            Ok(())
        }
        .or_else(|e: Error| e.wait().map(Err)))
    }

    pub async fn shutdown_all(&self) -> Result<(), Error> {
        let futs = self.0.mutate(|lock| {
            let mut futs = Vec::with_capacity(lock.len());
            for (id, service) in lock.iter() {
                let (id, service) = (id.clone(), service.clone());
                futs.push(async move {
                    if let Some(service) = service.write_owned().await.take() {
                        service.shutdown(None).await.with_ctx(|e| (e.kind, &id))?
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

type ServiceSlot = OwnedRwLockWriteGuard<Option<ServiceRef>>;
type Rollback = Box<dyn FnOnce(Option<Error>, ServiceSlot) -> BoxFuture<'static, ()> + Send>;

/// One operation on a package, holding its service lock throughout.
///
/// A failed, cancelled or dropped operation is rolled back before the lock is released.
struct ServiceOperation {
    cancel: Option<Fuse<oneshot::Receiver<()>>>,
    deregister_cancel: Option<Box<dyn FnOnce() + Send>>,
    rollback: Option<Rollback>,
    slot: Option<ServiceSlot>,
}
impl Drop for ServiceOperation {
    fn drop(&mut self) {
        if let Some(rollback) = self.disarm() {
            if let Some(slot) = self.slot.take() {
                tokio::spawn(rollback(None, slot));
            }
        }
    }
}
impl ServiceOperation {
    fn new(slot: ServiceSlot, rollback: Rollback) -> Self {
        Self {
            cancel: None,
            deregister_cancel: None,
            rollback: Some(rollback),
            slot: Some(slot),
        }
    }

    /// Cancelled by `cancel` firing or its sender dropping. `deregister` runs while the lock is
    /// still held.
    fn with_cancel(
        mut self,
        cancel: oneshot::Receiver<()>,
        deregister: impl FnOnce() + Send + 'static,
    ) -> Self {
        self.cancel = Some(cancel.fuse());
        self.deregister_cancel = Some(Box::new(deregister));
        self
    }

    /// Registers the operation as the package's `cancel-install` target.
    fn cancellable_install(self, ctx: &RpcContext, id: &PackageId) -> Self {
        let (cancel_send, cancel_recv) = oneshot::channel();
        ctx.cancellable_installs
            .mutate(|c| c.insert(id.clone(), cancel_send));
        let (ctx, id) = (ctx.clone(), id.clone());
        self.with_cancel(cancel_recv, move || {
            ctx.cancellable_installs.mutate(|c| c.remove(&id));
        })
    }

    fn disarm(&mut self) -> Option<Rollback> {
        if let Some(deregister) = self.deregister_cancel.take() {
            deregister();
        }
        self.rollback.take()
    }

    async fn cancellable<T>(
        cancel: Option<&mut Fuse<oneshot::Receiver<()>>>,
        operation: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        if let Some(cancel) = cancel {
            tokio::select! {
                res = operation => res,
                _ = cancel => Err(Error::new(eyre!("Operation Cancelled"), ErrorKind::Cancelled)),
            }
        } else {
            operation.await
        }
    }

    fn roll_back(&mut self, error: Error) -> Error {
        match (self.disarm(), self.slot.take()) {
            (Some(rollback), Some(slot)) => {
                let task_error = error.clone_output();
                error.with_task(tokio::spawn(rollback(Some(task_error), slot)))
            }
            _ => error,
        }
    }

    async fn handle<T>(
        &mut self,
        operation: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        Self::cancellable(self.cancel.as_mut(), operation)
            .await
            .map_err(|e| self.roll_back(e))
    }

    /// Releases the lock once the operation succeeds.
    async fn handle_last<T>(
        mut self,
        operation: impl for<'a> FnOnce(&'a mut Option<ServiceRef>) -> BoxFuture<'a, Result<T, Error>>,
    ) -> Result<T, Error> {
        let slot = self
            .slot
            .as_mut()
            .expect("a service operation keeps its lock until it is rolled back");
        let res = Self::cancellable(self.cancel.as_mut(), operation(&mut **slot)).await;
        match res {
            Ok(a) => {
                self.disarm();
                Ok(a)
            }
            Err(e) => Err(self.roll_back(e)),
        }
    }
}

fn reload_on_failure(ctx: RpcContext, id: PackageId, operation: &'static str) -> Rollback {
    let info = ServiceRefReloadInfo { ctx, id, operation };
    Box::new(move |error, mut slot| {
        async move {
            info.reload(error, &mut *slot).await.log_err();
        }
        .boxed()
    })
}

struct ServiceRefReloadInfo {
    ctx: RpcContext,
    id: PackageId,
    operation: &'static str,
}
impl ServiceRefReloadInfo {
    async fn reload(
        self,
        error: Option<Error>,
        service: &mut Option<ServiceRef>,
    ) -> Result<(), Error> {
        if let Some(error) = error {
            // Rolling back can take minutes, so the notification goes out before it starts.
            self.notify_failure(&error).await.log_err();
        }
        ServiceMap::load_into(&self.ctx, &self.id, service, LoadDisposition::Undo)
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

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    type Log = Arc<Mutex<Vec<&'static str>>>;

    fn recording_rollback(log: &Log) -> Rollback {
        let log = log.clone();
        Box::new(move |_, slot| {
            async move {
                for _ in 0..10 {
                    tokio::task::yield_now().await;
                }
                log.lock().unwrap().push("rollback");
                drop(slot);
            }
            .boxed()
        })
    }

    fn next_writer(
        lock: &Arc<RwLock<Option<ServiceRef>>>,
        log: &Log,
    ) -> tokio::task::JoinHandle<()> {
        let (lock, log) = (lock.clone(), log.clone());
        tokio::spawn(async move {
            let _slot = lock.write_owned().await;
            log.lock().unwrap().push("next operation");
        })
    }

    #[tokio::test]
    async fn cancelled_operation_rolls_back_before_the_next_operation_starts() {
        let lock = Arc::new(RwLock::new(None));
        let log = Log::default();
        let (cancel_send, cancel_recv) = oneshot::channel();
        let mut operation =
            ServiceOperation::new(lock.clone().write_owned().await, recording_rollback(&log))
                .with_cancel(cancel_recv, || ());
        let next = next_writer(&lock, &log);
        tokio::task::yield_now().await;

        drop(cancel_send);
        let error = operation
            .handle(futures::future::pending::<Result<(), Error>>())
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Cancelled);
        error.wait().await;
        next.await.unwrap();

        assert_eq!(*log.lock().unwrap(), ["rollback", "next operation"]);
    }

    #[tokio::test]
    async fn abandoned_operation_rolls_back_before_the_next_operation_starts() {
        let lock = Arc::new(RwLock::new(None));
        let log = Log::default();
        let operation =
            ServiceOperation::new(lock.clone().write_owned().await, recording_rollback(&log));
        let next = next_writer(&lock, &log);
        tokio::task::yield_now().await;

        assert!(
            operation
                .handle_last(|_| futures::future::pending::<Result<(), Error>>().boxed())
                .now_or_never()
                .is_none()
        );
        next.await.unwrap();

        assert_eq!(*log.lock().unwrap(), ["rollback", "next operation"]);
    }

    #[tokio::test]
    async fn finished_operation_deregisters_its_cancel_before_releasing_the_lock() {
        let lock = Arc::new(RwLock::new(None));
        let log = Log::default();
        let (_cancel_send, cancel_recv) = oneshot::channel();
        let deregister = {
            let (lock, log) = (lock.clone(), log.clone());
            move || {
                assert!(lock.try_write().is_err());
                log.lock().unwrap().push("deregistered");
            }
        };
        let operation =
            ServiceOperation::new(lock.clone().write_owned().await, recording_rollback(&log))
                .with_cancel(cancel_recv, deregister);
        let next = next_writer(&lock, &log);

        operation
            .handle_last(|_| async { Ok(()) }.boxed())
            .await
            .unwrap();
        next.await.unwrap();

        assert_eq!(*log.lock().unwrap(), ["deregistered", "next operation"]);
    }
}
