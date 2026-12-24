//! SNI demultiplexing for hostname-based shared-port mappings.
//!
//! Exact names take precedence over leading-label wildcards. An optional
//! fallback receives unmatched SNI, no-SNI TLS, and non-TLS traffic. A hostname
//! route or relay fallback holds a pool of backends, at most one per device:
//! connections rotate across the pool and move to the next backend when a
//! connect fails.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use ipnet::Ipv4Net;
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::Error;
use crate::net::port_map::pcp::RESULT_NO_RESOURCES;
use crate::net::port_map::pcp::hostname::{RESULT_HOSTNAME_TAKEN, canonical_hostname};
use crate::net::web_server::{Accept, AcceptStream, TcpMetadata};
use crate::util::future::NonDetachingJoinHandle;
use crate::util::io::BackTrackingIO;
use crate::util::sync::SyncMutex;

/// (external IP, external port).
type PortKey = (Ipv4Addr, u16);

const CLIENTHELLO_CAP: usize = 16384;
const CLIENTHELLO_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);
/// Connect deadline when a route has multiple backends.
const BACKEND_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Binding {
    port: u16,
    /// `None` for a permanent (DB-backed/manual) binding that never expires.
    expiry: Option<Instant>,
}

/// Backends keyed by device IP.
#[derive(Debug, Default)]
struct Pool {
    backends: BTreeMap<Ipv4Addr, Binding>,
    cursor: AtomicUsize,
}

impl Pool {
    fn targets(&self) -> impl Iterator<Item = (SocketAddrV4, &Binding)> {
        self.backends
            .iter()
            .map(|(ip, b)| (SocketAddrV4::new(*ip, b.port), b))
    }

    fn holds(&self, target: SocketAddrV4) -> bool {
        self.backends
            .get(target.ip())
            .is_some_and(|b| b.port == target.port())
    }

    fn restore(&mut self, device: Ipv4Addr, applied: &Binding, previous: Option<Binding>) {
        if self.backends.get(&device) == Some(applied) {
            match previous {
                Some(binding) => self.backends.insert(device, binding),
                None => self.backends.remove(&device),
            };
        }
    }

    /// Every backend, starting from the next one in round-robin order.
    fn rotation(&self) -> Vec<SocketAddrV4> {
        let mut targets: Vec<SocketAddrV4> = self.targets().map(|(t, _)| t).collect();
        if !targets.is_empty() {
            let start = self.cursor.fetch_add(1, Ordering::Relaxed) % targets.len();
            targets.rotate_left(start);
        }
        targets
    }

    fn prune(&mut self, now: Instant) {
        self.backends
            .retain(|_, b| b.expiry.is_none_or(|e| e > now));
    }
}

/// Sources permitted to use a port fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FallbackSource {
    Any,
    /// RFC1918 sources only.
    PrivateOnly,
}

const LOCAL_HANDOFF_BACKLOG: usize = 128;

/// Receives connections the demux hands to an in-process listener.
pub type LocalSink = tokio::sync::mpsc::Sender<(TcpMetadata, AcceptStream)>;

/// Accepts the connections sent through its paired [`LocalSink`].
pub struct LocalHandoff(tokio::sync::mpsc::Receiver<(TcpMetadata, AcceptStream)>);

impl LocalHandoff {
    pub fn channel() -> (LocalSink, Self) {
        let (sink, connections) = tokio::sync::mpsc::channel(LOCAL_HANDOFF_BACKLOG);
        (sink, Self(connections))
    }
}

impl Accept for LocalHandoff {
    type Metadata = TcpMetadata;
    fn poll_accept(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(Self::Metadata, AcceptStream), Error>> {
        match self.0.poll_recv(cx) {
            std::task::Poll::Ready(Some(accepted)) => std::task::Poll::Ready(Ok(accepted)),
            _ => std::task::Poll::Pending,
        }
    }
}

#[derive(Debug)]
enum Fallback {
    /// Relayed with the client's source address preserved. Never empty.
    Relay(Pool),
    /// Handed over in-process, with the client's addresses as its metadata.
    Local {
        sink: LocalSink,
        source: FallbackSource,
    },
}

/// Where an accepted connection goes.
#[derive(Debug)]
enum Route {
    /// Backends in the order they are tried.
    Relay(Vec<SocketAddrV4>),
    Local(LocalSink),
}

/// Hostname pools are never empty.
#[derive(Default)]
struct PortBindings {
    hostnames: BTreeMap<String, Pool>,
    fallback: Option<Fallback>,
}

impl PortBindings {
    fn prune(&mut self, now: Instant) {
        for pool in self.hostnames.values_mut() {
            pool.prune(now);
        }
        self.hostnames.retain(|_, pool| !pool.backends.is_empty());
    }
    fn is_empty(&self) -> bool {
        self.hostnames.is_empty() && self.fallback.is_none()
    }
    #[cfg(test)]
    fn select(&self, sni: Option<&str>, peer: Ipv4Addr) -> Option<Route> {
        self.select_with_fallback(sni, peer, None)
    }

    fn select_with_fallback(
        &self,
        sni: Option<&str>,
        peer: Ipv4Addr,
        local_fallback: Option<(LocalSink, FallbackSource)>,
    ) -> Option<Route> {
        if let Some(name) = sni {
            let pool = self.hostnames.get(name).or_else(|| {
                let (_, rest) = name.split_once('.')?;
                self.hostnames.get(&format!("*.{rest}"))
            });
            if let Some(pool) = pool {
                return Some(Route::Relay(pool.rotation()));
            }
        }
        let (sink, source) = match local_fallback {
            Some(local) => local,
            None => match self.fallback.as_ref()? {
                Fallback::Relay(pool) => return Some(Route::Relay(pool.rotation())),
                Fallback::Local { sink, source } => (sink.clone(), *source),
            },
        };
        match source {
            FallbackSource::Any => {}
            FallbackSource::PrivateOnly if peer.is_private() => {}
            FallbackSource::PrivateOnly => return None,
        }
        Some(Route::Local(sink))
    }
}

fn inherited_local_fallback(
    ports: &BTreeMap<PortKey, PortBindings>,
    key: PortKey,
) -> Option<(LocalSink, FallbackSource)> {
    match ports
        .get(&(Ipv4Addr::UNSPECIFIED, key.1))?
        .fallback
        .as_ref()?
    {
        Fallback::Local { sink, source } => Some((sink.clone(), *source)),
        Fallback::Relay(_) => None,
    }
}

/// One live hostname backend, as reported by [`SniDemux::snapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SniRoute {
    pub ext_ip: Ipv4Addr,
    pub ext_port: u16,
    pub hostname: String,
    pub target: SocketAddrV4,
    /// Seconds until the binding expires; `None` for a permanent binding.
    pub remaining_secs: Option<u64>,
}

/// Called `(ext_port, active)` when a port's listener starts/stops, so a gateway
/// can open/close inbound access (e.g. a StartWRT firewall ACCEPT rule).
type OnChange = Box<dyn Fn(u16, bool) + Send + Sync>;

/// Resolves a target's local subnet prefix for hairpin detection.
pub type LocalPrefix = Arc<dyn Fn(Ipv4Addr) -> BoxFuture<'static, Option<u8>> + Send + Sync>;

/// A registration that can restore the exact prior bindings.
pub struct SniRegistration {
    key: PortKey,
    device: Ipv4Addr,
    previous: PreviousBindings,
    applied: Binding,
}

enum PreviousBindings {
    Hostnames(Vec<(String, Option<Binding>)>),
    Fallback(Option<Binding>),
}

pub struct SniDemux {
    ports: Arc<SyncMutex<BTreeMap<PortKey, PortBindings>>>,
    listeners: SyncMutex<BTreeMap<PortKey, NonDetachingJoinHandle<()>>>,
    on_change: Option<OnChange>,
    local_prefix: Option<LocalPrefix>,
}

