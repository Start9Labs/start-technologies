use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{self, Utf8Bytes};
use clap::Parser;
use exver::Version;
use itertools::Itertools;
use patch_db::json_ptr::{JsonPointer, ROOT};
use patch_db::{Catchup, Dump, JsonSubscriber};
use rpc_toolkit::yajrc::RpcError;
use rpc_toolkit::{Context, HandlerArgs, HandlerExt, ParentHandler, from_fn_async};
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;
use tracing::instrument;

use crate::context::CliContext;
use crate::db::subscribe_start_from;
pub use crate::db::{
    ApplyWithPathParams as ApplyParams, DbCursor, DumpParams, ProjectionParams, SubscribeRes,
    SubscribeStart, SubscribeStartResult as SubscribeIndexResult,
};
use crate::prelude::*;
use crate::registry::RegistryDatabase;
use crate::registry::context::RegistryContext;
use crate::registry::device_info::WireCompatibility;
use crate::registry::health::SubscriptionStats;
use crate::registry::mirror::{IndexMirror, IndexView, index_mirror, mirror_key};
use crate::registry::package::index::RequesterParams;
use crate::registry::upstream::WRITES_INDEX;
use crate::rpc_continuations::{Guid, RpcContinuation, WebSocketPolicy};
use crate::util::serde::{HandlerExtSerde, apply_expr};
use crate::util::sync::SyncMutex;

lazy_static::lazy_static! {
    static ref INDEX: JsonPointer = "/index".parse().unwrap();
    static ref OS_INDEX: JsonPointer = "/index/os".parse().unwrap();
}

pub fn db_api<C: Context>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "dump",
            from_fn_async(cli_dump)
                .no_ts()
                .with_display_serializable()
                .with_about("about.filter-query-db"),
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
                .with_metadata("authenticated", Value::Bool(false))
                .with_metadata("get_signer", Value::Bool(true))
                .with_metadata(crate::mcp::MCP, Value::Bool(false))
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
                .with_metadata(WRITES_INDEX, Value::Bool(true))
                .with_metadata("admin", Value::Bool(true))
                .no_cli(),
        )
}

