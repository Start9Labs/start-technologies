use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::time::Duration;

use axum::extract::ws;
use clap::Parser;
use imbl::OrdMap;
use imbl_value::InternedString;
use ipnet::Ipv4Net;
use itertools::Itertools;
use patch_db::Dump;
use patch_db::json_ptr::{JsonPointer, ROOT};
use rpc_toolkit::yajrc::RpcError;
use rpc_toolkit::{Context, HandlerArgs, HandlerExt, ParentHandler, from_fn_async};
use serde::{Deserialize, Serialize};
use tracing::instrument;

use crate::GatewayId;
use crate::auth::AuthKeys;
use crate::context::CliContext;
use crate::db::model::public::NetworkInterfaceInfo;
use crate::db::subscribe_start;
pub use crate::db::{
    ApplyWithPathParams as ApplyParams, DumpParams, ProjectionParams, SubscribeParams,
    SubscribeRes, SubscribeStartResult,
};
use crate::net::dns_update::rfc2136::InjectedRecord;
use crate::net::transport::Transport;
use crate::prelude::*;
use crate::rpc_continuations::{Guid, RpcContinuation, WebSocketPolicy};
use crate::tunnel::context::TunnelContext;
use crate::tunnel::forward::address::{ForwardAddress, PinholeAddress};
use crate::tunnel::migrations;
use crate::tunnel::web::WebserverInfo;
use crate::tunnel::wg::{WgServer, WgSubnetConfig};
use crate::util::serde::{HandlerExtSerde, apply_expr};

#[derive(Default, Deserialize, Serialize, HasModel, VisitFields)]
#[serde(rename_all = "camelCase")]
#[model = "Model<Self>"]
pub struct TunnelDatabase {
    #[serde(default)]
    pub server_identity_key: crate::sign::instance::StoredIdentityKey,
    #[serde(default)]
    #[visit(ts(skip))]
    pub migrations: BTreeSet<InternedString>,
    pub webserver: WebserverInfo,
    pub password: Option<String>,
    /// Same key as the StartOS private db, so a 1.1.x db upgrades by serde
    /// default (empty — everyone signs in again) with no migration.
    #[serde(default)]
    pub session_pubkeys: AuthKeys,
    pub gateways: OrdMap<GatewayId, NetworkInterfaceInfo>,
    pub wg: WgServer,
    pub port_forwards: PortForwards,
    /// IPv6 GUA firewall pinholes: inbound to a client's own global address is
    /// accepted (no NAT — the GUA is directly routable), keyed by the exposed
    /// `[GUA]:port`. The v4 analogue is a `PortForward::Dnat`.
    #[serde(default)]
    pub pinholes6: Pinholes6,
    #[serde(default)]
    pub http_redirects: HttpRedirects,
}

rpc_toolkit::reflect_ts!(TunnelDatabase);
rpc_toolkit::ts_export!(TunnelDatabase, namespaces = ["tunnel"]);

impl TunnelDatabase {
    pub fn init() -> Self {
        let mut db = Self {
            migrations: migrations::MIGRATIONS
                .iter()
                .map(|m| m.name().into())
                .collect(),
            ..Default::default()
        };
        db.wg.subnets.0.insert(
            Ipv4Net::new_assert([10, 59, rand::random(), 1].into(), 24),
            WgSubnetConfig {
                name: "Default Subnet".into(),
                ..Default::default()
            },
        );
        db
    }
}

impl Model<TunnelDatabase> {
    /// Prune forwards whose target is no longer a known client. Returns the
    /// surviving sources, the dropped SNI routes, and the dropped SNI fallbacks,
    /// which the caller must unregister from the in-memory demux dataplane.
    pub fn gc_forwards(&mut self) -> Result<GcForwards, Error> {
        let mut keep_sources = BTreeSet::new();
        let mut dropped_sni: Vec<(SocketAddrV4, String, SocketAddrV4)> = Vec::new();
        let mut dropped_fallbacks: Vec<(SocketAddrV4, SocketAddrV4)> = Vec::new();
        let mut keep_targets = BTreeSet::new();
        for (_, cfg) in self.as_wg().as_subnets().as_entries()? {
            keep_targets.extend(cfg.as_clients().keys()?);
        }
        self.as_port_forwards_mut().mutate(|pf| {
            Ok(pf.0.retain(|k, v| {
                let keep = match v {
                    PortForward::Dnat { target, .. } => keep_targets.contains(target.ip()),
                    PortForward::Sni { routes, fallback } => {
                        routes.retain(|host, pool| {
                            dropped_sni.extend(
                                pool.remove_absent(&keep_targets)
                                    .map(|target| (k.address, host.clone(), target)),
                            );
                            !pool.is_empty()
                        });
                        dropped_fallbacks.extend(
                            fallback
                                .remove_absent(&keep_targets)
                                .map(|target| (k.address, target)),
                        );
                        !routes.is_empty() || !fallback.is_empty()
                    }
                };
                if keep {
                    keep_sources.insert(k.clone());
                }
                keep
            }))
        })?;
        Ok(GcForwards {
            keep_sources,
            dropped_sni,
            dropped_fallbacks,
        })
    }
}