impl SniDemux {
    pub fn new() -> Arc<Self> {
        Self::build(None, None)
    }

    /// Installs listener lifecycle and local-subnet hooks.
    pub fn with_on_change(
        on_change: impl Fn(u16, bool) + Send + Sync + 'static,
        local_prefix: Option<LocalPrefix>,
    ) -> Arc<Self> {
        Self::build(Some(Box::new(on_change)), local_prefix)
    }

    fn build(on_change: Option<OnChange>, local_prefix: Option<LocalPrefix>) -> Arc<Self> {
        let this = Arc::new(Self {
            ports: Arc::new(SyncMutex::new(BTreeMap::new())),
            listeners: SyncMutex::new(BTreeMap::new()),
            on_change,
            local_prefix,
        });
        let weak = Arc::downgrade(&this);
        tokio::spawn(async move {
            let mut divert_ok = true;
            loop {
                tokio::time::sleep(Duration::from_secs(30)).await;
                let Some(this) = weak.upgrade() else { break };
                this.prune();
                // Repair external divert-rule flushes while listeners are active.
                if this.listeners.peek(|l| !l.is_empty()) {
                    match crate::net::transparent::ensure_divert_infra().await {
                        Ok(repaired) => {
                            if repaired {
                                tracing::warn!(
                                    "SNI demux reply-path divert infra was missing; re-installed"
                                );
                            } else if !divert_ok {
                                tracing::info!("SNI demux reply-path divert re-assert recovered");
                            }
                            divert_ok = true;
                        }
                        Err(e) => {
                            if divert_ok {
                                tracing::warn!("SNI demux reply-path divert re-assert failed: {e}");
                            }
                            divert_ok = false;
                        }
                    }
                }
            }
        });
        this
    }

    /// Installs reply-path diversion before a route is granted.
    pub async fn prepare(&self) -> Result<(), u8> {
        #[cfg(test)]
        return Ok(());
        #[cfg(not(test))]
        crate::net::transparent::ensure_divert_infra_once()
            .await
            .map_err(|e| {
                tracing::warn!("SNI demux reply-path diversion failed: {e}");
                RESULT_NO_RESOURCES
            })
    }

    /// Registers all hostnames atomically for a device that holds them alone
    /// and starts their shared listener. Returns `RESULT_HOSTNAME_TAKEN` for a
    /// name another device holds or `RESULT_NO_RESOURCES` when the listener
    /// cannot bind.
    pub fn register(
        self: &Arc<Self>,
        ext_ip: Ipv4Addr,
        ext_port: u16,
        hostnames: &[String],
        target: SocketAddrV4,
        lifetime_secs: Option<u32>,
    ) -> Result<(), u8> {
        if hostnames.is_empty() {
            return Ok(());
        }
        self.register_transaction(ext_ip, ext_port, hostnames, target, lifetime_secs)
            .map(|_| ())
    }

    /// Registers hostnames like [`Self::register`] and returns their prior state.
    pub fn register_transaction(
        self: &Arc<Self>,
        ext_ip: Ipv4Addr,
        ext_port: u16,
        hostnames: &[String],
        target: SocketAddrV4,
        lifetime_secs: Option<u32>,
    ) -> Result<SniRegistration, u8> {
        self.add_backend(ext_ip, ext_port, hostnames, target, lifetime_secs, |pool| {
            pool.backends.keys().all(|ip| ip == target.ip())
        })
    }

    /// Adds the target to each hostname's pool and starts the shared listener.
    /// The caller owns the pooling policy. Returns `RESULT_NO_RESOURCES` when
    /// the listener cannot bind.
    pub fn join(
        self: &Arc<Self>,
        ext_ip: Ipv4Addr,
        ext_port: u16,
        hostnames: &[String],
        target: SocketAddrV4,
        lifetime_secs: Option<u32>,
    ) -> Result<(), u8> {
        if hostnames.is_empty() {
            return Ok(());
        }
        self.join_transaction(ext_ip, ext_port, hostnames, target, lifetime_secs)
            .map(|_| ())
    }

    /// Joins hostname pools like [`Self::join`] and returns their prior state.
    pub fn join_transaction(
        self: &Arc<Self>,
        ext_ip: Ipv4Addr,
        ext_port: u16,
        hostnames: &[String],
        target: SocketAddrV4,
        lifetime_secs: Option<u32>,
    ) -> Result<SniRegistration, u8> {
        self.add_backend(ext_ip, ext_port, hostnames, target, lifetime_secs, |_| true)
    }

    /// Fails with `RESULT_HOSTNAME_TAKEN` when `admits` refuses an existing pool.
    fn add_backend(
        self: &Arc<Self>,
        ext_ip: Ipv4Addr,
        ext_port: u16,
        hostnames: &[String],
        target: SocketAddrV4,
        lifetime_secs: Option<u32>,
        admits: impl Fn(&Pool) -> bool,
    ) -> Result<SniRegistration, u8> {
        let hostnames = &lowercased(hostnames);
        let now = Instant::now();
        let applied = Binding {
            port: target.port(),
            expiry: lifetime_secs.map(|s| now + Duration::from_secs(s as u64)),
        };
        let key = (ext_ip, ext_port);
        let device = *target.ip();
        let previous = self.ports.mutate(|ports| {
            let entry = ports.entry(key).or_default();
            entry.prune(now);
            if hostnames
                .iter()
                .filter_map(|name| entry.hostnames.get(name))
                .any(|pool| !admits(pool))
            {
                return Err(RESULT_HOSTNAME_TAKEN);
            }
            Ok(hostnames
                .iter()
                .map(|name| {
                    let pool = entry.hostnames.entry(name.clone()).or_default();
                    (name.clone(), pool.backends.insert(device, applied.clone()))
                })
                .collect::<Vec<_>>())
        });
        let previous = match previous {
            Ok(previous) => previous,
            Err(code) => {
                self.reap_if_empty(key);
                return Err(code);
            }
        };
        self.bind_registration(SniRegistration {
            key,
            device,
            previous: PreviousBindings::Hostnames(previous),
            applied,
        })
    }

    fn bind_registration(
        self: &Arc<Self>,
        registration: SniRegistration,
    ) -> Result<SniRegistration, u8> {
        let key = registration.key;
        if let Err(e) = self.ensure_listener(key) {
            tracing::warn!(
                "SNI demux bind on {}:{} failed; refusing the grant: {e}",
                key.0,
                key.1
            );
            self.rollback(registration);
            return Err(RESULT_NO_RESOURCES);
        }
        Ok(registration)
    }

    /// Restores bindings unchanged since the registration.
    pub fn rollback(&self, registration: SniRegistration) {
        let device = registration.device;
        self.ports.mutate(|ports| {
            let Some(entry) = ports.get_mut(&registration.key) else {
                return;
            };
            match registration.previous {
                PreviousBindings::Hostnames(previous) => {
                    for (name, previous) in previous {
                        if let Some(pool) = entry.hostnames.get_mut(&name) {
                            pool.restore(device, &registration.applied, previous);
                            if pool.backends.is_empty() {
                                entry.hostnames.remove(&name);
                            }
                        }
                    }
                }
                PreviousBindings::Fallback(previous) => {
                    if let Some(Fallback::Relay(pool)) = &mut entry.fallback {
                        pool.restore(device, &registration.applied, previous);
                        if pool.backends.is_empty() {
                            entry.fallback = None;
                        }
                    }
                }
            }
        });
        self.reap_if_empty(registration.key);
    }

    /// Removes the target from each hostname's pool.
    pub fn unregister(
        &self,
        ext_ip: Ipv4Addr,
        ext_port: u16,
        hostnames: &[String],
        target: SocketAddrV4,
    ) {
        let hostnames = &lowercased(hostnames);
        let key = (ext_ip, ext_port);
        self.ports.mutate(|ports| {
            if let Some(entry) = ports.get_mut(&key) {
                for name in hostnames {
                    if let Some(pool) = entry.hostnames.get_mut(name) {
                        if pool.holds(target) {
                            pool.backends.remove(target.ip());
                        }
                        if pool.backends.is_empty() {
                            entry.hostnames.remove(name);
                        }
                    }
                }
            }
        });
        self.reap_if_empty(key);
    }

