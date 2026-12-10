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
use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::access_points::{
    AccessPoint, AdminLogin, ApUpdateState, BandPolicy, PasswordSpec, ProfileSpec, SyncSnapshot,
    TunnelStatus, SYNC_FORMAT,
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
            Path::new(crate::auth::SHADOW_PATH),
            Path::new(crate::ssh_keys::AUTHORIZED_KEYS),
        )?,
        zonename: Some(crate::system::zonename(&cfgs["system"])),
    })
}

/// Absent credentials disable the login. An unreadable file aborts this sync.
fn admin_login(shadow: &Path, authorized_keys: &Path) -> Result<Option<AdminLogin>, Error> {
    let Some(root_hash) =
        crate::auth::get_shadow_hash(shadow, "root")?.filter(|hash| !hash.starts_with(['!', '*']))
    else {
        return Ok(None);
    };
    let keys = match std::fs::read_to_string(authorized_keys) {
        Ok(keys) => keys,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(Error::new(
                eyre!("read authorized keys: {e}"),
                ErrorKind::Filesystem,
            ));
        }
    };
    let ssh_keys = keys
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect();
    Ok(Some(AdminLogin {
        root_hash,
        ssh_keys,
    }))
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

pub(crate) struct StatusObservation {
    name: String,
    public_key: String,
    status: TunnelStatus,
}

impl StatusObservation {
    /// Updates observed state for the same adoption. The caller holds REGISTRY_LOCK.
    pub(crate) fn merge(self, registry: &mut [AccessPoint]) -> bool {
        let Some(ap) = registry
            .iter_mut()
            .find(|ap| ap.name == self.name && ap.public_key == self.public_key)
        else {
            return false;
        };
        let status = self.status;
        let generation = ap.generation_applied.max(status.generation);
        let changed = set_observed(&mut ap.generation_applied, generation)
            | set_observed(&mut ap.inventory, Some(status.inventory))
            | set_observed(&mut ap.clients, status.clients)
            | set_observed(&mut ap.version, status.version)
            | set_observed(&mut ap.needs_update, status.needs_update)
            | set_observed(&mut ap.dark, status.dark);
        let remembered = match crate::activity::record_ap_interruptions(ap, &status.interruptions) {
            Ok(Some(mark)) => set_observed(&mut ap.interruptions_seen, Some(mark)),
            Ok(None) => false,
            Err(e) => {
                tracing::warn!("sync: interruptions for '{}': {e}", ap.name);
                false
            }
        };
        changed | remembered | clear_stale_failure(ap)
    }
}

/// Access points reporting an unreadable payload format the earlier registry did not record.
pub(crate) fn began_needing_update<'a>(
    before: &'a [AccessPoint],
    after: &'a [AccessPoint],
) -> impl Iterator<Item = &'a AccessPoint> + 'a {
    after.iter().filter(|ap| {
        ap.needs_update
            && !before
                .iter()
                .any(|b| b.name == ap.name && b.public_key == ap.public_key && b.needs_update)
    })
}

fn set_observed<T: PartialEq>(field: &mut T, value: T) -> bool {
    if *field == value {
        return false;
    }
    *field = value;
    true
}

/// Clears a failed update once the access point serves on current firmware.
fn clear_stale_failure(ap: &mut AccessPoint) -> bool {
    let stale = ap
        .update
        .as_ref()
        .is_some_and(|u| u.state == ApUpdateState::Failed)
        && ap.dark == Some(false)
        && !crate::fleet_update::behind(ap, env!("CARGO_PKG_VERSION"));
    if stale {
        ap.update = None;
    }
    stale
}

/// A failed response leaves delivery uncertain until a later status confirms it.
struct Unconfirmed {
    attempted_at: Instant,
    generation: u64,
    error: String,
}

/// Unconfirmed pushes by access-point public key.
#[derive(Default)]
pub struct Pusher {
    unconfirmed: BTreeMap<String, Unconfirmed>,
}