/// The result of [`Model::<TunnelDatabase>::gc_forwards`]: surviving sources plus
/// the dataplane demux entries (SNI routes and hostname-less fallbacks) whose
/// target is no longer a known client and so must be unregistered.
pub struct GcForwards {
    pub keep_sources: BTreeSet<ForwardAddress>,
    pub dropped_sni: Vec<(SocketAddrV4, String, SocketAddrV4)>,
    pub dropped_fallbacks: Vec<(SocketAddrV4, SocketAddrV4)>,
}

/// One external-port forward: an nftables DNAT or an SNI-demultiplexed shared
/// port. Mutually exclusive for a given external address.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, VisitVariants)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PortForward {
    Dnat {
        target: SocketAddrV4,
        label: Option<String>,
        #[serde(default = "default_true")]
        enabled: bool,
        /// Contiguous ports forwarded (a PCP PORT_SET range); `1` for single-port.
        #[serde(default = "default_one")]
        count: u16,
        /// Gateway-created (PCP/UPnP) vs user-added. Drives the UI Manual/Automatic split.
        #[serde(default)]
        auto: bool,
    },
    Sni {
        /// hostname (lowercase; may be `*.suffix`) -> its backends.
        routes: BTreeMap<String, SniPool>,
        /// Backends for traffic whose SNI matches no `routes` entry, carries no
        /// SNI, or is not TLS. Empty closes the port to that traffic.
        #[serde(default)]
        fallback: SniPool,
    },
}

rpc_toolkit::reflect_ts!(PortForward);

/// The backends sharing one SNI route, keyed by device tunnel IP: at most one
/// per device. New connections rotate across the enabled backends and skip
/// any that fail to connect.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, VisitFields)]
pub struct SniPool(pub BTreeMap<Ipv4Addr, SniBackend>);

rpc_toolkit::reflect_ts!(SniPool);

impl SniPool {
    pub fn single(target: SocketAddrV4, label: Option<String>, enabled: bool, auto: bool) -> Self {
        Self(BTreeMap::from([(
            *target.ip(),
            SniBackend {
                port: target.port(),
                label,
                enabled,
                auto,
            },
        )]))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, device: &Ipv4Addr) -> Option<&SniBackend> {
        self.0.get(device)
    }

    pub fn backends(&self) -> impl Iterator<Item = (SocketAddrV4, &SniBackend)> {
        self.0
            .iter()
            .map(|(ip, backend)| (SocketAddrV4::new(*ip, backend.port), backend))
    }

    pub fn targets(&self) -> impl Iterator<Item = SocketAddrV4> + '_ {
        self.backends().map(|(target, _)| target)
    }

    pub fn enabled_targets(&self) -> impl Iterator<Item = SocketAddrV4> + '_ {
        self.backends()
            .filter(|(_, backend)| backend.enabled)
            .map(|(target, _)| target)
    }

    /// Automatic joins require every member, including disabled ones, to share a subnet.
    pub(super) fn admits_automatic(&self, device: Ipv4Addr, subnets: &[Ipv4Net]) -> bool {
        let subnet = subnets.iter().find(|net| net.contains(&device));
        self.0
            .keys()
            .all(|ip| subnet.is_some_and(|net| net.contains(ip)))
    }

    /// Rekeying cannot authorize new cross-subnet sharing for an automatic backend.
    pub(super) fn admits_rekey(&self, incoming: &Self, subnets: &[Ipv4Net]) -> bool {
        let admits = |held: &Self, moved: &Self| {
            moved
                .0
                .iter()
                .filter(|(_, backend)| backend.auto)
                .all(|(&device, _)| held.admits_automatic(device, subnets))
        };
        admits(self, incoming) && admits(incoming, self)
    }

    fn remove_absent<'a>(
        &'a mut self,
        devices: &'a BTreeSet<Ipv4Addr>,
    ) -> impl Iterator<Item = SocketAddrV4> + 'a {
        self.0
            .extract_if(.., |ip, _| !devices.contains(ip))
            .map(|(ip, backend)| SocketAddrV4::new(ip, backend.port))
    }

    /// Removes the backend at exactly `target`, returning whether it was held.
    pub fn remove_target(&mut self, target: SocketAddrV4) -> bool {
        if self
            .0
            .get(target.ip())
            .is_some_and(|backend| backend.port == target.port())
        {
            self.0.remove(target.ip());
            true
        } else {
            false
        }
    }
}

