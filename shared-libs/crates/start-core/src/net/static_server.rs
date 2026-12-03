use std::cmp::min;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use async_compression::tokio::bufread::GzipEncoder;
use axum::Router;
use axum::body::Body;
use axum::extract::{self as x, Request};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, any, get};
use base64::Engine;
use base64::display::Base64Display;
use digest::Digest;
use futures::future::ready;
use http::header::{
    ACCEPT_ENCODING, ACCEPT_RANGES, CACHE_CONTROL, CONNECTION, CONTENT_ENCODING, CONTENT_LENGTH,
    CONTENT_RANGE, CONTENT_TYPE, ETAG, IF_NONE_MATCH, RANGE, VARY,
};
use http::request::Parts as RequestParts;
use http::{HeaderValue, Method, StatusCode};
use imbl_value::InternedString;
use include_dir::Dir;
use new_mime_guess::MimeGuess;
use openssl::hash::MessageDigest;
use openssl::x509::X509;
use rpc_toolkit::{Context, HttpServer, ParentHandler, Server};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, BufReader};
use tokio_util::io::ReaderStream;
use url::Url;

use crate::context::{DiagnosticContext, InitContext, RpcContext, SetupContext};
use crate::hostname::ServerHostname;
use crate::middleware::auth::Auth;
use crate::middleware::auth::signature::{
    LoginMetadata, SignatureAuthContext, SignatureAuthorizationContext, SigningContext,
    verify_request_signature,
};
use crate::middleware::cors;
use crate::middleware::db::{SyncDb, SyncDbHeaderCompat};
use crate::middleware::json::RequireJson;
use crate::net::http::request_authority;
use crate::prelude::*;
use crate::registry::package::icon::{is_icon_url, request_icon};
use crate::rpc_continuations::{Guid, RpcContinuations};
use crate::s9pk::S9pk;
use crate::s9pk::merkle_archive::file_contents::FileContents;
use crate::s9pk::merkle_archive::source::FileSource;
use crate::s9pk::merkle_archive::source::encrypted::KeyStreamSource;
use crate::s9pk::merkle_archive::source::http::HttpSource;
use crate::s9pk::merkle_archive::source::multi_cursor_file::MultiCursorFile;
use crate::sign::Signer;
use crate::sign::commitment::merkle_archive::MerkleArchiveCommitment;
use crate::trusted_keys::Registries;
use crate::trusted_keys::connection::connected_registry_urls;
use crate::util::io::{maybe_open_file, open_file};
use crate::util::serde::BASE64;
use crate::{PackageId, main_api};

const NOT_FOUND: &str = "Not Found";
const METHOD_NOT_ALLOWED: &[u8] = b"Method Not Allowed";
const NOT_AUTHORIZED: &[u8] = b"Not Authorized";
const INTERNAL_SERVER_ERROR: &str = "Internal Server Error";
const IMMUTABLE_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";
const REVALIDATE_CACHE_CONTROL: &str = "no-cache";
const PRIVATE_IMMUTABLE_CACHE_CONTROL: &str = "private, max-age=31536000, immutable";
const IMMUTABLE_ASSETS_MANIFEST: &str = "immutable-assets.txt";

pub const EMPTY_DIR: Dir<'_> = Dir::new("", &[]);

pub trait UiContext: SignatureAuthContext + AsRef<RpcContinuations> + Clone + Sized {
    fn ui_dir() -> &'static Dir<'static>;
    fn api() -> ParentHandler<Self>;
    fn middleware(server: Server<Self>) -> HttpServer<Self>;
    fn extend_router(self, router: Router) -> Router {
        router
    }
    /// RPC, continuation, and optional protocol routes, before UI resources.
    fn rpc_server_routes(self, server: HttpServer<Self>) -> Router {
        session_rpc_router(self, server.clone(), any(server))
    }
    /// Applies layers after the UI fallback is installed.
    fn apply_outer_layers(self, router: Router) -> Router {
        router
    }
}

pub static UI_CELL: OnceLock<Dir<'static>> = OnceLock::new();

impl UiContext for RpcContext {
    fn ui_dir() -> &'static Dir<'static> {
        UI_CELL.get().unwrap_or(&EMPTY_DIR)
    }
    fn api() -> ParentHandler<Self> {
        main_api()
    }
    fn middleware(server: Server<Self>) -> HttpServer<Self> {
        server
            .middleware(
                Auth::new()
                    .with_local_auth()
                    .with_bearer_auth()
                    .with_signature_auth(),
            )
            .middleware(SyncDb::new())
            .middleware(SyncDbHeaderCompat::default())
    }
    fn rpc_server_routes(self, server: HttpServer<Self>) -> Router {
        let mcp = crate::mcp::router(self.clone(), server.clone())
            .unwrap_or_else(|e| {
                tracing::error!("MCP endpoint unavailable: {e}");
                tracing::debug!("{e:?}");
                Router::new()
            })
            .layer(cors::layer());
        session_rpc_router(self, server.clone(), any(server).layer(cors::layer())).merge(mcp)
    }
    fn extend_router(self, router: Router) -> Router {
        router
            .nest("/s9pk", s9pk_router(self.clone()))
            .route("/registry/icons/{url}", {
                let ctx = self.clone();
                get(|x::Path(url): x::Path<Url>, request: Request| async move {
                    if_authorized(&ctx, request, |_| async {
                        let registries = ctx
                            .db
                            .peek()
                            .await
                            .as_public()
                            .as_server_info()
                            .as_registries()
                            .de()?;
                        let (client, signer) = if is_registry_icon(&registries, &url) {
                            (ctx.client.get_without_redirects(), Some(ctx.signing_key()?))
                        } else {
                            (ctx.client.get(), None)
                        };
                        registry_icon_response(client, url, signer.as_ref()).await
                    })
                    .await
                    .unwrap_or_else(server_error)
                })
            })
            .route("/static/local-root-ca.crt", {
                let ctx = self.clone();
                get(move || {
                    let ctx = ctx.clone();
                    async move {
                        ctx.account
                            .peek(|account| cert_send(&account.root_ca_cert, &account.hostname))
                    }
                })
            })
            .route("/manifest.webmanifest", {
                let ctx = self.clone();
                get(move || {
                    let ctx = ctx.clone();
                    async move {
                        ctx.account
                            .peek(|account| webmanifest_send(Self::ui_dir(), &account.hostname))
                    }
                })
            })
            .route(
                "/static/local-root-ca.mobileconfig",
                get(move || {
                    let ctx = self.clone();
                    async move {
                        ctx.account.peek(|account| {
                            mobileconfig_send(&account.root_ca_cert, &account.hostname)
                        })
                    }
                }),
            )
    }
    fn apply_outer_layers(self, router: Router) -> Router {
        crate::net::domain_redirect::redirect_service_domains(self, router)
    }
}

impl UiContext for InitContext {
    fn ui_dir() -> &'static Dir<'static> {
        UI_CELL.get().unwrap_or(&EMPTY_DIR)
    }
    fn api() -> ParentHandler<Self> {
        main_api()
    }
    fn middleware(server: Server<Self>) -> HttpServer<Self> {
        server.middleware(RequireJson)
    }
    fn apply_outer_layers(self, router: Router) -> Router {
        local_hosts_only(router)
    }
}

impl UiContext for DiagnosticContext {
    fn ui_dir() -> &'static Dir<'static> {
        UI_CELL.get().unwrap_or(&EMPTY_DIR)
    }
    fn api() -> ParentHandler<Self> {
        main_api().with_metadata("authenticated", Value::Bool(false))
    }
    fn middleware(server: Server<Self>) -> HttpServer<Self> {
        server
            .middleware(RequireJson)
            .middleware(Auth::new().with_local_auth().with_shadow_password_auth())
    }
    fn apply_outer_layers(self, router: Router) -> Router {
        local_hosts_only(router)
    }
}

pub static SETUP_WIZARD_CELL: OnceLock<Dir<'static>> = OnceLock::new();

impl UiContext for SetupContext {
    fn ui_dir() -> &'static Dir<'static> {
        SETUP_WIZARD_CELL.get().unwrap_or(&EMPTY_DIR)
    }
    fn api() -> ParentHandler<Self> {
        main_api()
    }
    fn middleware(server: Server<Self>) -> HttpServer<Self> {
        server.middleware(RequireJson)
    }
    fn apply_outer_layers(self, router: Router) -> Router {
        local_hosts_only(router)
    }
}

#[derive(Clone)]
struct LocalUiHost(InternedString);

/// The bootstrap proof name must match the validated request authority.
pub(crate) fn local_ui_identity(extensions: &http::Extensions) -> Result<InternedString, Error> {
    extensions
        .get::<LocalUiHost>()
        .map(|name| name.0.clone())
        .ok_or_else(|| {
            Error::new(
                eyre!("{}", t!("net.static-server.unrecognized-host")),
                ErrorKind::InvalidSignature,
            )
        })
}

