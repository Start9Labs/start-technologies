use std::collections::{BTreeMap, BTreeSet};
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

/// The address a service sends as, shown to recipients as `name <account@domain>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct SmtpSender {
    #[arg(long = "from-name", help = "help.arg.smtp-sender-name")]
    pub name: Option<String>,
    #[arg(long = "from-account", help = "help.arg.smtp-sender-account")]
    pub account: String,
    #[arg(long = "from-domain", help = "help.arg.smtp-sender-domain")]
    pub domain: String,
}

rpc_toolkit::reflect_ts!(SmtpSender);
rpc_toolkit::ts_export!(SmtpSender, namespaces = [""]);

impl SmtpSender {
    /// Trims each part and rejects parts that do not form a valid address.
    fn normalized(self) -> Result<Self, Error> {
        let sender = Self {
            name: self
                .name
                .map(|name| name.trim().to_owned())
                .filter(|name| !name.is_empty()),
            account: self.account.trim().to_owned(),
            domain: self.domain.trim().to_owned(),
        };
        sender.address()?;
        Ok(sender)
    }

    fn parse(from: &str) -> Result<Self, Error> {
        let mailbox = from.trim().parse::<lettre::message::Mailbox>()?;
        Self {
            name: mailbox.name,
            account: mailbox.email.user().to_owned(),
            domain: mailbox.email.domain().to_owned(),
        }
        .normalized()
    }