/// One backend of an [`SniPool`]; its device IP is the pool key.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct SniBackend {
    pub port: u16,
    pub label: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Gateway-created vs user-added. Drives the UI Manual/Automatic split.
    #[serde(default)]
    pub auto: bool,
}

rpc_toolkit::reflect_ts!(SniBackend);

fn default_true() -> bool {
    true
}

fn default_one() -> u16 {
    1
}

/// A DNS record served by the tunnel (injected via RFC 2136 or added manually).
/// `value` is the rdata as text: an IP for A/AAAA, a name for CNAME, etc.
#[derive(Clone, Debug, Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct DnsRecordEntry {
    pub name: String,
    #[serde(rename = "type")]
    pub rtype: String,
    pub value: String,
    pub ttl: u32,
    /// The device IP that injected this, or `null` for a manual record.
    #[serde(default)]
    pub source: Option<String>,
}

rpc_toolkit::reflect_ts!(DnsRecordEntry);
rpc_toolkit::ts_export!(DnsRecordEntry, namespaces = ["tunnel"]);

impl From<&InjectedRecord> for DnsRecordEntry {
    fn from(record: &InjectedRecord) -> Self {
        let (name, rtype, value, ttl, source) = record.to_parts();
        Self {
            name,
            rtype,
            value,
            ttl,
            source: source.map(|s| s.to_string()),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, VisitFields)]
pub struct DnsRecords(pub Vec<DnsRecordEntry>);

rpc_toolkit::reflect_ts!(DnsRecords);

impl PortForward {
    pub(super) fn sni_pools(&self) -> impl Iterator<Item = (Option<&str>, &SniPool)> {
        match self {
            Self::Sni { routes, fallback } => Some((routes, fallback)),
            Self::Dnat { .. } => None,
        }
        .into_iter()
        .flat_map(|(routes, fallback)| {
            routes
                .iter()
                .map(|(host, pool)| (Some(host.as_str()), pool))
                .chain([(None, fallback)])
        })
    }

    pub fn transport(&self, key: ForwardAddress) -> Transport {
        match self {
            Self::Dnat { .. } => key.transport,
            Self::Sni { .. } => Transport::tcp(),
        }
    }

    /// Number of contiguous external ports this forward occupies: a DNAT spans
    /// its `count`; an SNI-demuxed forward holds the single shared port.
    pub fn port_span(&self) -> u16 {
        match self {
            PortForward::Dnat { count, .. } => (*count).max(1),
            PortForward::Sni { .. } => 1,
        }
    }
}

/// Per-IPv4 HTTP→HTTPS redirect state. The tunnel runs a redirect on port 80 of
/// every public IPv4 by default; this records the addresses where the user has
/// turned it off (absence = on). The redirect also yields to any port-forward
/// occupying port 80 on that IP, so the two never fight over the port.
#[derive(Clone, Debug, Default, Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct HttpRedirects {
    #[serde(default)]
    pub disabled: BTreeSet<Ipv4Addr>,
}

rpc_toolkit::reflect_ts!(HttpRedirects);
rpc_toolkit::ts_export!(HttpRedirects, namespaces = ["tunnel"]);

#[derive(Clone, Debug, Default, Deserialize, Serialize, VisitFields)]
pub struct PortForwards(pub BTreeMap<ForwardAddress, PortForward>);

rpc_toolkit::reflect_ts!(PortForwards);
impl Map for PortForwards {
    type Key = ForwardAddress;
    type Value = PortForward;
    fn key_str(key: &Self::Key) -> Result<impl AsRef<str>, Error> {
        Self::key_string(key)
    }
    fn key_string(key: &Self::Key) -> Result<InternedString, Error> {
        Ok(InternedString::from_display(key))
    }
}

/// One IPv6 GUA firewall entry, keyed by the exposed `[GUA]:external_port`. The
/// destination is always the same GUA. When `internal_port` is `None` (or equals
/// the key's port) it's a pure firewall pinhole — `ct state new accept`, no NAT.
/// When it differs it's a port-only DNAT to `[GUA]:internal_port` (e.g. 80→443),
/// the v6 analogue of a `PortForward::Dnat`.
#[derive(Clone, Debug, Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct Pinhole {
    pub label: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Contiguous ports opened, counting up from the key's port; `1` for single.
    #[serde(default = "default_one")]
    pub count: u16,
    /// Destination port on the GUA; `None` means "same as the external (key) port"
    /// — a pure pinhole. A different value makes this a port-DNAT.
    #[serde(default)]
    pub internal_port: Option<u16>,
    /// Gateway-created (PCP) vs user-added. Drives the UI Manual/Automatic split.
    #[serde(default)]
    pub auto: bool,
}

