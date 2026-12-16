use std::collections::{BTreeMap, BTreeSet};

use axum::Router;
use axum::extract::Request;
use axum::http::{StatusCode, Uri};
use axum::response::Redirect;
use futures::future::ready;
use imbl_value::InternedString;
use rpc_toolkit::{Context, HandlerExt, ParentHandler, Server, from_fn_async};
use serde::{Deserialize, Serialize};
use url::{Host, Url};

use crate::context::CliContext;
use crate::middleware::auth::Auth;
use crate::middleware::auth::session::RpcSessionUpgrader;
use crate::middleware::cors;
use crate::net::http::request_authority;
use crate::net::static_server::{bad_request, not_found, server_error};
use crate::net::utils::is_global_ip;
use crate::prelude::*;
use crate::registry::context::RegistryContext;
use crate::registry::device_info::DeviceInfoMiddleware;
use crate::registry::os::index::OsIndex;
use crate::registry::package::index::{PackageIndex, Requester, RequesterParams};
use crate::registry::reader::ReaderKey;
use crate::registry::signer::SignerInfo;
use crate::rpc_continuations::{Guid, RpcContinuations};
use crate::s9pk::manifest::LocaleString;
use crate::util::DataUrl;
use crate::util::serde::HandlerExtSerde;

pub mod admin;
pub mod asset;
mod cli_identity;
mod compat;
pub mod context;
pub mod db;
pub mod device_info;
pub mod health;
pub mod history;
pub mod info;
pub mod locales;
pub mod metrics;
mod migrations;
pub mod mirror;
pub mod os;
pub mod package;
pub mod reader;
pub mod signer;
pub mod sync;
pub mod upstream;

#[cfg(test)]
pub(crate) mod tests;

#[derive(Debug, Default, Deserialize, Serialize, HasModel)]
#[serde(rename_all = "camelCase")]
#[model = "Model<Self>"]
pub struct RegistryDatabase {
    #[serde(default)]
    pub server_identity_key: crate::sign::instance::StoredIdentityKey,
    #[serde(default)]
    pub migrations: BTreeSet<InternedString>,
    pub admins: BTreeSet<Guid>,
    pub index: FullIndex,
}

impl RegistryDatabase {
    pub fn init() -> Self {
        Self {
            migrations: migrations::MIGRATIONS
                .iter()
                .map(|m| m.name().into())
                .collect(),
            ..Default::default()
        }
    }
}

#[derive(Debug, Default, Deserialize, Serialize, HasModel, VisitFields)]
#[serde(rename_all = "camelCase")]
#[model = "Model<Self>"]
pub struct FullIndex {
    pub name: Option<String>,
    pub icon: Option<DataUrl<'static>>,
    pub description: Option<LocaleString>,
    /// Locale registry-owned `LocaleString`s fall back to when a requested one is missing.
    #[serde(default)]
    pub default_locale: Option<InternedString>,
    pub package: PackageIndex,
    pub os: OsIndex,
    pub signers: BTreeMap<Guid, SignerInfo>,
    #[serde(default)]
    pub trust_signers: BTreeSet<Guid>,
    /// Keys allowed to read the private s9pks that list them. Admin-only.
    #[serde(default)]
    pub readers: BTreeMap<Guid, ReaderKey>,
}

rpc_toolkit::reflect_ts!(FullIndex);
rpc_toolkit::ts_export!(FullIndex, namespaces = [""]);

impl Model<FullIndex> {
    /// Drops what the requester cannot see, and the reader directory for non-admins.
    pub fn retain_visible(&mut self, requester: Option<&Requester>) -> Result<(), Error> {
        self.as_package_mut().retain_visible(requester)?;
        if !requester.is_some_and(|requester| requester.admin) {
            self.as_readers_mut().ser(&BTreeMap::new())?;
        }
        Ok(())
    }

    pub(crate) fn retain_registered_package_signatures(&mut self) -> Result<(), Error> {
        let signers = self.as_signers().de()?;
        self.as_package_mut().mutate(|packages| {
            packages.retain_registered_signatures(&signers);
            Ok(())
        })
    }

    /// Resolves every `LocaleString` with `LocaleString::localize_for` and its owner's default.
    pub fn localize_for(&mut self, locale: Option<&str>) -> Result<(), Error> {
        let default = self.as_default_locale().de()?;
        self.for_each_unpackaged_locale_string(&mut |s| {
            s.localize_for(locale, default.as_deref())
        })?;
        for (_, package) in self.as_package_mut().as_packages_mut().as_entries_mut()? {
            for (_, version) in package.as_versions_mut().as_entries_mut()? {
                version.localize_for(locale)?;
            }
        }
        Ok(())
    }

    /// Visits every `LocaleString` outside `PackageIndex.packages`.
    pub(crate) fn for_each_unpackaged_locale_string(
        &mut self,
        f: &mut impl FnMut(&mut LocaleString),
    ) -> Result<(), Error> {
        self.as_description_mut()
            .mutate(|d| Ok(d.iter_mut().for_each(&mut *f)))?;
        for (_, category) in self.as_package_mut().as_categories_mut().as_entries_mut()? {
            category.as_name_mut().mutate(|n| Ok(f(n)))?;
        }
        for (_, version) in self.as_os_mut().as_versions_mut().as_entries_mut()? {
            version.as_release_notes_mut().mutate(|n| Ok(f(n)))?;
        }
        Ok(())
    }
}

pub async fn get_full_index(
    ctx: RegistryContext,
    params: RequesterParams,
) -> Result<FullIndex, Error> {
    let db = ctx.db.peek().await;
    let requester = params.requester(&db)?;
    let mut index = db.into_index();
    index.retain_visible(requester.as_ref())?;
    index.de()
}