impl Pusher {
    fn waiting(&self, key: &str, now: Instant) -> bool {
        self.unconfirmed
            .get(key)
            .is_some_and(|p| now.duration_since(p.attempted_at) < RETRY_AFTER)
    }

    fn confirmed(&mut self, key: &str, status: &TunnelStatus) -> Option<u64> {
        let generation = self.unconfirmed.get(key)?.generation;
        if status.needs_sync || status.generation < generation {
            return None;
        }
        self.unconfirmed.remove(key);
        Some(generation)
    }

    async fn push_if_needed(
        &mut self,
        ap: &AccessPoint,
        addr: IpAddr,
        status: &mut TunnelStatus,
        snapshot: &SyncSnapshot,
    ) {
        if let Some(generation) = self.confirmed(&ap.public_key, status) {
            log_pushed(&ap.name, generation);
        }
        let generation = snapshot.generation;
        let now = Instant::now();
        if status.format < SYNC_FORMAT
            || !needs_push(status.generation, generation, status.needs_sync)
            || self.waiting(&ap.public_key, now)
        {
            return;
        }
        if let Some(lost) = self.unconfirmed.remove(&ap.public_key) {
            log_unconfirmed(&ap.name, lost.generation, &lost.error);
        }
        match crate::control::push(addr, snapshot).await {
            Ok(()) => {
                status.generation = generation;
                log_pushed(&ap.name, generation);
            }
            Err(e) => {
                tracing::debug!("sync: push to '{}' unconfirmed: {e}", ap.name);
                self.unconfirmed.insert(
                    ap.public_key.clone(),
                    Unconfirmed {
                        attempted_at: now,
                        generation,
                        error: e.to_string(),
                    },
                );
            }
        }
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

fn log_unconfirmed(name: &str, generation: u64, error: &str) {
    tracing::warn!("sync: push to '{name}' was not confirmed: {error}");
    crate::activity::log(
        "access-point",
        "synced",
        false,
        &format!("Access point '{name}' has not confirmed configuration generation {generation}"),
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

/// Observations from live access points, including acknowledgements from this tick.
/// The caller must leave REGISTRY_LOCK unlocked across this call.
pub(crate) async fn tick(
    registry: &[AccessPoint],
    pusher: &mut Pusher,
) -> Result<Vec<StatusObservation>, Error> {
    pusher
        .unconfirmed
        .retain(|key, _| registry.iter().any(|ap| ap.public_key == *key));
    if registry.is_empty() {
        return Ok(Vec::new());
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
    let mut observations = Vec::new();
    for (ap, mut snapshot) in registry.iter().zip(snapshots) {
        if !ap.live {
            continue;
        }
        let Ok(addr) = ap.mgmt_address.parse::<IpAddr>() else {
            continue;
        };
        snapshot.generation = state.generation;
        match crate::control::status(addr, snapshot.generation).await {
            Ok(mut status) => {
                pusher
                    .push_if_needed(ap, addr, &mut status, &snapshot)
                    .await;
                observations.push(StatusObservation {
                    name: ap.name.clone(),
                    public_key: ap.public_key.clone(),
                    status,
                });
            }
            Err(e) => tracing::debug!("sync: status of '{}': {e}", ap.name),
        }
    }
    Ok(observations)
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
        s.dark = Some(false);
        s.needs_update = true;
        assert!(!clear_stale_failure(&mut s));
        s.needs_update = false;
        s.dark = Some(true);
        assert!(!clear_stale_failure(&mut s));
        s.dark = Some(false);
        assert!(clear_stale_failure(&mut s));
        assert!(s.update.is_none());
        s.version = "0.0.1".into();
        s.update = failed;
        assert!(!clear_stale_failure(&mut s));
    }

    #[test]
    fn status_merges_onto_a_fresh_entry_of_the_same_access_point_only() {
        let observe = || StatusObservation {
            name: "s1".into(),
            public_key: "k".into(),
            status: TunnelStatus {
                generation: 9,
                version: "1.6.0".into(),
                ..Default::default()
            },
        };
        let mut fresh = [ap()];
        fresh[0].ports.insert("eth2".into(), Some(102));
        assert!(observe().merge(&mut fresh));
        assert_eq!(
            (fresh[0].generation_applied, fresh[0].version.as_str()),
            (9, "1.6.0")
        );
        assert_eq!(fresh[0].ports.get("eth2"), Some(&Some(102)));
        assert!(!observe().merge(&mut fresh));
        let mut replaced = [AccessPoint {
            public_key: "other".into(),
            ..ap()
        }];
        assert!(!observe().merge(&mut replaced));
        assert_eq!(replaced[0].generation_applied, 0);
    }

    #[test]
    fn needing_an_update_is_reported_once_when_it_begins() {
        let observe = |needs_update| StatusObservation {
            name: "s1".into(),
            public_key: "k".into(),
            status: TunnelStatus {
                needs_update,
                ..Default::default()
            },
        };
        let before = [ap()];
        let mut after = before.clone();
        assert!(observe(true).merge(&mut after));
        let began: Vec<&str> = began_needing_update(&before, &after)
            .map(|ap| ap.name.as_str())
            .collect();
        assert_eq!(began, ["s1"]);

        let still = after.clone();
        observe(true).merge(&mut after);
        assert_eq!(began_needing_update(&still, &after).count(), 0);

        let readopted = [AccessPoint {
            public_key: "new".into(),
            needs_update: true,
            ..ap()
        }];
        assert_eq!(began_needing_update(&still, &readopted).count(), 1);

        let updated = after.clone();
        observe(false).merge(&mut after);
        assert_eq!(began_needing_update(&updated, &after).count(), 0);
    }

    #[test]
    fn a_failed_push_is_confirmed_by_status_or_given_up_after_the_delay() {
        let mut p = Pusher::default();
        let t0 = Instant::now();
        let unconfirmed = |generation| Unconfirmed {
            attempted_at: t0,
            generation,
            error: "timeout".into(),
        };
        p.unconfirmed.insert("key".into(), unconfirmed(7));
        assert!(p.waiting("key", t0 + Duration::from_secs(5)));
        let mut status = TunnelStatus {
            generation: 6,
            ..Default::default()
        };
        assert_eq!(p.confirmed("key", &status), None);
        status.generation = 7;
        status.needs_sync = true;
        assert_eq!(p.confirmed("key", &status), None);
        status.needs_sync = false;
        assert_eq!(p.confirmed("replacement-key", &status), None);
        assert_eq!(p.confirmed("key", &status), Some(7));
        assert!(!p.waiting("key", t0 + Duration::from_secs(5)));
        p.unconfirmed.insert("key".into(), unconfirmed(8));
        assert!(!p.waiting("key", t0 + RETRY_AFTER));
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

    #[test]
    fn an_unreadable_login_is_not_published_as_a_revocation() {
        let dir = tempfile::tempdir().unwrap();
        let shadow = dir.path().join("shadow");
        let keys = dir.path().join("authorized_keys");
        assert!(admin_login(&shadow, &keys).is_err());
        std::fs::write(&shadow, "root:$6$s$h:0:0:99999:7:::\n").unwrap();
        assert!(admin_login(&shadow, &keys)
            .unwrap()
            .unwrap()
            .ssh_keys
            .is_empty());
        std::fs::create_dir(&keys).unwrap();
        assert!(admin_login(&shadow, &keys).is_err());
    }

    #[test]
    fn the_main_routers_login_reaches_every_access_point() {
        let dir = tempfile::tempdir().unwrap();
        let shadow = dir.path().join("shadow");
        let keys = dir.path().join("authorized_keys");
        std::fs::write(&shadow, "root::0:0:99999:7:::\n").unwrap();
        assert!(admin_login(&shadow, &keys).unwrap().is_none());
        std::fs::write(&shadow, "root:$6$s$h:0:0:99999:7:::\n").unwrap();
        std::fs::write(&keys, "ssh-ed25519 AAAA one\n\n# note\nssh-rsa BBBB two\n").unwrap();
        let login = admin_login(&shadow, &keys).unwrap().unwrap();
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
