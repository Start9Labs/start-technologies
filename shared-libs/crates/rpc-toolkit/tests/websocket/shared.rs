use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use axum::body::Bytes;
use axum::extract::ws::Message;
use futures::future::BoxFuture;
use futures::{FutureExt, Sink, SinkExt, Stream, StreamExt};
use imbl_value::Value;
use rpc_toolkit::{
    from_fn_async, BoxWebSocket, Context, HandlerArgs, HandlerExt, ParentHandler, RpcStream,
    Server, UpgradedWebSocket, WebSocketOptions, WebSocketTransport, WebSocketUpgrader,
};
use yajrc::RpcError;

use super::{receive, send, serve};

#[derive(Clone)]
struct SharedContext {
    payload: Value,
    sent: Arc<Mutex<Vec<Vec<Bytes>>>>,
}
impl Context for SharedContext {}

/// Records each text message's segments before passing them on.
struct RecordingSocket {
    inner: BoxWebSocket,
    sent: Arc<Mutex<Vec<Vec<Bytes>>>>,
}

impl WebSocketTransport for RecordingSocket {
    fn start_send_text(&mut self, segments: Vec<Bytes>) -> Result<(), axum::Error> {
        self.sent.lock().unwrap().push(segments.clone());
        self.inner.start_send_text(segments)
    }
}
impl Stream for RecordingSocket {
    type Item = Result<Message, axum::Error>;
    fn poll_next(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Option<Self::Item>> {
        self.get_mut().inner.poll_next_unpin(cx)
    }
}
impl Sink<Message> for RecordingSocket {
    type Error = axum::Error;
    fn poll_ready(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        self.get_mut().inner.poll_ready_unpin(cx)
    }
    fn start_send(self: Pin<&mut Self>, message: Message) -> Result<(), Self::Error> {
        self.get_mut().inner.start_send_unpin(message)
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        self.get_mut().inner.poll_flush_unpin(cx)
    }
    fn poll_close(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        self.get_mut().inner.poll_close_unpin(cx)
    }
}

struct RecordingUpgrader;

impl WebSocketUpgrader<SharedContext> for RecordingUpgrader {
    fn max_wire_message_size(&self, logical: std::num::NonZeroUsize) -> std::num::NonZeroUsize {
        logical
    }
    fn request_context(&self, context: &SharedContext) -> SharedContext {
        context.clone()
    }
    fn upgrade(
        &self,
        context: Arc<SharedContext>,
        _: axum::http::request::Parts,
        socket: BoxWebSocket,
        _: WebSocketOptions,
    ) -> BoxFuture<'static, Result<UpgradedWebSocket<SharedContext>, axum::Error>> {
        async move {
            Ok(UpgradedWebSocket {
                socket: Box::new(RecordingSocket {
                    inner: socket,
                    sent: context.sent.clone(),
                }),
                context,
            })
        }
        .boxed()
    }
}

#[tokio::test]
async fn shared_payloads_reach_the_transport_as_one_encoding_for_every_request() {
    let payload = imbl_value::json!({ "index": { "name": "registry", "list": [1, 2, 3] } });
    let json = payload.shared_json();
    let context = SharedContext {
        payload,
        sent: Default::default(),
    };
    let base = context.clone();
    let server = Server::new(
        move || {
            let base = base.clone();
            async move { Ok(base) }
        },
        ParentHandler::new()
            .subcommand(
                "payload",
                from_fn_async(|args: HandlerArgs<SharedContext>| async move {
                    Ok::<_, RpcError>(args.context.payload.clone())
                })
                .no_cli()
                .no_ts(),
            )
            .subcommand(
                "stream",
                from_fn_async(
                    |args: HandlerArgs<
                        SharedContext,
                        rpc_toolkit::Empty,
                        rpc_toolkit::Empty,
                        Value,
                        Value,
                    >| async move {
                        let stream: RpcStream<Value, Value> = args.rpc_stream.unwrap();
                        let payload = args.context.payload.clone();
                        tokio::spawn(async move {
                            stream.send_value(payload).await.unwrap();
                            stream.close(Ok::<_, RpcError>(Value::Null)).unwrap();
                        });
                        Ok::<_, RpcError>(Value::Null)
                    },
                )
                .no_cli()
                .no_ts(),
            ),
    )
    .for_websocket()
    .with_upgrader(RecordingUpgrader);
    let (url, _guard) = serve(server).await;
    let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let expected = serde_json::json!({ "index": { "name": "registry", "list": [1, 2, 3] } });

    for id in [7, 8] {
        send(
            &mut socket,
            serde_json::json!({"jsonrpc":"2.0","id":id,"method":"payload"}),
        )
        .await;
        let response = receive(&mut socket).await;
        assert_eq!(response["id"], id);
        assert_eq!(response["result"], expected);
    }
    send(
        &mut socket,
        serde_json::json!({"jsonrpc":"2.0","rpcstream":"1.0","id":9,"method":"stream"}),
    )
    .await;
    assert_eq!(
        receive(&mut socket).await["result"],
        serde_json::Value::Null
    );
    let event = receive(&mut socket).await;
    assert_eq!(event["id"], 9);
    assert_eq!(event["result"], expected);

    let sent = context.sent.lock().unwrap();
    let carrying = sent
        .iter()
        .filter(|segments| {
            segments.iter().any(|segment| {
                segment.as_ptr() == json.get().as_ptr() && segment.len() == json.get().len()
            })
        })
        .count();
    assert_eq!(carrying, 3);
}
