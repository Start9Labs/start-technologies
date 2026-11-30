use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::sync::LazyLock;
use std::time::Duration;

use axum::extract::ws::Message;
use futures::{SinkExt, StreamExt};
use http::HeaderMap;
use reqwest::Client;
use reqwest_websocket::RequestBuilderExt;
use rpc_toolkit::yajrc::RpcError;
use rpc_toolkit::{BoxWebSocket, RpcResponse};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use url::Url;

use crate::middleware::auth::signature::rpc_request_body;
use crate::prelude::*;
use crate::sign::Signer;
use crate::sign::commitment::request::unix_timestamp;
use crate::sign::session::{PeerIdentity, PreparedClient, Rejection, Target};
use crate::util::net::secure::{DEFAULT_RPC_RESPONSE_LIMIT, EncryptedSocket, wire_message_size};
use crate::util::net::tungstenite::reqwest_transport;
use crate::util::sync::SyncMutex;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const WRITE_TIMEOUT: Duration = Duration::from_secs(15);

mod reusable;
pub use reusable::Client as SessionClient;

#[cfg(test)]
mod tests;

async fn upgrade(
    client: &Client,
    url: Url,
    headers: HeaderMap,
    maximum: usize,
) -> Result<BoxWebSocket, Error> {
    let config = WebSocketConfig::default()
        .read_buffer_size(4096)
        .write_buffer_size(0)
        .max_write_buffer_size(maximum)
        .max_message_size(Some(maximum))
        .max_frame_size(Some(maximum));
    let socket = client
        .get(url)
        .headers(headers)
        .upgrade()
        .web_socket_config(config)
        .send()
        .await
        .with_kind(ErrorKind::Network)?
        .into_websocket()
        .await
        .with_kind(ErrorKind::Network)?;
    Ok(reqwest_transport(socket))
}

/// Opens a legacy socket with the caller's HTTP/1-only network client.
pub async fn legacy(client: &Client, url: Url) -> Result<BoxWebSocket, Error> {
    tokio::time::timeout(
        CONNECT_TIMEOUT,
        upgrade(client, url, HeaderMap::new(), DEFAULT_RPC_RESPONSE_LIMIT),
    )
    .await
    .with_kind(ErrorKind::Network)?
}

/// Returns the verified peer and socket after completed encrypted admission.
/// The selected hostname supplies HTTP authority; the URL selects the dial address.
pub async fn connect(
    client: &Client,
    signer: &Signer,
    url: Url,
    address: &str,
    target: Target,
    mut headers: HeaderMap,
) -> Result<(PeerIdentity, EncryptedSocket), Error> {
    let mut logical = url.clone();
    logical
        .set_host(Some(address))
        .with_kind(ErrorKind::ParseUrl)?;
    headers.insert(
        http::header::HOST,
        logical[url::Position::BeforeHost..url::Position::AfterPort]
            .parse::<http::HeaderValue>()
            .with_kind(ErrorKind::ParseUrl)?,
    );
    admit(signer, address, target, || {
        upgrade(
            client,
            url.clone(),
            headers.clone(),
            wire_message_size(NonZeroUsize::new(DEFAULT_RPC_RESPONSE_LIMIT).unwrap()).get(),
        )
    })
    .await
}

/// Seconds to add to this host's clock to sign for each server, learned from admitted retries.
static SERVER_CLOCK_OFFSETS: LazyLock<SyncMutex<BTreeMap<InternedString, i64>>> =
    LazyLock::new(Default::default);

fn server_time(address: &str) -> i64 {
    unix_timestamp()
        + SERVER_CLOCK_OFFSETS.peek(|offsets| offsets.get(address).copied().unwrap_or_default())
}

/// Signs at the server's last known clock. A [`Rejection::ClockSkew`] on RPC reconnects once,
/// signed at the server's reported time, and remembers that offset once it admits.
/// A continuation's GUID is spent by its first upgrade and never reconnects.
pub(crate) async fn admit<F, Fut>(
    signer: &Signer,
    address: &str,
    target: Target,
    upgrade: F,
) -> Result<(PeerIdentity, EncryptedSocket), Error>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<BoxWebSocket, Error>>,
{
    let attempt = |timestamp: i64| {
        let target = target.clone();
        let upgrade = &upgrade;
        async move {
            let prepared = PreparedClient::at(signer, address, target, timestamp).await?;
            let limit = NonZeroUsize::new(DEFAULT_RPC_RESPONSE_LIMIT).unwrap();
            tokio::time::timeout(CONNECT_TIMEOUT, async {
                EncryptedSocket::initiate(upgrade().await?, prepared, limit).await
            })
            .await
            .with_kind(ErrorKind::Network)?
        }
    };
    let error = match attempt(server_time(address)).await {
        Err(error) => error,
        admitted => return admitted,
    };
    let timestamp = match Rejection::of(&error) {
        Some(Rejection::ClockSkew { timestamp }) if target == Target::Rpc => timestamp.0,
        Some(Rejection::ClockSkew { .. }) => return Err(clock_mismatch()),
        _ => return Err(error),
    };
    let offset = timestamp - unix_timestamp();
    match attempt(timestamp).await {
        Ok(admitted) => {
            SERVER_CLOCK_OFFSETS.mutate(|offsets| offsets.insert(address.into(), offset));
            Ok(admitted)
        }
        Err(error) if matches!(Rejection::of(&error), Some(Rejection::ClockSkew { .. })) => {
            Err(clock_mismatch())
        }
        Err(error) => Err(error),
    }
}

fn clock_mismatch() -> Error {
    Error::new(
        eyre!("{}", t!("middleware.auth.session.client.clock-mismatch")),
        ErrorKind::InvalidSignature,
    )
}

pub(crate) fn request_body(method: &str, params: Value) -> Result<String, RpcError> {
    let mut body = rpc_request_body(method, params)?;
    body.insert_str(1, "\"jsonrpc\":\"2.0\",");
    Ok(body)
}

pub(crate) async fn request(socket: &mut EncryptedSocket, body: String) -> Result<Value, RpcError> {
    tokio::time::timeout(WRITE_TIMEOUT, socket.send(Message::Text(body.into())))
        .await
        .with_kind(ErrorKind::Network)?
        .with_kind(ErrorKind::Network)?;
    loop {
        let message = socket
            .next()
            .await
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::UnexpectedEof))
            .with_kind(ErrorKind::Network)?
            .with_kind(ErrorKind::Network)?;
        match message {
            Message::Text(text) => {
                return serde_json::from_str::<RpcResponse>(&text)
                    .with_kind(ErrorKind::Deserialization)?
                    .result;
            }
            Message::Ping(payload) => {
                tokio::time::timeout(WRITE_TIMEOUT, socket.send(Message::Pong(payload)))
                    .await
                    .with_kind(ErrorKind::Network)?
                    .with_kind(ErrorKind::Network)?;
            }
            Message::Pong(_) => (),
            _ => {
                return Err(Error::new(
                    std::io::Error::from(std::io::ErrorKind::UnexpectedEof),
                    ErrorKind::Network,
                )
                .into());
            }
        }
    }
}