    /// Registers a source-preserving fallback held by the target's device alone.
    pub fn register_fallback(
        self: &Arc<Self>,
        ext_ip: Ipv4Addr,
        ext_port: u16,
        target: SocketAddrV4,
    ) -> Result<(), u8> {
        self.add_fallback_backend(ext_ip, ext_port, target, |pool| {
            pool.backends.keys().all(|ip| ip == target.ip())
        })
        .map(|_| ())
    }

    /// Adds the target to the port's source-preserving fallback pool.
    /// The caller owns the pooling policy.
    pub fn join_fallback(
        self: &Arc<Self>,
        ext_ip: Ipv4Addr,
        ext_port: u16,
        target: SocketAddrV4,
    ) -> Result<(), u8> {
        self.join_fallback_transaction(ext_ip, ext_port, target)
            .map(|_| ())
    }

    /// Joins a fallback pool and retains the device's prior binding for rollback.
    pub(in crate::tunnel) fn join_fallback_transaction(
        self: &Arc<Self>,
        ext_ip: Ipv4Addr,
        ext_port: u16,
        target: SocketAddrV4,
    ) -> Result<SniRegistration, u8> {
        self.add_fallback_backend(ext_ip, ext_port, target, |_| true)
    }

    fn add_fallback_backend(
        self: &Arc<Self>,
        ext_ip: Ipv4Addr,
        ext_port: u16,
        target: SocketAddrV4,
        admits: impl Fn(&Pool) -> bool,
    ) -> Result<SniRegistration, u8> {
        let key = (ext_ip, ext_port);
        let device = *target.ip();
        let applied = Binding {
            port: target.port(),
            expiry: None,
        };
        let previous = self.ports.mutate(|ports| {
            let entry = ports.entry(key).or_default();
            let Fallback::Relay(pool) = entry
                .fallback
                .get_or_insert_with(|| Fallback::Relay(Pool::default()))
            else {
                return Err(RESULT_HOSTNAME_TAKEN);
            };
            if !admits(pool) {
                return Err(RESULT_HOSTNAME_TAKEN);
            }
            Ok(pool.backends.insert(device, applied.clone()))
        })?;
        self.bind_registration(SniRegistration {
            key,
            device,
            previous: PreviousBindings::Fallback(previous),
            applied,
        })
    }

    /// Registers a source-scoped fallback that hands connections to an in-process listener.
    /// An unspecified external address also supplies the fallback to address-specific listeners.
    pub fn register_local_fallback(
        self: &Arc<Self>,
        ext_ip: Ipv4Addr,
        ext_port: u16,
        sink: LocalSink,
        source: FallbackSource,
    ) -> Result<(), u8> {
        let key = (ext_ip, ext_port);
        let previous = self.ports.mutate(|ports| {
            let entry = ports.entry(key).or_default();
            if matches!(&entry.fallback, Some(Fallback::Relay(_))) {
                return Err(RESULT_HOSTNAME_TAKEN);
            }
            Ok(entry.fallback.replace(Fallback::Local { sink, source }))
        })?;
        if let Err(e) = self.ensure_listener(key) {
            tracing::warn!(
                "SNI demux bind on {}:{} failed; refusing the fallback: {e}",
                key.0,
                key.1
            );
            self.ports.mutate(|ports| {
                if let Some(entry) = ports.get_mut(&key) {
                    entry.fallback = previous;
                }
            });
            self.reap_if_empty(key);
            return Err(RESULT_NO_RESOURCES);
        }
        Ok(())
    }

    /// Removes the target from the fallback pool on `(ext_ip, ext_port)`.
    pub fn unregister_fallback(&self, ext_ip: Ipv4Addr, ext_port: u16, target: SocketAddrV4) {
        self.change_fallback(ext_ip, ext_port, |fallback| {
            if let Some(Fallback::Relay(pool)) = fallback {
                if pool.holds(target) {
                    pool.backends.remove(target.ip());
                }
                if pool.backends.is_empty() {
                    *fallback = None;
                }
            }
        });
    }

    /// Clear the fallback on `(ext_ip, ext_port)`, only if held by `sink`.
    pub fn unregister_local_fallback(&self, ext_ip: Ipv4Addr, ext_port: u16, sink: &LocalSink) {
        self.change_fallback(ext_ip, ext_port, |fallback| {
            if matches!(fallback, Some(Fallback::Local { sink: held, .. }) if held.same_channel(sink))
            {
                *fallback = None;
            }
        });
    }

    fn change_fallback(
        &self,
        ext_ip: Ipv4Addr,
        ext_port: u16,
        change: impl FnOnce(&mut Option<Fallback>),
    ) {
        let key = (ext_ip, ext_port);
        self.ports.mutate(|ports| {
            if let Some(entry) = ports.get_mut(&key) {
                change(&mut entry.fallback);
            }
        });
        self.prune();
    }

    /// Live hostname backends, excluding port-level fallbacks.
    pub fn snapshot(&self) -> Vec<SniRoute> {
        let now = Instant::now();
        self.ports.peek(|ports| {
            let mut routes = Vec::new();
            for (&(ext_ip, ext_port), entry) in ports {
                for (name, pool) in &entry.hostnames {
                    for (target, b) in pool.targets() {
                        if b.expiry.is_some_and(|e| e <= now) {
                            continue;
                        }
                        routes.push(SniRoute {
                            ext_ip,
                            ext_port,
                            hostname: name.clone(),
                            target,
                            remaining_secs: b
                                .expiry
                                .map(|e| e.saturating_duration_since(now).as_secs()),
                        });
                    }
                }
            }
            routes
        })
    }

    /// Move all bindings to `new_ip`. A hostname or fallback already present at
    /// the destination keeps its pool. A failed destination listener drops its
    /// merged bindings.
    pub fn rekey_ipv4(self: &Arc<Self>, new_ip: Ipv4Addr) {
        let (moved, destinations): (Vec<PortKey>, BTreeSet<PortKey>) = self.ports.mutate(|ports| {
            let old_keys: Vec<PortKey> = ports
                .keys()
                .filter(|key| key.0 != new_ip)
                .copied()
                .collect();
            let mut moved = Vec::new();
            let mut destinations = BTreeSet::new();
            for old in old_keys {
                let Some(bindings) = ports.remove(&old) else {
                    continue;
                };
                let destination = (new_ip, old.1);
                let entry = ports.entry(destination).or_default();
                for (name, pool) in bindings.hostnames {
                    entry.hostnames.entry(name).or_insert(pool);
                }
                if entry.fallback.is_none() {
                    entry.fallback = bindings.fallback;
                }
                moved.push(old);
                destinations.insert(destination);
            }
            (moved, destinations)
        });
        for old in moved {
            if let Some(handle) = self.listeners.mutate(|listeners| listeners.remove(&old)) {
                drop(handle);
            }
        }
        for key in destinations {
            if let Err(e) = self.ensure_listener(key) {
                tracing::error!(
                    "SNI demux re-key bind on {}:{} failed; dropping the port's routes: {e}",
                    key.0,
                    key.1
                );
                self.ports.mutate(|ports| {
                    ports.remove(&key);
                });
                if let Some(cb) = &self.on_change {
                    cb(key.1, false);
                }
            }
        }
    }

    fn prune(&self) {
        let now = Instant::now();
        let empty: Vec<PortKey> = self.ports.mutate(|ports| {
            for entry in ports.values_mut() {
                entry.prune(now);
            }
            ports
                .iter()
                .filter(|(_, e)| e.is_empty())
                .map(|(k, _)| *k)
                .collect()
        });
        for key in empty {
            self.reap_if_empty(key);
        }
    }

