use std::collections::BTreeMap;

use chrono::Utc;
use clap::Parser;
use exver::{Version, VersionRange};
use imbl_value::InternedString;
use itertools::Itertools;
use rpc_toolkit::{Context, HandlerExt, ParentHandler, from_fn_async};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::context::CliContext;
use crate::prelude::*;
use crate::registry::context::RegistryContext;
use crate::registry::device_info::DeviceInfo;
use crate::registry::os::index::OsVersionInfo;
use crate::registry::upstream::WRITES_INDEX;
use crate::s9pk::git_hash::GitHash;
use crate::s9pk::manifest::LocaleString;
use crate::sign::AnyVerifyingKey;
use crate::util::serde::{HandlerExtSerde, WithIoFormat, display_serializable};

pub mod signer;

pub fn version_api<C: Context>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "add",
            from_fn_async(add_version)
                .with_metadata(WRITES_INDEX, Value::Bool(true))
                .with_metadata("admin", Value::Bool(true))
                .with_metadata("get_signer", Value::Bool(true))
                .no_display()
                .with_about("about.add-os-version")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "edit",
            from_fn_async(edit_version)
                .with_metadata(WRITES_INDEX, Value::Bool(true))
                .with_metadata("admin", Value::Bool(true))
                .no_display()
                .with_about("about.edit-os-version")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "remove",
            from_fn_async(remove_version)
                .with_metadata(WRITES_INDEX, Value::Bool(true))
                .with_metadata("admin", Value::Bool(true))
                .no_display()
                .with_about("about.remove-os-version")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "signer",
            signer::signer_api::<C>().with_about("about.add-remove-list-version-signers"),
        )
        .subcommand(
            "get",
            from_fn_async(get_version)
                .with_metadata("authenticated", Value::Bool(false))
                .with_metadata("get_device_info", Value::Bool(true))
                .override_return_ts_as::<super::index::OsVersionInfoMap>()
                .with_display_serializable()
                .with_custom_display_fn(|handle, result| {
                    display_version_info(handle.params, result)
                })
                .with_about("about.get-os-versions-info")
                .with_call_remote::<CliContext>(),
        )
}

#[derive(Debug, Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[command(rename_all = "kebab-case")]
#[serde(rename_all = "camelCase")]
pub struct AddVersionParams {
    #[arg(help = "help.arg.os-version")]
    pub version: Version,
    #[arg(help = "help.arg.release-notes", value_name = "RELEASE_NOTES_OR_JSON")]
    pub release_notes: LocaleString,
    #[arg(help = "help.arg.source-version-range")]
    pub source_version: VersionRange,
    #[arg(long, help = "help.arg.os-git-hash")]
    pub git_hash: Option<GitHash>,
    #[arg(long, help = "help.arg.expected-os-git-hash")]
    pub expected_git_hash: Option<GitHash>,
    #[arg(long, help = "help.arg.os-security", action = clap::ArgAction::Set)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security: Option<bool>,
    #[arg(skip)]
    #[visit(ts(skip))]
    #[serde(rename = "__Auth_signer")]
    pub signer: Option<AnyVerifyingKey>,
}

rpc_toolkit::reflect_ts!(AddVersionParams);
rpc_toolkit::ts_export!(AddVersionParams, namespaces = [""]);

impl AddVersionParams {
    pub(super) fn from_info(version: Version, info: &OsVersionInfo) -> Self {
        Self {
            version,
            release_notes: info.release_notes.clone(),
            source_version: info.source_version.clone(),
            git_hash: info.git_hash.clone(),
            expected_git_hash: None,
            security: Some(info.security),
            signer: None,
        }
    }
}