rpc_toolkit::reflect_ts!(Pinhole);

impl Pinhole {
    /// The destination port on the GUA: `internal_port` if remapped, else the
    /// external (key) port. `external` is `key.port()`.
    pub fn internal_port(&self, external: u16) -> u16 {
        self.internal_port.unwrap_or(external)
    }
    /// Whether this entry does port translation (DNAT) rather than a pure pinhole.
    pub fn is_dnat(&self, external: u16) -> bool {
        self.internal_port(external) != external
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, VisitFields)]
pub struct Pinholes6(pub BTreeMap<PinholeAddress, Pinhole>);

rpc_toolkit::reflect_ts!(Pinholes6);
impl Map for Pinholes6 {
    type Key = PinholeAddress;
    type Value = Pinhole;
    fn key_str(key: &Self::Key) -> Result<impl AsRef<str>, Error> {
        Self::key_string(key)
    }
    fn key_string(key: &Self::Key) -> Result<InternedString, Error> {
        Ok(InternedString::from_display(key))
    }
}
impl Pinholes6 {
    pub fn split_auto_transports(&mut self) -> Vec<(PinholeAddress, Pinhole)> {
        let legacy: Vec<_> = self
            .0
            .iter()
            .filter(|(key, entry)| key.transport == Transport::default() && entry.auto)
            .map(|(key, entry)| (key.clone(), entry.clone()))
            .collect();
        for (key, entry) in &legacy {
            self.0.remove(key);
            for protocol in key.transport.protocols() {
                self.0.insert(
                    PinholeAddress::new(key.address, (*protocol).into()),
                    entry.clone(),
                );
            }
        }
        legacy
    }

    pub fn overlapping(
        &self,
        key: impl Into<PinholeAddress>,
        count: u16,
    ) -> Option<PinholeAddress> {
        let key = key.into();
        self.0
            .iter()
            .find(|(other, entry)| {
                **other != key
                    && other.ip() == key.ip()
                    && other.transport.overlaps(&key.transport)
                    && other.port() <= key.port().saturating_add(count.saturating_sub(1))
                    && key.port()
                        <= other
                            .port()
                            .saturating_add(entry.count.max(1).saturating_sub(1))
            })
            .map(|(key, _)| key.clone())
    }
}
impl PortForwards {
    /// Socket-only operations select both transport rows unless an exact entry exists.
    pub fn operation_keys(&self, source: ForwardAddress) -> Vec<ForwardAddress> {
        if self.0.contains_key(&source) || source.transport != Transport::default() {
            return vec![source];
        }
        let keys: Vec<_> = self
            .0
            .keys()
            .filter(|key| key.address == source.address)
            .cloned()
            .collect();
        if keys.is_empty() { vec![source] } else { keys }
    }

    pub fn split_auto_transports(&mut self) -> Vec<(ForwardAddress, PortForward)> {
        let legacy: Vec<_> = self
            .0
            .iter()
            .filter(|(key, entry)| {
                key.transport == Transport::default()
                    && matches!(entry, PortForward::Dnat { auto: true, .. })
            })
            .map(|(key, entry)| (key.clone(), entry.clone()))
            .collect();
        for (key, entry) in &legacy {
            self.0.remove(key);
            for protocol in key.transport.protocols() {
                self.0.insert(
                    ForwardAddress::new(key.address, (*protocol).into()),
                    entry.clone(),
                );
            }
        }
        legacy
    }

    pub fn overlapping(
        &self,
        key: impl Into<ForwardAddress>,
        count: u16,
    ) -> Option<ForwardAddress> {
        let key = key.into();
        self.0
            .iter()
            .find(|(other, entry)| {
                **other != key
                    && other.ip() == key.ip()
                    && entry.transport((**other).clone()).overlaps(&key.transport)
                    && other.port() <= key.port().saturating_add(count.saturating_sub(1))
                    && key.port()
                        <= other
                            .port()
                            .saturating_add(entry.port_span().saturating_sub(1))
            })
            .map(|(key, _)| key.clone())
    }
    pub fn occupied(&self, address: impl Into<ForwardAddress>) -> bool {
        let address = address.into();
        self.0.iter().any(|(key, entry)| {
            key.ip() == address.ip()
                && entry
                    .transport(key.clone())
                    .protocols()
                    .contains(&crate::net::transport::TransportProtocol::Tcp)
                && key.port() <= address.port()
                && address.port()
                    <= key
                        .port()
                        .saturating_add(entry.port_span().saturating_sub(1))
        })
    }
}

