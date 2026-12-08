//! Config sync: the main router builds each access point's
//! payload from its own Wi-Fi, profiles and port assignments, numbers it, and
//! pushes it over the tunnel whenever it changes or an access point falls
//! behind.
//!
//! The payload is derived, never edited: every tick the main router rebuilds it
//! from its configs and compares a digest with the last one, so a password,
//! profile or port change reaches every access point within seconds with no
//! hook in the code that made the change. The generation is a counter the main
//! router keeps; an access point refuses anything older than what it applied.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::access_points::{
    AccessPoint, AdminLogin, ApUpdateState, BandPolicy, Interruption, InterruptionCause,
    InterruptionMark, InterruptionReport, PasswordSpec, ProfileSpec, SyncSnapshot, SYNC_FORMAT,
};
use crate::ap::ADMIN_VLAN;
use crate::lan_guard::{self, RaGrant};
use crate::prelude::*;
use crate::profiles::ProfileId;
use crate::wifi::Wifi;
use crate::ServerContext;

const STATE_PATH: &str = "/etc/startwrt/sync.json";
/// A push that failed is not retried before this; one that succeeded holds
/// nothing back.
const RETRY_AFTER: Duration = Duration::from_secs(30);

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct State {
    generation: u64,
    digest: String,
}

fn load_state() -> State {
    std::fs::read_to_string(STATE_PATH)
        .ok()
        .and_then(|c| serde_json::from_str(&c).ok())
        .unwrap_or_default()
}

async fn save_state(state: &State) -> Result<(), Error> {
    let content = serde_json::to_string(state)
        .map_err(|e| Error::new(eyre!("serialize sync state: {e}"), ErrorKind::Serialization))?;
    tokio::fs::write(STATE_PATH, content)
        .await
        .map_err(|e| Error::new(eyre!("write {STATE_PATH}: {e}"), ErrorKind::Filesystem))
}

/// The main router's side of every payload.
pub struct Inputs {
    pub wifi: Wifi<ProfileId>,
    pub profiles: Vec<ProfileId>,
    /// The Wi-Fi blackout schedule is in a window.
    pub blackout: bool,
    pub ra_grants: Vec<RaGrant>,
    pub login: Option<AdminLogin>,
    pub zonename: Option<String>,
}

async fn gather() -> Result<Inputs, Error> {
    let ctx = ServerContext::default();
    let wifi = crate::wifi::get(ctx.clone()).await?;
    let arena = uciedit::Arena::new();
    let cfgs = uciedit::parse_all("/etc/config", &arena, &["startwrt", "dhcp", "system"]).await?;
    let blackout = crate::wifi::inside_window(std::path::Path::new("/etc/config")).await?;
    Ok(Inputs {
        wifi,
        profiles: crate::profiles::list_config(ctx, &cfgs)?,
        blackout,
        ra_grants: lan_guard::ra_allow_grants(&cfgs).into_iter().collect(),
        login: admin_login(
            std::path::Path::new(crate::auth::SHADOW_PATH),
            std::path::Path::new(crate::ssh_keys::AUTHORIZED_KEYS),
        ),
        zonename: crate::system::zonename(&cfgs["system"]),
    })
}

/// The main router's login; none while it has no root password.
fn admin_login(shadow: &std::path::Path, authorized_keys: &std::path::Path) -> Option<AdminLogin> {
    let root_hash = crate::auth::get_shadow_hash(shadow, "root")
        .ok()
        .flatten()?;
    let ssh_keys = std::fs::read_to_string(authorized_keys)
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect();
    Some(AdminLogin {
        root_hash,
        ssh_keys,
    })
}

/// Each band's settings across the main router's radios: on while any radio
/// on it is, hidden unless an enabled one broadcasts.
fn band_policies(wifi: &Wifi<ProfileId>) -> BTreeMap<String, BandPolicy> {
    let mut bands: BTreeMap<String, BandPolicy> = BTreeMap::new();
    for radio in wifi.radios.values() {
        let policy = bands.entry(radio.band.clone()).or_insert(BandPolicy {
            enabled: false,
            hidden: true,
        });
        if radio.enabled {
            policy.enabled = true;
            policy.hidden &= !radio.broadcast;
        }
    }
    bands
}

// ── Payload ─────────────────────────────────────────────────────────────────

