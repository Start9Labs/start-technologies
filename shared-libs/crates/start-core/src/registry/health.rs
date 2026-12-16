use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use crate::prelude::*;
use crate::registry::context::RegistryContext;
use crate::util::sync::SyncMutex;

/// How long after refusing a dump the registry reports itself degraded.
const DEGRADED_AFTER_REFUSAL: Duration = Duration::from_secs(300);

/// Index subscription counters since the registry started.
#[derive(Default)]
pub struct SubscriptionStats {
    streams: AtomicUsize,
    dumps: AtomicU64,
    replays: AtomicU64,
    refused: AtomicU64,
    last_refusal: SyncMutex<Option<Instant>>,
}

/// Counts an open streamed subscription until dropped.
pub struct OpenStream<'a>(&'a SubscriptionStats);

impl Drop for OpenStream<'_> {
    fn drop(&mut self) {
        self.0.streams.fetch_sub(1, Ordering::Relaxed);
    }
}

impl SubscriptionStats {
    pub fn opened(&self) -> OpenStream<'_> {
        self.streams.fetch_add(1, Ordering::Relaxed);
        OpenStream(self)
    }

    pub fn dumped(&self) {
        self.dumps.fetch_add(1, Ordering::Relaxed);
    }

    pub fn replayed(&self) {
        self.replays.fetch_add(1, Ordering::Relaxed);
    }

    /// Passes the result through, counting a `RateLimited` error as a refused dump.
    pub fn counting_refusal<T>(&self, res: Result<T, Error>) -> Result<T, Error> {
        if res
            .as_ref()
            .is_err_and(|e| e.kind == ErrorKind::RateLimited)
        {
            self.refused.fetch_add(1, Ordering::Relaxed);
            self.last_refusal
                .mutate(|last| *last = Some(Instant::now()));
        }
        res
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Health {
    /// `degraded` within five minutes of refusing a dump.
    status: &'static str,
    streams: usize,
    mirrors: usize,
    dumps_in_flight: usize,
    max_concurrent_dumps: usize,
    dumps: u64,
    replays: u64,
    refused: u64,
    seconds_since_refusal: Option<u64>,
    history: Option<HistoryHealth>,
    rss_bytes: Option<u64>,
    peak_rss_bytes: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HistoryHealth {
    lineage: InternedString,
    floor: u64,
    revision: u64,
}

/// A `kB` field of `/proc/self/status`, in bytes.
fn proc_status_bytes(status: &str, field: &str) -> Option<u64> {
    let line = status.lines().find(|line| line.starts_with(field))?;
    let kb = line[field.len()..].trim().strip_suffix("kB")?.trim();
    kb.parse::<u64>().ok().map(|kb| kb * 1024)
}

impl Health {
    pub async fn of(ctx: &RegistryContext) -> Self {
        let stats = &ctx.subscription_stats;
        let since_refusal = stats
            .last_refusal
            .peek(|last| last.map(|last| last.elapsed()));
        let history = match ctx.index_mirrors.history() {
            Some(history) => {
                let (floor, revision) = history.reach().await;
                Some(HistoryHealth {
                    lineage: history.lineage().clone(),
                    floor,
                    revision,
                })
            }
            None => None,
        };
        let status = tokio::fs::read_to_string("/proc/self/status")
            .await
            .unwrap_or_default();
        Self {
            status: if since_refusal.is_some_and(|since| since < DEGRADED_AFTER_REFUSAL) {
                "degraded"
            } else {
                "ok"
            },
            streams: stats.streams.load(Ordering::Relaxed),
            mirrors: ctx.index_mirrors.live().await,
            dumps_in_flight: ctx.max_concurrent_dumps - ctx.dump_permits.available_permits(),
            max_concurrent_dumps: ctx.max_concurrent_dumps,
            dumps: stats.dumps.load(Ordering::Relaxed),
            replays: stats.replays.load(Ordering::Relaxed),
            refused: stats.refused.load(Ordering::Relaxed),
            seconds_since_refusal: since_refusal.map(|since| since.as_secs()),
            history,
            rss_bytes: proc_status_bytes(&status, "VmRSS:"),
            peak_rss_bytes: proc_status_bytes(&status, "VmHWM:"),
        }
    }
}

/// `GET /health`: 200 while ok, 503 while degraded.
pub async fn health(ctx: &RegistryContext) -> Response {
    let health = Health::of(ctx).await;
    let code = if health.status == "ok" {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (code, Json(health)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_memory_from_proc_status() {
        let status = "Name:\tregistrybox\nVmHWM:\t  3900000 kB\nVmRSS:\t   750000 kB\n";
        assert_eq!(proc_status_bytes(status, "VmRSS:"), Some(750_000 * 1024));
        assert_eq!(proc_status_bytes(status, "VmHWM:"), Some(3_900_000 * 1024));
        assert_eq!(proc_status_bytes(status, "VmSwap:"), None);
    }

    #[test]
    fn open_streams_count_until_dropped() {
        let stats = SubscriptionStats::default();
        let first = stats.opened();
        let second = stats.opened();
        assert_eq!(stats.streams.load(Ordering::Relaxed), 2);
        drop(first);
        drop(second);
        assert_eq!(stats.streams.load(Ordering::Relaxed), 0);
    }
}
