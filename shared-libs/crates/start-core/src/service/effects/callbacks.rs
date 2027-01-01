use std::cmp::min;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime};

use clap::Parser;
use futures::future::join_all;
use imbl::{OrdMap, Vector, vector};
use imbl_value::InternedString;
use patch_db::TypedDbWatch;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tracing::warn;

use crate::db::model::package::PackageState;
use crate::db::model::public::NetworkInterfaceInfo;
use crate::net::host::Host;
use crate::net::ssl::FullchainCertData;
use crate::prelude::*;
use crate::service::effects::context::EffectContext;
use crate::service::effects::net::ssl::Algorithm;
use crate::service::persistent_container::ServiceState;
use crate::service::rpc::{CallbackHandle, CallbackId};
use crate::service::{Service, rpc};
use crate::status::StatusInfo;
use crate::util::collections::EqMap;
use crate::util::future::NonDetachingJoinHandle;
use crate::util::rpc_client::UnixRpcClient;
use crate::util::sync::SyncMutex;
use crate::{GatewayId, HostId, PackageId, ServiceInterfaceId};

/// Abstraction for callbacks that are triggered by patchdb subscriptions.
///
/// Handles the subscribe-wait-fire-remove pattern: when a callback is first
/// registered for a key, a patchdb subscription is spawned. When the subscription
/// fires, all handlers are consumed and invoked, then the subscription stops.
/// A new subscription is created if a handler is registered again.
pub struct DbWatchedCallbacks<K: Ord> {
    label: &'static str,
    arguments: fn(Value) -> Result<Vector<Value>, Error>,
    inner: SyncMutex<BTreeMap<K, (NonDetachingJoinHandle<()>, Vec<CallbackHandler>)>>,
}

