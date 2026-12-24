use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::Duration;

use futures::future::ready;
use futures::{Future, FutureExt};
use imbl::{Vector, vector};
use imbl_value::InternedString;
use rpc_toolkit::{Empty, Server, ShutdownHandle};
use serde::de::DeserializeOwned;
use tokio::process::Command;
use tokio::sync::{Mutex, OnceCell, oneshot, watch};
use tracing::instrument;

use crate::context::RpcContext;
use crate::disk::mount::confined::ConfinedMount;
use crate::disk::mount::filesystem::bind::Bind;
use crate::disk::mount::filesystem::loop_dev::LoopDev;
use crate::disk::mount::filesystem::overlayfs::OverlayGuard;
use crate::disk::mount::filesystem::{MountType, ReadOnly};
use crate::disk::mount::guard::GenericMountGuard;
use crate::lxc::{BASE_IDMAP, HOST_RPC_SERVER_SOCKET, LxcConfig, LxcContainer, service_filesystem};
use crate::net::net_controller::NetService;
use crate::prelude::*;
use crate::rpc_continuations::Guid;
use crate::s9pk::S9pk;
use crate::s9pk::merkle_archive::source::FileSource;
use crate::service::effects::context::EffectContext;
use crate::service::effects::handler;
use crate::service::rpc::{
    CallbackHandle, CallbackId, CallbackParams, ExitParams, InitKind, InitParams,
};
use crate::service::{ProcedureName, Service, rpc};
use crate::util::Invoke;
use crate::util::future::NonDetachingJoinHandle;
use crate::util::io::create_file;
use crate::util::rpc_client::UnixRpcClient;
use crate::volume::data_dir;
use crate::{ARCH, DATA_DIR, ImageId, PACKAGE_DATA, VolumeId};

const RPC_CONNECT_TIMEOUT: Duration = Duration::from_secs(120);
const DROP_RPC_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);

async fn shutdown_rpc_server<ExitFuture, ExitError, Shutdown, ServerFuture>(
    exit: ExitFuture,
    shutdown: Shutdown,
    server: ServerFuture,
    timeout: Option<Duration>,
    errs: &mut ErrorCollection,
) where
    ExitFuture: Future<Output = Result<(), ExitError>>,
    ExitError: Into<Error>,
    Shutdown: FnOnce(),
    ServerFuture: Future<Output = Result<(), tokio::task::JoinError>>,
{
    let exit = match timeout {
        Some(timeout) => tokio::time::timeout(timeout, exit)
            .await
            .with_kind(ErrorKind::Timeout)
            .and_then(|result| result.map_err(Into::into)),
        None => exit.await.map_err(Into::into),
    };
    errs.handle(exit);
    shutdown();
    let server = match timeout {
        Some(timeout) => tokio::time::timeout(timeout, server)
            .await
            .with_kind(ErrorKind::Timeout)
            .and_then(|result| result.with_kind(ErrorKind::Cancelled)),
        None => server.await.with_kind(ErrorKind::Cancelled),
    };
    errs.handle(server);
}

#[derive(Debug, Clone)]
pub struct ServiceState {
    pub(super) rt_initialized: bool,
    pub(super) stop_rpc_result: Option<Result<(), (ErrorKind, crate::error::ErrorData)>>,
    /// Retiring runtimes refuse and interrupt starts without changing persisted run intent.
    pub(super) quiescing: bool,
    pub(super) callbacks: BTreeSet<Arc<CallbackId>>,
}

impl ServiceState {
    pub(super) fn needs_stop(&self, status: &crate::status::StatusInfo) -> bool {
        status.started.is_some() || !matches!(self.stop_rpc_result, Some(Ok(())))
    }

    pub(super) fn retirement_error(&self) -> Option<Error> {
        if self.quiescing {
            self.stop_error()
        } else {
            None
        }
    }

    fn stop_error(&self) -> Option<Error> {
        let (kind, data) = self.stop_rpc_result.as_ref()?.as_ref().err()?;
        Some(Error::new(data.clone(), *kind).with_info(data.info.clone()))
    }

