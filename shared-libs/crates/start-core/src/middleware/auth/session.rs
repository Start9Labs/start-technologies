use std::num::NonZeroUsize;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{FromRequestParts, Request};
use axum::response::{IntoResponse, Response};
use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt};
use http::StatusCode;
use rpc_toolkit::{UpgradedWebSocket, WebSocketOptions, WebSocketUpgrader};
use url::Url;

use super::signature::{SignatureAuthContext, request_identities};
use crate::prelude::*;
use crate::rpc_continuations::{Guid, RpcContinuations};
use crate::sign::AnyVerifyingKey;
use crate::sign::session::{ServerIdentity, Target};
use crate::util::net::secure::{EncryptedSocket, wire_message_size};

/// Immutable provenance of a completed encrypted exchange, without cached enrollment or roles.
#[derive(Clone)]
pub struct SecureSession {
    peer: AnyVerifyingKey,
    address: InternedString,
    origin: crate::net::request_origin::RequestOrigin,
}

impl SecureSession {
    /// The cryptographically verified remote identity, independently of enrollment.
    pub fn peer(&self) -> &AnyVerifyingKey {
        &self.peer
    }
    /// The ingress-validated server name bound into the exchange.
    pub fn address(&self) -> &InternedString {
        &self.address
    }

    pub(crate) fn origin(&self) -> &crate::net::request_origin::RequestOrigin {
        &self.origin
    }
}

/// The server identity and names an encrypted GUID continuation is admitted under.
pub struct ContinuationAdmission {
    server_identity: ServerIdentity,
    contexts: Vec<InternedString>,
}

impl ContinuationAdmission {
    pub fn new<'a, C: SignatureAuthContext>(
        context: &'a C,
        request: &'a Request,
    ) -> impl Future<Output = Result<Self, Error>> + Send + 'a {
        let contexts = request_identities(context, request);
        let server_identity = context.server_identity();
        async move {
            Ok(Self {
                contexts: contexts.await?,
                server_identity: server_identity?,
            })
        }
    }

    /// Admits a fresh encrypted continuation for this exact GUID.
    /// Applies no clock or nonce check: redeeming spends the single-use GUID.
    pub(crate) async fn accept(
        self,
        socket: rpc_toolkit::BoxWebSocket,
        incoming: NonZeroUsize,
        guid: &Guid,
    ) -> Result<EncryptedSocket, Error> {
        let (_, _, socket) = EncryptedSocket::accept(
            socket,
            &self.server_identity,
            &self.contexts,
            incoming,
            &Target::Continuation(guid.clone()),
            |_| async { Ok(()) },
        )
        .await?;
        Ok(socket)
    }
}

/// Redeems a GUID continuation on its `/rpc/v2/<guid>` route, through encrypted admission.
pub async fn redeem_encrypted_continuation<C: SignatureAuthContext + Sync>(
    context: &C,
    continuations: &RpcContinuations,
    guid: Guid,
    request: Request,
) -> Response {
    let admission = match ContinuationAdmission::new(context, &request).await {
        Ok(admission) => admission,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let (mut parts, _) = request.into_parts();
    let ws = match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
        Ok(ws) => ws,
        Err(rejection) => return rejection.into_response(),
    };
    match continuations.get_ws_handler(&guid).await {
        Some(handler) => handler.on_upgrade(ws, guid, Some(admission)),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Redeems a GUID continuation on its legacy `/ws/rpc/<guid>` route, in plaintext.
pub async fn redeem_plaintext_continuation(
    continuations: &RpcContinuations,
    guid: Guid,
    ws: WebSocketUpgrade,
) -> Response {
    match continuations.get_ws_handler(&guid).await {
        Some(handler) => handler.on_upgrade(ws, guid, None),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Provides connection provenance independently of database or authentication policy.
pub trait SessionContext {
    fn secure_session(&self) -> Option<&SecureSession> {
        None
    }
}

/// Browser transport settings generated from the native protocol owners.
pub fn browser_profile() -> serde_json::Value {
    let mut identity = crate::sign::session::wire_profile();
    identity["fingerprint"] = crate::sign::fingerprint::wire_profile();
    serde_json::json!({
        "identity": identity,
        "transport": crate::util::net::secure::browser_profile(),
        "rpcPath": RpcSessionUpgrader::PATH,
    })
}

/// Encrypted admission is mandatory for the bare RPC endpoint.
pub struct RpcSessionUpgrader;

impl RpcSessionUpgrader {
    /// The shared encrypted RPC endpoint.
    pub const PATH: &'static str = "/rpc/v2";

    /// RPC WebSocket endpoint under an HTTP deployment base.
    pub fn url(mut base: Url) -> Result<Url, Error> {
        let scheme = match base.scheme() {
            "https" => "wss",
            "http" => "ws",
            _ => {
                return Err(Error::new(
                    eyre!("{}", t!("context.cli.cannot-parse-scheme-from-base-url")),
                    ErrorKind::ParseUrl,
                ));
            }
        };
        base.path_segments_mut()
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
            .with_kind(ErrorKind::ParseUrl)?
            .pop_if_empty()
            .extend(Self::PATH.trim_start_matches('/').split('/'));
        base.set_scheme(scheme)
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
            .with_kind(ErrorKind::ParseUrl)?;
        Ok(base)
    }

    /// Signed-DH admission before RPC parsing.
    pub fn route<C: SignatureAuthContext + Clone>(
        server: rpc_toolkit::HttpServer<C>,
    ) -> axum::routing::MethodRouter {
        axum::routing::any(server.for_websocket().with_upgrader(Self))
            .layer(crate::middleware::cors::layer())
    }
}

pub mod client;

#[cfg(test)]
mod tests;

impl<C: SignatureAuthContext + Clone> WebSocketUpgrader<C> for RpcSessionUpgrader {
    fn max_wire_message_size(&self, logical: NonZeroUsize) -> NonZeroUsize {
        wire_message_size(logical)
    }
    fn request_context(&self, context: &C) -> C {
        context.clone()
    }
    fn upgrade(
        &self,
        context: Arc<C>,
        parts: http::request::Parts,
        socket: axum::extract::ws::WebSocket,
        options: WebSocketOptions,
    ) -> BoxFuture<'static, Result<UpgradedWebSocket<C>, axum::Error>> {
        async move {
            let request = Request::from_parts(parts, Body::empty());
            let socket: rpc_toolkit::BoxWebSocket = match request
                .extensions()
                .get::<crate::net::web_server::RouterEpoch>()
                .cloned()
            {
                Some(epoch) => Box::new(socket.take_until(Box::pin(epoch.changed()))),
                None => Box::new(socket),
            };
            let allowed = request_identities(&*context, &request)
                .await
                .map_err(|error| axum::Error::new(error.source))?;
            let server_identity = context
                .server_identity()
                .map_err(|error| axum::Error::new(error.source))?;
            let replay_check = context.replay_check();
            let (peer, address, socket) = EncryptedSocket::accept(
                socket,
                &server_identity,
                &allowed,
                options.max_message_size,
                &Target::Rpc,
                |commitment| replay_check.check(commitment),
            )
            .await
            .map_err(|error| axum::Error::new(error.source))?;
            let scoped = (*context).clone().with_secure_session(SecureSession {
                peer,
                address,
                origin: crate::net::request_origin::RequestOrigin::from_extensions(
                    request.extensions(),
                ),
            });
            Ok(UpgradedWebSocket {
                context: Arc::new(scoped),
                socket: Box::new(socket),
            })
        }
        .boxed()
    }
}
