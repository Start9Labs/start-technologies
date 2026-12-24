//! Persistent cache of auto-learned device identity, keyed by MAC: the last
//! hostname a device advertised, and its last DHCP fingerprint.
//!
//! dnsmasq's `/tmp/dhcp.leases` is RAM-backed and loses a device's hostname
//! whenever the in-memory state churns (lease expiry, dnsmasq restart, clients
//! that omit DHCP option 12 on renewals). Without a persistent record, such a
//! device falls back to a `device-<mac>` placeholder in the UI until it happens
//! to re-advertise its name. This cache remembers the last hostname a device
//! advertised so the placeholder is only ever shown for a device we have never
//! seen named. DHCP fingerprints (see `device_ident`) are cached alongside for
//! the same reason: the live capture file is tmpfs, so without this a device
//! that never renews between reboots would lose its OS label. An entry may
//! carry either or both — a Chromebook has a fingerprint but no hostname.
//!
//! Scope: the cache holds auto-learned data — DHCP-lease names, reverse-mDNS
//! (`.local`) names, and DHCP fingerprints. UCI static-host names (set via the
//! UI) are authoritative, live in `/etc/config/dhcp`, already survive
//! sysupgrade, and must never be pruned — so they are deliberately not cached
//! here. `devices::list` consults the cache only as a fallback below the live
//! UCI, DHCP-lease, and mDNS sources; a fresh live name always wins. The DNS
//! refresher owns the separate history of names served on Security Profiles.
//!
//! Storage: a JSON file written atomically (temp + rename), NOT SQLite. The file
//! is listed in `keep.d` so it survives sysupgrade and is captured by the
//! config-backup feature (`sysupgrade --create-backup`, which tars keep.d). An
//! atomic rename swaps inodes rather than mutating in place, so the external
//! `tar`/`fs::read` that copies it always sees one complete document — a live
//! SQLite file copied the same way could be torn mid-write. The in-memory map is
//! authoritative; disk is rewritten only when the map actually changes.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};

use crate::prelude::*;

const DIR: &str = "/etc/startwrt";
const PATH: &str = "/etc/startwrt/device_names.json";

/// Evict entries not seen for this long. 60 days comfortably covers MAC
/// rotation (modern macOS rotates its private address ~every 2 weeks) and
/// devices that are off the network for extended trips.
const RETENTION_SECS: i64 = 60 * 24 * 60 * 60;
/// Hard cap on entries, guarding against pathological churn (e.g. guest networks
/// with per-connection MAC randomization). Evicted oldest-first by `last_seen`.
const MAX_ENTRIES: usize = 1000;
/// Bump `last_seen` for an unchanged entry at most this often. Gates disk writes:
/// a quiet, stable network produces no map change and therefore no write.
const TOUCH_INTERVAL_SECS: i64 = 24 * 60 * 60;

/// One device's cached identity. `hostname: Option` (rather than a separate
/// map) keeps pre-fingerprint `device_names.json` files loading unchanged:
/// legacy entries always carried a hostname, and the new fields default.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedName {
    pub hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<crate::device_ident::Fingerprint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) lease_name: Option<LeaseName>,
    last_seen: i64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LeaseName {
    /// Profile interface, stable across subnet changes.
    pub(crate) profile: String,
    /// The name dnsmasq wrote, including a configured name it supplied.
    pub(crate) hostname: Option<String>,
    /// The hostname came from the name assigned to the device.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) configured: bool,
}

impl LeaseName {
    pub(crate) fn unassigned_hostname(&self) -> Option<&str> {
        self.hostname.as_deref().filter(|_| !self.configured)
    }

    /// Returns whether the mark is new.
    pub(crate) fn mark_configured(&mut self, name: &str) -> bool {
        let matches = self
            .hostname
            .as_deref()
            .is_some_and(|h| h.eq_ignore_ascii_case(name));
        let changed = matches && !self.configured;
        self.configured |= matches;
        changed
    }
}