    /// Records a failure only while retiring, for the owner replacing this runtime.
    pub(super) fn finish_stop(&mut self, result: Result<(), Error>) -> Result<(), Error> {
        if result.is_err() && !self.quiescing {
            return result;
        }
        self.stop_rpc_result = Some(result.map_err(|error| (error.kind, error.into())));
        self.stop_error().map_or(Ok(()), Err)
    }

    fn begin_start(&mut self) -> bool {
        if self.quiescing {
            return false;
        }
        self.stop_rpc_result = None;
        true
    }

    pub fn new() -> Self {
        Self {
            rt_initialized: false,
            stop_rpc_result: Some(Ok(())),
            quiescing: false,
            callbacks: Default::default(),
        }
    }
}

pub struct Subcontainer {
    pub(super) name: InternedString,
    pub(super) image_id: ImageId,
    /// Detaches before the backing overlay is released.
    pub(super) attached: ConfinedMount,
    pub(super) overlay: OverlayGuard<Arc<ConfinedMount>>,
    /// The attached mountpoint relative to the container rootfs.
    pub(super) rel: std::path::PathBuf,
}

impl Subcontainer {
    pub(super) async fn unmount(self) -> Result<(), Error> {
        let attached = self.attached.unmount(true).await;
        self.overlay.unmount(true).await?;
        attached
    }
}

/// Service filesystem and JavaScript runtime resources.
pub struct PersistentContainer {
    pub(super) s9pk: S9pk,
    pub(super) lxc_container: OnceCell<LxcContainer>,
    pub(super) rpc_client: UnixRpcClient,
    pub(super) rpc_server: watch::Sender<Option<(NonDetachingJoinHandle<()>, ShutdownHandle)>>,
    js_mount: Option<ConfinedMount>,
    pub(super) volumes: BTreeMap<VolumeId, ConfinedMount>,
    assets: Vec<ConfinedMount>,
    pub(super) images: BTreeMap<ImageId, Arc<ConfinedMount>>,
    pub(super) subcontainers: Arc<Mutex<BTreeMap<Guid, Subcontainer>>>,
    pub(super) forcing_stop: std::sync::atomic::AtomicBool,
    pub(super) subcontainer_cleanup: Arc<Mutex<()>>,
    /// Acquire before `subcontainers` when both locks are needed.
    pub(crate) shared_volumes: Arc<Mutex<crate::shared_volumes::mounts::SharedVolumeMounts>>,
    pub(super) state: Arc<watch::Sender<ServiceState>>,
    net_service: Option<NetService>,
    destroyed: bool,
}

impl PersistentContainer {
    #[instrument(skip_all)]
    pub async fn new(ctx: &RpcContext, s9pk: S9pk) -> Result<Self, Error> {
        let mut container = Self::new_filesystem(ctx, s9pk).await?;
        let lxc_container = container
            .lxc_container
            .get()
            .or_not_found("lxc container")?;
        let ip = lxc_container.ip().await?;
        let ipv6 = lxc_container.ipv6().await?;
        container.net_service = Some(
            ctx.net_controller
                .create_service(container.s9pk.as_manifest().id.clone(), ip, ipv6)
                .await?,
        );
        if let Some(callbacks) = ctx
            .callbacks
            .get_container_ip(&container.s9pk.as_manifest().id)
        {
            callbacks
                .call(vector![Value::String(Arc::new(ip.to_string()))])
                .await?;
        }
        Ok(container)
    }

    pub async fn new_backup(ctx: &RpcContext, s9pk: S9pk) -> Result<Self, Error> {
        let container = Self::new_filesystem(ctx, s9pk).await?;
        container.shared_volumes.lock().await.block();
        Ok(container)
    }

