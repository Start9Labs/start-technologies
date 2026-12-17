use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use axum::Json;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use crate::prelude::*;
use crate::registry::context::RegistryContext;

#[derive(Default)]
pub(super) struct SubscriptionStats {
    streams: AtomicUsize,
    dumps: AtomicU64,
    replays: AtomicU64,
}

/// Counts a stream producer until it exits, including a redeemed continuation.
pub(super) struct OpenStream<'a>(&'a SubscriptionStats);

impl Drop for OpenStream<'_> {
    fn drop(&mut self) {
        self.0.streams.fetch_sub(1, Ordering::Relaxed);
    }
}

impl SubscriptionStats {
    pub(super) fn opened(&self) -> OpenStream<'_> {
        self.streams.fetch_add(1, Ordering::Relaxed);
        OpenStream(self)
    }

    pub(super) fn dumped(&self) {
        self.dumps.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn replayed(&self) {
        self.replays.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Health {
    streams: usize,
    mirrors: usize,
    dumps: u64,
    replays: u64,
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
    async fn of(ctx: &RegistryContext) -> Self {
        let stats = &ctx.subscription_stats;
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
        let proc_status = tokio::fs::read_to_string("/proc/self/status")
            .await
            .unwrap_or_default();
        let mirrors = ctx.index_mirrors.live().await;
        Self {
            streams: stats.streams.load(Ordering::Relaxed),
            mirrors,
            dumps: stats.dumps.load(Ordering::Relaxed),
            replays: stats.replays.load(Ordering::Relaxed),
            history,
            rss_bytes: proc_status_bytes(&proc_status, "VmRSS:"),
            peak_rss_bytes: proc_status_bytes(&proc_status, "VmHWM:"),
        }
    }
}

pub(super) async fn health(ctx: &RegistryContext) -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(Health::of(ctx).await),
    )
        .into_response()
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