pub fn db_api<C: Context>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "dump",
            from_fn_async(cli_dump)
                .no_ts()
                .with_display_serializable()
                .with_about("about.filter-query-db-display-tables-records"),
        )
        .subcommand(
            "dump",
            from_fn_async(dump)
                .with_metadata("admin", Value::Bool(true))
                .no_cli(),
        )
        .subcommand(
            "subscribe",
            from_fn_async(subscribe)
                .with_metadata("get_signer", Value::Bool(true))
                .no_cli(),
        )
        .subcommand(
            "apply",
            from_fn_async(cli_apply)
                .no_ts()
                .no_display()
                .with_about("about.update-db-record"),
        )
        .subcommand(
            "apply",
            from_fn_async(apply)
                .with_metadata("admin", Value::Bool(true))
                .no_cli(),
        )
}

#[derive(Deserialize, Serialize, Parser)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct CliDumpParams {
    #[arg(long = "pointer", short = 'p', help = "help.arg.json-pointer")]
    pointer: Option<JsonPointer>,
    #[command(flatten)]
    #[serde(flatten)]
    projection: ProjectionParams,
    #[arg(help = "help.arg.database-path")]
    path: Option<PathBuf>,
}

#[instrument(skip_all)]
async fn cli_dump(
    HandlerArgs {
        context,
        parent_method,
        method,
        params:
            CliDumpParams {
                pointer,
                projection,
                path,
            },
        ..
    }: HandlerArgs<CliContext, CliDumpParams>,
) -> Result<Dump, RpcError> {
    let dump = if let Some(path) = path {
        PatchDb::open(path)
            .await?
            .dump_projected(
                &pointer.as_ref().map_or(ROOT, |p| p.borrowed()),
                &projection.into(),
            )
            .await
    } else {
        let method = parent_method.into_iter().chain(method).join(".");
        from_value::<Dump>(
            context
                .call_remote::<TunnelContext>(
                    &method,
                    to_value(&DumpParams {
                        pointer,
                        projection,
                    })?,
                )
                .await?,
        )?
    };

    Ok(dump)
}

pub async fn dump(
    ctx: TunnelContext,
    DumpParams {
        pointer,
        projection,
    }: DumpParams,
) -> Result<Dump, Error> {
    Ok(ctx
        .db
        .dump_projected(
            &pointer.as_ref().map_or(ROOT, |p| p.borrowed()),
            &projection.into(),
        )
        .await)
}

#[derive(Deserialize, Serialize, Parser)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct CliApplyParams {
    #[arg(help = "help.arg.db-apply-expr")]
    expr: String,
    #[arg(help = "help.arg.database-path")]
    path: Option<PathBuf>,
}

#[instrument(skip_all)]
async fn cli_apply(
    HandlerArgs {
        context,
        parent_method,
        method,
        params: CliApplyParams { expr, path },
        ..
    }: HandlerArgs<CliContext, CliApplyParams>,
) -> Result<(), RpcError> {
    if let Some(path) = path {
        PatchDb::open(path)
            .await?
            .apply_function(|db| {
                let res = apply_expr(
                    serde_json::to_value(patch_db::Value::from(db))
                        .with_kind(ErrorKind::Deserialization)?
                        .into(),
                    &expr,
                )?;

                Ok::<_, Error>((
                    to_value(
                        &serde_json::from_value::<TunnelDatabase>(res.clone().into()).with_ctx(
                            |_| {
                                (
                                    crate::ErrorKind::Deserialization,
                                    "result does not match database model",
                                )
                            },
                        )?,
                    )?,
                    (),
                ))
            })
            .await
            .result?;
    } else {
        let method = parent_method.into_iter().chain(method).join(".");
        context
            .call_remote::<TunnelContext>(&method, imbl_value::json!({ "expr": expr }))
            .await?;
    }

    Ok(())
}

pub async fn apply(
    ctx: TunnelContext,
    ApplyParams {
        expression: crate::db::ApplyParams { expr },
        ..
    }: ApplyParams,
) -> Result<(), Error> {
    ctx.db
        .mutate(|db| {
            let res = apply_expr(
                serde_json::to_value(patch_db::Value::from(db.clone()))
                    .with_kind(ErrorKind::Deserialization)?
                    .into(),
                &expr,
            )?;

            db.ser(
                &serde_json::from_value::<TunnelDatabase>(res.clone().into()).with_ctx(|_| {
                    (
                        crate::ErrorKind::Deserialization,
                        "result does not match database model",
                    )
                })?,
            )
        })
        .await
        .result
}