impl<K: Ord + Clone + Send + Sync + 'static> DbWatchedCallbacks<K> {
    pub fn new(label: &'static str) -> Self {
        Self::with_arguments(label, |value| Ok(vector![value]))
    }

    pub fn invalidation(label: &'static str) -> Self {
        Self::with_arguments(label, |_| Ok(vector![]))
    }

    fn with_arguments(
        label: &'static str,
        arguments: fn(Value) -> Result<Vector<Value>, Error>,
    ) -> Self {
        Self {
            label,
            arguments,
            inner: SyncMutex::new(BTreeMap::new()),
        }
    }

    pub fn add<T: Send + 'static>(
        self: &Arc<Self>,
        key: K,
        watch: TypedDbWatch<T>,
        handler: CallbackHandler,
    ) {
        self.add_filtered(key, watch, |_| true, handler)
    }

    /// Fires on the first change the filter accepts.
    pub fn add_filtered<T: Send + 'static>(
        self: &Arc<Self>,
        key: K,
        watch: TypedDbWatch<T>,
        mut relevant: impl FnMut(&Value) -> bool + Send + 'static,
        handler: CallbackHandler,
    ) {
        self.inner.mutate(|map| {
            map.entry(key.clone())
                .or_insert_with(|| {
                    let this = Arc::clone(self);
                    let k = key;
                    let label = self.label;
                    (
                        tokio::spawn(async move {
                            let mut watch = watch.untyped();
                            while watch.changed().await.is_ok() {
                                let value = watch.peek_and_mark_seen().unwrap_or_default();
                                if !relevant(&value) {
                                    continue;
                                }
                                if let Some(cbs) =
                                    this.remove(&k).and_then(CallbackHandlers::detach_watcher)
                                {
                                    if let Err(e) =
                                        async { cbs.call((this.arguments)(value)?).await }.await
                                    {
                                        tracing::error!("Error in {label} callback: {e}");
                                        tracing::debug!("{e:?}");
                                    }
                                }
                                break;
                            }
                        })
                        .into(),
                        Vec::new(),
                    )
                })
                .1
                .push(handler);
        })
    }

    fn remove(&self, key: &K) -> Option<(NonDetachingJoinHandle<()>, Vec<CallbackHandler>)> {
        self.inner.mutate(|map| map.remove(key))
    }

    pub fn gc(&self) {
        self.inner.mutate(|map| {
            map.retain(|_, (_, v)| {
                v.retain(|h| h.handle.is_active());
                !v.is_empty()
            });
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_callback_arguments_use_the_service_projection() {
        use crate::net::forward::AvailablePorts;
        use crate::net::host::binding::{BindInfo, BindOptions};
        use crate::net::service_interface::{HostnameInfo, HostnameMetadata};

        let mut binding = BindInfo::new(
            &mut AvailablePorts::new(),
            BindOptions {
                transport: Default::default(),
                preferred_external_port: 8080,
                add_ssl: None,
                secure: None,
                proxy: None,
            },
            false,
        )
        .unwrap();
        binding.addresses.available.insert(HostnameInfo {
            hostname: "192.0.2.10".into(),
            port: Some(8080),
            ssl: false,
            public: false,
            metadata: HostnameMetadata::Ipv4 {
                gateway: "eth0".parse().unwrap(),
            },
        });
        binding
            .addresses
            .insecure
            .insert(("192.0.2.10".into(), 8080, "eth0".parse().unwrap()));
        let mut host = Host::default();
        host.bindings.insert(80, binding);
        let callbacks = ServiceCallbacks::default();
        let arguments = callbacks.get_host_info.arguments;
        let values = arguments(imbl_value::to_value(&host).unwrap()).unwrap();
        assert_eq!(values.len(), 1);
        let projected: Host = imbl_value::from_value(values[0].clone()).unwrap();
        assert!(projected.bindings[&80].addresses.available.is_empty());
        assert_eq!(arguments(Value::Null).unwrap(), vector![Value::Null]);
    }

    #[tokio::test]
    async fn callback_in_flight_does_not_keep_the_container() -> Result<(), Error> {
        use tokio::io::AsyncBufReadExt;

        let tmp = crate::util::io::TmpDir::new().await?;
        let path = tmp.join("service.sock");
        let listener = tokio::net::UnixListener::bind(&path)?;
        let state = Arc::new(watch::Sender::new(ServiceState::new()));
        let rpc_client = Arc::new(UnixRpcClient::new(path));
        let handler = CallbackHandler {
            handle: "7".parse::<CallbackId>()?.register_in(&state),
            state: Arc::downgrade(&state),
            rpc_client: Arc::downgrade(&rpc_client),
        };

        let call = handler.call(vector![Value::from("changed")]);
        tokio::pin!(call);
        assert!(futures::poll!(&mut call).is_pending());
        assert!(Arc::try_unwrap(state).is_ok());
        call.await?;

        let (stream, _) = listener.accept().await?;
        let request = tokio::io::BufReader::new(stream)
            .lines()
            .next_line()
            .await?
            .unwrap();
        let request: serde_json::Value = serde_json::from_str(&request).unwrap();
        assert_eq!(request["method"], "callback");
        assert_eq!(
            request["params"],
            serde_json::json!({ "id": 7, "args": ["changed"] })
        );
        Ok(())
    }

    #[test]
    fn invalidation_callbacks_do_not_disclose_the_watched_value() {
        let callbacks = DbWatchedCallbacks::<()>::invalidation("volumes");
        assert!(
            (callbacks.arguments)(Value::from("private catalog"))
                .unwrap()
                .is_empty()
        );
        let callbacks = DbWatchedCallbacks::<()>::new("existing reader");
        assert_eq!(
            (callbacks.arguments)(Value::from("value")).unwrap(),
            vector![Value::from("value")]
        );
    }
}

pub struct ServiceCallbacks {
    inner: SyncMutex<ServiceCallbackMap>,
    get_host_info: Arc<DbWatchedCallbacks<(PackageId, HostId)>>,
    get_status: Arc<DbWatchedCallbacks<PackageId>>,
    get_service_interface: Arc<DbWatchedCallbacks<(PackageId, ServiceInterfaceId)>>,
    list_service_interfaces: Arc<DbWatchedCallbacks<PackageId>>,
    get_system_smtp: Arc<DbWatchedCallbacks<()>>,
    get_service_manifest: Arc<DbWatchedCallbacks<PackageId>>,
    get_shared_volumes: Arc<DbWatchedCallbacks<PackageId>>,
}

impl Default for ServiceCallbacks {
    fn default() -> Self {
        Self {
            inner: SyncMutex::new(ServiceCallbackMap::default()),
            get_host_info: Arc::new(DbWatchedCallbacks::with_arguments("host info", |value| {
                Ok(vector![super::net::host::project_host_info(value)?])
            })),
            get_status: Arc::new(DbWatchedCallbacks::new("get_status")),
            get_service_interface: Arc::new(DbWatchedCallbacks::new("get_service_interface")),
            list_service_interfaces: Arc::new(DbWatchedCallbacks::new("list_service_interfaces")),
            get_system_smtp: Arc::new(DbWatchedCallbacks::new("get_system_smtp")),
            get_service_manifest: Arc::new(DbWatchedCallbacks::new("get_service_manifest")),
            get_shared_volumes: Arc::new(DbWatchedCallbacks::invalidation("get_shared_volumes")),
        }
    }
}

#[derive(Default)]
struct ServiceCallbackMap {
    get_ssl_certificate: EqMap<
        (BTreeSet<InternedString>, FullchainCertData, Algorithm),
        (NonDetachingJoinHandle<()>, Vec<CallbackHandler>),
    >,
    get_container_ip: BTreeMap<PackageId, Vec<CallbackHandler>>,
    get_outbound_gateway: BTreeMap<PackageId, (NonDetachingJoinHandle<()>, Vec<CallbackHandler>)>,
}

impl ServiceCallbacks {
    fn mutate<T>(&self, f: impl FnOnce(&mut ServiceCallbackMap) -> T) -> T {
        self.inner.mutate(f)
    }

    pub fn gc(&self) {
        self.mutate(|this| {
            this.get_ssl_certificate.retain(|_, (_, v)| {
                v.retain(|h| h.handle.is_active());
                !v.is_empty()
            });
            this.get_outbound_gateway.retain(|_, (_, v)| {
                v.retain(|h| h.handle.is_active());
                !v.is_empty()
            });
        });
        self.get_host_info.gc();
        self.get_status.gc();
        self.get_service_interface.gc();
        self.list_service_interfaces.gc();
        self.get_system_smtp.gc();
        self.get_service_manifest.gc();
        self.get_shared_volumes.gc();
    }

    pub(super) fn add_get_service_interface<T: Send + 'static>(
        &self,
        package_id: PackageId,
        service_interface_id: ServiceInterfaceId,
        watch: TypedDbWatch<T>,
        handler: CallbackHandler,
    ) {
        self.get_service_interface
            .add((package_id, service_interface_id), watch, handler);
    }

    pub(super) fn add_list_service_interfaces<T: Send + 'static>(
        &self,
        package_id: PackageId,
        watch: TypedDbWatch<T>,
        handler: CallbackHandler,
    ) {
        self.list_service_interfaces.add(package_id, watch, handler);
    }

    pub(super) fn add_get_system_smtp<T: Send + 'static>(
        &self,
        watch: TypedDbWatch<T>,
        handler: CallbackHandler,
    ) {
        self.get_system_smtp.add((), watch, handler);
    }

    pub(super) fn add_get_host_info(
        &self,
        package_id: PackageId,
        host_id: HostId,
        watch: TypedDbWatch<Host>,
        handler: CallbackHandler,
    ) {
        self.get_host_info
            .add((package_id, host_id), watch, handler);
    }

    pub(super) fn add_get_ssl_certificate(
        self: &Arc<Self>,
        hostnames: BTreeSet<InternedString>,
        cert: FullchainCertData,
        algorithm: Algorithm,
        handler: CallbackHandler,
    ) {
        self.mutate(|this| {
            this.get_ssl_certificate
                .entry((hostnames.clone(), cert.clone(), algorithm))
                .or_insert_with(|| {
                    let callbacks = Arc::downgrade(self);
                    (
                        tokio::spawn(async move {
                            if let Err(e) = async {
                                loop {
                                    match cert
                                        .expiration()
                                        .ok()
                                        .and_then(|e| e.duration_since(SystemTime::now()).ok())
                                    {
                                        Some(d) => {
                                            tokio::time::sleep(min(Duration::from_secs(86400), d))
                                                .await
                                        }
                                        _ => break,
                                    }
                                }
                                let cbs = callbacks.upgrade().and_then(|callbacks| {
                                    callbacks.mutate(|this| {
                                        this.get_ssl_certificate
                                            .remove(&(hostnames, cert, algorithm))
                                            .and_then(CallbackHandlers::detach_watcher)
                                    })
                                });
                                if let Some(cbs) = cbs {
                                    cbs.call(vector![]).await?;
                                }
                                Ok::<_, Error>(())
                            }
                            .await
                            {
                                tracing::error!(
                                    "Error in callback handler for getSslCertificate: {e}"
                                );
                                tracing::debug!("{e:?}");
                            }
                        })
                        .into(),
                        Vec::new(),
                    )
                })
                .1
                .push(handler);
        })
    }

    pub(super) fn add_get_status(
        &self,
        package_id: PackageId,
        watch: TypedDbWatch<StatusInfo>,
        handler: CallbackHandler,
    ) {
        self.get_status.add(package_id, watch, handler);
    }

    pub(super) fn add_get_container_ip(&self, package_id: PackageId, handler: CallbackHandler) {
        self.mutate(|this| {
            this.get_container_ip
                .entry(package_id)
                .or_default()
                .push(handler)
        })
    }

    #[must_use]
    pub fn get_container_ip(&self, package_id: &PackageId) -> Option<CallbackHandlers> {
        self.mutate(|this| {
            this.get_container_ip
                .remove(package_id)
                .map(CallbackHandlers)
                .filter(|cb| !cb.0.is_empty())
        })
    }

    /// Register a callback for outbound gateway changes.
    pub(super) fn add_get_outbound_gateway(
        self: &Arc<Self>,
        package_id: PackageId,
        mut outbound_gateway: TypedDbWatch<Option<GatewayId>>,
        mut default_outbound: Option<TypedDbWatch<Option<GatewayId>>>,
        mut fallback: Option<TypedDbWatch<OrdMap<GatewayId, NetworkInterfaceInfo>>>,
        handler: CallbackHandler,
    ) {
        self.mutate(|this| {
            this.get_outbound_gateway
                .entry(package_id.clone())
                .or_insert_with(|| {
                    let callbacks = Arc::clone(self);
                    let key = package_id;
                    (
                        tokio::spawn(async move {
                            tokio::select! {
                                _ = outbound_gateway.changed() => {}
                                _ = async {
                                    if let Some(ref mut w) = default_outbound {
                                        let _ = w.changed().await;
                                    } else {
                                        std::future::pending::<()>().await;
                                    }
                                } => {}
                                _ = async {
                                    if let Some(ref mut w) = fallback {
                                        let _ = w.changed().await;
                                    } else {
                                        std::future::pending::<()>().await;
                                    }
                                } => {}
                            }
                            if let Some(cbs) = callbacks.mutate(|this| {
                                this.get_outbound_gateway
                                    .remove(&key)
                                    .and_then(CallbackHandlers::detach_watcher)
                            }) {
                                if let Err(e) = cbs.call(vector![]).await {
                                    tracing::error!("Error in outbound gateway callback: {e}");
                                    tracing::debug!("{e:?}");
                                }
                            }
                        })
                        .into(),
                        Vec::new(),
                    )
                })
                .1
                .push(handler);
        })
    }

    pub(super) fn add_get_shared_volumes<T: Send + 'static>(
        &self,
        package_id: PackageId,
        watch: TypedDbWatch<T>,
        relevant: impl FnMut(&Value) -> bool + Send + 'static,
        handler: CallbackHandler,
    ) {
        self.get_shared_volumes
            .add_filtered(package_id, watch, relevant, handler);
    }

    pub(crate) async fn invalidate_shared_volumes(&self, package: &PackageId) -> Result<(), Error> {
        if let Some((watcher, handlers)) = self.get_shared_volumes.remove(package) {
            drop(watcher);
            CallbackHandlers(handlers).call(vector![]).await?;
        }
        Ok(())
    }

    pub(super) fn add_get_service_manifest(
        &self,
        package_id: PackageId,
        watch: TypedDbWatch<PackageState>,
        handler: CallbackHandler,
    ) {
        self.get_service_manifest.add(package_id, watch, handler);
    }
}