    fn reap_if_empty(&self, key: PortKey) {
        let empty = self.ports.peek(|ports| {
            ports.get(&key).is_none_or(PortBindings::is_empty)
                && inherited_local_fallback(ports, key).is_none()
        });
        if empty {
            self.ports.mutate(|ports| {
                ports.remove(&key);
            });
            if let Some(handle) = self.listeners.mutate(|l| l.remove(&key)) {
                drop(handle);
                if let Some(cb) = &self.on_change {
                    cb(key.1, false);
                }
            }
        }
    }

    /// Starts the address-specific listener before callers grant a route.
    fn ensure_listener(self: &Arc<Self>, key: PortKey) -> std::io::Result<()> {
        let already = self
            .listeners
            .mutate(|listeners| listeners.contains_key(&key));
        if already {
            return Ok(());
        }
        if self
            .ports
            .peek(|ports| ports.get(&key).is_none_or(PortBindings::is_empty))
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no bindings for SNI listener",
            ));
        }
        let listener = crate::net::utils::bind_tokio_listener_reuse_port(
            SocketAddrV4::new(key.0, key.1).into(),
        )?;
        let ports = self.ports.clone();
        let handle = NonDetachingJoinHandle::from(tokio::spawn(run_listener(
            listener,
            key,
            ports,
            self.local_prefix.clone(),
        )));
        self.listeners.mutate(|l| {
            l.insert(key, handle);
        });
        if let Some(cb) = &self.on_change {
            cb(key.1, true);
        }
        Ok(())
    }
}

async fn run_listener(
    listener: tokio::net::TcpListener,
    key: PortKey,
    ports: Arc<SyncMutex<BTreeMap<PortKey, PortBindings>>>,
    local_prefix: Option<LocalPrefix>,
) {
    if let Err(e) = crate::net::transparent::ensure_divert_infra_once().await {
        tracing::warn!(
            "SNI demux reply-path divert setup failed (source preservation may be degraded): {e}"
        );
    }
    tracing::info!("SNI demux listening on {}:{}", key.0, key.1);
    loop {
        match listener.accept().await {
            Ok((conn, peer)) => {
                let ports = ports.clone();
                let local_prefix = local_prefix.clone();
                tokio::spawn(async move {
                    handle_conn(conn, peer, key, ports, local_prefix).await;
                });
            }
            Err(e) => {
                tracing::warn!("SNI demux accept on {}:{}: {e}", key.0, key.1);
                tokio::time::sleep(ACCEPT_RETRY_DELAY).await;
            }
        }
    }
}

async fn handle_conn(
    conn: TcpStream,
    peer: SocketAddr,
    key: PortKey,
    ports: Arc<SyncMutex<BTreeMap<PortKey, PortBindings>>>,
    local_prefix: Option<LocalPrefix>,
) {
    // Bound abandoned connections after peer disappearance.
    if let Err(e) =
        socket2::SockRef::from(&conn).set_tcp_keepalive(&crate::net::utils::default_keepalive())
    {
        tracing::error!("Failed to set tcp keepalive: {e}");
    }
    let local_addr = conn.local_addr();
    let mut conn = BackTrackingIO::new(conn);
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let sni = loop {
        match timeout(CLIENTHELLO_TIMEOUT, conn.read(&mut tmp)).await {
            Ok(Ok(0)) => break extract_sni(&buf),
            Ok(Ok(n)) => {
                buf.extend_from_slice(&tmp[..n]);
                if let Some(name) = extract_sni(&buf) {
                    break Some(name);
                }
                if record_complete(&buf) || buf.len() >= CLIENTHELLO_CAP {
                    break extract_sni(&buf);
                }
            }
            _ => break extract_sni(&buf),
        }
    };

    let SocketAddr::V4(peer) = peer else {
        return;
    };
    let selected = ports.peek(|p| {
        let local_fallback = inherited_local_fallback(p, key);
        p.get(&key)
            .and_then(|e| e.select_with_fallback(sni.as_deref(), *peer.ip(), local_fallback))
    });
    match selected {
        None => {}
        Some(Route::Local(sink)) => {
            let Ok(local_addr) = local_addr else {
                return;
            };
            let _ = conn.rewind();
            let metadata = TcpMetadata {
                peer_addr: SocketAddr::V4(peer),
                local_addr,
            };
            if sink.send((metadata, Box::pin(conn))).await.is_err() {
                tracing::trace!("SNI demux local listener for {peer} is gone");
            }
        }
        Some(Route::Relay(targets)) => {
            relay(conn.unwrap(), &buf, peer, &targets, &local_prefix).await
        }
    }
}

/// Relays to the first backend that connects.
async fn relay(
    mut conn: TcpStream,
    client_hello: &[u8],
    peer: SocketAddrV4,
    targets: &[SocketAddrV4],
    local_prefix: &Option<LocalPrefix>,
) {
    let mut upstream = None;
    for &target in targets {
        let connect = connect_backend(peer, target, local_prefix);
        let attempt = if targets.len() > 1 {
            timeout(BACKEND_CONNECT_TIMEOUT, connect).await
        } else {
            Ok(connect.await)
        };
        match attempt {
            Ok(Ok(stream)) => {
                upstream = Some(stream);
                break;
            }
            Ok(Err(e)) => tracing::warn!("SNI demux egress to {target} for {peer} failed: {e}"),
            Err(_) => tracing::warn!("SNI demux egress to {target} for {peer} timed out"),
        }
    }
    let Some(mut upstream) = upstream else {
        return;
    };
    if upstream.write_all(client_hello).await.is_err() {
        return;
    }
    let _ = copy_bidirectional(&mut conn, &mut upstream).await;
}

/// Connects with the client's source address, or the gateway's for hairpin traffic.
async fn connect_backend(
    peer: SocketAddrV4,
    target: SocketAddrV4,
    local_prefix: &Option<LocalPrefix>,
) -> std::io::Result<TcpStream> {
    if is_hairpin(local_prefix, *peer.ip(), *target.ip()).await {
        TcpStream::connect(SocketAddr::V4(target)).await
    } else {
        // A failed source-preserving connection must not fall back to gateway source.
        crate::net::transparent::transparent_connect(SocketAddr::V4(peer), SocketAddr::V4(target))
            .await
    }
}

async fn is_hairpin(local_prefix: &Option<LocalPrefix>, peer: Ipv4Addr, target: Ipv4Addr) -> bool {
    if peer == target {
        return true;
    }
    let Some(resolve) = local_prefix else {
        return false;
    };
    let Some(prefix) = resolve(target).await else {
        return false;
    };
    Ipv4Net::new(target, prefix).is_ok_and(|net| net.contains(&peer))
}

/// Whether `buf` holds at least one complete TLS handshake record.
fn record_complete(buf: &[u8]) -> bool {
    buf.len() >= 5 && buf.len() >= 5 + u16::from_be_bytes([buf[3], buf[4]]) as usize
}

fn lowercased(hostnames: &[String]) -> Vec<String> {
    hostnames.iter().map(|h| canonical_hostname(h)).collect()
}

/// Extract the (lowercased) SNI host_name from a buffered TLS ClientHello via
/// rustls, or `None` if absent / not yet complete / not TLS. The ClientHello is
/// only parsed, never answered — `buf` is still forwarded verbatim to the peer.
fn extract_sni(buf: &[u8]) -> Option<String> {
    let mut acceptor = tokio_rustls::rustls::server::Acceptor::default();
    let mut cursor = std::io::Cursor::new(buf);
    while let Ok(n) = acceptor.read_tls(&mut cursor) {
        if n == 0 {
            break;
        }
    }
    match acceptor.accept() {
        Ok(Some(accepted)) => accepted
            .client_hello()
            .server_name()
            .map(canonical_hostname),
        _ => None,
    }
}