pub async fn subscribe(
    HandlerArgs {
        context: ctx,
        params:
            SubscribeParams {
                pointer,
                since,
                projection,
                signer,
            },
        rpc_stream,
        ..
    }: HandlerArgs<TunnelContext, SubscribeParams, rpc_toolkit::Empty, patch_db::Revision>,
) -> Result<SubscribeStartResult, Error> {
    let pointer = pointer.unwrap_or_else(|| ROOT.to_owned());
    if let Some(stream) = rpc_stream {
        let (start, sub) =
            subscribe_start(&ctx.db, pointer, projection.into(), since.as_ref()).await;
        crate::auth::continuation_subscription(&ctx, signer)
            .await?
            .forward_stream(
                stream,
                futures::stream::unfold(sub, |mut sub| async move {
                    sub.recv().await.map(|revision| (Ok(revision), sub))
                }),
            );
        return Ok(SubscribeStartResult::Stream(start));
    }
    let (dump, mut sub) = ctx
        .db
        .dump_and_sub_projected(pointer, projection.into())
        .await;
    let guid = Guid::new();
    ctx.rpc_continuations
        .add(
            guid.clone(),
            RpcContinuation::ws_authed(
                crate::auth::continuation_subscription(&ctx, signer).await?,
                WebSocketPolicy::Authenticated,
                |mut ws| async move {
                    if let Err(e) = async {
                        loop {
                            tokio::select! {
                                rev = sub.recv() => {
                                    if let Some(rev) = rev {
                                        ws.send(ws::Message::Text(
                                            serde_json::to_string(&rev)
                                                .with_kind(ErrorKind::Serialization)?
                                                .into(),
                                        ))
                                        .await
                                        .with_kind(ErrorKind::Network)?;
                                    } else {
                                        return ws.normal_close("complete").await;
                                    }
                                }
                                msg = ws.recv() => {
                                    if msg.transpose().with_kind(ErrorKind::Network)?.is_none() {
                                        return Ok(())
                                    }
                                }
                            }
                        }
                    }
                    .await
                    {
                        if !crate::util::net::is_ws_reset_without_close(&e) {
                            tracing::error!("Error in db websocket: {e}");
                            tracing::debug!("{e:?}");
                        }
                    }
                },
                Duration::from_secs(30),
            ),
        )
        .await;

    Ok(SubscribeStartResult::Continuation(SubscribeRes {
        dump,
        guid,
    }))
}

#[cfg(test)]
fn backend(port: u16, auto: bool) -> SniBackend {
    SniBackend {
        port,
        label: None,
        enabled: true,
        auto,
    }
}

#[test]
fn sni_and_dnat_persistence_round_trip() {
    use crate::tunnel::migrations::{PortForwardKind, TunnelMigration};

    let device: Ipv4Addr = "10.59.0.2".parse().unwrap();
    let mut routes = BTreeMap::new();
    routes.insert(
        "id.example.com".to_string(),
        SniPool(BTreeMap::from([(device, backend(443, true))])),
    );
    let sni = PortForward::Sni {
        routes,
        fallback: SniPool::default(),
    };

    let sni_json = serde_json::to_value(&sni).unwrap();
    assert_eq!(sni_json["kind"], serde_json::json!("sni"));
    assert_eq!(
        sni_json["routes"]["id.example.com"]["10.59.0.2"]["port"],
        serde_json::json!(443)
    );
    let sni_back: PortForward = serde_json::from_value(sni_json).unwrap();
    assert_eq!(sni_back, sni);

    let dnat = PortForward::Dnat {
        target: "10.59.0.2:443".parse().unwrap(),
        label: None,
        enabled: true,
        count: 1,
        auto: false,
    };
    let dnat_json = serde_json::to_value(&dnat).unwrap();
    assert_eq!(dnat_json["kind"], serde_json::json!("dnat"));
    let dnat_back: PortForward = serde_json::from_value(dnat_json).unwrap();
    assert!(matches!(dnat_back, PortForward::Dnat { count: 1, .. }));

    // Legacy entry with no `kind` field, run through the m_01 migration.
    let mut legacy: imbl_value::Value = imbl_value::json!({
        "portForwards": {
            "1.2.3.4:443": {
                "target": "10.59.0.2:443",
                "label": null,
                "enabled": true,
                "count": 1
            }
        }
    });
    PortForwardKind.action(&mut legacy).unwrap();
    let migrated_entry = legacy["portForwards"]["1.2.3.4:443"].clone();
    let migrated: PortForward =
        serde_json::from_value(serde_json::to_value(&migrated_entry).unwrap()).unwrap();
    assert!(
        matches!(migrated, PortForward::Dnat { count: 1, .. }),
        "migrated legacy entry should be Dnat, got {migrated:?}"
    );
}