    async fn new_filesystem(ctx: &RpcContext, s9pk: S9pk) -> Result<Self, Error> {
        let lxc_container = ctx
            .lxc_manager
            .create(
                Some(
                    &Path::new(PACKAGE_DATA)
                        .join("logs")
                        .join(&s9pk.as_manifest().id),
                ),
                LxcConfig {
                    hardware_acceleration: s9pk.manifest.metadata.hardware_acceleration,
                    userspace_filesystems: s9pk.manifest.metadata.userspace_filesystems,
                    virtual_networking: s9pk.manifest.metadata.virtual_networking,
                    hardware_virtualization: s9pk.manifest.metadata.hardware_virtualization,
                },
            )
            .await?;
        let shared_volumes = if s9pk.as_manifest().shared_volumes {
            crate::shared_volumes::mounts::SharedVolumeMounts::new(lxc_container.rootfs_dir())
                .boxed()
                .await?
        } else {
            Default::default()
        };
        let shared_volumes = Arc::new(Mutex::new(shared_volumes));
        if s9pk.as_manifest().shared_volumes {
            ctx.shared_volume_access
                .register(&s9pk.as_manifest().id, &shared_volumes);
        }
        let rpc_client = lxc_container.connect_rpc(Some(RPC_CONNECT_TIMEOUT)).await?;
        let rootfs = confined_fs::Dir::open(lxc_container.rootfs_dir())?;
        let js_mount = ConfinedMount::mount(
            &LoopDev::from(
                &**s9pk
                    .as_archive()
                    .contents()
                    .get_path("javascript.squashfs")
                    .and_then(|f| f.as_file())
                    .or_not_found("javascript")?,
            ),
            &rootfs,
            Path::new("usr/lib/startos/package"),
            ReadOnly,
        )
        .await?;
        let is_compat = tokio::fs::metadata(js_mount.path().join("embassy.js"))
            .await
            .is_ok();

        let mut volumes = BTreeMap::new();

        let added = if is_compat {
            ["embassy".parse().unwrap()].into_iter().collect()
        } else {
            BTreeSet::default()
        };
        for volume in s9pk.as_manifest().volumes.union(&added) {
            let mount = ConfinedMount::mount(
                &service_filesystem(
                    Bind::new(data_dir(DATA_DIR, &s9pk.as_manifest().id, volume)),
                    &[],
                ),
                &rootfs,
                &Path::new("media/startos/volumes").join(volume),
                MountType::ReadWrite,
            )
            .await?;
            volumes.insert(volume.clone(), mount);
        }

        let assets_rel = Path::new("media/startos/assets");
        let assets = if let Some(sqfs) = s9pk
            .as_archive()
            .contents()
            .get_path("assets.squashfs")
            .and_then(|e| e.as_file())
        {
            vec![
                ConfinedMount::mount(
                    &service_filesystem(LoopDev::from(&**sqfs), &[]),
                    &rootfs,
                    assets_rel,
                    MountType::ReadWrite,
                )
                .await?,
            ]
        } else if let Some(dir) = s9pk
            .as_archive()
            .contents()
            .get_path("assets")
            .and_then(|e| e.as_directory())
        {
            // Per-asset squashfs archives use the legacy layout.
            let mut assets = Vec::new();
            for (asset, entry) in &**dir {
                let mountpoint = assets_rel.join(Path::new(asset).with_extension(""));
                let Some(sqfs) = entry.as_file() else {
                    continue;
                };
                assets.push(
                    ConfinedMount::mount(
                        &service_filesystem(LoopDev::from(&**sqfs), &[]),
                        &rootfs,
                        &mountpoint,
                        MountType::ReadWrite,
                    )
                    .await?,
                );
            }
            assets
        } else {
            Vec::new()
        };

        let mut images = BTreeMap::new();
        let image_path = lxc_container.rootfs_dir().join("media/startos/images");
        tokio::fs::create_dir_all(&image_path).await?;
        for (image, config) in &s9pk.as_manifest().images {
            let Some(arch) = config.resolve_arch(ARCH, image, s9pk.as_archive().contents()) else {
                continue;
            };
            let sqfs_path = Path::new("images")
                .join(arch)
                .join(image)
                .with_extension("squashfs");
            let sqfs = s9pk
                .as_archive()
                .contents()
                .get_path(&sqfs_path)
                .and_then(|e| e.as_file())
                .or_not_found(sqfs_path.display())?;
            images.insert(
                image.clone(),
                Arc::new(
                    ConfinedMount::mount(
                        &service_filesystem(LoopDev::from(&**sqfs), &[]),
                        &rootfs,
                        &Path::new("media/startos/images").join(image),
                        ReadOnly,
                    )
                    .await?,
                ),
            );
            let env_filename = Path::new(image.as_ref()).with_extension("env");
            if let Some(env) = s9pk
                .as_archive()
                .contents()
                .get_path(Path::new("images").join(arch).join(&env_filename))
                .and_then(|e| e.as_file())
            {
                env.copy(&mut create_file(image_path.join(&env_filename)).await?)
                    .await?;
            }
            let json_filename = Path::new(image.as_ref()).with_extension("json");
            if let Some(json) = s9pk
                .as_archive()
                .contents()
                .get_path(Path::new("images").join(arch).join(&json_filename))
                .and_then(|e| e.as_file())
            {
                json.copy(&mut create_file(image_path.join(&json_filename)).await?)
                    .await?;
            }
        }
        Ok(Self {
            s9pk,
            lxc_container: OnceCell::new_with(Some(lxc_container)),
            rpc_client,
            rpc_server: watch::channel(None).0,
            // procedures: Default::default(),
            js_mount: Some(js_mount),
            volumes,
            assets,
            images,
            subcontainers: Arc::new(Mutex::new(BTreeMap::new())),
            forcing_stop: std::sync::atomic::AtomicBool::new(false),
            subcontainer_cleanup: Arc::new(Mutex::new(())),
            shared_volumes,
            state: Arc::new(watch::channel(ServiceState::new()).0),
            net_service: None,
            destroyed: false,
        })
    }