/// What `devices::list` or the DNS refresher saw for one MAC during a single
/// poll.
pub struct Observation {
    /// Canonical uppercase MAC (matches the in-memory convention in devices.rs).
    pub mac: String,
    /// The name this MAC advertised this poll via a live source — the DHCP-lease
    /// hostname, or a reverse-mDNS `.local` name when DHCP gave none (`None` if
    /// neither). UCI static-host names are intentionally excluded.
    pub hostname: Option<String>,
    /// Set by the DNS refresher, independently of the display name.
    pub(crate) lease_name: Option<LeaseName>,
    /// The DHCP fingerprint captured for this MAC in the live hook file
    /// (`None` when the device hasn't DHCPed since boot — the cached value
    /// is kept, not erased).
    pub fingerprint: Option<crate::device_ident::Fingerprint>,
}

static WRITE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Authoritative in-memory map; unreadable storage degrades to an empty map.
static STORE: LazyLock<Mutex<HashMap<String, CachedName>>> = LazyLock::new(|| {
    let map = std::fs::read_to_string(PATH)
        .ok()
        .and_then(|c| serde_json::from_str(&c).ok())
        .unwrap_or_default();
    Mutex::new(map)
});

/// Snapshot of cached identity by uppercase MAC.
pub fn load_all() -> HashMap<String, CachedName> {
    match STORE.lock() {
        Ok(map) => map.clone(),
        Err(e) => {
            tracing::warn!("device_names: lock poisoned on load: {e}");
            HashMap::new()
        }
    }
}

pub(crate) struct Writer {
    _guard: tokio::sync::MutexGuard<'static, ()>,
}

/// The caller must acquire the writer before observing or removing DNS leases.
pub(crate) async fn writer() -> Writer {
    Writer {
        _guard: WRITE.lock().await,
    }
}

impl Writer {
    /// Records observations and prunes expired entries. Persistence is best-effort.
    pub(crate) async fn commit(self, observations: &[Observation], now: i64) {
        self.update(|map| {
            let changed = apply_observations(map, observations, now);
            prune(map, now) || changed
        })
        .await;
    }

    pub(crate) async fn forget(self, mac: &str) {
        self.update(|map| forget_in(map, mac)).await;
    }

    /// Publishes snapshots in mutation order, even if a caller stops waiting.
    async fn update(self, change: impl FnOnce(&mut HashMap<String, CachedName>) -> bool) {
        let snapshot = {
            let mut map = match STORE.lock() {
                Ok(map) => map,
                Err(e) => {
                    tracing::warn!("device_names: lock poisoned on update: {e}");
                    return;
                }
            };
            if !change(&mut map) {
                return;
            }
            map.clone()
        };
        let committed = tokio::task::spawn_blocking(move || {
            let _writer = self;
            persist(&snapshot)
        });
        match committed.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!("device_names: persist failed: {e}"),
            Err(e) => tracing::warn!("device_names: persist task failed: {e}"),
        }
    }
}

#[cfg(test)]
pub(crate) fn observed_names(observations: &[Observation]) -> HashMap<String, CachedName> {
    let mut names = HashMap::new();
    apply_observations(&mut names, observations, 1000);
    names
}

fn apply_observations(
    map: &mut HashMap<String, CachedName>,
    observations: &[Observation],
    now: i64,
) -> bool {
    let mut changed = false;
    for obs in observations {
        match map.get_mut(&obs.mac) {
            Some(entry) => {
                let updated = replace_observed(&mut entry.hostname, &obs.hostname)
                    | replace_lease_name(&mut entry.lease_name, &obs.lease_name)
                    | replace_observed(&mut entry.fingerprint, &obs.fingerprint);
                if updated || now - entry.last_seen >= TOUCH_INTERVAL_SECS {
                    entry.last_seen = now;
                    changed = true;
                }
            }
            None => {
                if obs.hostname.is_some() || obs.fingerprint.is_some() || obs.lease_name.is_some() {
                    map.insert(
                        obs.mac.clone(),
                        CachedName {
                            hostname: obs.hostname.clone(),
                            fingerprint: obs.fingerprint.clone(),
                            lease_name: obs.lease_name.clone(),
                            last_seen: now,
                        },
                    );
                    changed = true;
                }
            }
        }
    }
    changed
}

