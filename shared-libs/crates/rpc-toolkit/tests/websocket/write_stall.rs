use std::io;
use std::pin::Pin;
use std::task::{ready, Context as TaskContext, Poll};
use std::time::Duration;

use axum::extract::ws::Message;
use axum::routing::get;
use axum::serve::Listener;
use axum::{Extension, Router};
use futures::{FutureExt, Sink, SinkExt, Stream, StreamExt};
use rpc_toolkit::{ProgressIo, WebSocketOptions, WriteProgress, WriteStallTimeout};
use serde_json::json;
use tokio::io::{duplex, DuplexStream};
use tokio::time::{Instant, Sleep};
use tokio_tungstenite::client_async;
use tokio_tungstenite::tungstenite::Message as ClientMessage;

use super::{rpc_server, ServerGuard, TestContext};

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

struct DuplexListener(Option<ProgressIo<DuplexStream>>);

impl Listener for DuplexListener {
    type Io = ProgressIo<DuplexStream>;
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
    let progress = WriteProgress::default();
    let app = Router::new()
        .route("/rpc", get(rpc))
        .layer(Extension(progress.clone()));
    let _server = ServerGuard(tokio::spawn(async move {
        axum::serve(DuplexListener(Some(ProgressIo::new(server, progress))), app)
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