#[derive(Deserialize, Serialize, Parser)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct CliDumpParams {
    #[arg(long = "pointer", short = 'p', help = "help.arg.db-pointer")]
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
                .call_remote::<RegistryContext>(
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
    ctx: RegistryContext,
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

fn subscription_pointer(pointer: Option<JsonPointer>) -> Result<JsonPointer, Error> {
    let pointer = pointer.unwrap_or_else(|| INDEX.clone());
    ensure_code!(
        pointer.starts_with(&*INDEX),
        ErrorKind::InvalidRequest,
        "{}",
        rust_i18n::t!("registry.db.pointer-outside-index")
    );
    Ok(pointer)
}

const SUBSCRIPTION_CAPACITY: NonZeroUsize = NonZeroUsize::new(32).unwrap();

async fn subscription(db: &PatchDb, pointer: JsonPointer) -> (Dump, JsonSubscriber) {
    db.dump_and_sub_json(pointer, SUBSCRIPTION_CAPACITY).await
}

async fn subscription_replay(
    mirror: &IndexMirror,
    pointer: &JsonPointer,
    since: &DbCursor,
) -> Option<(Catchup, JsonSubscriber)> {
    if &since.epoch != mirror.epoch() {
        return None;
    }
    if let Some((id, revisions, sub)) = mirror
        .db
        .replay_and_sub_json(pointer, (&since.epoch, since.id), SUBSCRIPTION_CAPACITY)
        .await
    {
        return Some((Catchup::Replay { id, revisions }, sub));
    }
    let bridge = mirror.resume(since.id, pointer).await?;
    let (id, mut revisions, sub) = mirror
        .db
        .replay_and_sub_json(pointer, (&since.epoch, bridge.id), SUBSCRIPTION_CAPACITY)
        .await?;
    if !bridge.patch.is_empty() {
        revisions.insert(0, bridge);
    }
    Some((Catchup::Replay { id, revisions }, sub))
}

const DUMP_ADMISSION_WAIT: Duration = Duration::from_secs(10);

pub(super) struct DumpAdmission {
    limit: NonZeroUsize,
    permits: Arc<Semaphore>,
    last_refusal: SyncMutex<Option<LastRefusal>>,
}

struct LastRefusal {
    count: u64,
    at: Instant,
}

impl DumpAdmission {
    pub(super) fn new(limit: NonZeroUsize) -> Self {
        Self {
            limit,
            permits: Arc::new(Semaphore::new(limit.get())),
            last_refusal: Default::default(),
        }
    }

    pub(super) fn limit(&self) -> usize {
        self.limit.get()
    }

    pub(super) fn in_flight(&self) -> usize {
        self.limit() - self.permits.available_permits()
    }

    /// Refusal count and age from the same snapshot.
    pub(super) fn refusals(&self) -> (u64, Option<Duration>) {
        self.last_refusal.peek(|last| {
            last.as_ref()
                .map_or((0, None), |last| (last.count, Some(last.at.elapsed())))
        })
    }

    async fn acquire(&self) -> Result<OwnedSemaphorePermit, Error> {
        if let Ok(Ok(permit)) =
            tokio::time::timeout(DUMP_ADMISSION_WAIT, self.permits.clone().acquire_owned()).await
        {
            return Ok(permit);
        }
        self.last_refusal.mutate(|last| {
            *last = Some(LastRefusal {
                count: last.as_ref().map_or(1, |last| last.count + 1),
                at: Instant::now(),
            });
        });
        Err(Error::new(
            eyre!("{}", t!("registry.db.busy")),
            ErrorKind::RateLimited,
        ))
    }
}

/// A permit to send a full dump of the subtree, once one frees within the admission wait.
/// OS dumps are small enough to need none.
async fn admit_dump(
    admission: Option<&DumpAdmission>,
    pointer: &JsonPointer,
) -> Result<Option<OwnedSemaphorePermit>, Error> {
    let Some(admission) = admission.filter(|_| !pointer.starts_with(&*OS_INDEX)) else {
        return Ok(None);
    };
    admission.acquire().await.map(Some)
}

/// The dump's admission permit is returned with it; replays need none.
pub(super) async fn subscription_start(
    mirror: &IndexMirror,
    pointer: JsonPointer,
    since: Option<&DbCursor>,
    admission: Option<&DumpAdmission>,
) -> Result<(SubscribeStart, JsonSubscriber, Option<OwnedSemaphorePermit>), Error> {
    let (catchup, sub, permit) = if let Some(since) = since
        && let Some((catchup, sub)) = subscription_replay(mirror, &pointer, since).await
    {
        (catchup, sub, None)
    } else {
        let permit = admit_dump(admission, &pointer).await?;
        let (dump, sub) = subscription(&mirror.db, pointer).await;
        (Catchup::Dump(dump), sub, permit)
    };
    Ok((
        subscribe_start_from(mirror.epoch().clone(), catchup),
        sub,
        permit,
    ))
}

#[derive(Debug, Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct SubscribeIndexParams {
    pub pointer: Option<JsonPointer>,
    /// Client StartOS version. Omission preserves `sourceVersion` for registry mirrors.
    pub os_version: Option<Version>,
    /// Locale to resolve localized text to; one the index lacks gets the fallback. Omission keeps every translation.
    pub language: Option<InternedString>,
    /// The subscriber's last revision; resumes only within the epoch of the view that reported it.
    pub since: Option<DbCursor>,
    #[serde(flatten)]
    pub requester: RequesterParams,
}

rpc_toolkit::reflect_ts!(SubscribeIndexParams);

async fn visible_mirror(
    ctx: &RegistryContext,
    os_version: Option<Version>,
    language: Option<InternedString>,
    requester: RequesterParams,
) -> Result<Arc<IndexMirror>, Error> {
    let wire = WireCompatibility::for_index_subscription(os_version.as_ref())?;
    let (key, view) = match language.as_deref() {
        None => (
            mirror_key(&ctx.db.peek().await, requester.signer)?,
            IndexView::from(wire),
        ),
        Some(language) => {
            let snapshot = ctx.index_locales.snapshot(ctx.db.sequence().await).await?;
            let db: Model<RegistryDatabase> = snapshot.source.value.clone().into();
            let key = mirror_key(&db, requester.signer)?;
            let view = IndexView::localized(&db, &snapshot.locales, key.as_ref(), wire, language)?;
            (key, view)
        }
    };
    index_mirror(&ctx.index_mirrors, &ctx.db, key, view, &ctx.datadir).await
}

