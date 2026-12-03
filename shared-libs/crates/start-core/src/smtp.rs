use std::collections::BTreeMap;
use std::str::FromStr;

use clap::Parser;
use rpc_toolkit::{Context, HandlerExt, ParentHandler, from_fn_async};
use serde::{Deserialize, Serialize};

use crate::PackageId;
use crate::context::{CliContext, RpcContext};
use crate::db::model::DatabaseModel;
use crate::db::model::package::ManifestPreference;
use crate::mcp::{EFFECT, Effect};
use crate::prelude::*;
use crate::rpc_continuations::Guid;
use crate::system::{SmtpSecurity, SmtpValue, TestSmtpParams};
use crate::util::serde::HandlerExtSerde;

/// A 32-character uppercase base32 SMTP server identity.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, VisitFields)]
#[serde(try_from = "String", into = "String")]
#[visit(type_attributes(serde::try_from, serde::into))]
pub struct SmtpServerId(Guid);

rpc_toolkit::reflect_ts!(SmtpServerId);
rpc_toolkit::ts_export!(SmtpServerId, namespaces = [""]);

impl SmtpServerId {
    pub fn new() -> Self {
        Self(Guid::new())
    }
}

impl Default for SmtpServerId {
    fn default() -> Self {
        Self::new()
    }
}

impl TryFrom<String> for SmtpServerId {
    type Error = Error;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl FromStr for SmtpServerId {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Guid::from_str(value).map(Self).map_err(|error| Error {
            kind: ErrorKind::InvalidRequest,
            ..error
        })
    }
}

fn parse_id(value: &str) -> Result<SmtpServerId, String> {
    value
        .parse::<SmtpServerId>()
        .map_err(|error| error.to_string())
}

impl From<SmtpServerId> for String {
    fn from(value: SmtpServerId) -> Self {
        value.0.to_string()
    }
}

impl std::fmt::Display for SmtpServerId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl AsRef<str> for SmtpServerId {
    fn as_ref(&self) -> &str {
        self.0.as_ref()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct SmtpAssignment {
    /// Replaces the server's sender address for this service.
    pub from: Option<String>,
}

rpc_toolkit::reflect_ts!(SmtpAssignment);

#[derive(Debug, Clone, Serialize, Deserialize, HasModel, VisitFields)]
#[serde(rename_all = "camelCase")]
#[model = "Model<Self>"]
pub struct SmtpServer {
    pub name: String,
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub security: SmtpSecurity,
    pub username: String,
    pub from: String,
    /// The provider preset the server was entered with.
    pub provider: Option<String>,
    #[serde(default)]
    pub assignments: BTreeMap<PackageId, SmtpAssignment>,
}

rpc_toolkit::reflect_ts!(SmtpServer);
rpc_toolkit::ts_export!(SmtpServer, namespaces = [""]);

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmtpCredentials {
    pub password: Option<String>,
}

impl std::fmt::Debug for SmtpCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SmtpCredentials([redacted])")
    }
}

fn normalize_password(password: Option<String>) -> Option<String> {
    password.filter(|password| !password.is_empty())
}

fn password(db: &DatabaseModel, id: &SmtpServerId) -> Result<Option<String>, Error> {
    let credentials = db
        .as_private()
        .as_smtp_credentials()
        .as_idx(id)
        .map(|credentials| credentials.de())
        .transpose()?;
    Ok(normalize_password(
        credentials.and_then(|creds| creds.password),
    ))
}

fn set_password(
    db: &mut DatabaseModel,
    id: &SmtpServerId,
    password: Option<String>,
) -> Result<(), Error> {
    db.as_private_mut().as_smtp_credentials_mut().insert(
        id,
        &SmtpCredentials {
            password: normalize_password(password),
        },
    )?;
    Ok(())
}

fn value_of(
    db: &DatabaseModel,
    id: &SmtpServerId,
    server: SmtpServer,
    from: Option<String>,
) -> Result<SmtpValue, Error> {
    Ok(SmtpValue {
        password: password(db, id)?,
        host: server.host,
        port: server.port,
        from: from.unwrap_or(server.from),
        username: server.username,
        security: server.security,
    })
}