/// One access point's payload at `generation`. A port on a VLAN no profile
/// carries goes out unassigned.
fn build(inputs: &Inputs, ap: &AccessPoint, generation: u64) -> SyncSnapshot {
    let tags: BTreeSet<u16> = inputs.profiles.iter().map(|p| p.vlan_tag).collect();
    let known_ports: Option<BTreeSet<&str>> = ap.inventory.as_ref().map(|i| {
        i.ports
            .iter()
            .filter(|p| !p.uplink)
            .map(|p| p.name.as_str())
            .collect()
    });
    SyncSnapshot {
        generation,
        format: SYNC_FORMAT,
        ssid: inputs.wifi.ssid.clone(),
        broadcast_separately: inputs.wifi.broadcast_separately,
        country: inputs.wifi.country.clone(),
        profiles: inputs
            .profiles
            .iter()
            .map(|p| ProfileSpec {
                fullname: p.fullname.clone(),
                interface: p.interface.clone(),
                vlan_tag: p.vlan_tag,
            })
            .collect(),
        passwords: inputs
            .wifi
            .passwords
            .iter()
            .map(|p| PasswordSpec {
                label: p.label.clone(),
                key: p.password.clone(),
                vlan_tag: p.profile.as_ref().map_or(ADMIN_VLAN, |pr| pr.vlan_tag),
            })
            .collect(),
        ports: ap
            .ports
            .iter()
            .filter(|(name, _)| {
                known_ports
                    .as_ref()
                    .map_or(true, |k| k.contains(name.as_str()))
            })
            .map(|(n, v)| (n.clone(), v.filter(|t| tags.contains(t))))
            .collect(),
        bands: band_policies(&inputs.wifi),
        blackout: inputs.blackout,
        ra_grants: inputs.ra_grants.clone(),
        login: inputs.login.clone(),
        zonename: inputs.zonename.clone(),
    }
}

/// Every access point's payload, generation 0, and a digest over all of them.
fn build_all(inputs: &Inputs, registry: &[AccessPoint]) -> (Vec<SyncSnapshot>, String) {
    let mut snapshots = Vec::new();
    let mut hasher = blake3::Hasher::new();
    for ap in registry {
        let snapshot = build(inputs, ap, 0);
        hasher.update(ap.name.as_bytes());
        hasher.update(&serde_json::to_vec(&snapshot).expect("snapshot serializes"));
        snapshots.push(snapshot);
    }
    (snapshots, hasher.finalize().to_hex().to_string())
}

/// A generation never below what any access point has applied, so a main router
/// whose state file was lost does not push payloads they refuse as old.
pub fn floor_generation(generation: u64, registry: &[AccessPoint]) -> u64 {
    registry
        .iter()
        .map(|s| s.generation_applied)
        .fold(generation, u64::max)
}

/// Moves the state to the generation to announce. Returns whether it moved.
///
/// A generation raised to the floor is issued anew above it: the payload an
/// access point applied there may differ from the current one.
fn advance(state: &mut State, digest: String, registry: &[AccessPoint]) -> bool {
    let floor = floor_generation(state.generation, registry);
    if floor == state.generation && state.digest == digest {
        return false;
    }
    state.generation = floor + 1;
    state.digest = digest;
    true
}

/// Copies what `tick` learned about an access point onto the registry entry
/// read afresh after it, so the registry is not held locked across the calls.
/// Returns whether anything changed.
pub fn merge_status(into: &mut AccessPoint, from: &AccessPoint) -> bool {
    if into.public_key != from.public_key {
        return false;
    }
    let before = (
        into.generation_applied,
        into.inventory.clone(),
        into.clients.clone(),
        into.version.clone(),
        into.needs_update,
        into.dark,
        into.interruptions_seen.clone(),
    );
    into.generation_applied = into.generation_applied.max(from.generation_applied);
    into.inventory = from.inventory.clone();
    into.clients = from.clients.clone();
    into.version = from.version.clone();
    into.needs_update = from.needs_update;
    into.dark = from.dark;
    if from.interruptions_seen.is_some() {
        into.interruptions_seen = from.interruptions_seen.clone();
    }
    let after = (
        into.generation_applied,
        into.inventory.clone(),
        into.clients.clone(),
        into.version.clone(),
        into.needs_update,
        into.dark,
        into.interruptions_seen.clone(),
    );
    clear_stale_failure(into) | (before != after)
}