fn replace_lease_name(cached: &mut Option<LeaseName>, observed: &Option<LeaseName>) -> bool {
    let Some(mut observed) = observed.clone() else {
        return false;
    };
    // Rereading the same lease label cannot establish that the client sent it.
    let prior_configured = cached
        .as_ref()
        .filter(|l| l.configured && l.profile == observed.profile)
        .and_then(|l| l.hostname.as_deref());
    if let Some(hostname) = prior_configured {
        observed.mark_configured(hostname);
    }
    replace_observed(cached, &Some(observed))
}

fn replace_observed<T: Clone + PartialEq>(cached: &mut Option<T>, observed: &Option<T>) -> bool {
    if observed.is_some() && observed != &*cached {
        cached.clone_from(observed);
        true
    } else {
        false
    }
}

fn prune(map: &mut HashMap<String, CachedName>, now: i64) -> bool {
    let before = map.len();

    // Age cap.
    let cutoff = now - RETENTION_SECS;
    map.retain(|_, v| v.last_seen >= cutoff);

    // Count cap: keep the newest MAX_ENTRIES by last_seen.
    if map.len() > MAX_ENTRIES {
        let mut by_recency: Vec<(String, i64)> = map
            .iter()
            .map(|(mac, v)| (mac.clone(), v.last_seen))
            .collect();
        by_recency.sort_by(|a, b| b.1.cmp(&a.1));
        for (mac, _) in by_recency.into_iter().skip(MAX_ENTRIES) {
            map.remove(&mac);
        }
    }

    map.len() != before
}

fn forget_in(map: &mut HashMap<String, CachedName>, mac: &str) -> bool {
    map.remove(&mac.to_uppercase()).is_some()
}