fn assignment_for<'a>(
    db: &'a DatabaseModel,
    package: &PackageId,
) -> Result<
    Option<(
        SmtpServerId,
        &'a Model<SmtpServer>,
        &'a Model<SmtpAssignment>,
    )>,
    Error,
> {
    Ok(db
        .as_public()
        .as_smtp_servers()
        .as_entries()?
        .into_iter()
        .find_map(|(id, server)| {
            server
                .as_assignments()
                .as_idx(package)
                .map(|assignment| (id, server, assignment))
        }))
}

fn resolve(db: &DatabaseModel, package: &PackageId) -> Result<Option<SmtpValue>, Error> {
    let Some((id, server, assignment)) = assignment_for(db, package)? else {
        return Ok(None);
    };
    value_of(db, &id, server.de()?, assignment.de()?.from).map(Some)
}

fn legacy_server(db: &DatabaseModel) -> Result<Option<(SmtpServerId, &Model<SmtpServer>)>, Error> {
    Ok(db
        .as_private()
        .as_legacy_smtp_server()
        .de()?
        .and_then(|id| {
            db.as_public()
                .as_smtp_servers()
                .as_idx(&id)
                .map(|server| (id, server))
        }))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SmtpRead {
    Assigned,
    Legacy,
}

impl SmtpRead {
    /// The legacy reader respects per-service assignment for services that opt in.
    pub(crate) fn compat(capable: bool) -> Self {
        if capable {
            Self::Assigned
        } else {
            Self::Legacy
        }
    }

    pub(crate) fn read(
        self,
        db: &DatabaseModel,
        package: &PackageId,
    ) -> Result<Option<SmtpValue>, Error> {
        match self {
            Self::Assigned => resolve(db, package),
            Self::Legacy => legacy_server(db)?
                .map(|(id, server)| value_of(db, &id, server.de()?, None))
                .transpose(),
        }
    }
}

pub(crate) fn not_capable(package: &PackageId) -> Error {
    Error::new(
        eyre!("{}", t!("smtp.not-capable", package = package.to_string())),
        ErrorKind::InvalidRequest,
    )
}

fn require_capable(db: &DatabaseModel, package: &PackageId) -> Result<(), Error> {
    if db
        .as_public()
        .as_package_data()
        .as_idx(package)
        .or_not_found(package)?
        .as_state_info()
        .as_manifest(ManifestPreference::New)
        .as_smtp()
        .de()?
    {
        Ok(())
    } else {
        Err(not_capable(package))
    }
}

fn unassign_in(db: &mut DatabaseModel, package: &PackageId) -> Result<(), Error> {
    for (_, server) in db.as_public_mut().as_smtp_servers_mut().as_entries_mut()? {
        server.as_assignments_mut().remove(package)?;
    }
    Ok(())
}

/// Replaces the service's assignment; a service has at most one server.
fn assign_in(
    db: &mut DatabaseModel,
    id: &SmtpServerId,
    package: &PackageId,
    from: Option<String>,
) -> Result<(), Error> {
    db.as_public()
        .as_smtp_servers()
        .as_idx(id)
        .or_not_found(id)?;
    unassign_in(db, package)?;
    db.as_public_mut()
        .as_smtp_servers_mut()
        .as_idx_mut(id)
        .or_not_found(id)?
        .as_assignments_mut()
        .insert(
            package,
            &SmtpAssignment {
                from: from
                    .map(|from| from.trim().to_owned())
                    .filter(|from| !from.is_empty()),
            },
        )?;
    Ok(())
}

pub(crate) fn open_import_window(db: &mut DatabaseModel, package: &PackageId) -> Result<(), Error> {
    db.as_private_mut()
        .as_smtp_import_pending_mut()
        .mutate(|pending| {
            pending.insert(package.clone());
            Ok(())
        })
}

pub(crate) fn close_import_window(
    db: &mut DatabaseModel,
    package: &PackageId,
) -> Result<bool, Error> {
    db.as_private_mut()
        .as_smtp_import_pending_mut()
        .mutate(|pending| Ok(pending.remove(package)))
}

pub(crate) fn clear_assignment(db: &mut DatabaseModel, package: &PackageId) -> Result<(), Error> {
    close_import_window(db, package)?;
    unassign_in(db, package)
}

/// An update revokes SMTP only when the installed manifest no longer supports it.
pub(crate) fn finish_installation(
    db: &mut DatabaseModel,
    package: &PackageId,
    capable: bool,
) -> Result<(), Error> {
    if !capable {
        clear_assignment(db, package)?;
    }
    Ok(())
}

fn insert_server(
    db: &mut DatabaseModel,
    server: SmtpServer,
    password: Option<String>,
) -> Result<SmtpServerId, Error> {
    let id = SmtpServerId::new();
    db.as_public_mut()
        .as_smtp_servers_mut()
        .insert(&id, &server)?;
    set_password(db, &id, password)?;
    Ok(id)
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

/// A closed import window leaves the owner's assignment unchanged.
pub(crate) fn import_in(
    db: &mut DatabaseModel,
    package: &PackageId,
    title: &str,
    source: ImportSmtpSource,
    from: Option<String>,
) -> Result<Option<SmtpServerId>, Error> {
    if !close_import_window(db, package)? {
        return Ok(assignment_for(db, package)?.map(|(id, _, _)| id));
    }
    let target = match source {
        ImportSmtpSource::None => None,
        ImportSmtpSource::LegacySystem => legacy_server(db)?.map(|(id, _)| id),
        ImportSmtpSource::Value {
            value,
            provider,
            name,
        } => Some(import_server(db, title, value, provider, name)?),
    };
    if let Some(id) = &target {
        assign_in(db, id, package, from)?;
    }
    Ok(target)
}

fn import_server(
    db: &mut DatabaseModel,
    title: &str,
    mut value: SmtpValue,
    provider: Option<String>,
    name: Option<String>,
) -> Result<SmtpServerId, Error> {
    value.password = normalize_password(value.password);
    for (id, server) in db.as_public().as_smtp_servers().as_entries()? {
        if value_of(db, &id, server.de()?, None)? == value {
            return Ok(id);
        }
    }
    let name = name
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| {
            t!("smtp.imported-name", host = &value.host, package = title).into_owned()
        });
    insert_server(
        db,
        SmtpServer {
            name,
            host: value.host,
            port: value.port,
            security: value.security,
            username: value.username,
            from: value.from,
            provider,
            assignments: BTreeMap::new(),
        },
        value.password,
    )
}

pub fn handler<C: Context>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "list",
            from_fn_async(list)
                .with_metadata(EFFECT, Effect::Read.into())
                .with_display_serializable()
                .with_about("about.list-smtp-servers")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "add",
            from_fn_async(add)
                .with_metadata(EFFECT, Effect::Write.into())
                .with_display_serializable()
                .with_about("about.add-smtp-server")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "update",
            from_fn_async(update)
                .with_metadata(EFFECT, Effect::Destructive.into())
                .no_display()
                .with_about("about.update-smtp-server")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "rename",
            from_fn_async(rename)
                .with_metadata(EFFECT, Effect::Write.into())
                .no_display()
                .with_about("about.rename-smtp-server")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "remove",
            from_fn_async(remove)
                .with_metadata(EFFECT, Effect::Destructive.into())
                .no_display()
                .with_about("about.remove-smtp-server")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "test",
            from_fn_async(test)
                .with_metadata(EFFECT, Effect::Write.into())
                .no_display()
                .with_about("about.test-smtp-server")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "assign",
            from_fn_async(assign)
                .with_metadata(EFFECT, Effect::Destructive.into())
                .no_display()
                .with_about("about.assign-smtp-server")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "unassign",
            from_fn_async(unassign)
                .with_metadata(EFFECT, Effect::Destructive.into())
                .no_display()
                .with_about("about.unassign-smtp-server")
                .with_call_remote::<CliContext>(),
        )
}

