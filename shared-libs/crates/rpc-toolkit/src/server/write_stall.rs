use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{ready, Context, Poll, Waker};
use std::time::Duration;

use axum::extract::ws::Message;
use futures::{FutureExt, Sink, SinkExt, Stream, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::{Instant, Sleep};

/// Bytes a connection's transport has accepted for writing.
///
/// A server that serves each connection over [`ProgressIo`] and inserts its handle into
/// every request's extensions renews WebSocket write budgets on each accepted byte.
#[derive(Clone, Debug, Default)]
pub struct WriteProgress(Arc<AtomicU64>);

impl WriteProgress {
    fn written(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    fn record(&self, bytes: usize) {
        self.0.fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

/// Counts the bytes its transport accepts into a [`WriteProgress`].
#[pin_project::pin_project]
pub struct ProgressIo<T> {
    #[pin]
    inner: T,
    progress: WriteProgress,
}

impl<T> ProgressIo<T> {
    pub fn new(inner: T, progress: WriteProgress) -> Self {
        Self { inner, progress }
    }
}

impl<T: AsyncRead> AsyncRead for ProgressIo<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.project().inner.poll_read(cx, buf)
    }
}

impl<T: AsyncWrite> AsyncWrite for ProgressIo<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.project();
        let written = ready!(this.inner.poll_write(cx, buf))?;
        this.progress.record(written);
        Poll::Ready(Ok(written))
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.project();
        let written = ready!(this.inner.poll_write_vectored(cx, bufs))?;
        this.progress.record(written);
        Poll::Ready(Ok(written))
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.project().inner.poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.project().inner.poll_shutdown(cx)
    }
}

/// Fails a write once the transport accepts nothing for the timeout, then ends the stream.
///
/// Progress is a byte accepted by the [`WriteProgress`] given to [`Self::with_progress`],
/// or else a readiness, flush or close poll of the wrapped transport completing.
pub struct WriteStallTimeout<S> {
    inner: S,
    timeout: Duration,
    deadline: Option<Pin<Box<Sleep>>>,
    progress: Option<(WriteProgress, u64)>,
    timed_out: bool,
    reader: Option<Waker>,
}

fn stalled_write() -> axum::Error {
    axum::Error::new(io::Error::from(io::ErrorKind::TimedOut))
}

impl<S> WriteStallTimeout<S> {
    pub fn new(inner: S, timeout: Duration) -> Self {
        Self {
            inner,
            timeout,
            deadline: None,
            progress: None,
            timed_out: false,
            reader: None,
        }
    }

    /// Renews the timeout whenever the connection's transport accepts bytes.
    pub fn with_progress(mut self, progress: WriteProgress) -> Self {
        self.progress = Some((progress, 0));
        self
    }

    /// Whether bytes were accepted since the last observation.
    fn observe_progress(&mut self) -> bool {
        match &mut self.progress {
            Some((progress, seen)) => {
                let written = progress.written();
                let advanced = written != *seen;
                *seen = written;
                advanced
            }
            None => false,
        }
    }

    fn poll_deadline(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        loop {
            if self.deadline.is_none() {
                self.observe_progress();
                self.deadline = Some(Box::pin(tokio::time::sleep(self.timeout)));
            }
            let deadline = self.deadline.as_mut().unwrap();
            ready!(deadline.poll_unpin(cx));
            if !self.observe_progress() {
                return Poll::Ready(());
            }
            let renewed = Instant::now() + self.timeout;
            self.deadline.as_mut().unwrap().as_mut().reset(renewed);
        }
    }

    fn poll_progress(
        &mut self,
        cx: &mut Context<'_>,
        poll: impl FnOnce(&mut S, &mut Context<'_>) -> Poll<Result<(), axum::Error>>,
    ) -> Poll<Result<(), axum::Error>> {
        if !self.timed_out {
            if let Poll::Ready(result) = poll(&mut self.inner, cx) {
                self.deadline = None;
                return Poll::Ready(result);
            }
            ready!(self.poll_deadline(cx));
            self.timed_out = true;
            if let Some(reader) = self.reader.take() {
                reader.wake();
            }
        }
        Poll::Ready(Err(stalled_write()))
    }
}

impl<S: Stream + Unpin> Stream for WriteStallTimeout<S> {
    type Item = S::Item;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.timed_out {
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
            .poll_progress(cx, |inner, cx| inner.poll_ready_unpin(cx))
    }

    fn start_send(self: Pin<&mut Self>, message: Message) -> Result<(), Self::Error> {
        let this = self.get_mut();
        if this.timed_out {
            return Err(stalled_write());
        }
        this.inner.start_send_unpin(message)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.get_mut()
            .poll_progress(cx, |inner, cx| inner.poll_flush_unpin(cx))
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.get_mut()
            .poll_progress(cx, |inner, cx| inner.poll_close_unpin(cx))
    }
}
