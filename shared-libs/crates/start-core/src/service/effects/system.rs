use crate::db::model::Database;
use crate::s9pk::manifest::Manifest;
use crate::service::Service;
use crate::service::effects::callbacks::CallbackHandler;
use crate::service::effects::prelude::*;
use crate::service::rpc::CallbackId;
use crate::smtp::{ImportSmtpSource, SmtpRead, SmtpServerId};
use crate::system::SmtpValue;

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields, Parser)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct GetSmtpParams {
    #[arg(skip)]
    callback: Option<CallbackId>,
}

rpc_toolkit::reflect_ts!(GetSmtpParams);
rpc_toolkit::ts_export!(GetSmtpParams, namespaces = [""]);

fn capable_manifest(service: &Service) -> Result<&Manifest, Error> {
    let manifest = service.seed.persistent_container.s9pk.as_manifest();
    if manifest.smtp {
        Ok(manifest)
    } else {
        Err(crate::smtp::not_capable(&service.seed.id))
    }
}

async fn watched_smtp(
    service: &Service,
    callback: Option<CallbackId>,
    scope: SmtpRead,
) -> Result<Option<SmtpValue>, Error> {
    let package = &service.seed.id;
    let mut watch = service
        .seed
        .ctx
        .db
        .watch(patch_db::json_ptr::ROOT.to_owned())
        .await
        .typed::<Database>();
    let current = scope.read(&watch.peek_and_mark_seen()?, package)?;
    if let Some(callback) = callback {
        let callback = callback.register(&service.seed.persistent_container);
        let seen = current.clone();
        let watched = package.clone();
        service.seed.ctx.callbacks.add_get_smtp(
            package.clone(),
            scope,
            watch,
            move |value| {
                scope
                    .read(value.into(), &watched)
                    .map_or(true, |current| current != seen)
            },
            CallbackHandler::new(service, callback),
        );
    }
    Ok(current)
}

pub async fn get_smtp(
    context: EffectContext,
    GetSmtpParams { callback }: GetSmtpParams,
) -> Result<Option<SmtpValue>, Error> {
    let service = context.deref()?;
    capable_manifest(&service)?;
    watched_smtp(&service, callback, SmtpRead::Assigned).await
}

pub async fn get_system_smtp(
    context: EffectContext,
    GetSmtpParams { callback }: GetSmtpParams,
) -> Result<Option<SmtpValue>, Error> {
    let service = context.deref()?;
    let scope = SmtpRead::compat(service.seed.persistent_container.s9pk.as_manifest().smtp);
    watched_smtp(&service, callback, scope).await
}

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct ImportSmtpParams {
    pub source: ImportSmtpSource,
    /// Replaces the server's sender address for this service.
    pub from: Option<String>,
}

rpc_toolkit::reflect_ts!(ImportSmtpParams);
rpc_toolkit::ts_export!(ImportSmtpParams, namespaces = [""]);

/// Imports once after opt-in. A replay returns the current assignment without writing it.
pub async fn import_smtp(
    context: EffectContext,
    ImportSmtpParams { source, from }: ImportSmtpParams,
) -> Result<Option<SmtpServerId>, Error> {
    let service = context.deref()?;
    let title = capable_manifest(&service)?.metadata.title.clone();
    let package = service.seed.id.clone();
    service
        .seed
        .ctx
        .db
        .mutate(|db| crate::smtp::import_in(db, &package, &title, source, from))
        .await
        .result
}
