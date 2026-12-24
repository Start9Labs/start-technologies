use std::io;
use std::pin::Pin;
use std::task::{ready, Context, Poll, Waker};
use std::time::Duration;

use axum::extract::ws::Message;
use futures::{FutureExt, Sink, SinkExt, Stream, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::Sleep;

enum WriteState {
    Idle,
    Blocked(Pin<Box<Sleep>>),
    TimedOut,
}

/// Bounds stalled writes and ends the stream on a timeout.
///
/// Wrap the upgraded byte stream to renew the budget on partial writes. When only a
/// message sink is available, progress is a completed sink operation.
pub struct WriteStallTimeout<S> {
    inner: S,
    timeout: Duration,
    write: WriteState,
    reader: Option<Waker>,
}

fn stalled_write() -> io::Error {
    io::ErrorKind::TimedOut.into()
}

impl<S> WriteStallTimeout<S> {
    pub fn new(inner: S, timeout: Duration) -> Self {
        Self {
            inner,
            timeout,
            write: WriteState::Idle,
            reader: None,
        }
    }

    fn timed_out(&self) -> bool {
        matches!(self.write, WriteState::TimedOut)
    }

    fn poll_progress<T, E>(
        &mut self,
        cx: &mut Context<'_>,
        poll: impl FnOnce(&mut S, &mut Context<'_>) -> Poll<Result<T, E>>,
        error: impl FnOnce(io::Error) -> E,
    ) -> Poll<Result<T, E>> {
        if !self.timed_out() {
            if let Poll::Ready(result) = poll(&mut self.inner, cx) {
                self.write = WriteState::Idle;
                return Poll::Ready(result);
            }
            if matches!(self.write, WriteState::Idle) {
                self.write = WriteState::Blocked(Box::pin(tokio::time::sleep(self.timeout)));
            }
            if let WriteState::Blocked(deadline) = &mut self.write {
                ready!(deadline.poll_unpin(cx));
            }
            self.write = WriteState::TimedOut;
            if let Some(reader) = self.reader.take() {
                reader.wake();
            }
        }
        Poll::Ready(Err(error(stalled_write())))
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for WriteStallTimeout<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.timed_out() {
            return Poll::Ready(Err(stalled_write()));
        }
        this.reader = Some(cx.waker().clone());
        Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for WriteStallTimeout<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.get_mut().poll_progress(
            cx,
            |inner, cx| Pin::new(inner).poll_write(cx, buf),
            std::convert::identity,
        )
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().poll_progress(
            cx,
            |inner, cx| Pin::new(inner).poll_flush(cx),
            std::convert::identity,
        )
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().poll_progress(
            cx,
            |inner, cx| Pin::new(inner).poll_shutdown(cx),
            std::convert::identity,
        )
    }
}

impl<S: Stream + Unpin> Stream for WriteStallTimeout<S> {
    type Item = S::Item;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.timed_out() {
            return Poll::Ready(None);
        }
        this.reader = Some(cx.waker().clone());
        this.inner.poll_next_unpin(cx)
    }
}

impl<S: Sink<Message, Error = axum::Error> + Unpin> Sink<Message> for WriteStallTimeout<S> {
    type Error = axum::Error;

    fn poll_ready(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.get_mut()
            .poll_progress(cx, |inner, cx| inner.poll_ready_unpin(cx), axum::Error::new)
    }

    fn start_send(self: Pin<&mut Self>, message: Message) -> Result<(), Self::Error> {
        let this = self.get_mut();
        if this.timed_out() {
            return Err(axum::Error::new(stalled_write()));
        }
        this.inner.start_send_unpin(message)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.get_mut()
            .poll_progress(cx, |inner, cx| inner.poll_flush_unpin(cx), axum::Error::new)
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.get_mut()
            .poll_progress(cx, |inner, cx| inner.poll_close_unpin(cx), axum::Error::new)
    }
}

impl<S: super::WebSocketTransport> super::WebSocketTransport for WriteStallTimeout<S> {
    fn start_send_text(&mut self, segments: Vec<axum::body::Bytes>) -> Result<(), axum::Error> {
        if self.timed_out() {
            return Err(axum::Error::new(stalled_write()));
        }
        self.inner.start_send_text(segments)
    }
}