/// Serves requests addressed to an IP address, `localhost`, or a `.local` name.
pub(crate) fn local_hosts_only(router: Router) -> Router {
    router.layer(axum::middleware::from_fn(
        |mut request: Request, next: axum::middleware::Next| async move {
            let name = request_authority(&request)
                .map(|authority| authority.host().to_owned())
                .filter(|host| is_local_host(host));
            if let Some(name) = name {
                request
                    .extensions_mut()
                    .insert(LocalUiHost(InternedString::intern(&name)));
                next.run(request).await
            } else {
                (
                    StatusCode::FORBIDDEN,
                    [(CONTENT_TYPE, "text/plain; charset=utf-8")],
                    t!("net.static-server.unrecognized-host").into_owned(),
                )
                    .into_response()
            }
        },
    ))
}

fn is_local_host(host: &str) -> bool {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<std::net::IpAddr>()
        .is_ok()
        || host.eq_ignore_ascii_case("localhost")
        || host
            .strip_suffix('.')
            .unwrap_or(host)
            .rsplit_once('.')
            .is_some_and(|(_, tld)| tld.eq_ignore_ascii_case("local"))
}

/// Encrypted RPC and legacy-compatible continuation routes.
pub fn session_rpc_router<C>(ctx: C, server: HttpServer<C>, rpc: MethodRouter) -> Router
where
    C: crate::middleware::auth::signature::SignatureAuthContext
        + Clone
        + AsRef<RpcContinuations>
        + Sync,
{
    use crate::middleware::auth::session::{RpcSessionUpgrader, redeem_encrypted_continuation};

    rpc_router(ctx.clone(), rpc)
        .route(RpcSessionUpgrader::PATH, RpcSessionUpgrader::route(server))
        .route(
            &format!("{}/{{guid}}", RpcSessionUpgrader::PATH),
            any(
                move |x::Path(guid): x::Path<Guid>, request: x::Request| async move {
                    redeem_encrypted_continuation(&ctx, ctx.as_ref(), guid, request).await
                },
            ),
        )
}

pub fn rpc_router<C: Context + Clone + AsRef<RpcContinuations>>(
    ctx: C,
    rpc: MethodRouter,
) -> Router {
    let continuation = any({
        let ctx = ctx.clone();
        move |x::Path(guid): x::Path<Guid>, ws: axum::extract::ws::WebSocketUpgrade| async move {
            crate::middleware::auth::session::redeem_plaintext_continuation(ctx.as_ref(), guid, ws)
                .await
        }
    });
    Router::new()
        .route("/rpc/{*path}", rpc)
        .route(
            &format!("{}/{{guid}}", RpcContinuations::LEGACY_WS_PATH),
            continuation,
        )
        .route(
            "/rest/rpc/{guid}",
            any({
                let ctx = ctx.clone();
                move |x::Path(guid): x::Path<Guid>, request: x::Request| async move {
                    match AsRef::<RpcContinuations>::as_ref(&ctx)
                        .get_rest_handler(&guid)
                        .await
                    {
                        None => not_found(),
                        Some(cont) => cont(request).await.unwrap_or_else(rest_continuation_error),
                    }
                }
            }),
        )
}

/// Matches an exact path listed in `immutable-assets.txt`.
pub fn is_ui_asset_immutable(ui_dir: &Dir<'_>, path: &Path) -> bool {
    let Some(path) = path.to_str() else {
        return false;
    };
    ui_dir
        .get_file(IMMUTABLE_ASSETS_MANIFEST)
        .and_then(|file| std::str::from_utf8(file.contents()).ok())
        .is_some_and(|assets| assets.lines().any(|asset| asset == path))
}

/// Matches paths whose final segment has no extension.
pub fn is_ui_route(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .is_some_and(|name| !name.contains('.'))
}

fn serve_ui(req: Request, ui_dir: &'static Dir<'static>) -> Result<Response, Error> {
    let (request_parts, _body) = req.into_parts();
    match &request_parts.method {
        &Method::GET | &Method::HEAD => {
            let uri_path = request_parts
                .uri
                .path()
                .strip_prefix('/')
                .unwrap_or(request_parts.uri.path());

            let file = ui_dir.get_file(uri_path).or_else(|| {
                is_ui_route(uri_path)
                    .then(|| ui_dir.get_file("index.html"))
                    .flatten()
            });

            match file {
                Some(file) => FileData::from_embedded(&request_parts, file, ui_dir)
                    .into_response(&request_parts),
                None => Ok(not_found()),
            }
        }
        _ => Ok(method_not_allowed()),
    }
}

/// Hardening headers on every UI-origin response. The CSP is the backstop
/// that keeps an XSS from exfiltrating or persistently abusing the enrolled
/// signing key: same-origin scripts and connections only, no framing, no
/// plugin content. `'unsafe-inline'` styles are required by the `<style>`
/// tags Angular injects at runtime.
async fn add_security_headers(mut res: Response) -> Response {
    let headers = res.headers_mut();
    headers.insert(
        http::header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
             img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; \
             object-src 'none'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'",
        ),
    );
    headers.insert(
        http::header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    res
}

pub fn ui_router<C: UiContext>(ctx: C) -> Router {
    let server = C::middleware(Server::new(
        {
            let ctx = ctx.clone();
            move || ready(Ok(ctx.clone()))
        },
        C::api(),
    ));
    let router = ctx
        .clone()
        .extend_router(ctx.clone().rpc_server_routes(server))
        .fallback(any(|request: Request| async move {
            serve_ui(request, C::ui_dir()).unwrap_or_else(server_error)
        }));
    // Security headers cover responses produced by context layers.
    ctx.apply_outer_layers(router)
        .layer(axum::middleware::map_response(add_security_headers))
}

pub fn refresher() -> Router {
    Router::new().fallback(get(|request: Request| async move {
        let res = include_bytes!("./refresher.html");
        FileData {
            data: Body::from(&res[..]),
            content_range: None,
            e_tag: None,
            cache_control: Some(REVALIDATE_CACHE_CONTROL),
            encoding: None,
            len: Some(res.len() as u64),
            mime: Some("text/html".into()),
            digest: None,
        }
        .into_response(&request.into_parts().0)
        .unwrap_or_else(server_error)
    }))
}

fn s9pk_router(ctx: RpcContext) -> Router {
    Router::new()
        .route("/installed/{s9pk}", {
            let ctx = ctx.clone();
            get(
                |x::Path(s9pk): x::Path<String>, request: Request| async move {
                    if_authorized(&ctx, request, |request| async {
                        let id = s9pk
                            .strip_suffix(".s9pk")
                            .unwrap_or(&s9pk)
                            .parse::<PackageId>()?;
                        let (parts, _) = request.into_parts();
                        match FileData::from_installed_s9pk(
                            &parts,
                            &ctx.db
                                .peek()
                                .await
                                .into_public()
                                .into_package_data()
                                .into_idx(&id)
                                .or_not_found(&id)?
                                .into_s9pk()
                                .de()?,
                        )
                        .await?
                        {
                            Some(file) => file.into_response(&parts),
                            None => Ok(not_found()),
                        }
                    })
                    .await
                    .unwrap_or_else(server_error)
                },
            )
        })
        .route("/installed/{s9pk}/{*path}", {
            let ctx = ctx.clone();
            get(
                |x::Path((s9pk, path)): x::Path<(String, PathBuf)>,
                 x::RawQuery(query): x::RawQuery,
                 request: Request| async move {
                    if_authorized(&ctx, request, |request| async {
                        let id = s9pk
                            .strip_suffix(".s9pk")
                            .unwrap_or(&s9pk)
                            .parse::<PackageId>()?;
                        let installed = ctx
                            .db
                            .peek()
                            .await
                            .into_public()
                            .into_package_data()
                            .into_idx(&id)
                            .or_not_found(&id)?
                            .into_s9pk()
                            .de()?;
                        let s9pk = S9pk::deserialize(
                            &MultiCursorFile::from(open_file(&installed).await?),
                            query
                                .as_deref()
                                .map(MerkleArchiveCommitment::from_query)
                                .and_then(|a| a.transpose())
                                .transpose()?
                                .as_ref(),
                        )
                        .await?;
                        let (parts, _) = request.into_parts();
                        match FileData::from_s9pk(&parts, &s9pk, &path).await? {
                            Some(mut file) => {
                                file.cache_control = Some(installed_file_cache_control(
                                    &installed,
                                    query.as_deref(),
                                ));
                                file.into_response(&parts)
                            }
                            None => Ok(not_found()),
                        }
                    })
                    .await
                    .unwrap_or_else(server_error)
                },
            )
        })
        .route("/installing/{s9pk}/{*path}", {
            let ctx = ctx.clone();
            get(
                |x::Path((s9pk, path)): x::Path<(String, PathBuf)>, request: Request| async move {
                    if_authorized(&ctx, request, |request| async {
                        let id = s9pk
                            .strip_suffix(".s9pk")
                            .unwrap_or(&s9pk)
                            .parse::<PackageId>()?;
                        let Some(s9pk) = ctx.installing_s9pks.peek(|s| s.get(&id).cloned()) else {
                            return Ok(not_found());
                        };
                        let (parts, _) = request.into_parts();
                        match FileData::from_s9pk(&parts, &s9pk, &path).await? {
                            Some(file) => file.into_response(&parts),
                            None => Ok(not_found()),
                        }
                    })
                    .await
                    .unwrap_or_else(server_error)
                },
            )
        })
        .route(
            "/proxy/{url}/{*path}",
            get(
                |x::Path((url, path)): x::Path<(Url, PathBuf)>,
                 x::RawQuery(query): x::RawQuery,
                 request: Request| async move {
                    if_authorized(&ctx, request, |request| async {
                        let commitment = query
                            .as_deref()
                            .map(MerkleArchiveCommitment::from_query)
                            .and_then(|a| a.transpose())
                            .transpose()?;
                        let private = match &commitment {
                            Some(commitment) => crate::registry::sync::synced_keystream(
                                &ctx.db.peek().await,
                                &url,
                                commitment,
                            )?,
                            None => None,
                        };
                        let s9pk = S9pk::deserialize(
                            &Arc::new(KeyStreamSource::new(
                                HttpSource::new(ctx.client.get(), url).await?,
                                private,
                            )),
                            commitment.as_ref(),
                        )
                        .await?;
                        let (parts, _) = request.into_parts();
                        match FileData::from_s9pk(&parts, &s9pk, &path).await? {
                            Some(file) => file.into_response(&parts),
                            None => Ok(not_found()),
                        }
                    })
                    .await
                    .unwrap_or_else(server_error)
                },
            ),
        )
}