/// Drops a failed update's note once the access point no longer needs one.
fn clear_stale_failure(ap: &mut AccessPoint) -> bool {
    let stale = ap
        .update
        .as_ref()
        .is_some_and(|u| u.state == ApUpdateState::Failed)
        && !crate::fleet_update::behind(ap, env!("CARGO_PKG_VERSION"));
    if stale {
        ap.update = None;
    }
    stale
}

/// The interruptions a report holds past the recorded mark, and the mark to
/// record when it moves. A first report only sets the mark.
fn unseen<'a>(
    seen: Option<&InterruptionMark>,
    report: &'a InterruptionReport,
) -> (Vec<&'a Interruption>, Option<InterruptionMark>) {
    if report.instance.is_empty() {
        return (Vec::new(), None);
    }
    let last = report.items.last().map_or(0, |i| i.seq);
    let mark = InterruptionMark {
        instance: report.instance.clone(),
        seq: last,
    };
    match seen {
        None => (Vec::new(), Some(mark)),
        Some(s) if s.instance == report.instance => (
            report.items.iter().filter(|i| i.seq > s.seq).collect(),
            (last > s.seq).then_some(mark),
        ),
        Some(_) => (report.items.iter().collect(), Some(mark)),
    }
}

fn duration_text(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{} min {} s", secs / 60, secs % 60),
        _ => format!("{} h {} min", secs / 3600, secs % 3600 / 60),
    }
}

fn interruption_text(name: &str, i: &Interruption) -> String {
    let cause = match i.cause {
        InterruptionCause::Restart => "it restarted",
        InterruptionCause::SoftwareRestart => "its software restarted",
        InterruptionCause::LostMainRouter => "it lost contact with the main router",
        InterruptionCause::NotApplied => "it had not applied the main router's configuration",
        InterruptionCause::NeedsUpdate => "it needed a firmware update",
    };
    let mut text = format!(
        "Access point '{name}' was not serving for {}: {cause}",
        duration_text(i.duration_secs)
    );
    if i.ended_secs_ago >= 60 {
        text += &format!(" (serving again {} ago)", duration_text(i.ended_secs_ago));
    }
    text
}

fn log_interruption(name: &str, i: &Interruption) {
    crate::activity::log(
        "access-point",
        "interrupted",
        false,
        &interruption_text(name, i),
        None,
    );
}

/// A push whose request failed; the access point may have applied it anyway.
struct Unconfirmed {
    generation: u64,
    error: String,
}

/// Per-access-point push bookkeeping across ticks.
#[derive(Default)]
pub struct Pusher {
    last_attempt: BTreeMap<String, Instant>,
    unconfirmed: BTreeMap<String, Unconfirmed>,
}

impl Pusher {
    /// Whether the last attempt is still within the retry delay.
    fn waiting(&self, name: &str, now: Instant) -> bool {
        self.last_attempt
            .get(name)
            .is_some_and(|t| now.duration_since(*t) < RETRY_AFTER)
    }

    fn failed(&mut self, name: &str, generation: u64, error: String) {
        self.unconfirmed
            .insert(name.to_string(), Unconfirmed { generation, error });
    }

    fn succeeded(&mut self, name: &str) {
        self.last_attempt.remove(name);
        self.unconfirmed.remove(name);
    }

    /// The generation an unconfirmed push turns out to have delivered.
    fn confirmed(&mut self, name: &str, applied: u64) -> Option<u64> {
        let generation = self.unconfirmed.get(name)?.generation;
        (applied >= generation).then(|| {
            self.succeeded(name);
            generation
        })
    }

    /// An unconfirmed push, taken back to be reported as failed.
    fn give_up(&mut self, name: &str) -> Option<Unconfirmed> {
        self.unconfirmed.remove(name)
    }
}

fn log_pushed(name: &str, generation: u64) {
    crate::activity::log(
        "access-point",
        "synced",
        true,
        &format!("Pushed configuration generation {generation} to access point '{name}'"),
        None,
    );
}

fn log_unreached(name: &str, generation: u64, error: &str) {
    tracing::warn!("sync: push to '{name}' failed: {error}");
    crate::activity::log(
        "access-point",
        "synced",
        false,
        &format!("Configuration generation {generation} did not reach access point '{name}'"),
        Some(error),
    );
}

