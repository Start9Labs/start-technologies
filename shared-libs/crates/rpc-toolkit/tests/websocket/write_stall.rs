use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{ready, Context as TaskContext, Poll};
use std::time::Duration;

use axum::extract::ws::Message;
use futures::future::BoxFuture;
use futures::{FutureExt, Sink, SinkExt, Stream, StreamExt};
use rpc_toolkit::{
    BoxWebSocket, UpgradedWebSocket, WebSocketOptions, WebSocketUpgrader, WriteStallTimeout,
};
use serde_json::json;
use tokio::time::{Instant, Sleep};
use tokio_tungstenite::connect_async;

use super::{receive, rpc_server, send, serve, TestContext};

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

const PACE: Duration = Duration::from_millis(60);

/// Precedes each text message with four pings, writing one wire message per pace.
struct PacedAdapter {
    inner: BoxWebSocket,
    queue: VecDeque<Message>,
    pause: Pin<Box<Sleep>>,
}

impl PacedAdapter {
    fn drain(&mut self, cx: &mut TaskContext<'_>) -> Poll<Result<(), axum::Error>> {
        while !self.queue.is_empty() {
            ready!(self.pause.poll_unpin(cx));
            ready!(self.inner.poll_ready_unpin(cx))?;
            self.inner
                .start_send_unpin(self.queue.pop_front().unwrap())?;
            self.pause.as_mut().reset(Instant::now() + PACE);
        }
        Poll::Ready(Ok(()))
    }
}

impl Stream for PacedAdapter {
    type Item = Result<Message, axum::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Option<Self::Item>> {
        self.get_mut().inner.poll_next_unpin(cx)
    }
}

impl Sink<Message> for PacedAdapter {
    type Error = axum::Error;

    fn poll_ready(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        let this = self.get_mut();
        ready!(this.drain(cx))?;
        this.inner.poll_ready_unpin(cx)
    }

    fn start_send(self: Pin<&mut Self>, message: Message) -> Result<(), Self::Error> {
        let this = self.get_mut();
        if let Message::Text(_) = message {
            this.queue
                .extend((0..4).map(|_| Message::Ping(Default::default())));
        }
        this.queue.push_back(message);
        Ok(())
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        let this = self.get_mut();
        ready!(this.drain(cx))?;
        this.inner.poll_flush_unpin(cx)
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        let this = self.get_mut();
        ready!(this.drain(cx))?;
        this.inner.poll_close_unpin(cx)
    }
}

struct PacedUpgrader;
impl WebSocketUpgrader<TestContext> for PacedUpgrader {
    fn max_wire_message_size(&self, logical: std::num::NonZeroUsize) -> std::num::NonZeroUsize {
        logical
    }
    fn request_context(&self, context: &TestContext) -> TestContext {
        context.clone()
    }
    fn upgrade(
        &self,
        context: Arc<TestContext>,
        _: axum::http::request::Parts,
        socket: BoxWebSocket,
        _: WebSocketOptions,
    ) -> BoxFuture<'static, Result<UpgradedWebSocket<TestContext>, axum::Error>> {
        async move {
            Ok(UpgradedWebSocket {
                context,
                socket: Box::new(PacedAdapter {
                    inner: socket,
                    queue: VecDeque::new(),
                    pause: Box::pin(tokio::time::sleep(Duration::ZERO)),
                }),
            })
        }
        .boxed()
    }
}

#[tokio::test]
async fn a_reply_written_in_progressing_pieces_outlasts_the_send_timeout() {
    let options = WebSocketOptions {
        send_timeout: PACE * 5 / 2,
        ..Default::default()
    };
    let (url, _server) = serve(
        rpc_server(TestContext::default())
            .for_websocket()
            .with_options(options)
            .with_upgrader(PacedUpgrader),
    )
    .await;
    let (mut socket, _) = connect_async(url).await.unwrap();
    let started = Instant::now();
    send(
        &mut socket,
        json!({"jsonrpc":"2.0","id":1,"method":"echo","params":{"answer":7}}),
    )
    .await;
    assert_eq!(
        receive(&mut socket).await,
        json!({"jsonrpc":"2.0","id":1,"result":{"answer":7}})
    );
    assert!(started.elapsed() >= PACE * 4);
}