/// Immutable only when the `v` query parameter names the installed archive's file.
fn installed_file_cache_control(installed: &Path, query: Option<&str>) -> &'static str {
    let name = installed.file_name().and_then(|n| n.to_str());
    if name.is_some_and(|name| {
        query.is_some_and(|q| {
            form_urlencoded::parse(q.as_bytes()).any(|(k, v)| k == "v" && v == name)
        })
    }) {
        PRIVATE_IMMUTABLE_CACHE_CONTROL
    } else {
        REVALIDATE_CACHE_CONTROL
    }
}

fn is_registry_icon(registries: &Registries, target: &Url) -> bool {
    connected_registry_urls(registries)
        .filter_map(Result::ok)
        .any(|registry| is_icon_url(&registry, target))
}

async fn registry_icon_response(
    client: reqwest::Client,
    url: Url,
    signer: Option<&Signer>,
) -> Result<Response, Error> {
    let upstream = request_icon(&client, url, signer).await?;
    let mut response = Response::builder().status(upstream.status());
    for name in [CONTENT_TYPE, CACHE_CONTROL] {
        if let Some(value) = upstream.headers().get(&name) {
            response = response.header(name, value);
        }
    }
    response
        .body(Body::from_stream(upstream.bytes_stream()))
        .with_kind(ErrorKind::Network)
}

async fn if_authorized<
    C: SignatureAuthorizationContext<AdditionalMetadata = LoginMetadata>,
    F: FnOnce(Request) -> Fut,
    Fut: Future<Output = Result<Response, Error>> + Send,
>(
    ctx: &C,
    mut request: Request,
    f: F,
) -> Result<Response, Error> {
    let path = request.uri().path().to_owned();
    match async {
        let signer = verify_request_signature(ctx, &mut request).await?;
        ctx.check_pubkey(
            &ctx.db().peek().await,
            Some(&signer),
            LoginMetadata { login: false },
        )?;
        Ok(signer)
    }
    .await
    {
        Err(e) => Ok(unauthorized(e, &path)),
        Ok(_) => f(request).await,
    }
}

pub fn unauthorized(err: Error, path: &str) -> Response {
    tracing::warn!("unauthorized for {} @{:?}", err, path);
    tracing::debug!("{:?}", err);
    Response::builder()
        .status(StatusCode::UNAUTHORIZED)
        .body(NOT_AUTHORIZED.into())
        .unwrap()
}

/// HTTP status code 404
pub fn not_found() -> Response {
    (StatusCode::NOT_FOUND, NOT_FOUND).into_response()
}

/// HTTP status code 405
pub fn method_not_allowed() -> Response {
    Response::builder()
        .status(StatusCode::METHOD_NOT_ALLOWED)
        .body(METHOD_NOT_ALLOWED.into())
        .unwrap()
}

pub fn server_error(err: Error) -> Response {
    tracing::error!("internal server error: {}", err);
    tracing::debug!("{:?}", err);
    (StatusCode::INTERNAL_SERVER_ERROR, INTERNAL_SERVER_ERROR).into_response()
}

fn rest_continuation_error(err: Error) -> Response {
    if matches!(err.kind, ErrorKind::InvalidRequest) {
        (StatusCode::BAD_REQUEST, err.source.to_string()).into_response()
    } else {
        server_error(err)
    }
}

pub fn bad_request() -> Response {
    Response::builder()
        .status(StatusCode::BAD_REQUEST)
        .body(Body::empty())
        .unwrap()
}

fn webmanifest_send(
    ui_dir: &'static Dir<'static>,
    hostname: &ServerHostname,
) -> Result<Response, Error> {
    let mut manifest: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(
        ui_dir
            .get_file("manifest.webmanifest")
            .or_not_found("manifest.webmanifest")?
            .contents(),
    )
    .with_kind(ErrorKind::Deserialization)?;
    manifest.insert("name".into(), hostname.as_ref().into());
    manifest.insert("short_name".into(), hostname.as_ref().into());
    let body = serde_json::to_vec(&manifest).with_kind(ErrorKind::Serialization)?;

    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "application/manifest+json")
        .header(CACHE_CONTROL, REVALIDATE_CACHE_CONTROL)
        .header(CONTENT_LENGTH, body.len())
        .body(Body::from(body))
        .with_kind(ErrorKind::Network)
}

fn cert_send(cert: &X509, hostname: &ServerHostname) -> Result<Response, Error> {
    let pem = cert.to_pem()?;
    Response::builder()
        .status(StatusCode::OK)
        .header(
            http::header::ETAG,
            base32::encode(
                base32::Alphabet::Rfc4648 { padding: false },
                &*cert.digest(MessageDigest::sha256())?,
            )
            .to_lowercase(),
        )
        .header(http::header::CONTENT_TYPE, "application/x-x509-ca-cert")
        .header(http::header::CONTENT_LENGTH, pem.len())
        .header(
            http::header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}.crt\"", hostname.as_ref()),
        )
        .body(Body::from(pem))
        .with_kind(ErrorKind::Network)
}

/// An Apple configuration profile that installs the certificate as a trusted root.
pub fn root_ca_mobileconfig(cert: &X509, product: &str, host: &str) -> Result<String, Error> {
    let der = cert.to_der()?;
    let fingerprint = hex::encode(&*cert.digest(MessageDigest::sha256())?);
    let cert_uuid = format_uuid_from_hex(&fingerprint[..32]);
    let profile_uuid = format_uuid_from_hex(&fingerprint[32..64]);
    // Apple's plist parser drops an unpadded final base64 quantum.
    let der_b64 = base64::engine::general_purpose::STANDARD.encode(&der);

    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \t<key>PayloadContent</key>\n\
         \t<array>\n\
         \t\t<dict>\n\
         \t\t\t<key>PayloadCertificateFileName</key>\n\
         \t\t\t<string>{host}.crt</string>\n\
         \t\t\t<key>PayloadContent</key>\n\
         \t\t\t<data>{der_b64}</data>\n\
         \t\t\t<key>PayloadDescription</key>\n\
         \t\t\t<string>Adds the {product} root certificate authority for {host}.</string>\n\
         \t\t\t<key>PayloadDisplayName</key>\n\
         \t\t\t<string>{host} Root Certificate</string>\n\
         \t\t\t<key>PayloadIdentifier</key>\n\
         \t\t\t<string>com.start9.ca.cert.{cert_uuid}</string>\n\
         \t\t\t<key>PayloadType</key>\n\
         \t\t\t<string>com.apple.security.root</string>\n\
         \t\t\t<key>PayloadUUID</key>\n\
         \t\t\t<string>{cert_uuid}</string>\n\
         \t\t\t<key>PayloadVersion</key>\n\
         \t\t\t<integer>1</integer>\n\
         \t\t</dict>\n\
         \t</array>\n\
         \t<key>PayloadDescription</key>\n\
         \t<string>Trusts the root certificate authority for {host}.</string>\n\
         \t<key>PayloadDisplayName</key>\n\
         \t<string>{product} Root CA ({host})</string>\n\
         \t<key>PayloadIdentifier</key>\n\
         \t<string>com.start9.ca.profile.{profile_uuid}</string>\n\
         \t<key>PayloadType</key>\n\
         \t<string>Configuration</string>\n\
         \t<key>PayloadUUID</key>\n\
         \t<string>{profile_uuid}</string>\n\
         \t<key>PayloadVersion</key>\n\
         \t<integer>1</integer>\n\
         </dict>\n\
         </plist>\n",
    ))
}