    /// The mailbox address and display name, or an error for invalid input.
    pub fn address(&self) -> Result<String, Error> {
        let mailbox = lettre::message::Mailbox::new(
            self.name.clone(),
            lettre::Address::new(&self.account, &self.domain)?,
        );
        let mut address = String::new();
        std::fmt::write(&mut address, format_args!("{mailbox}"))
            .map_err(|_| lettre::address::AddressError::InvalidInput)?;
        Ok(address)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct SmtpAssignment {
    pub from: SmtpSender,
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
    from: String,
) -> Result<SmtpValue, Error> {
    Ok(SmtpValue {
        password: password(db, id)?,
        host: server.host,
        port: server.port,
        from,
        username: server.username,
        security: server.security,
    })
}

type AccountKey = (String, u16, SmtpSecurity, String, Option<String>);

/// Servers with the same key send as the same mailbox account.
fn account_key(
    host: &str,
    port: u16,
    security: SmtpSecurity,
    username: &str,
    password: Option<String>,
) -> AccountKey {
    (
        host.trim().to_lowercase(),
        port,
        security,
        username.to_owned(),
        normalize_password(password),
    )
}

fn find_account(
    db: &DatabaseModel,
    key: &AccountKey,
    except: Option<&SmtpServerId>,
) -> Result<Option<(SmtpServerId, SmtpServer)>, Error> {
    for (id, server) in db.as_public().as_smtp_servers().as_entries()? {
        if except == Some(&id) {
            continue;
        }
        let server = server.de()?;
        let existing = account_key(
            &server.host,
            server.port,
            server.security,
            &server.username,
            password(db, &id)?,
        );
        if existing == *key {
            return Ok(Some((id, server)));
        }
    }
    Ok(None)
}

fn reject_duplicate(
    db: &DatabaseModel,
    key: &AccountKey,
    except: Option<&SmtpServerId>,
) -> Result<(), Error> {
    match find_account(db, key, except)? {
        Some((_, existing)) => Err(Error::new(
            eyre!("{}", t!("smtp.duplicate", name = existing.name)),
            ErrorKind::InvalidRequest,
        )),
        None => Ok(()),
    }
}

fn name_key(name: &str) -> String {
    name.trim().to_lowercase()
}

/// The label itself, or the first `label (n)` that is not taken.
pub(crate) fn first_free_name(
    name: String,
    names: impl IntoIterator<Item = impl AsRef<str>>,
) -> String {
    let taken: BTreeSet<_> = names
        .into_iter()
        .map(|name| name_key(name.as_ref()))
        .collect();
    if !taken.contains(&name_key(&name)) {
        return name;
    }
    (2..)
        .map(|n| format!("{name} ({n})"))
        .find(|candidate| !taken.contains(&name_key(candidate)))
        .unwrap_or(name)
}

/// Server labels are unique, ignoring case and surrounding whitespace.
fn reject_taken_name(
    db: &DatabaseModel,
    name: &str,
    except: Option<&SmtpServerId>,
) -> Result<(), Error> {
    let key = name_key(name);
    for (id, server) in db.as_public().as_smtp_servers().as_entries()? {
        if except != Some(&id) && name_key(&server.as_name().de()?) == key {
            return Err(Error::new(
                eyre!("{}", t!("smtp.name-taken", name = name)),
                ErrorKind::InvalidRequest,
            ));
        }
    }
    Ok(())
}

fn unique_name(db: &DatabaseModel, name: String) -> Result<String, Error> {
    let names = db
        .as_public()
        .as_smtp_servers()
        .as_entries()?
        .into_iter()
        .map(|(_, server)| server.as_name().de())
        .collect::<Result<Vec<_>, _>>()?;
    Ok(first_free_name(name, names))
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
    let from = assignment.de()?.from.address()?;
    value_of(db, &id, server.de()?, from).map(Some)
}

/// The from address of the server-wide setting the legacy server came from.
fn legacy_from(db: &DatabaseModel) -> Result<Option<String>, Error> {
    db.as_private().as_legacy_smtp_from().de()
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
            Self::Legacy => {
                let (Some((id, server)), Some(from)) = (legacy_server(db)?, legacy_from(db)?)
                else {
                    return Ok(None);
                };
                value_of(db, &id, server.de()?, from).map(Some)
            }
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
    from: SmtpSender,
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
        .insert(package, &SmtpAssignment { from })?;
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
    /// Assigns the server for the same account, or a new one with these values.
    Value {
        value: SmtpValue,
        name: Option<String>,
    },
}

rpc_toolkit::reflect_ts!(ImportSmtpSource);

/// A closed import window leaves the owner's assignment unchanged.
pub(crate) fn import_in(
    db: &mut DatabaseModel,
    package: &PackageId,
    source: ImportSmtpSource,
    from: Option<String>,
) -> Result<Option<SmtpServerId>, Error> {
    if !close_import_window(db, package)? {
        return Ok(assignment_for(db, package)?.map(|(id, _, _)| id));
    }
    let (id, imported_from) = match source {
        ImportSmtpSource::None => return Ok(None),
        ImportSmtpSource::LegacySystem => {
            let Some((id, _)) = legacy_server(db)? else {
                return Ok(None);
            };
            (id, legacy_from(db)?)
        }
        ImportSmtpSource::Value { value, name } => {
            let from = value.from.clone();
            (import_server(db, value, name)?, Some(from))
        }
    };
    let Some(from) = from.or(imported_from) else {
        return Ok(None);
    };
    match SmtpSender::parse(&from) {
        Ok(sender) => {
            assign_in(db, &id, package, sender)?;
            Ok(Some(id))
        }
        Err(error) => {
            tracing::warn!(%package, ?error, "{}", t!("smtp.import-unparseable-from"));
            Ok(None)
        }
    }
}

/// Reuses the server for the same account.
fn import_server(
    db: &mut DatabaseModel,
    mut value: SmtpValue,
    name: Option<String>,
) -> Result<SmtpServerId, Error> {
    value.password = normalize_password(value.password);
    value.host = value.host.trim().to_owned();
    let key = account_key(
        &value.host,
        value.port,
        value.security,
        &value.username,
        value.password.clone(),
    );
    if let Some((id, _)) = find_account(db, &key, None)? {
        return Ok(id);
    }
    let name = name
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| {
            let time = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string();
            t!("smtp.imported-name", time = time).into_owned()
        });
    let name = unique_name(db, name)?;
    insert_server(
        db,
        SmtpServer {
            name,
            host: value.host,
            port: value.port,
            security: value.security,
            username: value.username,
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
    }: AddSmtpServerParams,
) -> Result<SmtpServerId, Error> {
    let host = host.trim().to_owned();
    let name = Some(name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| host.clone());
    ctx.db
        .mutate(|db| {
            reject_duplicate(
                db,
                &account_key(&host, port, security, &username, password.clone()),
                None,
            )?;
            reject_taken_name(db, &name, None)?;
            insert_server(
                db,
                SmtpServer {
                    name,
                    host,
                    port,
                    security,
                    username,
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
    /// Omitted keeps the stored label.
    #[arg(long, help = "help.arg.smtp-server-name")]
    pub name: Option<String>,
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
}

rpc_toolkit::reflect_ts!(UpdateSmtpServerParams);

/// Updates the label and connection settings in one transaction.
pub async fn update(ctx: RpcContext, params: UpdateSmtpServerParams) -> Result<(), Error> {
    ctx.db.mutate(|db| update_in(db, params)).await.result
}

fn update_in(
    db: &mut DatabaseModel,
    UpdateSmtpServerParams {
        id,
        name,
        host,
        port,
        security,
        username,
        password,
    }: UpdateSmtpServerParams,
) -> Result<(), Error> {
    let host = host.trim().to_owned();
    let effective = match &password {
        Some(password) => Some(password.clone()),
        None => self::password(db, &id)?,
    };
    reject_duplicate(
        db,
        &account_key(&host, port, security, &username, effective),
        Some(&id),
    )?;
    if let Some(name) = name {
        rename_in(db, &id, name)?;
    }
    db.as_public_mut()
        .as_smtp_servers_mut()
        .as_idx_mut(&id)
        .or_not_found(&id)?
        .mutate(|server| {
            server.host = host;
            server.port = port;
            server.security = security;
            server.username = username;
            Ok(())
        })?;
    if let Some(password) = password {
        set_password(db, &id, Some(password))?;
    }
    Ok(())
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
    ctx.db
        .mutate(|db| rename_in(db, &id, name))
        .await
        .result
}

fn rename_in(db: &mut DatabaseModel, id: &SmtpServerId, name: String) -> Result<(), Error> {
    let name = name.trim().to_owned();
    if name.is_empty() {
        return Err(Error::new(
            eyre!("{}", t!("smtp.name-required")),
            ErrorKind::InvalidRequest,
        ));
    }
    reject_taken_name(db, &name, Some(id))?;
    db.as_public_mut()
        .as_smtp_servers_mut()
        .as_idx_mut(id)
        .or_not_found(id)?
        .as_name_mut()
        .ser(&name)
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
        db.as_private_mut().as_legacy_smtp_from_mut().ser(&None)?;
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
    #[arg(long, help = "help.arg.smtp-from")]
    pub from: String,
    #[arg(help = "help.arg.smtp-to")]
    pub to: String,
}

rpc_toolkit::reflect_ts!(TestSmtpServerParams);

/// Sends a test message through a stored server.
pub async fn test(
    ctx: RpcContext,
    TestSmtpServerParams { id, from, to }: TestSmtpServerParams,
) -> Result<(), Error> {
    let value = {
        let db = ctx.db.peek().await;
        let server = db
            .as_public()
            .as_smtp_servers()
            .as_idx(&id)
            .or_not_found(&id)?
            .de()?;
        value_of(&db, &id, server, from)?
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
    #[command(flatten)]
    pub from: SmtpSender,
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
    let from = from.normalized()?;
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
                    "legacySmtpFrom": null,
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
            name: None,
        };
        open_import_window(&mut db, &package).unwrap();
        let imported = import_in(&mut db, &package, original.clone(), None).unwrap();
        assert!(imported.is_some());
        assert_eq!(
            import_in(&mut db, &package, original.clone(), None).unwrap(),
            imported,
        );

        clear_assignment(&mut db, &package).unwrap();
        assert_eq!(import_in(&mut db, &package, original, None).unwrap(), None,);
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
            name: None,
        };
        assert_eq!(import_in(&mut db, &package, source, None).unwrap(), None);
        assert!(db.as_public().as_smtp_servers().keys().unwrap().is_empty());
    }

    #[test]
    fn smtp_intent_follows_the_installed_manifest() {
        let mut db = db();
        let package = "mail-app".parse().unwrap();
        let value = server("smtp.example.com");
        let id = import_server(&mut db, value.clone(), None).unwrap();
        assign_in(
            &mut db,
            &id,
            &package,
            SmtpSender::parse(&value.from).unwrap(),
        )
        .unwrap();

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
        let id = import_server(&mut db, value.clone(), None).unwrap();
        db.as_private_mut()
            .as_legacy_smtp_server_mut()
            .ser(&Some(id))
            .unwrap();
        db.as_private_mut()
            .as_legacy_smtp_from_mut()
            .ser(&Some(value.from.clone()))
            .unwrap();

        assert_eq!(SmtpRead::compat(true).read(&db, &package).unwrap(), None);
        assert_eq!(
            SmtpRead::compat(false).read(&db, &package).unwrap(),
            Some(value)
        );
    }

    #[test]
    fn imports_of_one_account_share_a_server_and_keep_their_senders() {
        let mut db = db();
        let (first, second): (PackageId, PackageId) =
            ("nextcloud".parse().unwrap(), "gitea".parse().unwrap());
        let mut value = server("smtp.example.com");
        for (package, from) in [
            (&first, "Cloud <sender@example.com>"),
            (&second, "Git <sender@example.com>"),
        ] {
            value.from = from.to_owned();
            open_import_window(&mut db, package).unwrap();
            let source = ImportSmtpSource::Value {
                value: SmtpValue {
                    host: " SMTP.Example.com ".to_owned(),
                    ..value.clone()
                },
                name: None,
            };
            import_in(&mut db, package, source, None).unwrap();
        }
        assert_eq!(db.as_public().as_smtp_servers().keys().unwrap().len(), 1);
        assert_eq!(
            resolve(&db, &first).unwrap().unwrap().from,
            "Cloud <sender@example.com>"
        );
        assert_eq!(
            resolve(&db, &second).unwrap().unwrap().from,
            "Git <sender@example.com>"
        );
    }

    #[test]
    fn imported_servers_get_distinct_labels() {
        let mut db = db();
        let first = import_server(&mut db, server("one.example.com"), None).unwrap();
        let second = import_server(&mut db, server("two.example.com"), None).unwrap();
        let named =
            import_server(&mut db, server("three.example.com"), Some("Mail".into())).unwrap();
        let again =
            import_server(&mut db, server("four.example.com"), Some(" mail ".into())).unwrap();
        let name = |id: &SmtpServerId| {
            db.as_public()
                .as_smtp_servers()
                .as_idx(id)
                .unwrap()
                .as_name()
                .de()
                .unwrap()
        };
        assert!(name(&first).starts_with("Imported "));
        assert!(name(&second).starts_with("Imported "));
        assert_ne!(name(&first), name(&second));
        assert_eq!(name(&named), "Mail");
        assert_eq!(name(&again), "mail (2)");
    }

    #[test]
    fn a_label_in_use_is_refused_ignoring_case() {
        let mut db = db();
        let id = import_server(&mut db, server("smtp.example.com"), Some("Work".into())).unwrap();
        assert!(reject_taken_name(&db, " work ", None).is_err());
        assert!(reject_taken_name(&db, "Work", Some(&id)).is_ok());
        assert!(reject_taken_name(&db, "Home", None).is_ok());
    }

    #[test]
    fn a_rejected_label_leaves_the_assigned_account_unchanged() {
        let mut db = db();
        let package = "mail-app".parse().unwrap();
        let original = server("work.example.com");
        let id = import_server(&mut db, original.clone(), Some("Work".into())).unwrap();
        import_server(&mut db, server("home.example.com"), Some("Home".into())).unwrap();
        assign_in(
            &mut db,
            &id,
            &package,
            SmtpSender::parse(&original.from).unwrap(),
        )
        .unwrap();
        let edit = UpdateSmtpServerParams {
            id: id.clone(),
            name: Some(" home ".into()),
            host: "changed.example.com".into(),
            port: 465,
            security: SmtpSecurity::Tls,
            username: "changed".into(),
            password: Some("changed-password".into()),
        };

        assert!(update_in(&mut db, edit.clone()).is_err());
        assert_eq!(resolve(&db, &package).unwrap(), Some(original));
        let label = |db: &DatabaseModel| {
            db.as_public()
                .as_smtp_servers()
                .as_idx(&id)
                .unwrap()
                .as_name()
                .de()
                .unwrap()
        };
        assert_eq!(label(&db), "Work");

        update_in(
            &mut db,
            UpdateSmtpServerParams {
                name: Some(" Office ".into()),
                ..edit
            },
        )
        .unwrap();
        assert_eq!(label(&db), "Office");
        let saved = resolve(&db, &package).unwrap().unwrap();
        assert_eq!(saved.host, "changed.example.com");
        assert_eq!(saved.password.as_deref(), Some("changed-password"));
    }

    #[test]
    fn another_password_or_account_is_not_a_duplicate() {
        let mut db = db();
        let value = server("smtp.example.com");
        let id = import_server(&mut db, value.clone(), None).unwrap();
        let key = |host: &str, username: &str, password: &str| {
            account_key(
                host,
                value.port,
                value.security,
                username,
                Some(password.to_owned()),
            )
        };
        assert!(
            reject_duplicate(
                &db,
                &key("SMTP.example.com ", "sender", "example-password"),
                None
            )
            .is_err()
        );
        assert!(
            reject_duplicate(
                &db,
                &key("smtp.example.com", "sender", "example-password"),
                Some(&id)
            )
            .is_ok()
        );
        assert!(
            reject_duplicate(
                &db,
                &key("smtp.example.com", "sender", "other-password"),
                None
            )
            .is_ok()
        );
        assert!(
            reject_duplicate(
                &db,
                &key("smtp.example.com", "other", "example-password"),
                None
            )
            .is_ok()
        );
    }

    #[test]
    fn a_sender_composes_the_address_recipients_see() {
        let sender = |name: Option<&str>| SmtpSender {
            name: name.map(str::to_owned),
            account: " news ".to_owned(),
            domain: "example.com ".to_owned(),
        };
        assert_eq!(
            sender(Some(" Example News "))
                .normalized()
                .unwrap()
                .address()
                .unwrap(),
            "Example News <news@example.com>"
        );
        assert_eq!(
            sender(Some("")).normalized().unwrap().address().unwrap(),
            "news@example.com"
        );
        assert_eq!(
            sender(Some("Smith, Jo"))
                .normalized()
                .unwrap()
                .address()
                .unwrap(),
            "\"Smith, Jo\" <news@example.com>"
        );
        assert!(
            SmtpSender {
                name: None,
                account: "news".to_owned(),
                domain: "not a domain".to_owned(),
            }
            .normalized()
            .is_err()
        );
        assert_eq!(
            SmtpSender::parse("Example News <news@example.com>").unwrap(),
            sender(Some("Example News")).normalized().unwrap()
        );
    }

    #[test]
    fn a_sender_with_a_multiline_name_is_rejected() {
        assert!(
            SmtpSender {
                name: Some("Example\nNews".to_owned()),
                account: "news".to_owned(),
                domain: "example.com".to_owned(),
            }
            .normalized()
            .is_err()
        );
    }

    #[test]
    fn a_legacy_import_sends_as_the_server_wide_setting_or_its_custom_from() {
        let mut db = db();
        let value = server("smtp.example.com");
        let id = import_server(&mut db, value, None).unwrap();
        db.as_private_mut()
            .as_legacy_smtp_server_mut()
            .ser(&Some(id))
            .unwrap();
        db.as_private_mut()
            .as_legacy_smtp_from_mut()
            .ser(&Some("Server <server@example.com>".to_owned()))
            .unwrap();
        let (plain, custom): (PackageId, PackageId) =
            ("plain".parse().unwrap(), "custom".parse().unwrap());
        for (package, from) in [(&plain, None), (&custom, Some("App <app@example.com>"))] {
            open_import_window(&mut db, package).unwrap();
            import_in(
                &mut db,
                package,
                ImportSmtpSource::LegacySystem,
                from.map(str::to_owned),
            )
            .unwrap();
        }
        assert_eq!(
            resolve(&db, &plain).unwrap().unwrap().from,
            "Server <server@example.com>"
        );
        assert_eq!(
            resolve(&db, &custom).unwrap().unwrap().from,
            "App <app@example.com>"
        );
    }
}
