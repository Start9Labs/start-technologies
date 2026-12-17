use std::io;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::task::{ready, Context as TaskContext, Poll};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::Message;
use axum::routing::{any, get};
use axum::serve::Listener;
use axum::{Extension, Router};
use futures::{FutureExt, Sink, SinkExt, Stream, StreamExt};
use http::{Method, Request, StatusCode, Version};
use http_body_util::Empty;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::service::TowerToHyperService;
use rpc_toolkit::requests::{preserve_request_reply, RequestTasks};
use rpc_toolkit::{
    from_fn_async, HandlerArgs, HandlerExt, RpcWebSocketUpgrade, Server, WebSocketConfig,
    WebSocketOptions, WebSocketTaskOwner, WriteStallTimeout,
};
use serde_json::json;
use tokio::io::{duplex, AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, Sleep};
use tokio_tungstenite::client_async;
use tokio_tungstenite::tungstenite::Message as ClientMessage;
use yajrc::RpcError;

use super::{receive, rpc_server, send, tree, ServerGuard, TestContext};

const TIMEOUT: Duration = Duration::from_secs(15);

/// Accepts one wire message per interval.
struct PacedSink {
    interval: Duration,
    next: Pin<Box<Sleep>>,
}

impl PacedSink {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            next: Box::pin(tokio::time::sleep(interval)),
        }
    }
}

impl Sink<Message> for PacedSink {
    type Error = axum::Error;

    fn poll_ready(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        ready!(self.get_mut().next.poll_unpin(cx));
        Poll::Ready(Ok(()))
    }

    fn start_send(self: Pin<&mut Self>, _: Message) -> Result<(), Self::Error> {
        let this = self.get_mut();
        let next = Instant::now() + this.interval;
        this.next.as_mut().reset(next);
        Ok(())
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        self.poll_ready(cx)
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        self.poll_ready(cx)
    }
}

impl Stream for PacedSink {
    type Item = Result<Message, axum::Error>;

    fn poll_next(self: Pin<&mut Self>, _: &mut TaskContext<'_>) -> Poll<Option<Self::Item>> {
        Poll::Pending
    }
}

#[tokio::test(start_paused = true)]
async fn progressing_writes_outlast_the_stall_timeout() {
    let mut socket = WriteStallTimeout::new(PacedSink::new(TIMEOUT / 2), TIMEOUT);
    let started = Instant::now();
    for _ in 0..8 {
        socket
            .feed(Message::Binary(vec![0; 16].into()))
            .await
            .unwrap();
    }
    socket.flush().await.unwrap();
    assert!(started.elapsed() > TIMEOUT * 4);
}

#[tokio::test(start_paused = true)]
async fn a_write_without_progress_fails_at_the_stall_timeout() {
    let mut socket = WriteStallTimeout::new(PacedSink::new(TIMEOUT * 2), TIMEOUT);
    let started = Instant::now();
    let error = socket
        .send(Message::Binary(vec![0; 16].into()))
        .await
        .unwrap_err();
    assert_eq!(started.elapsed(), TIMEOUT);
    assert!(error.to_string().contains("timed out"), "{}", error);
}

#[tokio::test(start_paused = true)]
async fn a_stalled_write_ends_a_waiting_reader() {
    let (mut writer, mut reader) =
        WriteStallTimeout::new(PacedSink::new(TIMEOUT * 2), TIMEOUT).split();
    let read = tokio::spawn(async move { reader.next().await.is_none() });
    assert!(writer
        .send(Message::Binary(vec![0; 16].into()))
        .await
        .is_err());
    assert!(read.await.unwrap());
}