pub async fn subscribe(
    HandlerArgs {
        context,
        params,
        rpc_stream,
        ..
    }: HandlerArgs<
        RegistryContext,
        SubscribeIndexParams,
        rpc_toolkit::Empty,
        patch_db::Revision,
    >,
) -> Result<SubscribeIndexResult, Error> {
    let SubscribeIndexParams {
        pointer,
        os_version,
        language,
        since,
        requester,
    } = params;
    let pointer = subscription_pointer(pointer)?;
    let mirror = visible_mirror(&context, os_version, language, requester).await?;
    let stats = &context.subscription_stats;
    if let Some(stream) = rpc_stream {
        let (start, sub, permit) = subscription_start(
            &mirror,
            pointer,
            since.as_ref(),
            Some(&context.dump_admission),
        )
        .await?;
        if start.value.is_some() {
            stats.dumped();
        } else {
            stats.replayed();
        }
        stream_subscription(stats.clone(), stream, mirror, sub, permit);
        Ok(SubscribeIndexResult::Stream(start))
    } else {
        let _permit = admit_dump(Some(&context.dump_admission), &pointer).await?;
        stats.dumped();
        let (dump, sub) = subscription(&mirror.db, pointer).await;
        let guid = legacy_subscription(&context, mirror, sub).await;
        Ok(SubscribeIndexResult::Continuation(SubscribeRes {
            dump,
            guid,
        }))
    }
}

fn stream_subscription(
    stats: Arc<SubscriptionStats>,
    mut stream: rpc_toolkit::RpcStream<patch_db::Revision>,
    mirror: Arc<IndexMirror>,
    mut sub: JsonSubscriber,
    permit: Option<OwnedSemaphorePermit>,
) {
    tokio::spawn(async move {
        let _open = stats.opened();
        // Canceling revisions leaves a buffered initiating dump subject to admission.
        if let Some(permit) = permit {
            stream.started().await;
            drop(permit);
        }
        let result = async {
            loop {
                let revision = tokio::select! {
                    _ = stream.closed() => return Ok::<_, Error>(()),
                    result = mirror.closed() => return result,
                    revision = sub.recv() => revision?,
                };
                let Some(revision) = revision else {
                    return Ok(());
                };
                stream
                    .send(
                        serde_json::from_slice::<patch_db::Revision>(&revision)
                            .with_kind(ErrorKind::Deserialization)?,
                    )
                    .await?;
            }
        }
        .await;
        let _ = stream.close(result);
    });
}