/// Must not hold the service, whose shutdown requires sole ownership.
pub struct CallbackHandler {
    handle: CallbackHandle,
    state: Weak<watch::Sender<ServiceState>>,
    rpc_client: Weak<UnixRpcClient>,
}
impl CallbackHandler {
    pub fn new(service: &Service, handle: CallbackHandle) -> Self {
        let container = &service.seed.persistent_container;
        Self {
            handle,
            state: Arc::downgrade(&container.state),
            rpc_client: Arc::downgrade(&container.rpc_client),
        }
    }
    pub async fn call(mut self, args: Vector<Value>) -> Result<(), Error> {
        let handle = self.handle.take();
        let mut params = None;
        if let Some(state) = self.state.upgrade() {
            state.send_if_modified(|s| {
                params = handle.params(&mut s.callbacks, args);
                params.is_some()
            });
        }
        if let Some((params, rpc_client)) = params.zip(self.rpc_client.upgrade()) {
            rpc_client.notify(rpc::Callback, params).await?;
        }
        Ok(())
    }
}
impl Drop for CallbackHandler {
    fn drop(&mut self) {
        if self.handle.is_active() {
            warn!("Callback handler dropped while still active!");
        }
    }
}

pub struct CallbackHandlers(Vec<CallbackHandler>);
impl CallbackHandlers {
    /// Called by a watcher on its own entry, whose handle aborts it on drop.
    fn detach_watcher(
        (watcher, handlers): (NonDetachingJoinHandle<()>, Vec<CallbackHandler>),
    ) -> Option<Self> {
        // The map held the only handle. All the watcher has left is `call`,
        // a notify per handler that awaits no reply.
        watcher.detach();
        Some(Self(handlers)).filter(|cbs| !cbs.0.is_empty())
    }