impl Default for SniDemux {
    fn default() -> Self {
        Self {
            ports: Arc::new(SyncMutex::new(BTreeMap::new())),
            listeners: SyncMutex::new(BTreeMap::new()),
            on_change: None,
            local_prefix: None,
        }
    }
}

/// Never reissues a port within the test process, even after release.
#[cfg(test)]
pub(crate) fn non_ephemeral_listener(ip: Ipv4Addr) -> std::net::TcpListener {
    static NEXT_PORT: AtomicUsize = AtomicUsize::new(0);
    #[cfg(target_os = "linux")]
    static EPHEMERAL_PORTS: std::sync::LazyLock<std::ops::RangeInclusive<u16>> =
        std::sync::LazyLock::new(|| {
            let value = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range").unwrap();
            let mut bounds = value.split_whitespace();
            let start = bounds.next().unwrap().parse().unwrap();
            let end = bounds.next().unwrap().parse().unwrap();
            start..=end
        });

    loop {
        let port = (20_000..32_000)
            .nth(NEXT_PORT.fetch_add(1, Ordering::Relaxed))
            .expect("non-ephemeral TCP test ports exhausted");
        #[cfg(target_os = "linux")]
        if EPHEMERAL_PORTS.contains(&port) {
            continue;
        }

        match std::net::TcpListener::bind((ip, port)) {
            Ok(listener) => return listener,
            Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => continue,
            Err(err) => panic!("could not bind TCP test listener on {ip}:{port}: {err}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first backend a relay tries.
    fn relayed(route: Option<Route>) -> Option<SocketAddrV4> {
        match route {
            Some(Route::Relay(targets)) => targets.first().copied(),
            _ => None,
        }
    }

    fn handed_over(route: Option<Route>) -> bool {
        matches!(route, Some(Route::Local(_)))
    }

    fn sink() -> (
        LocalSink,
        tokio::sync::mpsc::Receiver<(TcpMetadata, AcceptStream)>,
    ) {
        tokio::sync::mpsc::channel(8)
    }

    fn free_port() -> u16 {
        non_ephemeral_listener(Ipv4Addr::LOCALHOST)
            .local_addr()
            .unwrap()
            .port()
    }

    /// A rustls-generated ClientHello carrying SNI.
    fn real_client_hello(sni: &str) -> Vec<u8> {
        use tokio_rustls::rustls::pki_types::ServerName;
        use tokio_rustls::rustls::{ClientConfig, ClientConnection, RootCertStore};

        let provider = std::sync::Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(RootCertStore::empty())
            .with_no_client_auth();
        let name = ServerName::try_from(sni.to_owned()).unwrap();
        let mut conn = ClientConnection::new(std::sync::Arc::new(config), name).unwrap();
        let mut buf = Vec::new();
        while conn.wants_write() {
            conn.write_tls(&mut buf).unwrap();
        }
        buf
    }

    #[tokio::test]
    async fn ui_fallback_survives_shared_port_routes_and_listener_changes() {
        use crate::net::web_server::Accept;
        use crate::tunnel::web::listener::UiListener;

        for listen_ip in [Ipv4Addr::UNSPECIFIED, Ipv4Addr::LOCALHOST] {
            let probe = non_ephemeral_listener(listen_ip);
            let port = probe.local_addr().unwrap().port();
            drop(probe);
            let demux = SniDemux::new();
            let source = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
            let service = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .unwrap();
            let SocketAddr::V4(target) = service.local_addr().unwrap() else {
                unreachable!()
            };
            let hostname = "service.example.com".to_owned();
            demux
                .register(
                    *source.ip(),
                    port,
                    std::slice::from_ref(&hostname),
                    target,
                    None,
                )
                .unwrap();

            let mut ui = UiListener::bind((listen_ip, port).into(), demux.clone()).unwrap();
            for name in ["admin.example.com", "service.example.com"] {
                let hello = real_client_hello(name);
                let mut client = TcpStream::connect(source).await.unwrap();
                client.write_all(&hello).await.unwrap();
                let mut upstream = if name == hostname {
                    Box::pin(
                        timeout(Duration::from_secs(2), service.accept())
                            .await
                            .unwrap()
                            .unwrap()
                            .0,
                    ) as crate::net::web_server::AcceptStream
                } else {
                    timeout(
                        Duration::from_secs(2),
                        futures::future::poll_fn(|cx| ui.poll_accept(cx)),
                    )
                    .await
                    .unwrap()
                    .unwrap()
                    .1
                };
                let mut received = vec![0; hello.len()];
                timeout(Duration::from_secs(2), upstream.read_exact(&mut received))
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(received, hello);
                upstream.write_all(b"reachable").await.unwrap();
                let mut reply = [0; 9];
                timeout(Duration::from_secs(2), client.read_exact(&mut reply))
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(&reply, b"reachable");
            }

            let payload = b"\x16\x03\x01\x00\x00";
            let mut client = TcpStream::connect(source).await.unwrap();
            client.write_all(payload).await.unwrap();
            let (_, mut upstream) = timeout(
                Duration::from_secs(2),
                futures::future::poll_fn(|cx| ui.poll_accept(cx)),
            )
            .await
            .unwrap()
            .unwrap();
            let mut received = [0; 5];
            upstream.read_exact(&mut received).await.unwrap();
            assert_eq!(&received, payload);

            drop(ui);
            demux.ports.peek(|p| {
                assert!(
                    p.get(&(listen_ip, port))
                        .is_none_or(|b| b.fallback.is_none())
                );
                assert!(
                    p[&(*source.ip(), port)]
                        .select(None, Ipv4Addr::LOCALHOST)
                        .is_none()
                );
            });
            let mut ui = UiListener::bind((listen_ip, port).into(), demux.clone()).unwrap();
            let mut client = TcpStream::connect(source).await.unwrap();
            client.write_all(payload).await.unwrap();
            timeout(
                Duration::from_secs(2),
                futures::future::poll_fn(|cx| ui.poll_accept(cx)),
            )
            .await
            .unwrap()
            .unwrap();
            demux.unregister(*source.ip(), port, &[hostname], target);
            assert!(demux.snapshot().is_empty());
            let mut client = TcpStream::connect(source).await.unwrap();
            client.write_all(payload).await.unwrap();
            timeout(
                Duration::from_secs(2),
                futures::future::poll_fn(|cx| ui.poll_accept(cx)),
            )
            .await
            .unwrap()
            .unwrap();
        }
    }

    #[test]
    fn parses_sni() {
        let hello = real_client_hello("git.example.com");
        assert_eq!(extract_sni(&hello).as_deref(), Some("git.example.com"));
    }

    #[test]
    fn non_tls_is_none() {
        assert_eq!(extract_sni(b"GET / HTTP/1.1\r\n"), None);
    }

    #[tokio::test]
    async fn fallback_register_ownership_and_coexistence() {
        let demux = SniDemux::new();
        let ip: Ipv4Addr = Ipv4Addr::LOCALHOST;
        let port = free_port();
        let fb = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 9), 443);
        let host_target = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 443);

        demux.register_fallback(ip, port, fb).unwrap();
        assert!(
            demux
                .register_fallback(ip, port, SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 8), 443))
                .is_err()
        );
        assert!(demux.register_fallback(ip, port, fb).is_ok());

        let anywhere = Ipv4Addr::new(203, 0, 113, 50);
        demux
            .register(ip, port, &["a.example.com".to_string()], host_target, None)
            .unwrap();
        demux.ports.peek(|p| {
            let pb = p.get(&(ip, port)).unwrap();
            assert_eq!(
                relayed(pb.select(Some("a.example.com"), anywhere)),
                Some(host_target)
            );
            assert_eq!(
                relayed(pb.select(Some("nope.example.com"), anywhere)),
                Some(fb)
            );
            assert_eq!(relayed(pb.select(None, anywhere)), Some(fb));
        });

        demux.unregister_fallback(ip, port, SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 8), 443));
        demux.ports.peek(|p| {
            assert!(matches!(
                &p.get(&(ip, port)).unwrap().fallback,
                Some(Fallback::Relay(pool)) if pool.holds(fb)
            ));
        });
        demux.unregister_fallback(ip, port, fb);
        demux.ports.peek(|p| {
            let pb = p.get(&(ip, port)).unwrap();
            assert!(pb.fallback.is_none());
            assert!(pb.select(None, anywhere).is_none());
            assert_eq!(
                relayed(pb.select(Some("a.example.com"), anywhere)),
                Some(host_target)
            );
        });
    }

    #[tokio::test]
    async fn local_fallback_source_policy() {
        let demux = SniDemux::new();
        let ip = Ipv4Addr::LOCALHOST;
        let port = free_port();
        let (ui, _connections) = sink();
        let host_target = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 443);
        demux
            .register_local_fallback(ip, port, ui.clone(), FallbackSource::PrivateOnly)
            .unwrap();
        demux
            .register(ip, port, &["a.example.com".to_string()], host_target, None)
            .unwrap();
        let private = Ipv4Addr::new(192, 168, 1, 2);
        let public = Ipv4Addr::new(203, 0, 113, 50);
        demux.ports.peek(|p| {
            let pb = p.get(&(ip, port)).unwrap();
            assert_eq!(
                relayed(pb.select(Some("a.example.com"), public)),
                Some(host_target)
            );
            assert!(handed_over(pb.select(None, private)));
            assert!(pb.select(None, public).is_none());
        });
        demux
            .register_local_fallback(ip, port, ui, FallbackSource::Any)
            .unwrap();
        demux.ports.peek(|p| {
            let pb = p.get(&(ip, port)).unwrap();
            assert!(handed_over(pb.select(None, public)));
        });
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn local_fallback_hands_over_the_client_connection_and_addresses() {
        let demux = SniDemux::new();
        let port = free_port();
        let (ui, mut connections) = sink();
        demux
            .register_local_fallback(Ipv4Addr::LOCALHOST, port, ui, FallbackSource::Any)
            .unwrap();
        let client_ip = Ipv4Addr::new(127, 0, 0, 2);
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind(SocketAddr::new(client_ip.into(), 0)).unwrap();
        let mut client = timeout(
            Duration::from_secs(5),
            socket.connect(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port)),
        )
        .await
        .unwrap()
        .unwrap();
        let hello = real_client_hello("ui.example.com");
        client.write_all(&hello).await.unwrap();
        let (metadata, mut stream) = timeout(Duration::from_secs(5), connections.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(metadata.peer_addr, client.local_addr().unwrap());
        assert_eq!(
            metadata.local_addr,
            SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port)
        );
        let mut received = vec![0; hello.len()];
        timeout(Duration::from_secs(5), stream.read_exact(&mut received))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received, hello);
        stream.write_all(b"reply").await.unwrap();
        let mut reply = [0; 5];
        timeout(Duration::from_secs(5), client.read_exact(&mut reply))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&reply, b"reply");
    }

    #[tokio::test]
    async fn bind_failure_refuses_grant_and_rolls_back() {
        let events = Arc::new(SyncMutex::new(Vec::<(u16, bool)>::new()));
        let recorded = events.clone();
        let demux = SniDemux::with_on_change(
            move |port, active| recorded.mutate(|e| e.push((port, active))),
            None,
        );
        let blocker = non_ephemeral_listener(Ipv4Addr::LOCALHOST);
        let port = blocker.local_addr().unwrap().port();
        let target = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 443);

        let err = demux
            .register(
                Ipv4Addr::LOCALHOST,
                port,
                &["a.example.com".to_string()],
                target,
                Some(3600),
            )
            .unwrap_err();
        assert_eq!(err, RESULT_NO_RESOURCES);
        assert!(demux.snapshot().is_empty(), "rolled back on bind failure");
        demux.listeners.peek(|l| assert!(l.is_empty()));
        assert!(events.peek(|e| e.is_empty()), "on_change must not fire");
        assert_eq!(
            demux
                .register_fallback(Ipv4Addr::LOCALHOST, port, target)
                .unwrap_err(),
            RESULT_NO_RESOURCES
        );
        demux
            .ports
            .peek(|p| assert!(!p.contains_key(&(Ipv4Addr::LOCALHOST, port))));

        drop(blocker);
        demux
            .register(
                Ipv4Addr::LOCALHOST,
                port,
                &["a.example.com".to_string()],
                target,
                Some(3600),
            )
            .unwrap();
        assert_eq!(demux.snapshot().len(), 1);
        assert_eq!(events.peek(|e| e.clone()), vec![(port, true)]);
    }

    #[tokio::test]
    async fn hostnames_match_in_any_case() {
        let wildcard =
            crate::net::utils::bind_tokio_listener_reuse_port((Ipv4Addr::UNSPECIFIED, 0).into())
                .unwrap();
        let port = wildcard.local_addr().unwrap().port();
        let key = (Ipv4Addr::LOCALHOST, port);
        let target = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 443);
        let demux = SniDemux::new();
        demux
            .register(
                key.0,
                port,
                &["Cloud.Example.com".to_string()],
                target,
                None,
            )
            .unwrap();
        demux.ports.peek(|p| {
            assert_eq!(
                relayed(p[&key].select(Some("cloud.example.com"), Ipv4Addr::LOCALHOST)),
                Some(target)
            );
        });
        demux.unregister(key.0, port, &["CLOUD.example.com".to_string()], target);
        assert!(demux.snapshot().is_empty());
    }

    #[tokio::test]
    async fn reuseport_bind_coexists_with_wildcard_listener() {
        let wildcard =
            crate::net::utils::bind_tokio_listener_reuse_port((Ipv4Addr::UNSPECIFIED, 0).into())
                .unwrap();
        let port = wildcard.local_addr().unwrap().port();
        let demux = SniDemux::new();
        demux
            .register(
                Ipv4Addr::LOCALHOST,
                port,
                &["a.example.com".to_string()],
                SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 443),
                Some(3600),
            )
            .unwrap();
        demux
            .listeners
            .peek(|l| assert!(l.contains_key(&(Ipv4Addr::LOCALHOST, port))));
    }

    #[tokio::test]
    async fn rollback_restores_a_renewed_binding() {
        let port = free_port();
        let demux = SniDemux::new();
        let hostname = "a.example.com".to_string();
        let target = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 443);
        demux
            .register(
                Ipv4Addr::LOCALHOST,
                port,
                std::slice::from_ref(&hostname),
                target,
                Some(30),
            )
            .unwrap();
        let before = demux.ports.peek(|ports| {
            ports[&(Ipv4Addr::LOCALHOST, port)].hostnames[&hostname]
                .backends
                .clone()
        });
        let registration = demux
            .register_transaction(
                Ipv4Addr::LOCALHOST,
                port,
                std::slice::from_ref(&hostname),
                target,
                Some(3600),
            )
            .unwrap();
        demux.rollback(registration);
        let after = demux.ports.peek(|ports| {
            ports[&(Ipv4Addr::LOCALHOST, port)].hostnames[&hostname]
                .backends
                .clone()
        });
        assert_eq!(after, before);
    }

    #[tokio::test]
    async fn rollback_restores_only_the_selected_fallback_backend() {
        let demux = SniDemux::new();
        let ip = Ipv4Addr::LOCALHOST;
        let port = free_port();
        let original = "10.59.0.2:443".parse().unwrap();
        let other = "10.59.0.3:8443".parse().unwrap();
        demux.join_fallback(ip, port, original).unwrap();
        let registration = demux
            .join_fallback_transaction(ip, port, "10.59.0.2:9443".parse().unwrap())
            .unwrap();
        demux.join_fallback(ip, port, other).unwrap();
        demux.rollback(registration);
        demux.ports.peek(|ports| {
            let Some(Fallback::Relay(pool)) = &ports[&(ip, port)].fallback else {
                panic!("missing fallback");
            };
            assert_eq!(
                pool.targets().map(|(target, _)| target).collect::<Vec<_>>(),
                [original, other],
            );
        });
    }

    fn pool(octets: &[u8]) -> Pool {
        Pool {
            backends: octets
                .iter()
                .map(|&o| {
                    (
                        Ipv4Addr::new(10, 0, 0, o),
                        Binding {
                            port: 443,
                            expiry: None,
                        },
                    )
                })
                .collect(),
            cursor: AtomicUsize::new(0),
        }
    }

    #[test]
    fn select_exact_wildcard_fallback() {
        let mut pb = PortBindings::default();
        let peer = Ipv4Addr::new(203, 0, 113, 50);
        pb.hostnames.insert("a.example.com".into(), pool(&[1]));
        pb.hostnames.insert("*.example.com".into(), pool(&[2]));
        pb.fallback = Some(Fallback::Relay(pool(&[9])));
        let sel = |sni| relayed(pb.select(sni, peer)).unwrap();
        assert_eq!(sel(Some("a.example.com")).ip().octets()[3], 1);
        assert_eq!(sel(Some("b.example.com")).ip().octets()[3], 2);
        assert_eq!(sel(Some("other.org")).ip().octets()[3], 9);
        assert_eq!(sel(None).ip().octets()[3], 9);
    }

    #[test]
    fn pools_rotate_and_offer_every_backend() {
        let mut pb = PortBindings::default();
        let peer = Ipv4Addr::new(203, 0, 113, 50);
        pb.hostnames
            .insert("a.example.com".into(), pool(&[1, 2, 3]));
        pb.fallback = Some(Fallback::Relay(pool(&[7, 8])));
        let order = |sni| match pb.select(sni, peer) {
            Some(Route::Relay(targets)) => targets
                .iter()
                .map(|t| t.ip().octets()[3])
                .collect::<Vec<_>>(),
            other => panic!("expected a relay, got {other:?}"),
        };
        assert_eq!(order(Some("a.example.com")), vec![1, 2, 3]);
        assert_eq!(order(Some("a.example.com")), vec![2, 3, 1]);
        assert_eq!(order(Some("a.example.com")), vec![3, 1, 2]);
        assert_eq!(order(Some("a.example.com")), vec![1, 2, 3]);
        assert_eq!(order(None), vec![7, 8]);
        assert_eq!(order(None), vec![8, 7]);
    }

    #[tokio::test]
    async fn register_is_exclusive_and_join_pools_devices() {
        let demux = SniDemux::new();
        let ip = Ipv4Addr::LOCALHOST;
        let port = free_port();
        let name = ["a.example.com".to_string()];
        let one = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 443);
        let two = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 2), 8443);
        let anywhere = Ipv4Addr::new(203, 0, 113, 50);

        demux.join(ip, port, &name, one, None).unwrap();
        demux.join(ip, port, &name, two, None).unwrap();
        assert_eq!(
            demux.register(ip, port, &name, one, None),
            Err(RESULT_HOSTNAME_TAKEN)
        );
        let mut snap = demux.snapshot();
        snap.sort_by_key(|r| r.target);
        assert_eq!(
            snap.iter().map(|r| r.target).collect::<Vec<_>>(),
            vec![one, two]
        );

        demux.join_fallback(ip, port, one).unwrap();
        demux.join_fallback(ip, port, two).unwrap();
        assert_eq!(
            demux.register_fallback(ip, port, one),
            Err(RESULT_HOSTNAME_TAKEN)
        );
        let (ui, _connections) = sink();
        assert_eq!(
            demux.register_local_fallback(ip, port, ui, FallbackSource::Any),
            Err(RESULT_HOSTNAME_TAKEN)
        );

        demux.unregister(ip, port, &name, one);
        demux.unregister_fallback(ip, port, two);
        demux.ports.peek(|p| {
            let pb = &p[&(ip, port)];
            assert_eq!(
                relayed(pb.select(Some("a.example.com"), anywhere)),
                Some(two)
            );
            assert_eq!(relayed(pb.select(None, anywhere)), Some(one));
        });
        demux.unregister(ip, port, &name, two);
        demux.unregister_fallback(ip, port, one);
        demux.ports.peek(|p| assert!(p.is_empty()));
        demux.listeners.peek(|l| assert!(l.is_empty()));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn relay_skips_a_refusing_backend() {
        let refused = {
            let closed = non_ephemeral_listener(Ipv4Addr::new(127, 0, 0, 2));
            let SocketAddr::V4(addr) = closed.local_addr().unwrap() else {
                unreachable!()
            };
            addr
        };
        let backend = tokio::net::TcpListener::bind((Ipv4Addr::new(127, 0, 0, 3), 0))
            .await
            .unwrap();
        let SocketAddr::V4(live) = backend.local_addr().unwrap() else {
            unreachable!()
        };
        let loopback: LocalPrefix = Arc::new(|_| Box::pin(async { Some(8) }));
        let demux = SniDemux::with_on_change(|_, _| {}, Some(loopback));
        let port = free_port();
        let name = ["probe.example.com".to_string()];
        demux
            .join(Ipv4Addr::LOCALHOST, port, &name, refused, None)
            .unwrap();
        demux
            .join(Ipv4Addr::LOCALHOST, port, &name, live, None)
            .unwrap();

        let hello = real_client_hello("probe.example.com");
        for _ in 0..2 {
            timeout(Duration::from_secs(5), async {
                let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
                    .await
                    .unwrap();
                client.write_all(&hello).await.unwrap();
                let (mut upstream, _) = backend.accept().await.unwrap();
                let mut received = vec![0; hello.len()];
                upstream.read_exact(&mut received).await.unwrap();
                assert_eq!(received, hello);
                upstream.write_all(b"reply").await.unwrap();
                let mut reply = [0; 5];
                client.read_exact(&mut reply).await.unwrap();
                assert_eq!(&reply, b"reply");
            })
            .await
            .expect("relay did not reach the live backend");
        }
    }

    #[tokio::test]
    async fn snapshot_reports_live_routes_with_remaining() {
        let demux = SniDemux::new();
        let ip = Ipv4Addr::LOCALHOST;
        let (port, fallback_port) = (free_port(), free_port());
        let t1 = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 443);
        let t2 = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 2), 443);
        demux
            .register(ip, port, &["a.example.com".to_string()], t1, Some(3600))
            .unwrap();
        demux
            .register(ip, port, &["b.example.com".to_string()], t2, None)
            .unwrap();
        demux.register_fallback(ip, fallback_port, t1).unwrap();

        let mut snap = demux.snapshot();
        snap.sort_by(|a, b| a.hostname.cmp(&b.hostname));
        assert_eq!(snap.len(), 2);
        assert_eq!(snap[0].hostname, "a.example.com");
        assert_eq!(snap[0].target, t1);
        assert_eq!((snap[0].ext_ip, snap[0].ext_port), (ip, port));
        let remaining = snap[0].remaining_secs.unwrap();
        assert!(remaining > 3590 && remaining <= 3600, "got {remaining}");
        assert_eq!(snap[1].remaining_secs, None);
    }

    #[tokio::test]
    async fn a_device_repoints_its_own_bindings() {
        let demux = SniDemux::new();
        let ip = Ipv4Addr::LOCALHOST;
        let port = free_port();
        let hostname = ["a.example.com".to_string()];
        let mine = |port| SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), port);
        let theirs = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 2), 9443);
        let anywhere = Ipv4Addr::new(203, 0, 113, 50);

        demux
            .register(ip, port, &hostname, mine(8443), None)
            .unwrap();
        demux.register_fallback(ip, port, mine(8443)).unwrap();
        assert_eq!(
            demux.register(ip, port, &hostname, theirs, None),
            Err(RESULT_HOSTNAME_TAKEN)
        );
        assert_eq!(
            demux.register_fallback(ip, port, theirs),
            Err(RESULT_HOSTNAME_TAKEN)
        );
        demux
            .register(ip, port, &hostname, mine(9443), None)
            .unwrap();
        demux.register_fallback(ip, port, mine(9443)).unwrap();
        demux.ports.peek(|p| {
            let pb = p.get(&(ip, port)).unwrap();
            assert_eq!(
                relayed(pb.select(Some("a.example.com"), anywhere)),
                Some(mine(9443))
            );
            assert_eq!(relayed(pb.select(None, anywhere)), Some(mine(9443)));
        });
    }

    #[tokio::test]
    async fn registering_no_hostnames_starts_no_listener() {
        let demux = SniDemux::new();
        let target = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 443);
        demux
            .register(Ipv4Addr::LOCALHOST, 0, &[], target, None)
            .unwrap();
        assert!(demux.ports.peek(|p| p.is_empty()));
        assert!(demux.listeners.peek(|l| l.is_empty()));
    }

    #[tokio::test]
    async fn rekey_failure_does_not_create_an_empty_listener() {
        let blocker = Arc::new(SyncMutex::new(Some(non_ephemeral_listener(
            Ipv4Addr::LOCALHOST,
        ))));
        let port = blocker.peek(|listener| listener.as_ref().unwrap().local_addr().unwrap().port());
        let release_blocker = blocker.clone();
        let demux = SniDemux::with_on_change(
            move |_, active| {
                if !active {
                    release_blocker.mutate(Option::take);
                }
            },
            None,
        );
        let target = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 443);
        for old_ip in [Ipv4Addr::new(127, 0, 0, 2), Ipv4Addr::new(127, 0, 0, 3)] {
            demux
                .register(
                    old_ip,
                    port,
                    &[format!("{old_ip}.example.com")],
                    target,
                    None,
                )
                .unwrap();
        }

        demux.rekey_ipv4(Ipv4Addr::LOCALHOST);

        demux.ports.peek(|ports| assert!(ports.is_empty()));
        demux
            .listeners
            .peek(|listeners| assert!(listeners.is_empty()));
    }

    #[tokio::test]
    async fn rekey_moves_bindings_and_never_fires_teardown() {
        let events = Arc::new(SyncMutex::new(Vec::<(u16, bool)>::new()));
        let recorded = events.clone();
        let demux = SniDemux::with_on_change(
            move |port, active| recorded.mutate(|e| e.push((port, active))),
            None,
        );
        let old_ip = Ipv4Addr::new(203, 0, 113, 1);
        let new_ip = Ipv4Addr::new(203, 0, 113, 2);
        let t1 = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 443);
        let t2 = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 2), 443);

        demux
            .register(
                old_ip,
                44313,
                &["a.example.com".to_string()],
                t1,
                Some(3600),
            )
            .unwrap();
        demux.register_fallback(old_ip, 44313, t1).unwrap();
        demux
            .register(new_ip, 44313, &["a.example.com".to_string()], t2, None)
            .unwrap();
        demux
            .register(new_ip, 44313, &["c.example.com".to_string()], t2, None)
            .unwrap();

        demux.rekey_ipv4(new_ip);

        demux.ports.peek(|p| {
            assert!(p.get(&(old_ip, 44313)).is_none(), "old key drained");
            let pb = p.get(&(new_ip, 44313)).unwrap();
            assert_eq!(
                pb.hostnames["a.example.com"]
                    .targets()
                    .map(|(t, _)| t)
                    .collect::<Vec<_>>(),
                vec![t2],
                "existing pool at the new key wins the collision"
            );
            assert!(pb.hostnames["c.example.com"].holds(t2));
            assert!(
                matches!(&pb.fallback, Some(Fallback::Relay(pool)) if pool.holds(t1)),
                "moved fallback fills the empty slot"
            );
        });
        demux.listeners.peek(|l| {
            assert!(l.contains_key(&(new_ip, 44313)) && !l.contains_key(&(old_ip, 44313)))
        });
        assert!(
            events.peek(|e| e.iter().all(|&(_, active)| active)),
            "rekey must never fire on_change(port, false)"
        );

        let before = events.peek(|e| e.len());
        demux.rekey_ipv4(new_ip);
        assert_eq!(events.peek(|e| e.len()), before);
    }

    #[tokio::test(start_paused = true)]
    async fn a_single_backend_is_not_subject_to_the_failover_deadline() {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let (client, accepted) = tokio::join!(
            TcpStream::connect(listener.local_addr().unwrap()),
            listener.accept(),
        );
        let _client = client.unwrap();
        let (conn, _) = accepted.unwrap();
        let peer = "127.0.0.1:5000".parse().unwrap();
        let target = "127.0.0.2:443".parse().unwrap();
        let resolver: LocalPrefix = Arc::new(|_| Box::pin(std::future::pending()));

        assert!(
            timeout(
                BACKEND_CONNECT_TIMEOUT * 2,
                relay(conn, &[], peer, &[target], &Some(resolver)),
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn self_hairpin_needs_no_subnet_resolver() {
        let target = Ipv4Addr::new(10, 59, 0, 2);
        assert!(is_hairpin(&None, target, target).await);
        assert!(!is_hairpin(&None, Ipv4Addr::new(10, 59, 0, 3), target).await);
        let unknown: LocalPrefix = Arc::new(|_| Box::pin(async { None }));
        assert!(is_hairpin(&Some(unknown), target, target).await);
    }

    #[tokio::test]
    async fn self_hairpin_relays_hostname_and_fallback_traffic() {
        for named in [true, false] {
            let backend = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .unwrap();
            let SocketAddr::V4(target) = backend.local_addr().unwrap() else {
                unreachable!();
            };
            let port = free_port();
            let demux = SniDemux::new();
            if named {
                demux
                    .register(
                        Ipv4Addr::LOCALHOST,
                        port,
                        &["probe.example.com".into()],
                        target,
                        None,
                    )
                    .unwrap();
            } else {
                demux
                    .register_fallback(Ipv4Addr::LOCALHOST, port, target)
                    .unwrap();
            }
            timeout(Duration::from_secs(3), async {
                let hello = real_client_hello("probe.example.com");
                let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
                    .await
                    .unwrap();
                client.write_all(&hello).await.unwrap();
                let (mut upstream, _) = backend.accept().await.unwrap();
                let mut received = vec![0; hello.len()];
                upstream.read_exact(&mut received).await.unwrap();
                assert_eq!(received, hello);
                upstream.write_all(b"reply").await.unwrap();
                let mut reply = [0; 5];
                client.read_exact(&mut reply).await.unwrap();
                assert_eq!(&reply, b"reply");
                client.shutdown().await.unwrap();
                upstream.shutdown().await.unwrap();
            })
            .await
            .expect("self-hairpin relay timed out");
        }
    }

    #[tokio::test]
    async fn hairpin_is_scoped_to_the_targets_own_subnet() {
        let lan = Ipv4Net::new(Ipv4Addr::new(192, 168, 1, 0), 24).unwrap();
        let resolver: LocalPrefix = Arc::new(move |ip: Ipv4Addr| {
            Box::pin(async move { lan.contains(&ip).then_some(lan.prefix_len()) })
                as BoxFuture<'static, Option<u8>>
        });
        let host = Some(resolver);
        let target = Ipv4Addr::new(192, 168, 1, 10);

        assert!(is_hairpin(&host, Ipv4Addr::new(192, 168, 1, 50), target).await);
        assert!(!is_hairpin(&host, Ipv4Addr::new(192, 168, 9, 50), target).await);
        assert!(!is_hairpin(&host, Ipv4Addr::new(203, 0, 113, 50), target).await);
        assert!(
            !is_hairpin(
                &host,
                Ipv4Addr::new(10, 0, 0, 5),
                Ipv4Addr::new(10, 0, 0, 9)
            )
            .await
        );
        assert!(!is_hairpin(&None, Ipv4Addr::new(192, 168, 1, 50), target).await);
    }
}