async fn legacy_subscription(
    ctx: &RegistryContext,
    mirror: Arc<IndexMirror>,
    mut sub: JsonSubscriber,
) -> Guid {
    let guid = Guid::new();
    let stats = ctx.subscription_stats.clone();
    ctx.rpc_continuations
        .add(
            guid.clone(),
            RpcContinuation::ws(
                WebSocketPolicy::Public,
                |mut ws| async move {
                    let _open = stats.opened();
                    if let Err(e) = async {
                        loop {
                            tokio::select! {
                                result = mirror.closed() => {
                                    result?;
                                    return ws.normal_close("complete").await;
                                }
                                rev = sub.recv() => {
                                    let Some(rev) = rev? else {
                                        return ws.normal_close("complete").await;
                                    };
                                    ws.send(ws::Message::Text(
                                        Utf8Bytes::try_from(rev)
                                            .with_kind(ErrorKind::Serialization)?,
                                    ))
                                    .await
                                    .with_kind(ErrorKind::Network)?;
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
                            tracing::error!("Error in registry db websocket: {e}");
                            tracing::debug!("{e:?}");
                        }
                    }
                },
                Duration::from_secs(30),
            ),
        )
        .await;

    guid
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::registry::mirror::IndexMirrors;

    async fn named_mirror() -> (TypedPatchDb<RegistryDatabase>, Arc<IndexMirror>) {
        let db = TypedPatchDb::load_unchecked(PatchDb::in_memory());
        let mut database = RegistryDatabase::init();
        database.index.name = Some("registry".to_owned());
        db.put(&ROOT, &database).await.unwrap();
        let mirror = index_mirror(
            &IndexMirrors::default(),
            &db,
            None,
            IndexView::default(),
            Path::new(""),
        )
        .await
        .unwrap();
        (db, mirror)
    }

    #[tokio::test]
    async fn subscription_preserves_dump_and_revision_wire_format() {
        let (db, mirror) = named_mirror().await;
        let name = "/index/name".parse::<JsonPointer>().unwrap();
        let (start, mut sub, _) = subscription_start(&mirror, name.clone(), None, None)
            .await
            .unwrap();
        let wire = serde_json::to_value(SubscribeIndexResult::Stream(start)).unwrap();
        assert_eq!(wire["value"], "registry");
        assert!(wire["revisions"].is_null());
        assert!(wire["epoch"].is_string());
        let dump: Dump = serde_json::from_value(wire).unwrap();
        db.put(&name, &"renamed").await.unwrap();
        let revision: patch_db::Revision =
            serde_json::from_slice(&sub.recv().await.unwrap().unwrap()).unwrap();
        assert_eq!(revision.id, dump.id + 1);
        let mut value = dump.value;
        patch_db::json_patch::patch(&mut value, &revision.patch).unwrap();
        assert_eq!(value, imbl_value::json!("renamed"));
    }

    #[tokio::test]
    async fn subscription_replays_only_within_its_epoch() {
        let (db, mirror) = named_mirror().await;
        let name = "/index/name".parse::<JsonPointer>().unwrap();
        let (start, mut first, _) = subscription_start(&mirror, name.clone(), None, None)
            .await
            .unwrap();
        db.put(&name, &"renamed").await.unwrap();
        assert!(first.recv().await.unwrap().is_some());
        let cursor = DbCursor {
            epoch: start.epoch.clone(),
            id: start.id,
        };
        let (resumed, mut sub, _) = subscription_start(&mirror, name.clone(), Some(&cursor), None)
            .await
            .unwrap();
        assert!(resumed.value.is_none());
        let revisions = resumed.revisions.unwrap();
        assert_eq!(revisions.len(), 1);
        assert_eq!(resumed.id, start.id + 1);
        db.put(&name, &"again").await.unwrap();
        let next: patch_db::Revision =
            serde_json::from_slice(&sub.recv().await.unwrap().unwrap()).unwrap();
        assert_eq!(next.id, resumed.id + 1);

        let (_other_db, other) = named_mirror().await;
        let (other, _, _) = subscription_start(&other, name, Some(&cursor), None)
            .await
            .unwrap();
        assert_ne!(other.epoch, start.epoch);
        assert!(other.revisions.is_none());
        assert_eq!(other.value, Some(imbl_value::json!("registry")));
    }

    #[tokio::test(start_paused = true)]
    async fn dumps_wait_for_a_permit_and_replays_and_os_dumps_need_none() {
        let (_db, mirror) = named_mirror().await;
        let name = "/index/name".parse::<JsonPointer>().unwrap();
        let admission = Arc::new(DumpAdmission::new(NonZeroUsize::MIN));
        let (start, _, held) = subscription_start(&mirror, name.clone(), None, Some(&admission))
            .await
            .unwrap();
        assert!(held.is_some());

        let refused = subscription_start(&mirror, name.clone(), None, Some(&admission)).await;
        assert!(matches!(refused, Err(e) if e.kind == ErrorKind::RateLimited));
        let cursor = DbCursor {
            epoch: start.epoch.clone(),
            id: start.id,
        };
        let (replay, _, none) =
            subscription_start(&mirror, name.clone(), Some(&cursor), Some(&admission))
                .await
                .unwrap();
        assert!(replay.revisions.is_some() && none.is_none());
        let (_, _, none) = subscription_start(&mirror, OS_INDEX.clone(), None, Some(&admission))
            .await
            .unwrap();
        assert!(none.is_none());

        let waiting = tokio::spawn({
            let (mirror, name, admission) = (mirror.clone(), name.clone(), admission.clone());
            async move {
                subscription_start(&mirror, name, None, Some(&admission))
                    .await
                    .map(|(_, _, permit)| permit.is_some())
            }
        });
        tokio::time::sleep(DUMP_ADMISSION_WAIT / 2).await;
        drop(held);
        assert!(waiting.await.unwrap().unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn health_reports_a_refusal_during_the_probe_for_five_minutes() {
        use axum::body::{Body, to_bytes};
        use axum::http::{Request, StatusCode, header};
        use tower_service::Service;

        use crate::registry::context::test_context;
        use crate::registry::registry_router;
        use crate::sign::AnySigningKey;

        let temp = tempfile::tempdir().unwrap();
        let ctx = test_context(
            temp.path().into(),
            AnySigningKey::generate().verifying_key(),
        )
        .await;
        let mut held = Vec::new();
        for _ in 0..ctx.dump_admission.limit() {
            held.push(ctx.dump_admission.acquire().await.unwrap());
        }
        let mut router = registry_router(ctx.clone());
        let request = || {
            Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap()
        };
        let response = router.call(request()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");

        let mirrors = ctx.index_mirrors.lock().await;
        let mut probe = std::pin::pin!(router.call(request()));
        assert!(futures::poll!(&mut probe).is_pending());
        let refused = ctx.dump_admission.acquire().await;
        assert!(matches!(refused, Err(error) if error.kind == ErrorKind::RateLimited));
        drop(mirrors);
        let response = probe.await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        let health: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(health["status"], "degraded");
        assert_eq!(health["refused"], 1);
        assert_eq!(health["secondsSinceRefusal"], 0);
        assert_eq!(health["dumpsInFlight"], held.len());
        assert_eq!(health["maxConcurrentDumps"], held.len());

        drop(held);
        tokio::time::advance(Duration::from_secs(299)).await;
        assert_eq!(
            router.call(request()).await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(
            router.call(request()).await.unwrap().status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn subscription_closes_after_32_queued_revisions_and_reconnects() {
        let db = PatchDb::in_memory();
        db.put(&ROOT, &imbl_value::json!({"index": {"name": "registry"}}))
            .await
            .unwrap();
        let (_, mut sub) = subscription(&db, INDEX.clone()).await;
        for i in 0..32 {
            db.put(&"/index/name".parse::<JsonPointer>().unwrap(), &i)
                .await
                .unwrap();
        }
        assert!(sub.recv().await.unwrap().is_some());
        for i in 32..66 {
            db.put(&"/index/name".parse::<JsonPointer>().unwrap(), &i)
                .await
                .unwrap();
        }
        assert!(sub.recv().await.unwrap().is_none());
        let (dump, _) = subscription(&db, INDEX.clone()).await;
        assert_eq!(dump.value, imbl_value::json!({"name": 65}));
    }

    #[test]
    fn subscribe_params_allow_an_omitted_or_null_pointer() {
        for params in [
            serde_json::json!({}),
            serde_json::json!({ "pointer": null }),
        ] {
            let params: SubscribeIndexParams = serde_json::from_value(params).unwrap();
            assert!(params.pointer.is_none());
            assert!(params.language.is_none());
        }
        let params: SubscribeIndexParams =
            serde_json::from_value(serde_json::json!({ "language": "pl_PL" })).unwrap();
        assert_eq!(params.language.as_deref(), Some("pl_PL"));
    }

    #[test]
    fn subscription_pointer_defaults_to_index() {
        assert_eq!(subscription_pointer(None).unwrap(), INDEX.clone());
    }

    #[test]
    fn subscription_pointer_accepts_index_descendants() {
        for pointer in ["/index", "/index/package", "/index/os/versions"] {
            let pointer: JsonPointer = pointer.parse().unwrap();
            assert_eq!(
                subscription_pointer(Some(pointer.clone())).unwrap(),
                pointer
            );
        }
    }

    #[test]
    fn subscription_pointer_rejects_paths_outside_index() {
        for pointer in ["", "/", "/admins", "/serverIdentityKey", "/indexing"] {
            let err = subscription_pointer(Some(pointer.parse().unwrap())).unwrap_err();
            assert!(matches!(err.kind, ErrorKind::InvalidRequest));
        }
    }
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
                        &serde_json::from_value::<RegistryDatabase>(res.clone().into()).with_ctx(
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
            .call_remote::<RegistryContext>(&method, imbl_value::json!({ "expr": expr }))
            .await?;
    }

    Ok(())
}

pub async fn apply(
    ctx: RegistryContext,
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
                &serde_json::from_value::<RegistryDatabase>(res.clone().into()).with_ctx(|_| {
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