    #[instrument(skip_all)]
    pub async fn mount_backup(
        &self,
        backup_path: impl AsRef<Path>,
        mount_type: MountType,
    ) -> Result<ConfinedMount, Error> {
        let backup_path = backup_path.as_ref();
        let rootfs = confined_fs::Dir::open(
            self.lxc_container
                .get()
                .ok_or_else(|| {
                    Error::new(
                        eyre!("{}", t!("service.persistent-container.container-destroyed")),
                        ErrorKind::Incoherent,
                    )
                })?
                .rootfs_dir(),
        )?;
        tokio::fs::create_dir_all(backup_path).await?;
        let bind = service_filesystem(Bind::new(backup_path), &[]);
        ConfinedMount::mount(
            &bind,
            &rootfs,
            Path::new("media/startos/backup"),
            mount_type,
        )
        .await
    }

    #[instrument(skip_all)]
    async fn serve_effects(&self, seed: Weak<Service>) -> Result<(), Error> {
        let socket_server_context = EffectContext::new(seed);
        let server = Server::new(move || ready(Ok(socket_server_context.clone())), handler());
        let path = self
            .lxc_container
            .get()
            .ok_or_else(|| {
                Error::new(
                    eyre!("{}", t!("service.persistent-container.container-destroyed")),
                    ErrorKind::Incoherent,
                )
            })?
            .rpc_dir()
            .join(HOST_RPC_SERVER_SOCKET);
        let (send, recv) = oneshot::channel();
        let handle = NonDetachingJoinHandle::from(tokio::spawn(async move {
            let chown_status = async {
                let res = server.run_unix(&path, |err| {
                    tracing::error!(
                        "{}",
                        t!(
                            "service.persistent-container.error-on-unix-socket",
                            path = path.display(),
                            error = err
                        )
                    )
                })?;
                Command::new("chown")
                    .arg(format!("{0}:{0}", BASE_IDMAP.to_id))
                    .arg(&path)
                    .invoke(ErrorKind::Filesystem)
                    .await?;
                Ok::<_, Error>(res)
            };
            let (shutdown, fut) = match chown_status.await {
                Ok((shutdown, fut)) => (Ok(shutdown), Some(fut)),
                Err(e) => (Err(e), None),
            };
            if send.send(shutdown).is_err() {
                panic!("failed to send shutdown handle");
            }
            if let Some(fut) = fut {
                fut.await;
            }
        }));
        let shutdown = recv.await.map_err(|_| {
            Error::new(
                eyre!(
                    "{}",
                    t!("service.persistent-container.unix-socket-server-panicked")
                ),
                ErrorKind::Unknown,
            )
        })??;
        if self
            .rpc_server
            .send_replace(Some((handle, shutdown)))
            .is_some()
        {
            return Err(Error::new(
                eyre!("{}", t!("service.persistent-container.already-initialized")),
                ErrorKind::InvalidRequest,
            ));
        }

        Ok(())
    }