fn mobileconfig_send(cert: &X509, hostname: &ServerHostname) -> Result<Response, Error> {
    let host = hostname.as_ref();
    let plist = root_ca_mobileconfig(cert, "StartOS", host)?;

    Response::builder()
        .status(StatusCode::OK)
        .header(
            http::header::ETAG,
            base32::encode(
                base32::Alphabet::Rfc4648 { padding: false },
                &*cert.digest(MessageDigest::sha256())?,
            )
            .to_lowercase(),
        )
        .header(
            http::header::CONTENT_TYPE,
            "application/x-apple-aspen-config",
        )
        .header(http::header::CONTENT_LENGTH, plist.len())
        .header(
            http::header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}.mobileconfig\"", host),
        )
        .body(Body::from(plist))
        .with_kind(ErrorKind::Network)
}

fn format_uuid_from_hex(hex32: &str) -> String {
    format!(
        "{}-{}-{}-{}-{}",
        &hex32[0..8],
        &hex32[8..12],
        &hex32[12..16],
        &hex32[16..20],
        &hex32[20..32],
    )
}

fn accepts_encoding(req: &RequestParts, encoding: &str) -> bool {
    req.headers
        .get_all(ACCEPT_ENCODING)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|h| h.split(','))
        .filter_map(|e| e.split(';').next())
        .any(|e| e.trim() == encoding)
}

fn if_none_match(req: &RequestParts, e_tag: &str) -> bool {
    req.headers
        .get_all(IF_NONE_MATCH)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|h| h.split(','))
        .any(|candidate| candidate.trim() == e_tag)
}

/// Ignores a range it cannot satisfy.
fn parse_range(header: &HeaderValue, len: u64) -> Option<(u64, u64)> {
    let (start, end) = header
        .to_str()
        .ok()?
        .strip_prefix("bytes=")?
        .split_once('-')?;
    let last = len.checked_sub(1)?;
    let (start, end) = if start.is_empty() {
        (len.saturating_sub(end.parse().ok()?), last)
    } else if end.is_empty() {
        (start.parse().ok()?, last)
    } else {
        (start.parse().ok()?, min(end.parse().ok()?, last))
    };
    (start <= end).then_some((start, end))
}

fn precompressed(
    req: &RequestParts,
    ui_dir: &'static Dir<'static>,
    path: &Path,
    encoding: &'static str,
    extension: &str,
) -> Option<(&'static str, &'static [u8])> {
    if !accepts_encoding(req, encoding) {
        return None;
    }
    let file = ui_dir.get_file(format!("{}.{extension}", path.display()))?;
    Some((encoding, file.contents()))
}

struct FileData {
    data: Body,
    len: Option<u64>,
    content_range: Option<(u64, u64, u64)>,
    encoding: Option<&'static str>,
    e_tag: Option<String>,
    cache_control: Option<&'static str>,
    mime: Option<InternedString>,
    digest: Option<(&'static str, Vec<u8>)>,
}
impl FileData {
    fn from_embedded(
        req: &RequestParts,
        file: &'static include_dir::File<'static>,
        ui_dir: &'static Dir<'static>,
    ) -> Self {
        let path = file.path();
        let size = file.contents().len() as u64;
        let range = req.headers.get(RANGE).and_then(|r| parse_range(r, size));
        let (encoding, data) = if range.is_some() {
            (None, file.contents())
        } else if let Some((encoding, data)) = precompressed(req, ui_dir, path, "br", "br")
            .or_else(|| precompressed(req, ui_dir, path, "gzip", "gz"))
        {
            (Some(encoding), data)
        } else {
            (None, file.contents())
        };
        let data = match range {
            Some((start, end)) => &data[start as usize..=end as usize],
            None => data,
        };

        Self {
            data: if req.method == Method::HEAD {
                Body::empty()
            } else {
                Body::from(data)
            },
            len: Some(data.len() as u64),
            content_range: range.map(|(start, end)| (start, end, size)),
            encoding,
            e_tag: file
                .metadata()
                .map(|metadata| e_tag(path, metadata.modified(), encoding)),
            cache_control: Some(if is_ui_asset_immutable(ui_dir, path) {
                IMMUTABLE_CACHE_CONTROL
            } else {
                REVALIDATE_CACHE_CONTROL
            }),
            mime: MimeGuess::from_path(path)
                .first()
                .map(|m| m.essence_str().into()),
            digest: None,
        }
    }

    fn encode<R: AsyncRead + Send + 'static>(gzip: bool, data: R, len: u64) -> (Option<u64>, Body) {
        if gzip {
            (
                None,
                Body::from_stream(ReaderStream::new(GzipEncoder::new(BufReader::new(data)))),
            )
        } else {
            (Some(len), Body::from_stream(ReaderStream::new(data)))
        }
    }

    async fn from_installed_s9pk(req: &RequestParts, path: &Path) -> Result<Option<Self>, Error> {
        let Some(mut file) = maybe_open_file(path).await? else {
            return Ok(None);
        };
        let metadata = file
            .metadata()
            .await
            .with_ctx(|_| (ErrorKind::Filesystem, path.display().to_string()))?;
        let size = metadata.len();
        let range = req.headers.get(RANGE).and_then(|r| parse_range(r, size));
        let gzip = range.is_none() && accepts_encoding(req, "gzip");
        let encoding = gzip.then_some("gzip");
        let (len, data) = match range {
            Some((start, end)) => {
                let len = end + 1 - start;
                file.seek(std::io::SeekFrom::Start(start)).await?;
                Self::encode(gzip, file.take(len), len)
            }
            None => Self::encode(gzip, file, size),
        };

        Ok(Some(Self {
            data: if req.method == Method::HEAD {
                Body::empty()
            } else {
                data
            },
            len,
            content_range: range.map(|(start, end)| (start, end, size)),
            encoding,
            e_tag: Some(e_tag(path, metadata.modified()?, encoding)),
            cache_control: Some(REVALIDATE_CACHE_CONTROL),
            mime: MimeGuess::from_path(path)
                .first()
                .map(|m| m.essence_str().into()),
            digest: None,
        }))
    }

    /// `icon` and `dependencies/<id>/icon` resolve to the archive's icon of any extension.
    async fn from_s9pk<S: FileSource + Clone>(
        req: &RequestParts,
        s9pk: &S9pk<S>,
        path: &Path,
    ) -> Result<Option<Self>, Error> {
        let parts: Vec<_> = path.iter().filter_map(|p| p.to_str()).collect();
        let icon = match parts[..] {
            ["icon"] => s9pk.icon().await.ok(),
            ["dependencies", id, "icon"] => match id.parse::<PackageId>() {
                Ok(id) => s9pk.dependency_icon(&id).await?,
                Err(_) => None,
            },
            _ => None,
        };
        let (path, file) = match &icon {
            Some((name, entry)) => (path.with_file_name(&**name), entry),
            None => match s9pk.as_archive().contents().get_path(path) {
                Some(file) => (path.to_owned(), file),
                None => return Ok(None),
            },
        };
        let path = path.as_path();
        let Some(contents) = file.as_file() else {
            return Ok(None);
        };
        let (digest, size) = if let Some((hash, size)) = file.hash() {
            (Some(("blake3", hash.as_bytes().to_vec())), size)
        } else {
            (None, contents.size().await?)
        };

        Ok(Some(
            Self::from_s9pk_contents(req, path, contents, digest, size).await?,
        ))
    }