fn persist(map: &HashMap<String, CachedName>) -> Result<(), Error> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    let content = serde_json::to_vec_pretty(map)
        .map_err(|e| Error::new(eyre!("serialize device_names: {e}"), ErrorKind::Filesystem))?;
    std::fs::create_dir_all(DIR)?;
    let mut file = tempfile::NamedTempFile::new_in(DIR)?;
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(&content)?;
    file.as_file().sync_all()?;
    file.persist(PATH).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(mac: &str, hostname: Option<&str>) -> Observation {
        Observation {
            mac: mac.to_string(),
            hostname: hostname.map(String::from),
            lease_name: None,
            fingerprint: None,
        }
    }

    fn fp(options: &str, vendor_class: &str) -> crate::device_ident::Fingerprint {
        crate::device_ident::Fingerprint {
            options: options.into(),
            vendor_class: vendor_class.into(),
        }
    }

    fn obs_fp(mac: &str, hostname: Option<&str>, options: &str, vc: &str) -> Observation {
        Observation {
            mac: mac.to_string(),
            hostname: hostname.map(String::from),
            lease_name: None,
            fingerprint: Some(fp(options, vc)),
        }
    }

    fn leased(mac: &str, hostname: &str, profile: &str) -> Observation {
        Observation {
            mac: mac.to_string(),
            hostname: Some(hostname.into()),
            lease_name: Some(LeaseName {
                profile: profile.into(),
                hostname: Some(hostname.into()),
                configured: false,
            }),
            fingerprint: None,
        }
    }

    #[test]
    fn a_display_name_update_preserves_the_dns_lease_name() {
        let mac = "AA:BB:CC:00:00:10";
        let mut m = observed_names(&[leased(mac, "nas", "lan")]);
        assert!(apply_observations(
            &mut m,
            &[obs(mac, Some("nas-mdns"))],
            1001
        ));
        let entry = &m[mac];
        assert_eq!(entry.hostname.as_deref(), Some("nas-mdns"));
        let claim = entry.lease_name.as_ref().unwrap();
        assert_eq!(claim.profile, "lan");
        assert_eq!(claim.hostname.as_deref(), Some("nas"));

        assert!(apply_observations(
            &mut m,
            &[leased(mac, "nas", "guest")],
            1002
        ));
        assert_eq!(m[mac].lease_name.as_ref().unwrap().profile, "guest");
    }

    #[test]
    fn a_legacy_lease_name_marked_as_configured_stays_configured_on_reread() {
        let mac = "AA:BB:CC:00:00:10";
        let mut names: HashMap<String, CachedName> = serde_json::from_str(
            r#"{"AA:BB:CC:00:00:10":{"hostname":"nas","lastSeen":1000,"leaseName":{"profile":"lan","hostname":"nas"}}}"#,
        )
        .unwrap();
        let claim = names.get_mut(mac).unwrap().lease_name.as_mut().unwrap();
        assert!(claim.mark_configured("NAS"));
        apply_observations(&mut names, &[leased(mac, "nas", "lan")], 1001);
        let claim = names[mac].lease_name.as_ref().unwrap();
        assert_eq!(claim.profile, "lan");
        assert_eq!(claim.unassigned_hostname(), None);

        apply_observations(&mut names, &[leased(mac, "other", "lan")], 1002);
        assert_eq!(
            names[mac]
                .lease_name
                .as_ref()
                .unwrap()
                .unassigned_hostname(),
            Some("other")
        );
    }

    #[test]
    fn only_a_configured_lease_name_adds_to_the_stored_form() {
        let mut lease_name = leased("AA:BB:CC:00:00:10", "nas", "lan")
            .lease_name
            .unwrap();
        let stored = serde_json::json!({ "profile": "lan", "hostname": "nas" });
        assert_eq!(serde_json::to_value(&lease_name).unwrap(), stored);
        lease_name.mark_configured("nas");
        let stored = serde_json::json!({ "profile": "lan", "hostname": "nas", "configured": true });
        assert_eq!(serde_json::to_value(&lease_name).unwrap(), stored);
    }

    #[test]
    fn learns_dhcp_name() {
        let mut m = HashMap::new();
        assert!(apply_observations(
            &mut m,
            &[obs("AA:BB:CC:00:00:01", Some("debian"))],
            1000
        ));
        assert_eq!(
            m.get("AA:BB:CC:00:00:01").unwrap().hostname.as_deref(),
            Some("debian")
        );
    }

    #[test]
    fn ignores_unknown_without_name() {
        let mut m = HashMap::new();
        assert!(!apply_observations(
            &mut m,
            &[obs("AA:BB:CC:00:00:02", None)],
            1000
        ));
        assert!(m.is_empty());
    }

    #[test]
    fn name_change_overwrites() {
        let mut m = HashMap::new();
        apply_observations(&mut m, &[obs("AA:BB:CC:00:00:03", Some("old"))], 1000);
        assert!(apply_observations(
            &mut m,
            &[obs("AA:BB:CC:00:00:03", Some("new"))],
            1001
        ));
        assert_eq!(
            m.get("AA:BB:CC:00:00:03").unwrap().hostname.as_deref(),
            Some("new")
        );
    }

    #[test]
    fn touch_within_interval_is_noop() {
        let mut m = HashMap::new();
        apply_observations(&mut m, &[obs("AA:BB:CC:00:00:04", Some("nas"))], 1000);
        let changed = apply_observations(
            &mut m,
            &[obs("AA:BB:CC:00:00:04", None)],
            1000 + TOUCH_INTERVAL_SECS - 1,
        );
        assert!(!changed);
        assert_eq!(m.get("AA:BB:CC:00:00:04").unwrap().last_seen, 1000);
    }

    #[test]
    fn touch_past_interval_updates_last_seen_only() {
        let mut m = HashMap::new();
        apply_observations(&mut m, &[obs("AA:BB:CC:00:00:05", Some("nas"))], 1000);
        let t = 1000 + TOUCH_INTERVAL_SECS + 1;
        assert!(apply_observations(
            &mut m,
            &[obs("AA:BB:CC:00:00:05", None)],
            t
        ));
        let entry = m.get("AA:BB:CC:00:00:05").unwrap();
        assert_eq!(entry.last_seen, t);
        assert_eq!(entry.hostname.as_deref(), Some("nas"));
    }

    #[test]
    fn learns_fingerprint_without_hostname() {
        // The Chromebook case: fingerprint, never a name.
        let mut m = HashMap::new();
        assert!(apply_observations(
            &mut m,
            &[obs_fp("AA:BB:CC:00:00:08", None, "1,3,6", "dhcpcd-10.0.6")],
            1000
        ));
        let entry = m.get("AA:BB:CC:00:00:08").unwrap();
        assert_eq!(entry.hostname, None);
        assert_eq!(entry.fingerprint, Some(fp("1,3,6", "dhcpcd-10.0.6")));
    }

    #[test]
    fn fingerprint_and_hostname_merge_independently() {
        let mut m = HashMap::new();
        apply_observations(
            &mut m,
            &[obs_fp("AA:BB:CC:00:00:09", None, "1,3,6", "MSFT 5.0")],
            1000,
        );
        // Hostname arrives later without a fingerprint: fingerprint is kept.
        assert!(apply_observations(
            &mut m,
            &[obs("AA:BB:CC:00:00:09", Some("desktop"))],
            1001
        ));
        let entry = m.get("AA:BB:CC:00:00:09").unwrap();
        assert_eq!(entry.hostname.as_deref(), Some("desktop"));
        assert_eq!(entry.fingerprint, Some(fp("1,3,6", "MSFT 5.0")));
        // Changed fingerprint refreshes; unchanged one within the touch
        // interval is a no-op.
        assert!(apply_observations(
            &mut m,
            &[obs_fp("AA:BB:CC:00:00:09", None, "1,121,3", "")],
            1002
        ));
        assert!(!apply_observations(
            &mut m,
            &[obs_fp("AA:BB:CC:00:00:09", None, "1,121,3", "")],
            1003
        ));
    }

    #[test]
    fn legacy_json_without_fingerprint_loads() {
        // Pre-fingerprint device_names.json entries carry only hostname+lastSeen.
        let m: HashMap<String, CachedName> =
            serde_json::from_str(r#"{"AA:BB:CC:00:00:0A":{"hostname":"nas","lastSeen":1000}}"#)
                .unwrap();
        let entry = m.get("AA:BB:CC:00:00:0A").unwrap();
        assert_eq!(entry.hostname.as_deref(), Some("nas"));
        assert_eq!(entry.fingerprint, None);
        assert!(entry.lease_name.is_none());
        assert_eq!(entry.last_seen, 1000);
    }

    #[test]
    fn prune_evicts_by_age() {
        let mut m = HashMap::new();
        m.insert(
            "AA:BB:CC:00:00:06".to_string(),
            CachedName {
                hostname: Some("stale".to_string()),
                fingerprint: None,
                lease_name: None,
                last_seen: 1000,
            },
        );
        assert!(prune(&mut m, 1000 + RETENTION_SECS + 1));
        assert!(m.is_empty());
    }

    #[test]
    fn prune_enforces_count_cap_keeping_newest() {
        let mut m = HashMap::new();
        for i in 0..(MAX_ENTRIES as i64 + 5) {
            m.insert(
                format!("MAC-{i}"),
                CachedName {
                    hostname: Some(format!("h{i}")),
                    fingerprint: None,
                    lease_name: None,
                    last_seen: 1000 + i,
                },
            );
        }
        assert!(prune(&mut m, 2000));
        assert_eq!(m.len(), MAX_ENTRIES);
        // The five oldest (lowest last_seen) were dropped; the newest survives.
        assert!(!m.contains_key("MAC-0"));
        assert!(m.contains_key(&format!("MAC-{}", MAX_ENTRIES as i64 + 4)));
    }

    #[test]
    fn forget_is_case_insensitive() {
        let mut m = HashMap::new();
        apply_observations(&mut m, &[obs("AA:BB:CC:00:00:07", Some("gone"))], 1000);
        assert!(forget_in(&mut m, "aa:bb:cc:00:00:07"));
        assert!(m.is_empty());
    }
}
