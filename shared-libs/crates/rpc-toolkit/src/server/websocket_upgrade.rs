use std::convert::TryFrom;
use std::future::Future;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocketUpgrade};
use axum::extract::FromRequestParts;
use axum::response::Response;
use futures::future::ready;
use futures::{SinkExt, StreamExt};
use http::request::Parts;
use http::{header, StatusCode, Version};
use hyper::upgrade::OnUpgrade;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
pub use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame as WireClose, Role};
use tokio_tungstenite::tungstenite::{Message as WireMessage, Utf8Bytes as WireText};
use tokio_tungstenite::WebSocketStream;

use super::websocket::BoxWebSocket;
use super::write_stall::WriteStallTimeout;

/// A WebSocket upgrade with an optional write timeout scoped to the upgraded stream.
pub struct RpcWebSocketUpgrade {
    pending: OnUpgrade,
    accept_key: Option<String>,
}

impl<S: Send + Sync> FromRequestParts<S> for RpcWebSocketUpgrade {
    type Rejection = WebSocketUpgradeRejection;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        // Axum removes the upgrade future during validation.
        let pending = parts.extensions.get::<OnUpgrade>().cloned();
        let _ = WebSocketUpgrade::from_request_parts(parts, state).await?;
        let accept_key = (parts.version <= Version::HTTP_11)
            .then(|| derive_accept_key(parts.headers[header::SEC_WEBSOCKET_KEY].as_bytes()));
        Ok(Self {
            pending: pending.expect("validated upgrades have an OnUpgrade"),
            accept_key,
        })
    }
}

impl RpcWebSocketUpgrade {
    /// Returns the HTTP upgrade response and gives the callback the negotiated stream.
    /// A stalled write cannot borrow progress from other streams on the connection.
    #[must_use = "return the upgrade response to establish the WebSocket"]
    pub fn on_upgrade<F, Fut>(
        self,
        config: WebSocketConfig,
        write_timeout: Option<Duration>,
        callback: F,
    ) -> Response
    where
        F: FnOnce(BoxWebSocket) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let Self {
            pending,
            accept_key,
        } = self;
        tokio::spawn(async move {
            let Ok(io) = pending.await else {
                return;
            };
            let io = TokioIo::new(io);
            let socket = match write_timeout {
                Some(timeout) => server_socket(WriteStallTimeout::new(io, timeout), config).await,
                None => server_socket(io, config).await,
            };
            callback(socket).await;
        });
        match accept_key {
            Some(key) => Response::builder()
                .status(StatusCode::SWITCHING_PROTOCOLS)
                .header(header::CONNECTION, "upgrade")
                .header(header::UPGRADE, "websocket")
                .header(header::SEC_WEBSOCKET_ACCEPT, key)
                .body(Body::empty())
                .unwrap(),
            None => Response::new(Body::empty()),
        }
    }
}

async fn server_socket<I: AsyncRead + AsyncWrite + Send + Unpin + 'static>(
    io: I,
    config: WebSocketConfig,
) -> BoxWebSocket {
    let socket = WebSocketStream::from_raw_socket(io, Role::Server, Some(config)).await;
    super::websocket::box_websocket(
        socket
            .sink_map_err(axum::Error::new)
            .with(|message| ready(Ok::<_, axum::Error>(to_wire(message))))
            .filter_map(|message| {
                ready(match message {
                    Ok(message) => from_wire(message).map(Ok),
                    Err(error) => Some(Err(axum::Error::new(error))),
                })
            }),
    )
}

fn wire_text(text: Utf8Bytes) -> WireText {
    WireText::try_from(Bytes::from(text)).expect("validated Axum text")
}

fn axum_text(text: WireText) -> Utf8Bytes {
    Utf8Bytes::try_from(Bytes::from(text)).expect("validated Tungstenite text")
}

fn to_wire(message: Message) -> WireMessage {
    match message {
        Message::Text(text) => WireMessage::Text(wire_text(text)),
        Message::Binary(bytes) => WireMessage::Binary(bytes),
        Message::Ping(bytes) => WireMessage::Ping(bytes),
        Message::Pong(bytes) => WireMessage::Pong(bytes),
        Message::Close(frame) => WireMessage::Close(frame.map(|frame| WireClose {
            code: frame.code.into(),
            reason: wire_text(frame.reason),
        })),
    }
}

fn from_wire(message: WireMessage) -> Option<Message> {
    Some(match message {
        WireMessage::Text(text) => Message::Text(axum_text(text)),
        WireMessage::Binary(bytes) => Message::Binary(bytes),
        WireMessage::Ping(bytes) => Message::Ping(bytes),
        WireMessage::Pong(bytes) => Message::Pong(bytes),
        WireMessage::Close(frame) => Message::Close(frame.map(|frame| CloseFrame {
            code: frame.code.into(),
            reason: axum_text(frame.reason),
        })),
        WireMessage::Frame(_) => return None,
    })
}