    async fn from_s9pk_contents<S: FileSource>(
        req: &RequestParts,
        path: &Path,
        contents: &FileContents<S>,
        digest: Option<(&'static str, Vec<u8>)>,
        size: u64,
    ) -> Result<Self, Error> {
        let range = req.headers.get(RANGE).and_then(|r| parse_range(r, size));
        let gzip = range.is_none() && accepts_encoding(req, "gzip");
        let len = range.map_or(size, |(start, end)| end + 1 - start);
        let (len, data) = if req.method == Method::HEAD {
            ((!gzip).then_some(len), Body::empty())
        } else if let Some((start, _)) = range {
            Self::encode(gzip, contents.slice(start, len).await?, len)
        } else {
            Self::encode(gzip, contents.reader().await?.take(len), len)
        };

        Ok(Self {
            data,
            len,
            content_range: range.map(|(start, end)| (start, end, size)),
            encoding: gzip.then_some("gzip"),
            e_tag: None,
            cache_control: None,
            mime: MimeGuess::from_path(path)
                .first()
                .map(|m| m.essence_str().into()),
            digest,
        })
    }

    fn into_response(self, req: &RequestParts) -> Result<Response, Error> {
        let mut builder = Response::builder()
            .header(VARY, "Accept-Encoding")
            .header(ACCEPT_RANGES, "bytes");
        if let Some(mime) = self.mime {
            builder = builder.header(CONTENT_TYPE, &*mime);
        }
        if let Some(e_tag) = &self.e_tag {
            builder = builder.header(ETAG, &**e_tag);
        }
        if let Some(cache_control) = self.cache_control {
            builder = builder.header(CACHE_CONTROL, cache_control);
        }
        if let Some((algorithm, digest)) = self.digest {
            builder = builder.header(
                "File-Digest",
                format!("{algorithm}=:{}:", Base64Display::new(&digest, &BASE64)),
            );
        }
        if req
            .headers
            .get_all(CONNECTION)
            .iter()
            .flat_map(|s| s.to_str().ok())
            .flat_map(|s| s.split(","))
            .any(|s| s.trim() == "keep-alive")
        {
            builder = builder.header(CONNECTION, "keep-alive");
        }

        if self
            .e_tag
            .as_deref()
            .is_some_and(|e_tag| if_none_match(req, e_tag))
        {
            return builder
                .status(StatusCode::NOT_MODIFIED)
                .body(Body::empty())
                .with_kind(ErrorKind::Network);
        }
        if let Some((start, end, size)) = self.content_range {
            builder = builder
                .header(CONTENT_RANGE, format!("bytes {start}-{end}/{size}"))
                .status(StatusCode::PARTIAL_CONTENT);
        }
        if let Some(len) = self.len {
            builder = builder.header(CONTENT_LENGTH, len);
        }
        if let Some(encoding) = self.encoding {
            builder = builder.header(CONTENT_ENCODING, encoding);
        }
        builder.body(self.data).with_kind(ErrorKind::Network)
    }
}

fn e_tag(path: &Path, modified: SystemTime, encoding: Option<&str>) -> String {
    let mut hasher = sha2::Sha256::new();
    hasher.update(format!(
        "{path:?}:{modified:?}:{}",
        encoding.unwrap_or("identity")
    ));
    let res = hasher.finalize();
    format!(
        "\"{}\"",
        base32::encode(base32::Alphabet::Rfc4648 { padding: false }, res.as_slice()).to_lowercase()
    )
}

#[cfg(test)]
mod icon_tests;

#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod startup_tests;

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::body::{Bytes, to_bytes};
    use http::header::HeaderName;
    use include_dir::{DirEntry, File, Metadata};

    use super::*;

    const METADATA: Metadata = Metadata::new(
        Duration::from_secs(1),
        Duration::from_secs(1),
        Duration::from_secs(1),
    );