/// The current generation the main router announces, after this tick's rebuild.
pub fn current_generation() -> u64 {
    load_state().generation
}

fn needs_push(applied: u64, current: u64, needs_sync: bool) -> bool {
    applied < current || (applied == current && needs_sync)
}

/// One tick: rebuild, bump the generation if anything changed, read each live
/// access point's status, and push to those behind or requesting a full apply.
/// `live` names the access points whose tunnel is up. Returns whether the registry changed.
pub async fn tick(
    registry: &mut [AccessPoint],
    live: &BTreeSet<String>,
    pusher: &mut Pusher,
) -> Result<bool, Error> {
    if registry.is_empty() {
        return Ok(false);
    }
    let inputs = gather().await?;
    let (snapshots, digest) = build_all(&inputs, registry);
    let mut state = load_state();
    if advance(&mut state, digest, registry) {
        save_state(&state).await?;
        tracing::info!(
            "sync: configuration changed; generation {}",
            state.generation
        );
    }
    let generation = state.generation;
    let mut changed = false;
    for (ap, mut snapshot) in registry.iter_mut().zip(snapshots) {
        if !live.contains(&ap.name) {
            continue;
        }
        let Ok(addr) = ap.mgmt_address.parse::<IpAddr>() else {
            continue;
        };
        let needs_sync = match crate::control::status(addr, generation).await {
            Ok(status) => {
                if ap.generation_applied != status.generation {
                    ap.generation_applied = status.generation;
                    changed = true;
                }
                if ap.inventory.as_ref() != Some(&status.inventory) {
                    ap.inventory = Some(status.inventory);
                    changed = true;
                }
                if ap.clients != status.clients {
                    ap.clients = status.clients;
                    changed = true;
                }
                if ap.version != status.version {
                    ap.version = status.version;
                    changed = true;
                }
                if ap.needs_update != status.needs_update {
                    ap.needs_update = status.needs_update;
                    changed = true;
                }
                if ap.dark != status.dark {
                    ap.dark = status.dark;
                    changed = true;
                }
                if clear_stale_failure(ap) {
                    changed = true;
                }
                let (ended, mark) = unseen(ap.interruptions_seen.as_ref(), &status.interruptions);
                for i in ended {
                    log_interruption(&ap.name, i);
                }
                if mark.is_some() {
                    ap.interruptions_seen = mark;
                    changed = true;
                }
                if !status.needs_sync {
                    if let Some(delivered) = pusher.confirmed(&ap.name, ap.generation_applied) {
                        log_pushed(&ap.name, delivered);
                    }
                }
                if status.format < SYNC_FORMAT {
                    continue;
                }
                status.needs_sync
            }
            Err(e) => {
                tracing::debug!("sync: status of '{}': {e}", ap.name);
                continue;
            }
        };
        if !needs_push(ap.generation_applied, generation, needs_sync) {
            continue;
        }
        let now = Instant::now();
        if pusher.waiting(&ap.name, now) {
            continue;
        }
        if let Some(lost) = pusher.give_up(&ap.name) {
            log_unreached(&ap.name, lost.generation, &lost.error);
        }
        pusher.last_attempt.insert(ap.name.clone(), now);
        snapshot.generation = generation;
        match crate::control::push(addr, &snapshot).await {
            Ok(()) => {
                pusher.succeeded(&ap.name);
                ap.generation_applied = generation;
                changed = true;
                log_pushed(&ap.name, generation);
            }
            Err(e) => {
                tracing::debug!("sync: push to '{}' unconfirmed: {e}", ap.name);
                pusher.failed(&ap.name, generation, e.to_string());
            }
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access_points::{Inventory, PortInfo, RadioInfo};
    use crate::wifi::{Password, WifiRadio};

    fn radio(name: &str, bands: &[&str]) -> RadioInfo {
        RadioInfo {
            name: name.into(),
            phy: "phy0".into(),
            bands: bands.iter().map(|b| b.to_string()).collect(),
        }
    }

    #[test]
    fn an_incomplete_apply_requests_a_push_at_the_current_generation() {
        assert!(!needs_push(5, 5, false));
        assert!(needs_push(5, 5, true));
        assert!(needs_push(4, 5, false));
        assert!(!needs_push(6, 5, false));
        assert!(!needs_push(6, 5, true));
    }

    #[test]
    fn generation_never_falls_below_an_applied_one() {
        let mut s = ap();
        s.generation_applied = 11;
        assert_eq!(floor_generation(0, &[s.clone()]), 11);
        assert_eq!(floor_generation(12, &[s]), 12);
    }

    #[test]
    fn generation_moves_only_on_a_change_or_a_floor_raise() {
        let mut s = ap();
        s.generation_applied = 7;
        let mut state = State {
            generation: 7,
            digest: "d".into(),
        };
        assert!(!advance(&mut state, "d".into(), &[s.clone()]));
        assert_eq!(state.generation, 7);
        assert!(advance(&mut state, "e".into(), &[s]));
        assert_eq!(state.generation, 8);
    }

    #[test]
    fn a_failed_update_clears_once_nothing_is_behind() {
        let failed = Some(crate::access_points::ApUpdate {
            target: env!("CARGO_PKG_VERSION").into(),
            state: ApUpdateState::Failed,
            message: Some("x".into()),
            stage: None,
        });
        let mut s = ap();
        s.version = env!("CARGO_PKG_VERSION").into();
        s.update = failed.clone();
        s.needs_update = true;
        assert!(!clear_stale_failure(&mut s));
        s.needs_update = false;
        assert!(clear_stale_failure(&mut s));
        assert!(s.update.is_none());
        s.version = "0.0.1".into();
        s.update = failed;
        assert!(!clear_stale_failure(&mut s));
    }

    #[test]
    fn status_merges_onto_a_fresh_entry_of_the_same_access_point_only() {
        let mut seen = ap();
        seen.generation_applied = 9;
        seen.version = "1.6.0".into();
        let mut fresh = ap();
        fresh.ports.insert("eth2".into(), Some(102));
        assert!(merge_status(&mut fresh, &seen));
        assert_eq!(
            (fresh.generation_applied, fresh.version.as_str()),
            (9, "1.6.0")
        );
        assert!(
            fresh.ports.contains_key("eth2"),
            "a change made meanwhile is kept"
        );
        assert!(!merge_status(&mut fresh, &seen));
        let mut replaced = ap();
        replaced.public_key = "other".into();
        assert!(!merge_status(&mut replaced, &seen));
        assert_eq!(replaced.generation_applied, 0);
    }

    #[test]
    fn a_failed_push_is_confirmed_by_status_or_given_up_after_the_delay() {
        let mut p = Pusher::default();
        let t0 = Instant::now();
        p.last_attempt.insert("s1".into(), t0);
        p.failed("s1", 7, "timeout".into());
        assert!(p.waiting("s1", t0 + Duration::from_secs(5)));
        assert_eq!(p.confirmed("s1", 6), None);
        assert_eq!(p.confirmed("s1", 7), Some(7));
        assert!(!p.waiting("s1", t0 + Duration::from_secs(5)));
        assert!(p.give_up("s1").is_none());
        p.last_attempt.insert("s1".into(), t0);
        p.failed("s1", 8, "timeout".into());
        assert!(!p.waiting("s1", t0 + RETRY_AFTER));
        let lost = p.give_up("s1").unwrap();
        assert_eq!((lost.generation, lost.error.as_str()), (8, "timeout"));
    }

    fn inputs() -> Inputs {
        let admin = ProfileId {
            fullname: "Admin".into(),
            interface: "lan".into(),
            vlan_tag: 1,
        };
        let guest = ProfileId {
            fullname: "guest".into(),
            interface: "yyiph".into(),
            vlan_tag: 101,
        };
        let mut passwords = BTreeSet::new();
        passwords.insert(Password {
            label: "Default".into(),
            profile: None,
            password: "adminpw".into(),
        });
        passwords.insert(Password {
            label: "Guest".into(),
            profile: Some(guest.clone()),
            password: "guestpw".into(),
        });
        passwords.insert(Password {
            label: "Kids".into(),
            profile: Some(guest.clone()),
            password: "kidspw".into(),
        });
        let mut radios = BTreeMap::new();
        radios.insert(
            "radio0".to_string(),
            WifiRadio {
                band: "2g".into(),
                channel: "1".into(),
                width: Some(20),
                enabled: true,
                broadcast: true,
            },
        );
        Inputs {
            wifi: Wifi {
                ssid: "Home".into(),
                broadcast_separately: false,
                country: Some("US".into()),
                radios,
                passwords,
            },
            profiles: vec![admin, guest],
            blackout: false,
            ra_grants: Vec::new(),
            login: None,
            zonename: None,
        }
    }

    fn interruption(seq: u64, cause: InterruptionCause) -> Interruption {
        Interruption {
            seq,
            ended_secs_ago: 5,
            duration_secs: 37,
            cause,
        }
    }

    #[test]
    fn each_interruption_is_logged_once_across_restarts_of_either_side() {
        let report = |instance: &str, items: Vec<Interruption>| InterruptionReport {
            instance: instance.into(),
            items,
        };
        let first = report("a", vec![interruption(1, InterruptionCause::Restart)]);
        let (ended, mark) = unseen(None, &first);
        assert!(ended.is_empty());
        let mark = mark.unwrap();
        assert_eq!(unseen(Some(&mark), &first), (Vec::new(), None));
        let later = report(
            "a",
            vec![
                interruption(1, InterruptionCause::Restart),
                interruption(2, InterruptionCause::LostMainRouter),
            ],
        );
        let (ended, mark) = unseen(Some(&mark), &later);
        assert_eq!(ended, [&later.items[1]]);
        let mark = mark.unwrap();
        let restarted = report("b", vec![interruption(1, InterruptionCause::Restart)]);
        let (ended, mark) = unseen(Some(&mark), &restarted);
        assert_eq!(ended, [&restarted.items[0]]);
        assert_eq!(mark.unwrap().instance, "b");
        assert_eq!(unseen(None, &report("", Vec::new())), (Vec::new(), None));
    }

    #[test]
    fn an_interruption_reads_as_how_long_and_why() {
        assert_eq!(
            interruption_text("garage", &interruption(1, InterruptionCause::Restart)),
            "Access point 'garage' was not serving for 37 s: it restarted"
        );
        let earlier = Interruption {
            ended_secs_ago: 3725,
            duration_secs: 95,
            ..interruption(2, InterruptionCause::LostMainRouter)
        };
        assert_eq!(
            interruption_text("garage", &earlier),
            "Access point 'garage' was not serving for 1 min 35 s: it lost contact with the main router (serving again 1 h 2 min ago)"
        );
    }

    #[test]
    fn the_main_routers_login_reaches_every_access_point() {
        let dir = tempfile::tempdir().unwrap();
        let shadow = dir.path().join("shadow");
        let keys = dir.path().join("authorized_keys");
        std::fs::write(&shadow, "root::0:0:99999:7:::\n").unwrap();
        assert!(admin_login(&shadow, &keys).is_none());
        std::fs::write(&shadow, "root:$6$s$h:0:0:99999:7:::\n").unwrap();
        std::fs::write(&keys, "ssh-ed25519 AAAA one\n\n# note\nssh-rsa BBBB two\n").unwrap();
        let login = admin_login(&shadow, &keys).unwrap();
        assert_eq!(login.root_hash, "$6$s$h");
        assert_eq!(login.ssh_keys, ["ssh-ed25519 AAAA one", "ssh-rsa BBBB two"]);
        let inputs = Inputs {
            login: Some(login.clone()),
            zonename: Some("America/Denver".into()),
            ..inputs()
        };
        let snapshot = build(&inputs, &ap(), 1);
        assert_eq!(snapshot.login, Some(login));
        assert_eq!(snapshot.zonename.as_deref(), Some("America/Denver"));
    }

    #[tokio::test]
    async fn access_points_receive_the_same_profile_scoped_ra_grants() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("dhcp"),
            "config host 'a'\n\toption mac 'AA:BB:CC:DD:EE:FF'\n\toption _allow_ra 'guest'\n\n\
             config host 'b'\n\toption mac '11:22:33:44:55:66'\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("startwrt"),
            "config profile 'lan'\n\toption fullname 'Admin'\n\toption interface 'lan'\n\toption vlan_tag '1'\n\n\
             config profile 'guest'\n\toption fullname 'Guest'\n\toption interface 'guest'\n\toption vlan_tag '101'\n",
        )
        .unwrap();
        let arena = uciedit::Arena::new();
        let cfgs = uciedit::parse_all(dir.path(), &arena, &["dhcp", "startwrt"])
            .await
            .unwrap();
        let inputs = Inputs {
            ra_grants: lan_guard::ra_allow_grants(&cfgs).into_iter().collect(),
            ..inputs()
        };
        let snapshot = build(&inputs, &ap(), 1);
        assert!(snapshot.format > 1);
        assert_eq!(
            snapshot.ra_grants,
            vec![RaGrant {
                vlan: 101,
                mac: "aa:bb:cc:dd:ee:ff".into(),
            }]
        );
    }

    fn ap() -> AccessPoint {
        AccessPoint {
            name: "s1".into(),
            public_key: "k".into(),
            mgmt_address: "10.42.1.2".into(),
            ports: BTreeMap::from([("eth0".to_string(), Some(101)), ("eth9".to_string(), None)]),
            inventory: Some(Inventory {
                ports: vec![
                    PortInfo {
                        name: "eth0".into(),
                        uplink: false,
                        link: true,
                    },
                    PortInfo {
                        name: "eth1".into(),
                        uplink: true,
                        link: true,
                    },
                ],
                radios: vec![radio("radio0", &["2g", "5g"])],
            }),
            ..Default::default()
        }
    }

    #[test]
    fn payload_carries_every_password_with_its_vlan_and_only_known_ports() {
        let (snaps, digest) = build_all(&inputs(), &[ap()]);
        let s = &snaps[0];
        assert_eq!(s.generation, 0);
        assert_eq!(s.profiles.len(), 2);
        let mut keys: Vec<(String, u16)> = s
            .passwords
            .iter()
            .map(|p| (p.key.clone(), p.vlan_tag))
            .collect();
        keys.sort();
        assert_eq!(
            keys,
            vec![
                ("adminpw".into(), 1),
                ("guestpw".into(), 101),
                ("kidspw".into(), 101)
            ]
        );
        assert_eq!(s.ports, BTreeMap::from([("eth0".to_string(), Some(101))]));
        assert_eq!(digest.len(), 64);
        // Same inputs, same digest; a changed password, a new one.
        let (_, again) = build_all(&inputs(), &[ap()]);
        assert_eq!(digest, again);
        let mut i2 = inputs();
        i2.wifi.ssid = "Other".into();
        assert_ne!(build_all(&i2, &[ap()]).1, digest);
    }

    #[test]
    fn each_band_follows_the_main_routers_radios() {
        let mut i = inputs();
        let policy = band_policies(&i.wifi);
        assert_eq!(
            policy.get("2g"),
            Some(&BandPolicy {
                enabled: true,
                hidden: false
            })
        );
        assert_eq!(policy.get("5g"), None);
        let r = i.wifi.radios.get_mut("radio0").unwrap();
        r.broadcast = false;
        assert!(band_policies(&i.wifi)["2g"].hidden);
        let r = i.wifi.radios.get_mut("radio0").unwrap();
        r.enabled = false;
        assert!(!band_policies(&i.wifi)["2g"].enabled);
        i.blackout = true;
        let (snaps, _) = build_all(&i, &[ap()]);
        assert!(snaps[0].blackout);
    }

    #[test]
    fn a_port_on_a_vlan_no_profile_carries_goes_out_unassigned() {
        let mut s = ap();
        s.ports.insert("eth0".into(), Some(102));
        let snapshot = build(&inputs(), &s, 0);
        assert_eq!(snapshot.ports, BTreeMap::from([("eth0".to_string(), None)]));
        s.ports.insert("eth0".into(), Some(1));
        assert_eq!(
            build(&inputs(), &s, 0).ports,
            BTreeMap::from([("eth0".to_string(), Some(1))])
        );
    }

    #[test]
    fn a_restored_lower_generation_issues_one_above_what_was_applied() {
        let mut s = ap();
        s.generation_applied = 11;
        let mut state = State {
            generation: 4,
            digest: "d".into(),
        };
        assert!(advance(&mut state, "d".into(), &[s.clone()]));
        assert_eq!(state.generation, 12);
        assert!(!advance(&mut state, "d".into(), &[s.clone()]));
        assert_eq!(state.generation, 12);
        assert!(advance(&mut state, "e".into(), &[s]));
        assert_eq!((state.generation, state.digest.as_str()), (13, "e"));
    }
}