#[test]
fn sni_pool_serde_defaults() {
    let pf: PortForward = serde_json::from_value(serde_json::json!({
        "kind": "sni",
        "routes": {
            "id.example.com": { "10.59.0.2": { "port": 443, "label": null } }
        }
    }))
    .unwrap();
    let PortForward::Sni { routes, fallback } = pf else {
        panic!("expected Sni");
    };
    assert!(fallback.is_empty());
    let backend = &routes["id.example.com"].0[&"10.59.0.2".parse::<Ipv4Addr>().unwrap()];
    assert!(backend.enabled && !backend.auto);
}

#[test]
fn sni_pool_removes_only_the_exact_target() {
    let a: Ipv4Addr = "10.59.0.2".parse().unwrap();
    let b: Ipv4Addr = "10.59.0.3".parse().unwrap();
    let mut pool = SniPool(BTreeMap::from([
        (a, backend(443, true)),
        (b, backend(8443, false)),
    ]));
    assert_eq!(
        pool.targets().collect::<Vec<_>>(),
        vec![SocketAddrV4::new(a, 443), SocketAddrV4::new(b, 8443)]
    );
    assert!(!pool.remove_target(SocketAddrV4::new(a, 8443)));
    assert!(pool.remove_target(SocketAddrV4::new(a, 443)));
    pool.0.get_mut(&b).unwrap().enabled = false;
    assert_eq!(pool.enabled_targets().count(), 0);
    assert_eq!(pool.0.len(), 1);
}

#[test]
fn socket_only_controls_keep_addressing_both_split_protocol_rows() {
    let address: SocketAddrV4 = "192.0.2.1:5000".parse().unwrap();
    let tcp = ForwardAddress::new(address, Transport::tcp());
    let udp = ForwardAddress::new(address, Transport::udp());
    let entry = PortForward::Dnat {
        target: "10.59.0.2:6000".parse().unwrap(),
        label: None,
        enabled: true,
        count: 1,
        auto: true,
    };
    let mut forwards = PortForwards(BTreeMap::from([
        (tcp.clone(), entry.clone()),
        (udp.clone(), entry.clone()),
    ]));
    assert_eq!(
        forwards.operation_keys(address.into()),
        vec![tcp.clone(), udp.clone()]
    );
    assert_eq!(forwards.operation_keys(tcp.clone()), vec![tcp.clone()]);
    forwards.0.remove(&tcp);
    forwards.0.insert(
        address.into(),
        PortForward::Sni {
            routes: BTreeMap::new(),
            fallback: SniPool(BTreeMap::from([(
                "10.59.0.2".parse().unwrap(),
                backend(6000, true),
            )])),
        },
    );
    assert_eq!(
        forwards.operation_keys(address.into()),
        vec![address.into()]
    );
}

#[test]
fn port_forward_overlap_detection() {
    let dnat = |target: &str, count: u16| PortForward::Dnat {
        target: target.parse().unwrap(),
        label: None,
        enabled: true,
        count,
        auto: false,
    };
    let src = |s: &str| s.parse::<ForwardAddress>().unwrap();

    let mut map = BTreeMap::new();
    // An existing 10-port range 8000..=8009 on WAN IP 1.2.3.4.
    map.insert(src("1.2.3.4:8000"), dnat("10.0.0.2:8000", 10));
    // An SNI forward occupying the single port 443.
    map.insert(
        src("1.2.3.4:443"),
        PortForward::Sni {
            routes: BTreeMap::new(),
            fallback: SniPool::default(),
        },
    );
    let forwards = PortForwards(map);

    // A single port inside the existing range overlaps it.
    assert_eq!(
        forwards.overlapping(src("1.2.3.4:8005"), 1),
        Some(src("1.2.3.4:8000")),
    );
    // A new range straddling the end of the existing range overlaps.
    assert_eq!(
        forwards.overlapping(src("1.2.3.4:8009"), 5),
        Some(src("1.2.3.4:8000")),
    );
    // A range that swallows the single SNI port overlaps it.
    assert_eq!(
        forwards.overlapping(src("1.2.3.4:440"), 8),
        Some(src("1.2.3.4:443")),
    );
    // An adjacent, disjoint range (8010..=8019) does not overlap.
    assert_eq!(forwards.overlapping(src("1.2.3.4:8010"), 10), None);
    // The same span on a different WAN IP does not overlap.
    assert_eq!(forwards.overlapping(src("5.6.7.8:8005"), 1), None);
    // The exact same source key is excluded (collision / re-assert, not overlap).
    assert_eq!(forwards.overlapping(src("1.2.3.4:8000"), 10), None);
}

