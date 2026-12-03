use crate::db::model::DatabaseModel;
use crate::service::effects::callbacks::CallbackHandler;
use crate::service::effects::prelude::*;
use crate::service::rpc::CallbackId;
use crate::smtp::SmtpServerId;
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

/// The assigned server's values, for services built before per-service SMTP falling back to the
/// server the server-wide setting became.
fn system_smtp(db: &DatabaseModel, package: &crate::PackageId) -> Result<Option<SmtpValue>, Error> {
    match crate::smtp::resolve(db, package)? {
        Some(value) => Ok(Some(value)),
        None => crate::smtp::legacy_value(db),
    }
}

async fn watched_smtp(
    context: EffectContext,
    callback: Option<CallbackId>,
    legacy: bool,
) -> Result<Option<SmtpValue>, Error> {
    let service = context.deref()?;
    let package = service.seed.id.clone();
    let read = move |db: &DatabaseModel, package: &crate::PackageId| {
        if legacy {
            system_smtp(db, package)
        } else {
            crate::smtp::resolve(db, package)
        }
    };
    let mut watch = service
        .seed
        .ctx
        .db
        .watch(patch_db::json_ptr::ROOT.to_owned())
        .await
        .typed::<DatabaseModel>();
    let current = read(
        &DatabaseModel::from(watch.as_mut().peek_and_mark_seen()?),
        &package,
    )?;
    if let Some(callback) = callback {
        let callback = callback.register(&service.seed.persistent_container);
        let seen = imbl_value::to_value(&current).with_kind(ErrorKind::Serialization)?;
        let watched = package.clone();
        service.seed.ctx.callbacks.add_get_smtp(
            package,
            legacy,
            watch,
            move |value| {
                read(&DatabaseModel::from(value.clone()), &watched)
                    .and_then(|v| imbl_value::to_value(&v).with_kind(ErrorKind::Serialization))
                    .map_or(true, |v| v != seen)
            },
            CallbackHandler::new(&service, callback),
        );
    }
    Ok(current)
}

pub async fn get_smtp(
    context: EffectContext,
    GetSmtpParams { callback }: GetSmtpParams,
) -> Result<Option<SmtpValue>, Error> {
    watched_smtp(context, callback, false).await
}

pub async fn get_system_smtp(
    context: EffectContext,
    GetSmtpParams { callback }: GetSmtpParams,
) -> Result<Option<SmtpValue>, Error> {
    watched_smtp(context, callback, true).await
}

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitVariants)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ImportSmtpSource {
    /// Closes the import window without assigning a server.
    None,
    /// Assigns the server the server-wide setting became, while it remains.
    LegacySystem,
    /// Assigns an identical existing server, or a new one with these values.
    Value {
        value: SmtpValue,
        provider: Option<String>,
        name: Option<String>,
    },
}

rpc_toolkit::reflect_ts!(ImportSmtpSource);

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct ImportSmtpParams {
    pub source: ImportSmtpSource,
    /// Replaces the server's sender address for this service.
    pub from: Option<String>,
}

rpc_toolkit::reflect_ts!(ImportSmtpParams);
rpc_toolkit::ts_export!(ImportSmtpParams, namespaces = [""]);

/// Moves a service's own SMTP settings into the server's table, once, after the update that
/// introduces per-service SMTP. Returns the assigned server.
pub async fn import_smtp(
    context: EffectContext,
    ImportSmtpParams { source, from }: ImportSmtpParams,
) -> Result<Option<SmtpServerId>, Error> {
    let service = context.deref()?;
    let package = service.seed.id.clone();
    let manifest = service.seed.persistent_container.s9pk.as_manifest();
    if !manifest.smtp {
        return Err(crate::smtp::not_capable(&package));
    }
    let title = manifest.metadata.title.clone();
    service
        .seed
        .ctx
        .db
        .mutate(|db| {
            if !db
                .as_private()
                .as_smtp_import_pending()
                .de()?
                .contains(&package)
            {
                return Err(Error::new(
                    eyre!("{}", t!("smtp.import-closed")),
                    ErrorKind::Authorization,
                ));
            }
            crate::smtp::close_import_window(db, &package)?;
            let target = match source {
                ImportSmtpSource::None => None,
                ImportSmtpSource::LegacySystem => db
                    .as_private()
                    .as_legacy_smtp_server()
                    .de()?
                    .filter(|id| db.as_public().as_smtp_servers().as_idx(id).is_some()),
                ImportSmtpSource::Value {
                    value,
                    provider,
                    name,
                } => Some(match crate::smtp::find_identical(db, &value)? {
                    Some(id) => id,
                    None => crate::smtp::insert_server(
                        db,
                        crate::smtp::SmtpServer {
                            name: name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| {
                                t!("smtp.imported-name", host = &value.host, package = &*title)
                                    .into_owned()
                            }),
                            host: value.host,
                            port: value.port,
                            security: value.security,
                            username: value.username,
                            from: value.from,
                            provider,
                            assignments: Default::default(),
                        },
                        value.password,
                    )?,
                }),
            };
            if let Some(id) = &target {
                crate::smtp::assign_in(db, id, &package, from.filter(|f| !f.trim().is_empty()))?;
            }
            Ok(target)
        })
        .await
        .result
}