    const fn file(path: &'static str, contents: &'static [u8]) -> DirEntry<'static> {
        DirEntry::File(File::new(path, contents).with_metadata(METADATA))
    }

    static TEST_UI_DIR: Dir<'static> = Dir::new(
        "",
        &[
            file("index.html", b"<html>StartOS</html>"),
            file(
                IMMUTABLE_ASSETS_MANIFEST,
                b"main-ABCDEFGH.js\nmedia/font-ABCDEFGH.woff2\n",
            ),
            file("main-ABCDEFGH.js", b"console.log('StartOS')"),
            file("main-ABCDEFGH.js.gz", b"compressed javascript"),
            file("ngsw-worker.js", b"self.addEventListener()"),
            file("assets/logo.svg", b"<svg></svg>"),
            file("media/font-ABCDEFGH.woff2", b"font"),
        ],
    );

    struct UnreadableSource;

    impl FileSource for UnreadableSource {
        type Reader = std::io::Cursor<&'static [u8]>;
        type SliceReader = Self::Reader;

        async fn size(&self) -> Result<u64, Error> {
            panic!("HEAD read the source size")
        }

        async fn reader(&self) -> Result<Self::Reader, Error> {
            panic!("HEAD opened the source reader")
        }

        async fn slice(&self, _: u64, _: u64) -> Result<Self::SliceReader, Error> {
            panic!("HEAD sliced the source")
        }
    }

    fn request(method: Method, uri: &str, headers: &[(HeaderName, &str)]) -> Request {
        let mut request = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            request = request.header(name, *value);
        }
        request.body(Body::empty()).unwrap()
    }

    fn ui_response(method: Method, uri: &str, headers: &[(HeaderName, &str)]) -> Response {
        serve_ui(request(method, uri, headers), &TEST_UI_DIR).unwrap()
    }

    fn ui_get(uri: &str, headers: &[(HeaderName, &str)]) -> Response {
        ui_response(Method::GET, uri, headers)
    }

    fn header(response: &Response, name: HeaderName) -> &str {
        response
            .headers()
            .get(name)
            .map_or("", |header| header.to_str().unwrap())
    }

    async fn body(response: Response) -> Bytes {
        to_bytes(response.into_body(), usize::MAX).await.unwrap()
    }

    #[tokio::test]
    async fn registry_icon_proxy_preserves_status_type_caching_and_bytes_only() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        for (status, content_type, cache_control, contents) in [
            (
                "200 OK",
                "image/svg+xml",
                "public, max-age=604800",
                "<svg/>",
            ),
            ("404 Not Found", "text/plain", "", "missing icon"),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = Url::parse(&format!(
                "http://{}/icons/test/1.0.0:0",
                listener.local_addr().unwrap()
            ))
            .unwrap();
            let upstream = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                    let len = socket.read(&mut buffer).await.unwrap();
                    assert_ne!(len, 0);
                    request.extend_from_slice(&buffer[..len]);
                }
                assert!(request.starts_with(b"GET /icons/test/1.0.0:0 HTTP/1.1\r\n"));
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\n\
                             {}Content-Length: {}\r\nSet-Cookie: session=upstream\r\n\
                             Location: https://example.com/\r\n\
                             Content-Security-Policy: default-src *\r\n\
                             Connection: close\r\n\r\n{contents}",
                            if cache_control.is_empty() {
                                String::new()
                            } else {
                                format!("Cache-Control: {cache_control}\r\n")
                            },
                            contents.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
            });
            let response = registry_icon_response(client.clone(), url, None)
                .await
                .unwrap();
            assert_eq!(response.status().as_u16().to_string(), &status[..3]);
            assert_eq!(header(&response, CONTENT_TYPE), content_type);
            assert_eq!(header(&response, CACHE_CONTROL), cache_control);
            assert_eq!(
                response.headers().len(),
                if cache_control.is_empty() { 1 } else { 2 }
            );
            assert_eq!(body(response).await, contents);
            upstream.await.unwrap();
        }
    }

    #[test]
    fn installed_files_are_immutable_only_when_pinned_to_the_installed_archive() {
        let installed = Path::new("/media/startos/data/package-data/archive/installed/abc.s9pk");
        for (query, expected) in [
            (Some("v=abc.s9pk"), PRIVATE_IMMUTABLE_CACHE_CONTROL),
            (
                Some("rootSighash=x&v=abc.s9pk"),
                PRIVATE_IMMUTABLE_CACHE_CONTROL,
            ),
            (Some("v=abcx.s9pk"), REVALIDATE_CACHE_CONTROL),
            (Some("v="), REVALIDATE_CACHE_CONTROL),
            (Some("w=abc.s9pk"), REVALIDATE_CACHE_CONTROL),
            (None, REVALIDATE_CACHE_CONTROL),
        ] {
            assert_eq!(
                installed_file_cache_control(installed, query),
                expected,
                "{query:?}"
            );
        }
    }

    #[test]
    fn immutable_assets_are_declared_by_exact_path() {
        assert!(is_ui_asset_immutable(
            &TEST_UI_DIR,
            Path::new("main-ABCDEFGH.js")
        ));
        assert!(is_ui_asset_immutable(
            &TEST_UI_DIR,
            Path::new("media/font-ABCDEFGH.woff2")
        ));
        assert!(!is_ui_asset_immutable(
            &TEST_UI_DIR,
            Path::new("main-ABCDEFGH.js.gz")
        ));
        assert!(!is_ui_asset_immutable(
            &TEST_UI_DIR,
            Path::new("index.html")
        ));
        assert!(!is_ui_asset_immutable(
            &EMPTY_DIR,
            Path::new("main-ABCDEFGH.js")
        ));
    }

    #[test]
    fn ui_cache_policy_follows_the_manifest() {
        for path in [
            "/",
            "/ngsw-worker.js",
            "/assets/logo.svg",
            "/immutable-assets.txt",
            "/main-ABCDEFGH.js.gz",
        ] {
            let response = ui_get(path, &[]);
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(
                header(&response, CACHE_CONTROL),
                REVALIDATE_CACHE_CONTROL,
                "{path}"
            );
            assert!(response.headers().contains_key(ETAG), "{path}");
        }
        for path in ["/main-ABCDEFGH.js", "/media/font-ABCDEFGH.woff2"] {
            let response = ui_get(path, &[]);
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(
                header(&response, CACHE_CONTROL),
                IMMUTABLE_CACHE_CONTROL,
                "{path}"
            );
        }

        let gzip = ui_get("/main-ABCDEFGH.js", &[(ACCEPT_ENCODING, "gzip, br")]);
        assert_eq!(header(&gzip, CONTENT_ENCODING), "gzip");
        assert_eq!(header(&gzip, CACHE_CONTROL), IMMUTABLE_CACHE_CONTROL);
    }

    #[tokio::test]
    async fn revalidation_matches_the_representation() {
        let identity = ui_get("/main-ABCDEFGH.js", &[]);
        let identity_e_tag = header(&identity, ETAG).to_owned();
        assert_eq!(header(&identity, VARY), "Accept-Encoding");
        let gzip = ui_get("/main-ABCDEFGH.js", &[(ACCEPT_ENCODING, "gzip")]);
        let gzip_e_tag = header(&gzip, ETAG).to_owned();
        assert_ne!(gzip_e_tag, identity_e_tag);

        let matched = ui_get(
            "/main-ABCDEFGH.js",
            &[(IF_NONE_MATCH, &format!("\"old\", {identity_e_tag}"))],
        );
        assert_eq!(matched.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(header(&matched, ETAG), identity_e_tag);
        assert!(body(matched).await.is_empty());

        let stale = ui_get("/main-ABCDEFGH.js", &[(IF_NONE_MATCH, &gzip_e_tag)]);
        assert_eq!(stale.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn spa_fallback_serves_index_for_routes_only() {
        let index = body(ui_get("/", &[])).await;
        for path in [
            "/settings/general",
            "/settings/general/",
            "/route.name/child",
            "/settings/general?tab=a.b",
        ] {
            let response = ui_get(path, &[]);
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(header(&response, CONTENT_TYPE), "text/html", "{path}");
            assert_eq!(body(response).await, index, "{path}");
        }
        for path in ["/missing.js", "/assets/missing/icon.svg", "/.hidden"] {
            assert_eq!(ui_get(path, &[]).status(), StatusCode::NOT_FOUND, "{path}");
        }
        assert_eq!(
            ui_response(Method::POST, "/", &[]).status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
    }

    #[test]
    fn byte_ranges_are_parsed_or_ignored() {
        let parse = |range: &str| parse_range(&HeaderValue::from_str(range).unwrap(), 20);
        assert_eq!(parse("bytes=0-4"), Some((0, 4)));
        assert_eq!(parse("bytes=10-"), Some((10, 19)));
        assert_eq!(parse("bytes=5-50"), Some((5, 19)));
        assert_eq!(parse("bytes=-5"), Some((15, 19)));
        assert_eq!(parse("bytes=-50"), Some((0, 19)));
        for ignored in [
            "bytes=20-",
            "bytes=10-5",
            "bytes=-0",
            "bytes=-",
            "bytes=0-4,10-15",
            "bytes=garbage-",
            "items=0-5",
        ] {
            assert_eq!(parse(ignored), None, "{ignored}");
        }
        assert_eq!(parse_range(&HeaderValue::from_static("bytes=0-"), 0), None);
    }

    #[tokio::test]
    async fn ranged_ui_requests_serve_identity_bytes() {
        let ranged = ui_get(
            "/main-ABCDEFGH.js",
            &[(RANGE, "bytes=0-4"), (ACCEPT_ENCODING, "gzip")],
        );
        assert_eq!(ranged.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(header(&ranged, CONTENT_RANGE), "bytes 0-4/22");
        assert_eq!(header(&ranged, CONTENT_LENGTH), "5");
        assert!(!ranged.headers().contains_key(CONTENT_ENCODING));
        assert_eq!(body(ranged).await, "conso");

        let ignored = ui_get("/main-ABCDEFGH.js", &[(RANGE, "bytes=22-")]);
        assert_eq!(ignored.status(), StatusCode::OK);
        assert!(!ignored.headers().contains_key(CONTENT_RANGE));

        let head = ui_response(Method::HEAD, "/main-ABCDEFGH.js", &[]);
        assert_eq!(head.status(), StatusCode::OK);
        assert_eq!(header(&head, CONTENT_LENGTH), "22");
        assert!(body(head).await.is_empty());
    }

    #[tokio::test]
    async fn s9pk_file_digest_names_the_decoded_file_on_every_response() {
        use async_compression::tokio::bufread::GzipDecoder;

        async fn response(
            bytes: &Arc<[u8]>,
            digest: &[u8],
            headers: &[(HeaderName, &str)],
        ) -> Response {
            let contents = FileContents::new(bytes.clone());
            let parts = request(Method::GET, "/asset.bin", headers).into_parts().0;
            FileData::from_s9pk_contents(
                &parts,
                Path::new("asset.bin"),
                &contents,
                Some(("blake3", digest.to_vec())),
                bytes.len() as u64,
            )
            .await
            .unwrap()
            .into_response(&parts)
            .unwrap()
        }

        let bytes: Arc<[u8]> = Arc::from(&b"signed package bytes"[..]);
        let digest = blake3::hash(&bytes).as_bytes().to_vec();
        let expected = format!("blake3=:{}:", Base64Display::new(&digest, &BASE64));
        let file_digest = HeaderName::from_static("file-digest");

        let full = response(&bytes, &digest, &[]).await;
        assert_eq!(full.status(), StatusCode::OK);
        assert_eq!(header(&full, file_digest.clone()), expected);
        assert_eq!(body(full).await, bytes.as_ref());

        let ranged = response(
            &bytes,
            &digest,
            &[(RANGE, "bytes=2-7"), (ACCEPT_ENCODING, "gzip")],
        )
        .await;
        assert_eq!(ranged.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(header(&ranged, CONTENT_RANGE), "bytes 2-7/20");
        assert!(!ranged.headers().contains_key(CONTENT_ENCODING));
        assert_eq!(header(&ranged, file_digest.clone()), expected);
        assert_eq!(body(ranged).await, &bytes[2..=7]);

        let gzip = response(&bytes, &digest, &[(ACCEPT_ENCODING, "gzip")]).await;
        assert_eq!(header(&gzip, CONTENT_ENCODING), "gzip");
        assert_eq!(header(&gzip, file_digest), expected);
        let mut decoded = Vec::new();
        GzipDecoder::new(BufReader::new(std::io::Cursor::new(body(gzip).await)))
            .read_to_end(&mut decoded)
            .await
            .unwrap();
        assert_eq!(decoded, bytes.as_ref());
    }

    #[tokio::test]
    async fn s9pk_head_does_not_read_contents() {
        for (headers, encoding, length) in [
            (vec![], "", "21"),
            (vec![(ACCEPT_ENCODING, "gzip")], "gzip", ""),
        ] {
            let contents = FileContents::new(UnreadableSource);
            let parts = request(Method::HEAD, "/asset.bin", &headers).into_parts().0;
            let response =
                FileData::from_s9pk_contents(&parts, Path::new("asset.bin"), &contents, None, 21)
                    .await
                    .unwrap()
                    .into_response(&parts)
                    .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(header(&response, CONTENT_ENCODING), encoding);
            assert_eq!(header(&response, CONTENT_LENGTH), length);
            assert!(body(response).await.is_empty());
        }
    }

    #[tokio::test]
    async fn installed_s9pks_revalidate_and_resume() {
        async fn response(path: &Path, headers: &[(HeaderName, &str)]) -> Response {
            let parts = request(Method::GET, "/", headers).into_parts().0;
            FileData::from_installed_s9pk(&parts, path)
                .await
                .unwrap()
                .unwrap()
                .into_response(&parts)
                .unwrap()
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("package.s9pk");
        tokio::fs::write(&path, b"0123456789").await.unwrap();

        let full = response(&path, &[]).await;
        assert_eq!(header(&full, CACHE_CONTROL), REVALIDATE_CACHE_CONTROL);
        let e_tag = header(&full, ETAG).to_owned();
        assert_eq!(body(full).await, "0123456789");

        let not_modified = response(&path, &[(IF_NONE_MATCH, &e_tag)]).await;
        assert_eq!(not_modified.status(), StatusCode::NOT_MODIFIED);

        let gzip = response(&path, &[(ACCEPT_ENCODING, "gzip")]).await;
        assert_eq!(header(&gzip, CONTENT_ENCODING), "gzip");
        assert_ne!(header(&gzip, ETAG), e_tag);

        let ranged = response(&path, &[(RANGE, "bytes=2-5"), (ACCEPT_ENCODING, "gzip")]).await;
        assert_eq!(ranged.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(header(&ranged, CONTENT_RANGE), "bytes 2-5/10");
        assert!(!ranged.headers().contains_key(CONTENT_ENCODING));
        assert_eq!(body(ranged).await, "2345");

        let parts = request(Method::GET, "/", &[]).into_parts().0;
        assert!(
            FileData::from_installed_s9pk(&parts, &dir.path().join("missing.s9pk"))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn s9pk_icon_aliases_resolve_any_extension() {
        use crate::s9pk::merkle_archive::directory_contents::DirectoryContents;
        use crate::s9pk::merkle_archive::{Entry, MerkleArchive};
        use crate::s9pk::v2::SIG_CONTEXT;

        let manifest: crate::s9pk::manifest::Manifest = serde_json::from_value(serde_json::json!({
            "id": "test",
            "version": "1.0.0:0",
            "canMigrateTo": "*",
            "canMigrateFrom": "*",
            "title": "Test",
            "description": { "short": "Test", "long": "Test" },
            "releaseNotes": "Test",
            "gitHash": null,
            "license": "MIT",
            "packageRepo": "https://example.com",
            "upstreamRepo": "https://example.com",
            "marketingUrl": null,
            "donationUrl": null,
            "osVersion": "0.4.0",
            "sdkVersion": "2.0.9",
            "hardwareAcceleration": false,
            "userspaceFilesystems": false,
            "virtualNetworking": false,
            "hardwareVirtualization": false,
            "plugins": [],
            "satisfies": [],
            "images": {},
            "volumes": [],
            "dependencies": {},
            "hardwareRequirements": { "device": [], "ram": null, "arch": ["aarch64"] }
        }))
        .unwrap();
        let mut archive = DirectoryContents::<Arc<[u8]>>::new();
        for (path, contents) in [
            ("icon.svg", &b"<svg/>"[..]),
            ("LICENSE.md", b"MIT"),
            ("dependencies/bitcoind/icon.png", b"png"),
        ] {
            archive
                .insert_path(path, Entry::file(Arc::from(contents)))
                .unwrap();
        }
        let s9pk = S9pk::new_with_manifest(
            MerkleArchive::new(
                archive,
                ed25519_dalek::SigningKey::from_bytes(&[1; 32]),
                SIG_CONTEXT,
            ),
            None,
            manifest,
        );
        let parts = request(Method::GET, "/", &[]).into_parts().0;
        let get = |path: &'static str| FileData::from_s9pk(&parts, &s9pk, Path::new(path));

        let icon = get("icon").await.unwrap().unwrap();
        assert_eq!(icon.mime.as_deref(), Some("image/svg+xml"));
        assert_eq!(body(icon.into_response(&parts).unwrap()).await, "<svg/>");

        let dep = get("dependencies/bitcoind/icon").await.unwrap().unwrap();
        assert_eq!(dep.mime.as_deref(), Some("image/png"));
        assert_eq!(body(dep.into_response(&parts).unwrap()).await, "png");

        assert!(get("dependencies/lnd/icon").await.unwrap().is_none());
        assert!(get("LICENSE.md").await.unwrap().is_some());
    }

    #[derive(Clone)]
    struct ContinuationTestContext(Arc<RpcContinuations>);

    impl Context for ContinuationTestContext {}

    impl AsRef<RpcContinuations> for ContinuationTestContext {
        fn as_ref(&self) -> &RpcContinuations {
            &self.0
        }
    }

    fn continuation_test_router() -> (Arc<RpcContinuations>, Router) {
        let continuations = Arc::new(RpcContinuations::new());
        let context = ContinuationTestContext(continuations.clone());
        let factory_context = context.clone();
        let server = Server::new(
            move || ready(Ok(factory_context.clone())),
            ParentHandler::new(),
        )
        .for_http();
        (continuations, rpc_router(context, any(server)))
    }

    #[tokio::test]
    async fn rest_continuation_errors_expose_only_invalid_request_messages() {
        use tower_service::Service;

        use crate::rpc_continuations::RpcContinuation;

        let (continuations, mut router) = continuation_test_router();
        for (kind, status) in [
            (ErrorKind::InvalidRequest, StatusCode::BAD_REQUEST),
            (ErrorKind::Filesystem, StatusCode::INTERNAL_SERVER_ERROR),
            (ErrorKind::Network, StatusCode::INTERNAL_SERVER_ERROR),
            (ErrorKind::Authorization, StatusCode::INTERNAL_SERVER_ERROR),
        ] {
            let guid = Guid::new();
            let message = t!("service.action-files.size-limit", max = 3).into_owned();
            let error_message = message.clone();
            continuations
                .add(
                    guid.clone(),
                    RpcContinuation::rest(
                        move |_| ready(Err(Error::new(eyre!(error_message), kind))),
                        Duration::from_secs(30),
                    ),
                )
                .await;
            let request = || {
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/rest/rpc/{guid}"))
                    .body(Body::empty())
                    .unwrap()
            };
            let response = router.call(request()).await.unwrap();
            assert_eq!(response.status(), status);
            assert_eq!(
                response.headers()[CONTENT_TYPE],
                "text/plain; charset=utf-8"
            );
            let expected = if status == StatusCode::BAD_REQUEST {
                message.as_str()
            } else {
                INTERNAL_SERVER_ERROR
            };
            assert_eq!(body(response).await, expected);
            let replay = router.call(request()).await.unwrap();
            assert_eq!(replay.status(), StatusCode::NOT_FOUND);
            assert_eq!(replay.headers()[CONTENT_TYPE], "text/plain; charset=utf-8");
            assert_eq!(body(replay).await, NOT_FOUND);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn expired_rest_continuations_return_a_plaintext_not_found() {
        use tower_service::Service;

        use crate::rpc_continuations::RpcContinuation;

        let (continuations, mut router) = continuation_test_router();
        let guid = Guid::new();
        continuations
            .add(
                guid.clone(),
                RpcContinuation::rest(
                    |_| ready(Ok(StatusCode::NO_CONTENT.into_response())),
                    Duration::from_secs(30),
                ),
            )
            .await;
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(31)).await;
        tokio::task::yield_now().await;
        let response = router
            .call(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/rest/rpc/{guid}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            response.headers()[CONTENT_TYPE],
            "text/plain; charset=utf-8"
        );
        assert_eq!(body(response).await, NOT_FOUND);
    }

    async fn status_for_host(host: &str) -> StatusCode {
        use tower_service::Service;

        let mut router = local_hosts_only(Router::new().fallback(|| async { "ok" }));
        router
            .call(
                http::Request::builder()
                    .header(http::header::HOST, host)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn local_hosts_only_rejects_rebound_names() {
        for host in [
            "start.local",
            "Start.LOCAL.",
            "adjective-noun.local:80",
            "192.168.1.5",
            "192.168.1.5:80",
            "[fe80::1]",
            "[::1]:80",
            "localhost",
        ] {
            assert_eq!(status_for_host(host).await, StatusCode::OK, "{host}");
        }
        for host in [
            "attacker.example",
            "start.local.attacker.example",
            "local",
            "192.168.1.5.nip.io",
        ] {
            assert_eq!(status_for_host(host).await, StatusCode::FORBIDDEN, "{host}");
        }
    }

    const TEST_ROOT_CA_REM0_PEM: &str = "\
-----BEGIN CERTIFICATE-----
MIICDzCCAbWgAwIBAgIUDAC0Mqjjw9hxXJEJhqQqtotaFXQwCgYIKoZIzj0EAwIw
VTEwMC4GA1UEAwwnc2FtcGxlLXNlcnZlci1hYWFhYWFhYWFhYSBMb2NhbCBSb290
IENBMQ8wDQYDVQQKDAZTdGFydDkxEDAOBgNVBAsMB1N0YXJ0T1MwHhcNMjYxMTIx
MjIzNzQyWhcNMjcxMTIxMjIzNzQyWjBVMTAwLgYDVQQDDCdzYW1wbGUtc2VydmVy
LWFhYWFhYWFhYWFhIExvY2FsIFJvb3QgQ0ExDzANBgNVBAoMBlN0YXJ0OTEQMA4G
A1UECwwHU3RhcnRPUzBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABKY8+WKRKUuC
j3Uuz1nkfw1EVHfNQnQ073yNaBQO39xkTu2KaI37SMG0St2biw5qYbYO7PGsPP1c
KTCSs5Ef8wOjYzBhMB0GA1UdDgQWBBRsh1fDQuPYWEKEp6zzPNAAmqvfbjAfBgNV
HSMEGDAWgBRsh1fDQuPYWEKEp6zzPNAAmqvfbjAPBgNVHRMBAf8EBTADAQH/MA4G
A1UdDwEB/wQEAwIBhjAKBggqhkjOPQQDAgNIADBFAiEAyqloTZNBV/JMwnRK6l02
X1fK/EpQz5QELbQbjBPwBx4CIA0bcleyzFSByCfuhgviG6EnALj6M0n5m+W9knqx
1yzz
-----END CERTIFICATE-----
";

    const TEST_ROOT_CA_REM1_PEM: &str = "\
-----BEGIN CERTIFICATE-----
MIIB+zCCAaGgAwIBAgIUQ0LYzK4XJ+CW4ue7SFLYamOnFZgwCgYIKoZIzj0EAwIw
SzEmMCQGA1UEAwwdc2FtcGxlLXNlcnZlci1hIExvY2FsIFJvb3QgQ0ExDzANBgNV
BAoMBlN0YXJ0OTEQMA4GA1UECwwHU3RhcnRPUzAeFw0yNjExMjEyMjM3NDJaFw0y
NzExMjEyMjM3NDJaMEsxJjAkBgNVBAMMHXNhbXBsZS1zZXJ2ZXItYSBMb2NhbCBS
b290IENBMQ8wDQYDVQQKDAZTdGFydDkxEDAOBgNVBAsMB1N0YXJ0T1MwWTATBgcq
hkjOPQIBBggqhkjOPQMBBwNCAATFt1NYAP/yKPYUOkUobL3HHgKgdN/DovTmUITH
m4CykblF7s2YhLikjzq7CB3tfribLA+mN3yuQAj7nfry6l+Mo2MwYTAdBgNVHQ4E
FgQUOLWGV7d16MWwpjC2maSRg+eof6wwHwYDVR0jBBgwFoAUOLWGV7d16MWwpjC2
maSRg+eof6wwDwYDVR0TAQH/BAUwAwEB/zAOBgNVHQ8BAf8EBAMCAYYwCgYIKoZI
zj0EAwIDSAAwRQIhALl/+3e3dwRqkD+CYP4rk27jekOQr6+2Qsc4Z2phMbXIAiBH
dGZNoZZLWmfXEwZPv9Tq6pY6hS088Lt9/XUysR7Rlg==
-----END CERTIFICATE-----
";

    const TEST_ROOT_CA_REM2_PEM: &str = "\
-----BEGIN CERTIFICATE-----
MIIB/DCCAaOgAwIBAgIUJbJuxjDEBeEde3aEG/kybbeRAHgwCgYIKoZIzj0EAwIw
TDEnMCUGA1UEAwwec2FtcGxlLXNlcnZlci1hYSBMb2NhbCBSb290IENBMQ8wDQYD
VQQKDAZTdGFydDkxEDAOBgNVBAsMB1N0YXJ0T1MwHhcNMjYxMTIxMjIzNzQyWhcN
MjcxMTIxMjIzNzQyWjBMMScwJQYDVQQDDB5zYW1wbGUtc2VydmVyLWFhIExvY2Fs
IFJvb3QgQ0ExDzANBgNVBAoMBlN0YXJ0OTEQMA4GA1UECwwHU3RhcnRPUzBZMBMG
ByqGSM49AgEGCCqGSM49AwEHA0IABI+g5NoSxbob4pMYWbvAbavUR9qftq0HS/HP
bo7az9bEkJO9/Vx65vKyE2KBr/cuX/LwTuKnNt9LmeLVSl9tTTKjYzBhMB0GA1Ud
DgQWBBR6riCPvqcqKD2EUap1+BOjEcSxDDAfBgNVHSMEGDAWgBR6riCPvqcqKD2E
Uap1+BOjEcSxDDAPBgNVHRMBAf8EBTADAQH/MA4GA1UdDwEB/wQEAwIBhjAKBggq
hkjOPQQDAgNHADBEAiAStj8F8Hy526Nbe/2QMJOYR+5QexslfE85djJHRZ7zUAIg
UqTiFM1q937JmYep0ZfMnRULzbwCtB82Ioixx6/Hvqs=
-----END CERTIFICATE-----
";

    fn extract_mobileconfig_cert_data(plist: &str) -> String {
        fn dict_value<'a>(dict: &'a xmltree::Element, key: &str) -> &'a xmltree::Element {
            let mut children = dict.children.iter().filter_map(|n| n.as_element());
            while let Some(el) = children.next() {
                if el.name == "key" && el.get_text().as_deref() == Some(key) {
                    return children
                        .next()
                        .unwrap_or_else(|| panic!("missing value for plist key {key}"));
                }
            }
            panic!("missing plist key {key}");
        }

        let root = xmltree::Element::parse(plist.as_bytes()).unwrap();
        assert_eq!(root.name, "plist");
        let top_dict = root.get_child("dict").unwrap();
        let payloads = dict_value(top_dict, "PayloadContent");
        assert_eq!(payloads.name, "array");
        let cert_dict = payloads.get_child("dict").unwrap();
        let data = dict_value(cert_dict, "PayloadContent");
        assert_eq!(data.name, "data");
        data.get_text().unwrap().into_owned()
    }

    #[test]
    fn root_ca_mobileconfig_pads_base64_for_all_der_length_mod_3() {
        for (pem, expected_rem, expected_padding) in [
            (TEST_ROOT_CA_REM0_PEM, 0, 0),
            (TEST_ROOT_CA_REM1_PEM, 1, 2),
            (TEST_ROOT_CA_REM2_PEM, 2, 1),
        ] {
            let cert = X509::from_pem(pem.as_bytes()).unwrap();
            let der = cert.to_der().unwrap();
            assert_eq!(der.len() % 3, expected_rem);

            for (product, target_host) in [
                ("StartOS", "sample-server.local"),
                ("StartWRT", "router.lan"),
            ] {
                let plist = root_ca_mobileconfig(&cert, product, target_host).unwrap();
                let data_b64 = extract_mobileconfig_cert_data(&plist);
                assert_eq!(
                    data_b64.len() % 4,
                    0,
                    "{product} DER len {} (mod 3 = {expected_rem}) produced unpadded base64 len {}",
                    der.len(),
                    data_b64.len()
                );
                assert_eq!(
                    data_b64.bytes().rev().take_while(|&b| b == b'=').count(),
                    expected_padding,
                    "{product} DER len {} (mod 3 = {expected_rem})",
                    der.len()
                );
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(&data_b64)
                    .unwrap_or_else(|e| {
                        panic!(
                            "{product} DER len {} failed strict STANDARD decode: {e}",
                            der.len()
                        )
                    });
                assert_eq!(decoded, der);
                let round_tripped = X509::from_der(&decoded).unwrap();
                assert_eq!(
                    round_tripped
                        .digest(MessageDigest::sha256())
                        .unwrap()
                        .as_ref(),
                    cert.digest(MessageDigest::sha256()).unwrap().as_ref()
                );
            }
        }
    }

    #[tokio::test]
    async fn mobileconfig_send_serves_padded_profile_with_matching_headers() {
        let hostname = ServerHostname::new(InternedString::intern("sample-server")).unwrap();
        let cert = X509::from_pem(TEST_ROOT_CA_REM1_PEM.as_bytes()).unwrap();
        let der = cert.to_der().unwrap();
        assert_eq!(der.len() % 3, 1);

        let response = mobileconfig_send(&cert, &hostname).unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            header(&response, CONTENT_TYPE),
            "application/x-apple-aspen-config"
        );
        assert_eq!(
            header(&response, http::header::CONTENT_DISPOSITION),
            "attachment; filename=\"sample-server.mobileconfig\""
        );
        let content_length: usize = header(&response, CONTENT_LENGTH).parse().unwrap();
        let raw_body = body(response).await;
        assert_eq!(raw_body.len(), content_length);

        let plist = std::str::from_utf8(&raw_body).unwrap();
        let data_b64 = extract_mobileconfig_cert_data(plist);
        assert_eq!(data_b64.len() % 4, 0);
        assert!(data_b64.ends_with("=="));
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&data_b64)
            .unwrap();
        assert_eq!(decoded, der);
    }
}
