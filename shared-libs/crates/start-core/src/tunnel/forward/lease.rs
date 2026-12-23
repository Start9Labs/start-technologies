//! In-memory leases for auto (PCP-created) forwards, pinholes, and SNI routes.
//!
//! StartOS renews each PCP mapping before its lease lapses. If it stops (server
//! offline, exposure withdrawn, WireGuard key rotated) the [`reaper`](run) tears
//! the mapping down so a stale auto-forward can't linger on the gateway. Manual
//! (user-added) entries carry no lease and never expire.
//!
//! Volatile by design — leases live here, not in PatchDb, so a client's periodic
//! renewal never churns the persisted config (and never wakes DB subscribers).
//! On startup every auto DB entry is granted a fresh lease ([`seed_from_db`]);
//! the client's re-MAP after a tunnel restart (RFC 6887 §8.5 epoch reset) renews
//! it, and anything a departed client never renews is reaped after one lease.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::{Duration, Instant};

use crate::net::port_map::server::GatewayBackend;
use crate::prelude::*;
use crate::tunnel::context::TunnelContext;
use crate::tunnel::db::PortForward;
use crate::tunnel::forward::address::{ForwardAddress, PinholeAddress};

/// Lease granted to an auto entry restored from the DB on startup; the client's
/// re-MAP refreshes it well within this. Matches the server's max granted lease.
const STARTUP_LEASE_SECONDS: u32 = 3600;

/// Identity of one auto mapping's lease. DNAT and pinhole are keyed by their
/// single external address; an SNI backend by its hostname and device, since
/// hostnames share one external port and devices share one hostname.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum LeaseKey {
    Dnat(ForwardAddress),
    Sni {
        source: SocketAddrV4,
        hostname: String,
        device: Ipv4Addr,
    },
    /// A device's backend in the hostname-less fallback on an SNI-demuxed port.
    SniFallback {
        source: SocketAddrV4,
        device: Ipv4Addr,
    },
    Pinhole(PinholeAddress),
}

pub type Leases = BTreeMap<LeaseKey, Instant>;

/// Stamp (or refresh) an auto mapping's lease to `now + lifetime`, and wake the
/// reaper so it can pull its next wake-up earlier if this lease is now the
/// soonest to expire.
pub fn stamp(ctx: &TunnelContext, key: LeaseKey, lifetime: u32) {
    let expiry = Instant::now() + Duration::from_secs(u64::from(lifetime));
    ctx.leases.mutate(|l| {
        l.insert(key, expiry);
    });
    ctx.lease_wake.notify_one();
}

/// Forget a lease (the mapping was explicitly removed).
pub fn forget(ctx: &TunnelContext, key: &LeaseKey) {
    ctx.leases.mutate(|l| {
        l.remove(key);
    });
}

/// Grant a fresh lease to every auto forward / pinhole / SNI route in the DB —
/// run once at startup so restored auto entries expire if their client never
/// returns. Manual entries are left unleased (permanent).
pub async fn seed_from_db(ctx: &TunnelContext) -> Result<(), Error> {
    let peek = ctx.db.peek().await;
    let expiry = Instant::now() + Duration::from_secs(u64::from(STARTUP_LEASE_SECONDS));
    let mut seed = Vec::new();
    for (source, entry) in peek.as_port_forwards().de()?.0 {
        match entry {
            PortForward::Dnat { auto: true, .. } => seed.push(LeaseKey::Dnat(source)),
            PortForward::Sni { routes, fallback } => {
                for (hostname, pool) in routes {
                    for (device, backend) in pool.0 {
                        if backend.auto {
                            seed.push(LeaseKey::Sni {
                                source: source.address,
                                hostname: hostname.clone(),
                                device,
                            });
                        }
                    }
                }
                for (device, backend) in fallback.0 {
                    if backend.auto {
                        seed.push(LeaseKey::SniFallback {
                            source: source.address,
                            device,
                        });
                    }
                }
            }
            PortForward::Dnat { .. } => {}
        }
    }
    for (key, ph) in peek.as_pinholes6().de()?.0 {
        if ph.auto {
            seed.push(LeaseKey::Pinhole(key));
        }
    }
    ctx.leases.mutate(|l| {
        for key in seed {
            l.entry(key).or_insert(expiry);
        }
    });
    Ok(())
}

/// The reaper: tear down any auto mapping whose lease has lapsed, then sleep
/// exactly until the soonest remaining lease is due (or until a newly stamped,
/// sooner lease wakes it). Runs for the life of the tunnel.
pub async fn run(ctx: TunnelContext) {
    loop {
        match reap_expired(&ctx).await {
            Some(next) => {
                tokio::select! {
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(next)) => {}
                    _ = ctx.lease_wake.notified() => {}
                }
            }
            // No leases outstanding — wait for the next stamp to wake us.
            None => ctx.lease_wake.notified().await,
        }
    }
}

/// Keys whose lease has lapsed as of `now`.
fn expired_keys(leases: &Leases, now: Instant) -> Vec<LeaseKey> {
    leases
        .iter()
        .filter(|(_, exp)| **exp <= now)
        .map(|(k, _)| k.clone())
        .collect()
}

