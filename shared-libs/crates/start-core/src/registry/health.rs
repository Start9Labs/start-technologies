use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use axum::Json;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use crate::prelude::*;
use crate::registry::context::RegistryContext;

const DEGRADED_AFTER_REFUSAL: Duration = Duration::from_secs(300);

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
#[serde(rename_all = "lowercase")]
enum HealthStatus {
    Ok,
    /// At least one dump admission failed in the last five minutes.
    Degraded,
}

impl HealthStatus {
    fn code(&self) -> StatusCode {
        match self {
            Self::Ok => StatusCode::OK,
            Self::Degraded => StatusCode::SERVICE_UNAVAILABLE,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Health {
    status: HealthStatus,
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
        let (refused, since_refusal) = ctx.dump_admission.refusals();
        Self {
            status: if since_refusal.is_some_and(|since| since < DEGRADED_AFTER_REFUSAL) {
                HealthStatus::Degraded
            } else {
                HealthStatus::Ok
            },
            streams: stats.streams.load(Ordering::Relaxed),
            mirrors,
            dumps_in_flight: ctx.dump_admission.in_flight(),
            max_concurrent_dumps: ctx.dump_admission.limit(),
            dumps: stats.dumps.load(Ordering::Relaxed),
            replays: stats.replays.load(Ordering::Relaxed),
            refused,
            seconds_since_refusal: since_refusal.map(|since| since.as_secs()),
            history,
            rss_bytes: proc_status_bytes(&proc_status, "VmRSS:"),
            peak_rss_bytes: proc_status_bytes(&proc_status, "VmHWM:"),
        }
    }
}

pub(super) async fn health(ctx: &RegistryContext) -> Response {
    let health = Health::of(ctx).await;
    (
        health.status.code(),
        [(header::CACHE_CONTROL, "no-store")],
        Json(health),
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