    pub async fn init(
        &self,
        seed: Weak<Service>,
        event_id: Guid,
        kind: Option<InitKind>,
    ) -> Result<(), Error> {
        self.serve_effects(seed).await?;
        self.rpc_client
            .request(rpc::Init, InitParams { id: event_id, kind })
            .await?;
        Ok(())
    }

    pub async fn init_backup(&self, seed: Weak<Service>, event_id: Guid) -> Result<(), Error> {
        self.serve_effects(seed).await?;
        self.rpc_client
            .request(rpc::InitBackup, rpc::BackupInitParams { id: event_id })
            .await?;
        Ok(())
    }

    #[instrument(skip_all)]
    fn destroy(
        &mut self,
        uninit: Option<ExitParams>,
        rpc_shutdown_timeout: Option<Duration>,
    ) -> Option<impl Future<Output = Result<(), Error>> + 'static> {
        if self.destroyed {
            return None;
        }
        let version = self.s9pk.as_manifest().version.clone();
        let rpc_client = self.rpc_client.clone();
        let rpc_server = self.rpc_server.send_replace(None);
        let js_mount = self.js_mount.take();
        let volumes = std::mem::take(&mut self.volumes);
        let assets = std::mem::take(&mut self.assets);
        let images = std::mem::take(&mut self.images);
        let subcontainers = self.subcontainers.clone();
        let subcontainer_cleanup = self.subcontainer_cleanup.clone();
        let shared_volumes = self.shared_volumes.clone();
        let lxc_container = self.lxc_container.take();
        let net_service = self.net_service.take();
        self.destroyed = true;
        Some(async move {
            let mut errs = ErrorCollection::new();
            if let Some((hdl, shutdown)) = rpc_server {
                shutdown_rpc_server(
                    rpc_client.request(
                        rpc::Exit,
                        uninit.unwrap_or_else(|| ExitParams::target_version(&*version)),
                    ),
                    || shutdown.shutdown(),
                    hdl,
                    rpc_shutdown_timeout,
                    &mut errs,
                )
                .await;
            }
            errs.handle(shared_volumes.lock().await.clear().await);
            if let Some(net_service) = net_service {
                net_service.remove_all().await.log_err();
            }
            for (_, volume) in volumes {
                errs.handle(volume.unmount(true).await);
            }
            for assets in assets {
                errs.handle(assets.unmount(true).await);
            }
            let mut subcontainers = subcontainers.lock().await;
            let _cleanup = subcontainer_cleanup.lock().await;
            for (_, subcontainer) in std::mem::take(&mut *subcontainers) {
                errs.handle(subcontainer.unmount().await);
            }
            for (_, images) in images {
                errs.handle(images.unmount().await);
            }
            if let Some(js_mount) = js_mount {
                errs.handle(js_mount.unmount(true).await);
            }
            if let Some(lxc_container) = lxc_container {
                errs.handle(lxc_container.exit().await);
            }
            errs.into_result()
        })
    }

    #[instrument(skip_all)]
    pub async fn exit(mut self, uninit: Option<ExitParams>) -> Result<(), Error> {
        if let Some(destroy) = self.destroy(uninit, None) {
            destroy.await?;
        }
        tracing::info!(
            "{}",
            t!(
                "service.persistent-container.service-exited",
                id = self.s9pk.as_manifest().id
            )
        );

        Ok(())
    }

    pub(super) async fn hard_exit(mut self) -> Result<(), Error> {
        let lxc = self.lxc_container.take().or_not_found("lxc container")?;
        let mut errors = ErrorCollection::new();
        if let Some(destroy) = self.destroy(None, None) {
            errors.handle(destroy.await);
        }
        errors.handle(lxc.finish_exit().await);
        errors.into_result()
    }

    pub(super) fn set_forcing_stop(&self, forcing: bool) {
        self.forcing_stop
            .store(forcing, std::sync::atomic::Ordering::SeqCst);
        self.state.send_modify(|_| {});
    }

    pub(super) async fn force_stop(&self) -> Result<(), Error> {
        super::effects::subcontainer::kill_all(self).await
    }

    pub(super) fn net_service(&self) -> Result<&NetService, Error> {
        self.net_service.as_ref().or_not_found("network service")
    }

    #[instrument(skip_all)]
    pub async fn start(&self) -> Result<bool, Error> {
        ensure_code!(
            !self.forcing_stop.load(std::sync::atomic::Ordering::SeqCst),
            ErrorKind::InvalidRequest,
            "{}",
            t!("control.force-stop-in-progress")
        );
        if !self.state.send_if_modified(ServiceState::begin_start) {
            return Ok(false);
        }
        self.rpc_client.request(rpc::Start, Empty {}).await?;
        Ok(true)
    }

    #[instrument(skip_all)]
    pub async fn stop(&self) -> Result<(), Error> {
        self.state.send_modify(|state| state.stop_rpc_result = None);
        let result = self
            .rpc_client
            .request(rpc::Stop, Empty {})
            .await
            .map_err(Error::from);
        publish_stop(&self.state, result)
    }

    #[instrument(skip_all)]
    pub async fn execute<O>(
        &self,
        id: Guid,
        name: ProcedureName,
        input: Value,
        timeout: Option<Duration>,
    ) -> Result<O, Error>
    where
        O: DeserializeOwned,
    {
        self._execute(id, name, input, timeout)
            .await
            .and_then(from_value)
    }

    #[instrument(skip_all)]
    pub async fn sanboxed<O>(
        &self,
        id: Guid,
        name: ProcedureName,
        input: Value,
        timeout: Option<Duration>,
    ) -> Result<O, Error>
    where
        O: DeserializeOwned,
    {
        self._sandboxed(id, name, input, timeout)
            .await
            .and_then(from_value)
    }

    #[instrument(skip_all)]
    pub async fn callback(&self, handle: CallbackHandle, args: Vector<Value>) -> Result<(), Error> {
        let mut params = None;
        self.state.send_if_modified(|s| {
            params = handle.params(&mut s.callbacks, args);
            params.is_some()
        });
        if let Some(params) = params {
            self._callback(params).await?;
        }
        Ok(())
    }

    #[instrument(skip_all)]
    async fn _execute(
        &self,
        id: Guid,
        name: ProcedureName,
        input: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, Error> {
        let fut = self.rpc_client.request(
            rpc::Execute,
            rpc::ExecuteParams::new(id, name, input, timeout),
        );

        Ok(if let Some(timeout) = timeout {
            tokio::time::timeout(timeout, fut)
                .await
                .with_kind(ErrorKind::Timeout)??
        } else {
            fut.await?
        })
    }

    #[instrument(skip_all)]
    async fn _sandboxed(
        &self,
        id: Guid,
        name: ProcedureName,
        input: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, Error> {
        let fut = self.rpc_client.request(
            rpc::Sandbox,
            rpc::ExecuteParams::new(id, name, input, timeout),
        );

        Ok(if let Some(timeout) = timeout {
            tokio::time::timeout(timeout, fut)
                .await
                .with_kind(ErrorKind::Timeout)??
        } else {
            fut.await?
        })
    }

    #[instrument(skip_all)]
    async fn _callback(&self, params: CallbackParams) -> Result<(), Error> {
        self.rpc_client.notify(rpc::Callback, params).await?;
        Ok(())
    }
}

/// An unrecorded failure leaves the actor in its retry delay.
fn publish_stop(
    state: &watch::Sender<ServiceState>,
    result: Result<(), Error>,
) -> Result<(), Error> {
    let mut outcome = Ok(());
    state.send_if_modified(|state| {
        outcome = state.finish_stop(result);
        state.stop_rpc_result.is_some()
    });
    outcome
}

impl Drop for PersistentContainer {
    fn drop(&mut self) {
        if let Some(destroy) = self.destroy(None, Some(DROP_RPC_SHUTDOWN_TIMEOUT)) {
            tokio::spawn(async move { destroy.await.log_err() });
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_retiring_runtime_records_and_announces_a_failed_stop() {
        for quiescing in [false, true] {
            let mut state = super::ServiceState::new();
            state.quiescing = quiescing;
            state.stop_rpc_result = None;
            let (state, receiver) = tokio::sync::watch::channel(state);
            let error = crate::error::Error::new(
                color_eyre::eyre::eyre!("runtime exited"),
                crate::error::ErrorKind::Network,
            );
            assert!(super::publish_stop(&state, Err(error)).is_err());
            assert_eq!(receiver.has_changed().unwrap(), quiescing);
            let state = state.borrow();
            assert!(state.needs_stop(&crate::status::StatusInfo::default()));
            let recorded = state.stop_error();
            assert_eq!(recorded.is_some(), quiescing);
            if let Some(error) = recorded {
                assert_eq!(error.kind, crate::error::ErrorKind::Network);
                assert!(error.to_string().contains("runtime exited"));
            }
        }
    }

    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    #[test]
    fn quiescing_serializes_start_admission_and_retains_in_flight_stop_obligation() {
        for start_first in [false, true] {
            let (state, _) = watch::channel(ServiceState::new());
            if start_first {
                assert!(state.send_if_modified(ServiceState::begin_start));
            }
            state.send_modify(|state| state.quiescing = true);
            assert!(!state.send_if_modified(ServiceState::begin_start));
            assert_eq!(
                matches!(state.borrow().stop_rpc_result, Some(Ok(()))),
                !start_first
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn drop_rpc_shutdown_bounds_exit_and_server_waits() {
        let shutdown_called = Arc::new(AtomicBool::new(false));
        let shutdown_observer = shutdown_called.clone();
        let mut errs = ErrorCollection::new();

        tokio::time::timeout(
            DROP_RPC_SHUTDOWN_TIMEOUT * 2 + Duration::from_secs(1),
            shutdown_rpc_server(
                futures::future::pending::<Result<(), Error>>(),
                move || shutdown_observer.store(true, Ordering::SeqCst),
                futures::future::pending::<Result<(), tokio::task::JoinError>>(),
                Some(DROP_RPC_SHUTDOWN_TIMEOUT),
                &mut errs,
            ),
        )
        .await
        .expect("RPC shutdown exceeded both bounds");

        assert!(shutdown_called.load(Ordering::SeqCst));
        assert!(errs.into_result().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn explicit_rpc_shutdown_exceeds_drop_bounds() {
        let shutdown_called = Arc::new(AtomicBool::new(false));
        let shutdown_observer = shutdown_called.clone();
        let wait = DROP_RPC_SHUTDOWN_TIMEOUT + Duration::from_secs(1);
        let start = tokio::time::Instant::now();
        let mut errs = ErrorCollection::new();

        shutdown_rpc_server(
            async {
                tokio::time::sleep(wait).await;
                Ok::<_, Error>(())
            },
            move || shutdown_observer.store(true, Ordering::SeqCst),
            async {
                tokio::time::sleep(wait).await;
                Ok::<_, tokio::task::JoinError>(())
            },
            None,
            &mut errs,
        )
        .await;

        assert_eq!(start.elapsed(), wait * 2);
        assert!(shutdown_called.load(Ordering::SeqCst));
        assert!(errs.into_result().is_ok());
    }
}