/// Reap every lapsed auto mapping, returning the soonest still-pending expiry
/// (the reaper's next wake-up), or `None` if no leases remain.
async fn reap_expired(ctx: &TunnelContext) -> Option<Instant> {
    let now = Instant::now();
    let expired = ctx.leases.peek(|l| expired_keys(l, now));
    for key in expired {
        // Re-check under the lock: a renewal between the snapshot and here
        // re-stamps a later expiry, in which case the client still wants it.
        if ctx
            .leases
            .peek(|l| l.get(&key).is_none_or(|exp| *exp > now))
        {
            continue;
        }
        match &key {
            LeaseKey::Dnat(source) => reap_dnat(ctx, source.clone()).await,
            LeaseKey::Sni {
                source,
                hostname,
                device,
            } => reap_sni(ctx, *source, hostname, *device).await,
            LeaseKey::SniFallback { source, device } => {
                reap_sni_fallback(ctx, *source, *device).await
            }
            LeaseKey::Pinhole(k) => reap_pinhole(ctx, k.clone()).await,
        }
        // Drop the lease unless a renewal extended it while we reaped.
        ctx.leases.mutate(|l| {
            if l.get(&key).is_some_and(|exp| *exp <= now) {
                l.remove(&key);
            }
        });
    }
    ctx.leases.peek(|l| l.values().min().copied())
}

async fn reap_dnat(ctx: &TunnelContext, source: ForwardAddress) {
    // Never touch a manual forward or an SNI-occupied port; only auto DNAT.
    let auto = ctx
        .db
        .peek()
        .await
        .as_port_forwards()
        .de()
        .ok()
        .and_then(|pf| pf.0.get(&source).cloned())
        .is_some_and(|e| matches!(e, PortForward::Dnat { auto: true, .. }));
    if !auto {
        return;
    }
    if ctx
        .db
        .mutate(|db| {
            db.as_port_forwards_mut().mutate(|pf| {
                pf.0.remove(&source);
                Ok(())
            })
        })
        .await
        .result
        .is_ok()
    {
        if let Some(rc) = ctx.active_forwards.mutate(|m| m.remove(&source)) {
            drop(rc);
            ctx.forward.gc().await.log_err();
        }
        tracing::info!("PCP lease lapsed: removed auto forward {source}");
    }
}

async fn reap_sni(ctx: &TunnelContext, source: SocketAddrV4, hostname: &str, device: Ipv4Addr) {
    let target = ctx
        .db
        .peek()
        .await
        .as_port_forwards()
        .de()
        .ok()
        .and_then(|pf| match pf.0.get(&source.into()) {
            Some(PortForward::Sni { routes, .. }) => routes
                .get(hostname)?
                .get(&device)
                .filter(|backend| backend.auto)
                .map(|backend| SocketAddrV4::new(device, backend.port)),
            _ => None,
        });
    let Some(target) = target else {
        return;
    };
    ctx.remove_sni_forward(source, target, &[hostname.to_string()])
        .await;
    tracing::info!("PCP lease lapsed: removed auto SNI route {hostname} to {target} on {source}");
}

async fn reap_sni_fallback(ctx: &TunnelContext, source: SocketAddrV4, device: Ipv4Addr) {
    let target = ctx
        .db
        .peek()
        .await
        .as_port_forwards()
        .de()
        .ok()
        .and_then(|pf| match pf.0.get(&source.into()) {
            Some(PortForward::Sni { fallback, .. }) => fallback
                .get(&device)
                .filter(|backend| backend.auto)
                .map(|backend| SocketAddrV4::new(device, backend.port)),
            _ => None,
        });
    let Some(target) = target else {
        return;
    };
    ctx.remove_sni_fallback(source, target).await;
    tracing::info!("PCP lease lapsed: removed auto SNI fallback to {target} on {source}");
}

async fn reap_pinhole(ctx: &TunnelContext, key: PinholeAddress) {
    if crate::tunnel::forward::pinhole::remove_pinhole(
        ctx,
        *key.ip(),
        key.port(),
        true,
        key.transport.clone(),
    )
    .await
    {
        tracing::info!("PCP lease lapsed: removed auto pinhole {key}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_lapsed_leases_are_selected() {
        let now = Instant::now();
        let mut leases = Leases::new();
        let live = LeaseKey::Dnat("1.2.3.4:443".parse().unwrap());
        let lapsed = LeaseKey::Dnat("1.2.3.4:8443".parse().unwrap());
        let boundary = LeaseKey::Pinhole("[2001:db8::1]:443".parse().unwrap());
        leases.insert(live.clone(), now + Duration::from_secs(60));
        leases.insert(lapsed.clone(), now - Duration::from_secs(1));
        leases.insert(boundary.clone(), now); // exactly due

        let mut expired = expired_keys(&leases, now);
        expired.sort();
        let mut want = vec![lapsed, boundary];
        want.sort();
        assert_eq!(expired, want, "live lease must survive, due/lapsed reaped");
    }

    #[test]
    fn sni_leases_are_per_hostname_and_device() {
        let now = Instant::now();
        let source: SocketAddrV4 = "5.6.7.8:443".parse().unwrap();
        let key = |hostname: &str, device: [u8; 4]| LeaseKey::Sni {
            source,
            hostname: hostname.into(),
            device: device.into(),
        };
        let mut leases = Leases::new();
        let lapsed = key("a.example.com", [10, 59, 0, 2]);
        leases.insert(lapsed.clone(), now - Duration::from_secs(1));
        leases.insert(
            key("b.example.com", [10, 59, 0, 2]),
            now + Duration::from_secs(60),
        );
        leases.insert(
            key("a.example.com", [10, 59, 0, 3]),
            now + Duration::from_secs(60),
        );
        assert_eq!(expired_keys(&leases, now), vec![lapsed]);
    }
}