pub async fn list(ctx: RpcContext) -> Result<BTreeMap<SmtpServerId, SmtpServer>, Error> {
    ctx.db.peek().await.as_public().as_smtp_servers().de()
}

#[derive(Debug, Clone, Serialize, Deserialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct AddSmtpServerParams {
    #[arg(long, help = "help.arg.smtp-server-name")]
    pub name: String,
    #[arg(long, help = "help.arg.smtp-host")]
    pub host: String,
    #[arg(long, help = "help.arg.smtp-port")]
    pub port: u16,
    #[arg(long, help = "help.arg.smtp-security")]
    #[serde(default)]
    pub security: SmtpSecurity,
    #[arg(long, help = "help.arg.smtp-username")]
    pub username: String,
    #[arg(long, help = "help.arg.smtp-password")]
    pub password: Option<String>,
    #[arg(long, help = "help.arg.smtp-from")]
    pub from: String,
    #[arg(long, help = "help.arg.smtp-provider")]
    pub provider: Option<String>,
}

rpc_toolkit::reflect_ts!(AddSmtpServerParams);

pub async fn add(
    ctx: RpcContext,
    AddSmtpServerParams {
        name,
        host,
        port,
        security,
        username,
        password,
        from,
        provider,
    }: AddSmtpServerParams,
) -> Result<SmtpServerId, Error> {
    let name = Some(name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| host.clone());
    ctx.db
        .mutate(|db| {
            insert_server(
                db,
                SmtpServer {
                    name,
                    host,
                    port,
                    security,
                    username,
                    from,
                    provider,
                    assignments: BTreeMap::new(),
                },
                password,
            )
        })
        .await
        .result
}