pub fn registry_api<C: Context>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "index",
            from_fn_async(get_full_index)
                .with_metadata("authenticated", Value::Bool(false))
                .with_metadata("get_signer", Value::Bool(true))
                .with_display_serializable()
                .with_about("about.list-registry-info-packages")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "info",
            info::info_api::<C>().with_about("about.commands-registry-info"),
        )
        .subcommand(
            "os",
            os::os_api::<C>().with_about("about.commands-os-assets-versions"),
        )
        .subcommand(
            "package",
            package::package_api::<C>().with_about("about.commands-index-add-get-packages"),
        )
        .subcommand(
            "admin",
            admin::admin_api::<C>().with_about("about.commands-add-list-admins-signers"),
        )
        .subcommand(
            "db",
            db::db_api::<C>().with_about("about.commands-registry-db"),
        )
        .subcommand(
            "metrics",
            metrics::metrics_api::<C>().with_about("about.commands-registry-metrics"),
        )
}

pub(crate) fn registry_server(ctx: RegistryContext) -> rpc_toolkit::HttpServer<RegistryContext> {
    Server::new(move || ready(Ok(ctx.clone())), registry_api())
        .middleware(upstream::MirrorGuard)
        .middleware(Auth::new().with_local_auth().with_signature_auth())
        .middleware(DeviceInfoMiddleware::new())
}

async fn marketplace_redirect(req: Request) -> Result<Redirect, StatusCode> {
    let request_scheme = req
        .headers()
        .get("x-forwarded-proto")
        .map(|value| value.to_str())
        .transpose()
        .map_err(|_| StatusCode::BAD_REQUEST)?
        .or(req.uri().scheme_str())
        .unwrap_or("http");
    if !matches!(request_scheme, "http" | "https") {
        return Err(StatusCode::BAD_REQUEST);
    }
    let authority = request_authority(&req).ok_or(StatusCode::BAD_REQUEST)?;
    // Local Network Access can permit HTTP to LAN registries.
    let http_eligible = match Host::parse(authority.host()) {
        Ok(Host::Domain(host)) => {
            let domain = host.strip_suffix('.').unwrap_or(&host);
            matches!(domain, "local" | "localhost")
                || domain.ends_with(".local")
                || domain.ends_with(".localhost")
                || domain.ends_with(".onion")
        }
        Ok(Host::Ipv4(ip)) => !is_global_ip(ip.into()),
        Ok(Host::Ipv6(ip)) => !is_global_ip(ip.into()),
        Err(_) => false,
    };
    let scheme = if http_eligible {
        request_scheme
    } else {
        "https"
    };
    let registry = Uri::builder()
        .scheme(scheme)
        .authority(authority)
        .path_and_query("/")
        .build()
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    let mut marketplace = Url::parse("https://marketplace.start9.com/").unwrap();
    marketplace
        .query_pairs_mut()
        .append_pair("registry", &registry.to_string());
    Ok(Redirect::temporary(marketplace.as_str()))
}

pub fn registry_router(ctx: RegistryContext) -> Router {
    use axum::extract as x;
    use axum::routing::{any, get};
    let server = registry_server(ctx.clone());
    let plaintext = get({
        let ctx = ctx.clone();
        move |x::Path(path): x::Path<String>, ws: rpc_toolkit::RpcWebSocketUpgrade| async move {
            match Guid::from(&path) {
                None => bad_request(),
                Some(guid) => {
                    crate::middleware::auth::session::redeem_plaintext_continuation(
                        &ctx.rpc_continuations,
                        guid,
                        ws,
                    )
                    .await
                }
            }
        }
    });
    let encrypted = get({
        let ctx = ctx.clone();
        move |x::Path(path): x::Path<String>, request: x::Request| async move {
            match Guid::from(&path) {
                None => bad_request(),
                Some(guid) => {
                    crate::middleware::auth::session::redeem_encrypted_continuation(
                        &ctx,
                        &ctx.rpc_continuations,
                        guid,
                        request,
                    )
                    .await
                }
            }
        }
    });
    Router::new()
        .route("/", get(marketplace_redirect))
        .route(
            "/health",
            get({
                let ctx = ctx.clone();
                move || async move { health::health(&ctx).await }
            }),
        )
        .route("/rpc/{*path}", any(server.clone()).layer(cors::layer()))
        .route(RpcSessionUpgrader::PATH, RpcSessionUpgrader::route(server))
        .route(
            &format!("/{}/{{*path}}", package::icon::ICON_PATH),
            get({
                let ctx = ctx.clone();
                move |x::Path(path): x::Path<String>, request: x::Request| async move {
                    package::icon::stored_icon(&ctx, &path, request).await
                }
            }),
        )
        .route(
            &format!("{}/{{*path}}", RpcSessionUpgrader::PATH),
            encrypted,
        )
        .route(
            &format!("{}/{{*path}}", RpcContinuations::LEGACY_WS_PATH),
            plaintext,
        )
        .route(
            "/rest/rpc/{*path}",
            any({
                let ctx = ctx.clone();
                move |request: x::Request| async move {
                    let path = request
                        .uri()
                        .path()
                        .strip_prefix("/rest/rpc/")
                        .unwrap_or_default();
                    match Guid::from(&path) {
                        None => {
                            tracing::debug!("No Guid Path");
                            bad_request()
                        }
                        Some(guid) => match ctx.rpc_continuations.get_rest_handler(&guid).await {
                            None => not_found(),
                            Some(cont) => cont(request).await.unwrap_or_else(server_error),
                        },
                    }
                }
            }),
        )
}