pub async fn add_version(
    ctx: RegistryContext,
    AddVersionParams {
        version,
        release_notes,
        source_version,
        git_hash,
        expected_git_hash,
        security,
        signer,
    }: AddVersionParams,
) -> Result<(), Error> {
    ctx.db
        .mutate(|db| {
            let signer = signer
                .map(|s| db.as_index().as_signers().get_signer(&s))
                .transpose()?;
            db.as_index_mut()
                .as_os_mut()
                .as_versions_mut()
                .upsert(&version, || Ok(OsVersionInfo::default()))?
                .mutate(|i| {
                    if let Some(expected) = expected_git_hash {
                        i.require_git_hash(&expected)?;
                    }
                    i.release_notes = release_notes;
                    i.source_version = source_version;
                    if let Some(git_hash) = git_hash {
                        i.git_hash = Some(git_hash);
                    }
                    if let Some(security) = security {
                        i.security = security;
                    }
                    i.authorized.extend(signer);
                    Ok(())
                })
        })
        .await
        .result
}

/// Edits an existing release; omitted fields, assets and authorized signers remain unchanged.
#[derive(Debug, Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[command(rename_all = "kebab-case")]
#[serde(rename_all = "camelCase")]
pub struct EditVersionParams {
    #[arg(help = "help.arg.os-version")]
    pub version: Version,
    #[arg(
        long,
        help = "help.arg.release-notes",
        value_name = "RELEASE_NOTES_OR_JSON"
    )]
    pub release_notes: Option<LocaleString>,
    #[arg(long, help = "help.arg.source-version-range")]
    pub source_version: Option<VersionRange>,
    #[arg(long, help = "help.arg.os-git-hash")]
    pub git_hash: Option<GitHash>,
    #[arg(long, help = "help.arg.expected-os-git-hash")]
    pub expected_git_hash: Option<GitHash>,
    #[arg(long, help = "help.arg.os-security", action = clap::ArgAction::Set)]
    pub security: Option<bool>,
}

rpc_toolkit::reflect_ts!(EditVersionParams);
rpc_toolkit::ts_export!(EditVersionParams, namespaces = [""]);

pub async fn edit_version(
    ctx: RegistryContext,
    EditVersionParams {
        version,
        release_notes,
        source_version,
        git_hash,
        expected_git_hash,
        security,
    }: EditVersionParams,
) -> Result<(), Error> {
    ctx.db
        .mutate(|db| {
            db.as_index_mut()
                .as_os_mut()
                .as_versions_mut()
                .as_idx_mut(&version)
                .or_not_found(&version)?
                .mutate(|info| {
                    if let Some(expected) = expected_git_hash {
                        info.require_git_hash(&expected)?;
                    }
                    if let Some(release_notes) = release_notes {
                        info.release_notes = release_notes;
                    }
                    if let Some(source_version) = source_version {
                        info.source_version = source_version;
                    }
                    if let Some(git_hash) = git_hash {
                        info.git_hash = Some(git_hash);
                    }
                    if let Some(security) = security {
                        info.security = security;
                    }
                    Ok(())
                })
        })
        .await
        .result
}

#[derive(Debug, Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[command(rename_all = "kebab-case")]
#[serde(rename_all = "camelCase")]
pub struct RemoveVersionParams {
    #[arg(help = "help.arg.os-version")]
    pub version: Version,
}

rpc_toolkit::reflect_ts!(RemoveVersionParams);
rpc_toolkit::ts_export!(RemoveVersionParams, namespaces = [""]);

pub async fn remove_version(
    ctx: RegistryContext,
    RemoveVersionParams { version }: RemoveVersionParams,
) -> Result<(), Error> {
    ctx.db
        .mutate(|db| {
            db.as_index_mut()
                .as_os_mut()
                .as_versions_mut()
                .remove(&version)?;
            Ok(())
        })
        .await
        .result
}

#[derive(Debug, Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[command(rename_all = "kebab-case")]
#[serde(rename_all = "camelCase")]
pub struct GetOsVersionParams {
    #[arg(long = "src", help = "help.arg.source-version")]
    pub source_version: Option<Version>,
    #[arg(long, help = "help.arg.target-version-range")]
    pub target_version: Option<VersionRange>,
    #[arg(long = "id", help = "help.arg.server-id")]
    server_id: Option<String>,
    #[arg(long, help = "help.arg.platform")]
    pub(crate) platform: Option<InternedString>,
    #[visit(ts(skip))]
    #[arg(skip)]
    #[serde(rename = "__DeviceInfo_device_info")]
    pub device_info: Option<DeviceInfo>,
}