#[derive(Debug, Clone, Serialize, Deserialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct UpdateSmtpServerParams {
    #[arg(help = "help.arg.smtp-server-id", value_parser = parse_id)]
    pub id: SmtpServerId,
    #[arg(long, help = "help.arg.smtp-host")]
    pub host: String,
    #[arg(long, help = "help.arg.smtp-port")]
    pub port: u16,
    #[arg(long, help = "help.arg.smtp-security")]
    #[serde(default)]
    pub security: SmtpSecurity,
    #[arg(long, help = "help.arg.smtp-username")]
    pub username: String,
    /// Omitted keeps the stored password; empty clears it.
    #[arg(long, help = "help.arg.smtp-update-password")]
    pub password: Option<String>,
    #[arg(long, help = "help.arg.smtp-from")]
    pub from: String,
    #[arg(long, help = "help.arg.smtp-provider")]
    pub provider: Option<String>,
}

rpc_toolkit::reflect_ts!(UpdateSmtpServerParams);

pub async fn update(
    ctx: RpcContext,
    UpdateSmtpServerParams {
        id,
        host,
        port,
        security,
        username,
        password,
        from,
        provider,
    }: UpdateSmtpServerParams,
) -> Result<(), Error> {
    ctx.db
        .mutate(|db| {
            db.as_public_mut()
                .as_smtp_servers_mut()
                .as_idx_mut(&id)
                .or_not_found(&id)?
                .mutate(|server| {
                    server.host = host;
                    server.port = port;
                    server.security = security;
                    server.username = username;
                    server.from = from;
                    server.provider = provider;
                    Ok(())
                })?;
            if let Some(password) = password {
                set_password(db, &id, Some(password))?;
            }
            Ok(())
        })
        .await
        .result
}

#[derive(Debug, Clone, Serialize, Deserialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct RenameSmtpServerParams {
    #[arg(help = "help.arg.smtp-server-id", value_parser = parse_id)]
    pub id: SmtpServerId,
    #[arg(help = "help.arg.smtp-server-name")]
    pub name: String,
}

rpc_toolkit::reflect_ts!(RenameSmtpServerParams);