#[tokio::test(start_paused = true)]
async fn stall_budget_runs_from_the_last_partial_write() {
    let (writer, mut peer) = duplex(4);
    let mut writer = WriteStallTimeout::new(writer, TIMEOUT);
    let sending = writer.write_all(b"abcdefghijkl");
    tokio::pin!(sending);
    assert!(futures::poll!(sending.as_mut()).is_pending());

    tokio::time::advance(TIMEOUT / 2).await;
    let mut read = [0; 4];
    peer.read_exact(&mut read).await.unwrap();
    assert_eq!(&read, b"abcd");
    assert!(futures::poll!(sending.as_mut()).is_pending());

    let tick = Duration::from_millis(1);
    tokio::time::advance(TIMEOUT - tick).await;
    assert!(futures::poll!(sending.as_mut()).is_pending());
    tokio::time::advance(tick).await;
    assert_eq!(sending.await.unwrap_err().kind(), io::ErrorKind::TimedOut);
}

struct DuplexListener(Option<DuplexStream>);

impl Listener for DuplexListener {
    type Io = DuplexStream;
    type Addr = ();

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.0.take() {
            Some(io) => (io, ()),
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn partial_writes_of_one_wire_message_outlast_the_stall_timeout() {
    const CAPACITY: usize = 1024;
    let (client, server) = duplex(CAPACITY);
    let rpc = rpc_server(TestContext::default())
        .for_websocket()
        .with_options(WebSocketOptions {
            send_timeout: TIMEOUT,
            ..Default::default()
        });
    let app = Router::new().route("/rpc", get(rpc));
    let _server = ServerGuard(tokio::spawn(async move {
        axum::serve(DuplexListener(Some(server)), app)
            .await
            .unwrap();
    }));
    let (mut socket, _) = client_async("ws://in-process.test/rpc", client)
        .await
        .unwrap();
    let params = json!({"payload": "x".repeat(5 * CAPACITY)});
    socket
        .send(ClientMessage::Text(
            json!({"jsonrpc":"2.0","id":1,"method":"echo","params":params})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();

    let started = Instant::now();
    let reply = socket.next();
    tokio::pin!(reply);
    // Each poll frees at most one buffer of write capacity.
    for _ in 0..8 {
        tokio::time::sleep(TIMEOUT / 3).await;
        if let Poll::Ready(message) = futures::poll!(reply.as_mut()) {
            let message = message.expect("missing reply").expect("reply write failed");
            let ClientMessage::Text(text) = message else {
                panic!("expected a text reply, got {:?}", message);
            };
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&text).unwrap(),
                json!({"jsonrpc":"2.0","id":1,"result":params}),
            );
            assert!(started.elapsed() > TIMEOUT);
            return;
        }
    }
    panic!("the reply did not complete with continuous write progress");
}

#[tokio::test(start_paused = true)]
async fn quiescence_cancels_producers_while_a_sibling_reply_is_still_writing() {
    const CAPACITY: usize = 1024;
    let (client, server) = duplex(CAPACITY);
    let context = TestContext::default();
    let base = context.clone();
    let rpc = Server::new(
        move || futures::future::ready(Ok(base.clone())),
        tree()
            .subcommand(
                "wait",
                from_fn_async(|args: HandlerArgs<TestContext>| async move {
                    preserve_request_reply();
                    args.context.started.notify_one();
                    args.context.release.notified().await;
                    Ok::<_, RpcError>(())
                })
                .no_cli()
                .no_ts(),
            )
            .subcommand(
                "large",
                from_fn_async(|args: HandlerArgs<TestContext>| async move {
                    args.context.started.notify_one();
                    Ok::<_, RpcError>("x".repeat(5 * CAPACITY))
                })
                .no_cli()
                .no_ts(),
            ),
    )
    .for_websocket()
    .with_options(WebSocketOptions {
        send_timeout: TIMEOUT,
        ..Default::default()
    });
    let requests = RequestTasks::default();
    let owner = requests.clone();
    let (task, connection) = oneshot::channel();
    let task = Mutex::new(Some(task));
    let upgrades = WebSocketTaskOwner::new(move |future| {
        let operation = owner.run(future);
        let guard = ServerGuard(tokio::spawn(async move {
            let _ = operation.await;
        }));
        let _ = task.lock().unwrap().take().unwrap().send(guard);
    });
    let app = Router::new()
        .route("/rpc", get(rpc))
        .layer(Extension(upgrades));
    let _server = ServerGuard(tokio::spawn(async move {
        axum::serve(DuplexListener(Some(server)), app)
            .await
            .unwrap();
    }));
    let (mut socket, _) = client_async("ws://in-process.test/rpc", client)
        .await
        .unwrap();
    let _connection = connection.await.unwrap();

    for (id, method, params) in [
        (1, "blocked", json!({"value":0})),
        (2, "wait", json!({})),
        (3, "large", json!({})),
    ] {
        send(
            &mut socket,
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
        )
        .await;
        tokio::time::timeout(TIMEOUT / 3, context.started.notified())
            .await
            .unwrap();
    }
    {
        let reply = socket.next();
        tokio::pin!(reply);
        assert!(futures::poll!(reply.as_mut()).is_pending());
    }
    assert_eq!(context.dropped.load(Ordering::SeqCst), 0);
    tokio::time::timeout(TIMEOUT / 3, requests.quiesce())
        .await
        .expect("producer cancellation must not wait for the socket to flush");
    assert_eq!(context.dropped.load(Ordering::SeqCst), 1);

    assert_eq!(
        receive(&mut socket).await,
        json!({"jsonrpc":"2.0","id":3,"result":"x".repeat(5 * CAPACITY)})
    );
    let rejected = receive(&mut socket).await;
    assert_eq!(rejected["id"], 1);
    assert_eq!(rejected["error"]["code"], -32800);
    context.release.notify_one();
    assert_eq!(
        receive(&mut socket).await,
        json!({"jsonrpc":"2.0","id":2,"result":null})
    );
}

#[tokio::test(start_paused = true)]
async fn sibling_http2_responses_do_not_extend_a_stalled_websocket_write() {
    let (client, server) = duplex(8192);
    let (complete, mut result) = mpsc::channel(1);
    let app = Router::new()
        .route("/health", get(|| async { StatusCode::NO_CONTENT }))
        .route(
            "/ws",
            any(move |upgrade: RpcWebSocketUpgrade| async move {
                upgrade.on_upgrade(
                    WebSocketConfig::default().write_buffer_size(0),
                    Some(TIMEOUT),
                    move |mut socket| async move {
                        let result = async {
                            for _ in 0..8 {
                                socket.send(Message::Binary(vec![0; 4096].into())).await?;
                            }
                            Ok::<_, axum::Error>(())
                        }
                        .await;
                        let _ = complete.try_send(result);
                    },
                )
            }),
        );
    let _server = ServerGuard(tokio::spawn(async move {
        hyper::server::conn::http2::Builder::new(TokioExecutor::new())
            .enable_connect_protocol()
            .serve_connection(TokioIo::new(server), TowerToHyperService::new(app))
            .await
            .unwrap();
    }));
    let (mut sender, driver) = hyper::client::conn::http2::Builder::new(TokioExecutor::new())
        .initial_stream_window_size(1024)
        .handshake(TokioIo::new(client))
        .await
        .unwrap();
    let _client = ServerGuard(tokio::spawn(async move { driver.await.unwrap() }));
    let health = || {
        Request::builder()
            .uri("http://in-process.test/health")
            .body(Empty::<Bytes>::new())
            .unwrap()
    };
    assert_eq!(
        sender.send_request(health()).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    sender.ready().await.unwrap();
    let mut upgrade = Request::builder()
        .method(Method::CONNECT)
        .version(Version::HTTP_2)
        .uri("http://in-process.test/ws")
        .header("sec-websocket-version", "13")
        .body(Empty::<Bytes>::new())
        .unwrap();
    upgrade
        .extensions_mut()
        .insert(hyper::ext::Protocol::from_static("websocket"));
    let response = sender.send_request(upgrade).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let _peer = hyper::upgrade::on(response).await.unwrap();

    for _ in 0..4 {
        tokio::time::sleep(TIMEOUT / 3).await;
        assert_eq!(
            sender.send_request(health()).await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
    }
    let error = result.try_recv().unwrap().unwrap_err();
    assert!(error.to_string().contains("timed out"), "{}", error);
}