#[test]
fn port_forward_occupied_gates_http_redirect() {
    let dnat = |target: &str, count: u16| PortForward::Dnat {
        target: target.parse().unwrap(),
        label: None,
        enabled: true,
        count,
        auto: false,
    };
    let src = |s: &str| s.parse::<ForwardAddress>().unwrap();

    let mut map = BTreeMap::new();
    map.insert(src("1.2.3.4:80"), dnat("10.0.0.2:80", 1));
    map.insert(
        src("5.6.7.8:443"),
        PortForward::Sni {
            routes: BTreeMap::new(),
            fallback: SniPool::default(),
        },
    );
    // A range on 9.9.9.9 spanning 78..=82, which swallows port 80.
    map.insert(src("9.9.9.9:78"), dnat("10.0.0.2:78", 5));
    let pf = PortForwards(map);

    // A single-port forward exactly on :80 occupies it.
    assert!(pf.occupied(src("1.2.3.4:80")));
    // A range that covers 80 occupies it.
    assert!(pf.occupied(src("9.9.9.9:80")));
    // An IP whose only forward is on 443 leaves :80 free for the redirect.
    assert!(!pf.occupied(src("5.6.7.8:80")));
    // A :80 forward on one IP does not occupy :80 on a different IP.
    assert!(!pf.occupied(src("2.2.2.2:80")));
    // A neighboring port outside every span is free.
    assert!(!pf.occupied(src("9.9.9.9:90")));
}

#[test]
fn pinhole_persistence_round_trip() {
    let gua = |s: &str| s.parse::<PinholeAddress>().unwrap();
    let ph = Pinhole {
        label: Some("Home Assistant".into()),
        enabled: true,
        count: 1,
        internal_port: None,
        auto: false,
    };
    let json = serde_json::to_value(&ph).unwrap();
    let back: Pinhole = serde_json::from_value(json).unwrap();
    assert_eq!(back.label.as_deref(), Some("Home Assistant"));
    assert!(back.enabled);
    assert_eq!(back.count, 1);
    assert!(!back.auto);
    // No remap → pure pinhole; internal port resolves to the external (key) port.
    assert_eq!(back.internal_port(8443), 8443);
    assert!(!back.is_dnat(8443));

    // A gateway (PCP) entry deserialized from a bare map: defaults fill enabled/count.
    let map: Pinholes6 = serde_json::from_value(serde_json::json!({
        "[2001:db8::1]:8443": { "label": "PCP", "auto": true }
    }))
    .unwrap();
    let e = map.0.get(&gua("[2001:db8::1]:8443")).unwrap();
    assert!(e.enabled);
    assert_eq!(e.count, 1);
    assert!(e.auto);
    assert_eq!(e.internal_port, None);

    // A port-DNAT entry (80 → 443, the v6 HTTP-redirect case).
    let redirect = Pinhole {
        label: Some("HTTP redirect".into()),
        enabled: true,
        count: 1,
        internal_port: Some(443),
        auto: false,
    };
    let back: Pinhole = serde_json::from_value(serde_json::to_value(&redirect).unwrap()).unwrap();
    assert_eq!(back.internal_port(80), 443);
    assert!(back.is_dnat(80));
}

#[test]
fn pinhole_overlap_detection() {
    let gua = |s: &str| s.parse::<PinholeAddress>().unwrap();
    let ph = |count: u16| Pinhole {
        label: None,
        enabled: true,
        count,
        internal_port: None,
        auto: false,
    };
    let mut map = BTreeMap::new();
    map.insert(gua("[2001:db8::1]:8000"), ph(10));
    let holes = Pinholes6(map);
    // Overlaps the 8000..=8009 range.
    assert_eq!(
        holes.overlapping(gua("[2001:db8::1]:8005"), 1),
        Some(gua("[2001:db8::1]:8000"))
    );
    // Adjacent, disjoint (8010) does not overlap.
    assert_eq!(holes.overlapping(gua("[2001:db8::1]:8010"), 1), None);
    // Same span on a different GUA does not overlap.
    assert_eq!(holes.overlapping(gua("[2001:db8::2]:8005"), 1), None);
    // The exact key is excluded (collision / re-assert, not overlap).
    assert_eq!(holes.overlapping(gua("[2001:db8::1]:8000"), 10), None);
}