pub async fn rename(
    ctx: RpcContext,
    RenameSmtpServerParams { id, name }: RenameSmtpServerParams,
) -> Result<(), Error> {
    let name = name.trim().to_owned();
    if name.is_empty() {
        return Err(Error::new(
            eyre!("{}", t!("smtp.name-required")),
            ErrorKind::InvalidRequest,
        ));
    }
    ctx.db
        .mutate(|db| {
            db.as_public_mut()
                .as_smtp_servers_mut()
                .as_idx_mut(&id)
                .or_not_found(&id)?
                .as_name_mut()
                .ser(&name)
        })
        .await
        .result
}

#[derive(Debug, Clone, Serialize, Deserialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct RemoveSmtpServerParams {
    #[arg(help = "help.arg.smtp-server-id", value_parser = parse_id)]
    pub id: SmtpServerId,
    /// Removes the server even while services use it.
    #[arg(long, help = "help.arg.smtp-remove-force")]
    #[serde(default)]
    pub force: bool,
}

rpc_toolkit::reflect_ts!(RemoveSmtpServerParams);

pub async fn remove(
    ctx: RpcContext,
    RemoveSmtpServerParams { id, force }: RemoveSmtpServerParams,
) -> Result<(), Error> {
    ctx.db.mutate(|db| remove_in(db, &id, force)).await.result
}

fn remove_in(db: &mut DatabaseModel, id: &SmtpServerId, force: bool) -> Result<(), Error> {
    let assigned = db
        .as_public()
        .as_smtp_servers()
        .as_idx(id)
        .or_not_found(id)?
        .as_assignments()
        .keys()?;
    if !force && !assigned.is_empty() {
        return Err(Error::new(
            eyre!(
                "{}",
                t!(
                    "smtp.in-use",
                    packages = assigned
                        .iter()
                        .map(|p| AsRef::<str>::as_ref(p))
                        .collect::<Vec<&str>>()
                        .join(", ")
                )
            ),
            ErrorKind::InvalidRequest,
        ));
    }
    db.as_public_mut().as_smtp_servers_mut().remove(id)?;
    db.as_private_mut().as_smtp_credentials_mut().remove(id)?;
    if db.as_private().as_legacy_smtp_server().de()?.as_ref() == Some(id) {
        db.as_private_mut().as_legacy_smtp_server_mut().ser(&None)?;
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct TestSmtpServerParams {
    #[arg(help = "help.arg.smtp-server-id", value_parser = parse_id)]
    pub id: SmtpServerId,
    #[arg(help = "help.arg.smtp-to")]
    pub to: String,
}

rpc_toolkit::reflect_ts!(TestSmtpServerParams);

/// Sends a test message through a stored server.
pub async fn test(
    ctx: RpcContext,
    TestSmtpServerParams { id, to }: TestSmtpServerParams,
) -> Result<(), Error> {
    let value = {
        let db = ctx.db.peek().await;
        let server = db
            .as_public()
            .as_smtp_servers()
            .as_idx(&id)
            .or_not_found(&id)?
            .de()?;
        value_of(&db, &id, server, None)?
    };
    crate::system::test_smtp(
        ctx,
        TestSmtpParams {
            host: value.host,
            port: value.port,
            from: value.from,
            to,
            username: value.username,
            password: value.password.unwrap_or_default(),
            security: value.security,
        },
    )
    .await
}

#[derive(Debug, Clone, Serialize, Deserialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct AssignSmtpServerParams {
    #[arg(help = "help.arg.smtp-server-id", value_parser = parse_id)]
    pub id: SmtpServerId,
    #[arg(help = "help.arg.package-id")]
    pub package_id: PackageId,
    #[arg(long, help = "help.arg.smtp-assignment-from")]
    pub from: Option<String>,
}

rpc_toolkit::reflect_ts!(AssignSmtpServerParams);

pub async fn assign(
    ctx: RpcContext,
    AssignSmtpServerParams {
        id,
        package_id,
        from,
    }: AssignSmtpServerParams,
) -> Result<(), Error> {
    ctx.db
        .mutate(|db| {
            require_capable(db, &package_id)?;
            assign_in(db, &id, &package_id, from)?;
            close_import_window(db, &package_id)?;
            Ok(())
        })
        .await
        .result
}

#[derive(Debug, Clone, Serialize, Deserialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct UnassignSmtpServerParams {
    #[arg(help = "help.arg.package-id")]
    pub package_id: PackageId,
}