    pub async fn call(self, args: Vector<Value>) -> Result<(), Error> {
        let mut err = ErrorCollection::new();
        for res in join_all(self.0.into_iter().map(|cb| cb.call(args.clone()))).await {
            err.handle(res);
        }
        err.into_result()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, VisitFields, Parser)]
#[group(skip)]
#[visit(ts(
    type = "z.union([z.object({ only: z.array(z.number()) }), z.object({ except: z.array(z.number()) })])"
))]
pub struct ClearCallbacksParams {
    #[arg(long, conflicts_with = "except", help = "help.arg.only-callbacks")]
    pub only: Option<Vec<CallbackId>>,
    #[arg(long, conflicts_with = "only", help = "help.arg.except-callbacks")]
    pub except: Option<Vec<CallbackId>>,
}

rpc_toolkit::reflect_ts!(ClearCallbacksParams);
rpc_toolkit::ts_export!(ClearCallbacksParams, namespaces = [""]);

pub(super) fn clear_callbacks(
    context: EffectContext,
    ClearCallbacksParams { only, except }: ClearCallbacksParams,
) -> Result<(), Error> {
    let context = context.deref()?;
    let only = only.map(|only| only.into_iter().collect::<BTreeSet<_>>());
    let except = except.map(|except| except.into_iter().collect::<BTreeSet<_>>());
    context.seed.persistent_container.state.send_modify(|s| {
        s.callbacks.retain(|cb| {
            only.as_ref().map_or(true, |only| !only.contains(cb))
                && except.as_ref().map_or(true, |except| except.contains(cb))
        })
    });
    context.seed.ctx.callbacks.gc();
    Ok(())
}