rpc_toolkit::reflect_ts!(GetOsVersionParams);
rpc_toolkit::ts_export!(GetOsVersionParams, namespaces = [""]);

pub async fn get_version(
    ctx: RegistryContext,
    GetOsVersionParams {
        source_version: source,
        target_version: target,
        server_id,
        platform,
        device_info,
    }: GetOsVersionParams,
) -> Result<Value, Error> {
    let source = source.or_else(|| device_info.as_ref().map(|d| d.os.version.clone()));
    let platform = platform.or_else(|| device_info.as_ref().map(|d| d.os.platform.clone()));
    if let (Some(server_id), Some(arch)) = (server_id, &platform) {
        const MAX_SERVER_ID_LEN: usize = 256;
        if server_id.len() <= MAX_SERVER_ID_LEN {
            let created_at = Utc::now().to_rfc3339();
            let arch = arch.to_string();
            let os_version = source.as_ref().map(|v| v.to_string());
            let ctx = ctx.clone();
            tokio::task::spawn_blocking(move || {
                ctx.metrics_db.mutate(|conn| {
                    if let Err(e) = conn.execute(
                        concat!(
                            "INSERT INTO user_activity ",
                            "(created_at, server_id, arch, os_version) ",
                            "VALUES (?1, ?2, ?3, ?4)"
                        ),
                        params![created_at, server_id, arch, os_version],
                    ) {
                        warn!("failed to record user activity metric: {e}");
                    }
                });
            });
        }
    }
    select_versions(
        ctx.db.peek().await.as_index().as_os(),
        source.as_ref(),
        target.as_ref(),
        platform.as_ref(),
    )
}

pub(crate) fn select_versions(
    index: &Model<crate::registry::os::index::OsIndex>,
    source: Option<&Version>,
    target: Option<&VersionRange>,
    platform: Option<&InternedString>,
) -> Result<Value, Error> {
    let res = to_value::<BTreeMap<Version, OsVersionInfo>>(
        &index
            .clone()
            .into_versions()
            .into_entries()?
            .into_iter()
            .map(|(v, i)| i.de().map(|i| (v, i)))
            .filter_ok(|(version, info)| {
                platform.map_or(true, |p| info.squashfs.contains_key(p))
                    && target.map_or(true, |t| version.satisfies(t))
                    && source.map_or(true, |s| s.satisfies(&info.source_version))
            })
            .collect::<Result<_, _>>()?,
    )?;
    Ok(res)
}