rpc_toolkit::reflect_ts!(UnassignSmtpServerParams);

pub async fn unassign(
    ctx: RpcContext,
    UnassignSmtpServerParams { package_id }: UnassignSmtpServerParams,
) -> Result<(), Error> {
    ctx.db
        .mutate(|db| clear_assignment(db, &package_id))
        .await
        .result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> DatabaseModel {
        DatabaseModel::from(
            to_value(&serde_json::json!({
                "public": { "smtpServers": {} },
                "private": {
                    "smtpCredentials": {},
                    "legacySmtpServer": null,
                    "smtpImportPending": [],
                },
            }))
            .unwrap(),
        )
    }

    fn server(host: &str) -> SmtpValue {
        SmtpValue {
            host: host.to_owned(),
            port: 587,
            security: SmtpSecurity::Starttls,
            from: "sender@example.com".to_owned(),
            username: "sender".to_owned(),
            password: Some("example-password".to_owned()),
        }
    }

    #[test]
    fn a_replayed_import_returns_the_owner_choice_without_reassigning() {
        let mut db = db();
        let package = "mail-app".parse().unwrap();
        let original = ImportSmtpSource::Value {
            value: server("original.example.com"),
            provider: None,
            name: None,
        };
        open_import_window(&mut db, &package).unwrap();
        let imported = import_in(&mut db, &package, "Mail", original.clone(), None).unwrap();
        assert!(imported.is_some());
        assert_eq!(
            import_in(&mut db, &package, "Mail", original.clone(), None).unwrap(),
            imported,
        );

        clear_assignment(&mut db, &package).unwrap();
        assert_eq!(
            import_in(&mut db, &package, "Mail", original, None).unwrap(),
            None,
        );
        assert_eq!(db.as_public().as_smtp_servers().keys().unwrap().len(), 1);
        assert_eq!(resolve(&db, &package).unwrap(), None);
    }

    #[test]
    fn opting_out_before_an_import_keeps_mail_unassigned() {
        let mut db = db();
        let package = "mail-app".parse().unwrap();
        open_import_window(&mut db, &package).unwrap();
        clear_assignment(&mut db, &package).unwrap();
        let source = ImportSmtpSource::Value {
            value: server("smtp.example.com"),
            provider: None,
            name: None,
        };
        assert_eq!(
            import_in(&mut db, &package, "Mail", source, None).unwrap(),
            None
        );
        assert!(db.as_public().as_smtp_servers().keys().unwrap().is_empty());
    }

    #[test]
    fn smtp_intent_follows_the_installed_manifest() {
        let mut db = db();
        let package = "mail-app".parse().unwrap();
        let value = server("smtp.example.com");
        let id = import_server(&mut db, "Mail", value.clone(), None, None).unwrap();
        assign_in(&mut db, &id, &package, None).unwrap();

        finish_installation(&mut db, &package, true).unwrap();
        assert_eq!(resolve(&db, &package).unwrap(), Some(value));

        finish_installation(&mut db, &package, false).unwrap();
        assert_eq!(resolve(&db, &package).unwrap(), None);
        assert!(db.as_public().as_smtp_servers().as_idx(&id).is_some());

        open_import_window(&mut db, &package).unwrap();
        finish_installation(&mut db, &package, false).unwrap();
        assert!(!close_import_window(&mut db, &package).unwrap());
    }

    #[test]
    fn only_the_legacy_reader_ignores_the_absence_of_an_assignment() {
        let mut db = db();
        let package = "mail-app".parse().unwrap();
        let value = server("smtp.example.com");
        let id = import_server(&mut db, "Mail", value.clone(), None, None).unwrap();
        db.as_private_mut()
            .as_legacy_smtp_server_mut()
            .ser(&Some(id))
            .unwrap();

        assert_eq!(SmtpRead::compat(true).read(&db, &package).unwrap(), None);
        assert_eq!(
            SmtpRead::compat(false).read(&db, &package).unwrap(),
            Some(value)
        );
    }
}