pub fn display_version_info<T>(params: WithIoFormat<T>, info: Value) -> Result<(), Error> {
    use prettytable::*;

    let info = from_value::<BTreeMap<Version, OsVersionInfo>>(info)?;

    if let Some(format) = params.format {
        return display_serializable(format, info);
    }

    let mut table = Table::new();
    table.add_row(row![bc =>
        "VERSION",
        "RELEASE NOTES",
        "GIT HASH",
        "SECURITY",
        "ISO PLATFORMS",
        "IMG PLATFORMS",
        "SQUASHFS PLATFORMS",
    ]);
    for (version, info) in &info {
        table.add_row(row![
            &version.to_string(),
            &info.release_notes.clone().localized(None),
            info.git_hash.as_deref().unwrap_or("N/A"),
            info.security,
            &info.iso.keys().into_iter().join(", "),
            &info.img.keys().into_iter().join(", "),
            &info.squashfs.keys().into_iter().join(", "),
        ]);
    }
    print_table(&table)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use imbl_value::json;

    use super::*;

    #[test]
    fn publication_accepts_release_metadata_from_cli_and_rpc() {
        let params = AddVersionParams::try_parse_from([
            "add",
            "0.4.0.5",
            "Notes",
            ">=0.4.0",
            "--git-hash",
            "0123456789abcdef",
            "--security",
            "true",
        ])
        .unwrap();
        let value = to_value(&params).unwrap();
        assert!(value.get("headline").is_none());
        assert_eq!(value["releaseNotes"].as_str(), Some("Notes"));
        assert_eq!(value["gitHash"].as_str(), Some("0123456789abcdef"));
        assert_eq!(value["security"].as_bool(), Some(true));
        let params: AddVersionParams = from_value(value).unwrap();
        assert_eq!(params.git_hash.as_deref(), Some("0123456789abcdef"));
        assert_eq!(params.security, Some(true));
        assert!(
            AddVersionParams::try_parse_from(["add", "0.4.0.5", "Notes", "*", "--security"])
                .is_err()
        );
    }

    #[test]
    fn publication_without_metadata_leaves_it_out_of_the_request() {
        let cli = AddVersionParams::try_parse_from(["add", "0.4.0.5", "Notes", ">=0.4.0"]).unwrap();
        assert!(cli.git_hash.is_none());
        assert!(cli.security.is_none());
        assert!(to_value(&cli).unwrap().get("security").is_none());
        let rpc: AddVersionParams = from_value(json!({
            "version": "0.4.0.5", "releaseNotes": "Notes", "sourceVersion": ">=0.4.0",
        }))
        .unwrap();
        assert!(rpc.git_hash.is_none());
        assert!(rpc.security.is_none());
        let explicit: AddVersionParams = from_value(json!({
            "version": "0.4.0.5", "releaseNotes": "Notes", "sourceVersion": ">=0.4.0",
            "security": false,
        }))
        .unwrap();
        assert_eq!(explicit.security, Some(false));
        assert_eq!(to_value(&explicit).unwrap()["security"], json!(false));
    }

    #[test]
    fn add_version_uses_locale_string_for_cli_rpc_and_promotion() {
        for notes in [
            json!("English notes"),
            json!({ "en_US": "English notes", "pl_PL": "Polskie informacje" }),
        ] {
            let argument = serde_json::to_string(&notes).unwrap();
            let cli = AddVersionParams::try_parse_from(["add", "0.4.0.5", &argument, "*"]).unwrap();
            let rpc: AddVersionParams = from_value(json!({
                "version": "0.4.0.5",
                "releaseNotes": notes,
                "sourceVersion": "*",
            }))
            .unwrap();
            assert_eq!(to_value(&cli).unwrap(), to_value(&rpc).unwrap());
            assert_eq!(to_value(&cli).unwrap()["releaseNotes"], notes);
        }
        let plain =
            AddVersionParams::try_parse_from(["add", "0.4.0.5", "English notes", "*"]).unwrap();
        assert_eq!(
            plain.release_notes,
            LocaleString::Translated("English notes".into())
        );
    }

    #[test]
    fn edits_accept_partial_metadata_from_cli_and_rpc() {
        let cli = EditVersionParams::try_parse_from(["edit", "0.4.0.5"]).unwrap();
        let rpc: EditVersionParams = from_value(json!({ "version": "0.4.0.5" })).unwrap();
        assert_eq!(to_value(&cli).unwrap(), to_value(&rpc).unwrap());
        assert!(cli.security.is_none());

        for security in ["true", "false"] {
            let notes = r#"{"en_US":"Notes","pl_PL":"Informacje"}"#;
            let cli = EditVersionParams::try_parse_from([
                "edit",
                "0.4.0.5",
                "--release-notes",
                notes,
                "--source-version",
                ">=0.4.0.1",
                "--git-hash",
                "new-build",
                "--expected-git-hash",
                "old-build",
                "--security",
                security,
            ])
            .unwrap();
            let rpc: EditVersionParams = from_value(json!({
                "version": "0.4.0.5",
                "releaseNotes": { "en_US": "Notes", "pl_PL": "Informacje" },
                "sourceVersion": ">=0.4.0.1",
                "gitHash": "new-build",
                "expectedGitHash": "old-build",
                "security": security == "true",
            }))
            .unwrap();
            assert_eq!(to_value(&cli).unwrap(), to_value(&rpc).unwrap());
            assert_eq!(cli.security, Some(security == "true"));
        }
    }

    #[test]
    fn translated_notes_capability_is_visible_in_cli_help() {
        use clap::CommandFactory;
        let help = AddVersionParams::command().render_long_help().to_string();
        assert!(help.contains("<RELEASE_NOTES_OR_JSON>"));
    }
}
