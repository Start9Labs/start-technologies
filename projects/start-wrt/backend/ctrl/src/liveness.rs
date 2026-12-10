//! Whether a management tunnel is alive, and what each end does about it.
//!
//! The main router records which access points are in contact and behind
//! which trunk port, re-pins the endpoint it last learned so it can initiate a
//! handshake itself, and runs config sync over the live tunnels (`sync`). An access point whose tunnel is not alive takes its SSIDs down and
//! cuts its access ports, and brings them back once the tunnel has held for a
//! moment.
//!
//! Liveness is traffic received. Each end sends the other an echo every
//! tick, so a tunnel that is up receives something every few seconds from
//! a peer that is really there. WireGuard's own keepalive cannot be relied
//! on for this: a peer re-arms its keepalive timer on every packet it
//! receives, so of two peers with the same interval one ends up sending all
//! the keepalives and the other none, and the sender sees silence. Handshake
//! age alone would not do either, since a busy session rekeys only every
//! two to three minutes.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::access_points::{self, Interruption, InterruptionCause, InterruptionReport, RouterRole};

pub const TICK: Duration = Duration::from_secs(5);
/// One keepalive may be lost; two in a row is dark.
pub const THRESHOLD: Duration = Duration::from_secs(45);
/// A resumed tunnel must hold this long before the access point reopens, and
/// the access point must have applied the main router's current generation.
pub const RESUME_AFTER: Duration = Duration::from_secs(10);
/// A session is renewed at least this often while traffic flows; an older
/// handshake on first sight says nothing about the present.
const HANDSHAKE_FRESH: u64 = 180;
const PERSIST_EVERY: Duration = Duration::from_secs(60);

/// One reading of `wg show <interface> dump` for a tunnel's single peer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Observation {
    pub endpoint: Option<String>,
    /// Unix seconds; 0 before any handshake.
    pub latest_handshake: u64,
    pub rx_bytes: u64,
}

/// The first peer line; the first line is the interface itself.
pub fn parse_dump(dump: &str) -> Option<Observation> {
    let fields: Vec<&str> = dump.lines().nth(1)?.split('\t').collect();
    if fields.len() < 7 {
        return None;
    }
    Some(Observation {
        endpoint: Some(fields[2])
            .filter(|e| *e != "(none)" && !e.is_empty())
            .map(str::to_string),
        latest_handshake: fields[4].parse().unwrap_or(0),
        rx_bytes: fields[5].parse().unwrap_or(0),
    })
}

/// Judges one tunnel across readings.
#[derive(Default)]
pub struct Monitor {
    last: Option<Observation>,
    progressed_at: Option<Instant>,
}

impl Monitor {
    /// Live while packets keep arriving: a changed receive counter or a new
    /// handshake within the threshold. A missing interface is dead.
    pub fn observe(&mut self, obs: Option<&Observation>, now: Instant, now_unix: u64) -> bool {
        match (obs, &self.last) {
            (Some(o), Some(l)) => {
                if o.rx_bytes != l.rx_bytes || o.latest_handshake != l.latest_handshake {
                    self.progressed_at = Some(now);
                }
            }
            (Some(o), None) => {
                if o.latest_handshake > 0
                    && now_unix.saturating_sub(o.latest_handshake) < HANDSHAKE_FRESH
                {
                    self.progressed_at = Some(now);
                }
            }
            (None, _) => self.progressed_at = None,
        }
        self.last = obs.cloned();
        self.progressed_at
            .is_some_and(|t| now.duration_since(t) < THRESHOLD)
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

async fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let out = tokio::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn observe_interface(interface: &str) -> Option<Observation> {
    command_output("wg", &["show", interface, "dump"])
        .await
        .and_then(|d| parse_dump(&d))
}

/// One echo to the peer's tunnel address, not waited for: the reply, and the
/// peer's own echoes, are what the next readings count.
fn probe(addr: &str) {
    let addr = addr.to_string();
    tokio::spawn(async move {
        let _ = crate::run_quiet_async(
            tokio::process::Command::new("ping").args(["-c", "1", "-W", "2", "-q", &addr]),
        )
        .await;
    });
}

static RUNNING: std::sync::Mutex<bool> = std::sync::Mutex::new(false);

/// Starts the loop, once. Each tick follows the role on record, so a router
/// adopted or released while it runs switches sides without a restart. On its
/// own thread: adoption calls this from a runtime that ends with the exchange.
pub fn start() {
    {
        let mut running = RUNNING.lock().unwrap();
        if *running {
            return;
        }
        *running = true;
    }
    if let Err(e) = std::thread::Builder::new()
        .name("liveness".into())
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("liveness runtime")
                .block_on(run());
            *RUNNING.lock().unwrap() = false;
        })
    {
        tracing::error!("liveness: failed to start thread: {e}");
        *RUNNING.lock().unwrap() = false;
    }
}

async fn run() {
    let mut main = MainSide::default();
    let mut ap = ApSide::default();
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let role = access_points::load_role();
        match role.role {
            RouterRole::Main => main.tick().await,
            RouterRole::AccessPoint if role.is_adopted() => ap.tick(&role).await,
            RouterRole::AccessPoint => ap.reset(),
        }
    }
}

// ── Main router ─────────────────────────────────────────────────────────────

/// `[<ip>%<scope>]:<port>` or `<ip>:<port>` as `wg` prints it.
pub fn endpoint_host(endpoint: &str) -> Option<(&str, Option<&str>)> {
    let inner = endpoint
        .strip_prefix('[')
        .and_then(|e| e.split_once(']'))
        .map(|(host, _)| host)
        .or_else(|| endpoint.rsplit_once(':').map(|(host, _)| host))?;
    Some(match inner.split_once('%') {
        Some((ip, scope)) => (ip, Some(scope)),
        None => (inner, None),
    })
}

/// `ip -6 neigh show dev <scope>`: the link-layer address of `ip`.
pub fn neighbour_mac(neigh: &str, ip: &str) -> Option<String> {
    neigh.lines().find_map(|line| {
        let mut w = line.split_whitespace();
        (w.next()? == ip).then(|| ())?;
        let w: Vec<&str> = w.collect();
        w.iter()
            .position(|t| *t == "lladdr")
            .and_then(|i| w.get(i + 1))
            .map(|m| m.to_string())
    })
}

/// `bridge fdb show br <bridge> vlan <id>`: the port that learned `mac`.
pub fn fdb_port(fdb: &str, mac: &str) -> Option<String> {
    fdb.lines().find_map(|line| {
        let w: Vec<&str> = line.split_whitespace().collect();
        (w.first() == Some(&mac) && !w.contains(&"permanent")).then(|| ())?;
        w.iter()
            .position(|t| *t == "dev")
            .and_then(|i| w.get(i + 1))
            .map(|p| p.to_string())
    })
}

/// The trunk port an access point's handshakes arrive on.
async fn port_for_endpoint(endpoint: &str) -> Option<String> {
    let (ip, Some(scope)) = endpoint_host(endpoint)? else {
        return None;
    };
    let (bridge, vlan) = scope.rsplit_once('.')?;
    let neigh = command_output("ip", &["-6", "neigh", "show", "dev", scope]).await?;
    let mac = neighbour_mac(&neigh, ip)?;
    let fdb = command_output("bridge", &["fdb", "show", "br", bridge, "vlan", vlan]).await?;
    fdb_port(&fdb, &mac)
}

async fn repin_endpoint(interface: &str, public_key: &str, endpoint: &str) {
    if command_output(
        "wg",
        &["set", interface, "peer", public_key, "endpoint", endpoint],
    )
    .await
    .is_none()
    {
        tracing::debug!("liveness: could not re-pin {endpoint} on {interface}");
    }
}

/// The endpoint `wg` reported, with its scope moved to `device`.
pub fn rescope_endpoint(endpoint: &str, device: &str) -> Option<String> {
    let (host, port) = endpoint.strip_prefix('[')?.split_once("]:")?;
    let (ip, scope) = host.split_once('%')?;
    (scope != device).then(|| format!("[{ip}%{device}]:{port}"))
}

fn backhaul_device() -> Option<String> {
    let arena = uciedit::Arena::new();
    let file = std::fs::File::open("/etc/config/network").ok()?;
    let network = uciedit::Config::parse_io(&arena, file).ok()?;
    network
        .sections
        .iter()
        .find(|s| {
            s.ty() == "interface"
                && s.name().as_deref() == Some(crate::backhaul::BACKHAUL_INTERFACE)
        })
        .and_then(|s| s.get::<uciedit::openwrt::NetworkInterface>().ok())
        .map(|i| i.device)
}

#[derive(Default)]
struct MainSide {
    monitors: BTreeMap<String, Monitor>,
    pusher: crate::sync::Pusher,
    last_persist: Option<Instant>,
}

impl MainSide {
    async fn tick(&mut self) {
        let now = Instant::now();
        let now_unix = unix_now();
        let backhaul = backhaul_device();
        let _guard = access_points::REGISTRY_LOCK.lock().await;
        let mut registry = access_points::load_registry();
        self.monitors
            .retain(|name, _| registry.iter().any(|s| s.name == *name));
        let mut changed = false;
        for ap in &mut registry {
            let interface = crate::mgmt_tunnel::ap_interface_name(&ap.name);
            probe(&ap.mgmt_address);
            let obs = observe_interface(&interface).await;
            let live = self.monitors.entry(ap.name.clone()).or_default().observe(
                obs.as_ref(),
                now,
                now_unix,
            );
            if let (Some(ep), Some(device)) = (&ap.endpoint, &backhaul) {
                if let Some(moved) = rescope_endpoint(ep, device) {
                    ap.endpoint = Some(moved);
                    changed = true;
                }
            }
            match obs.as_ref().and_then(|o| o.endpoint.as_deref()) {
                Some(ep) if ap.endpoint.as_deref() != Some(ep) && live => {
                    ap.endpoint = Some(ep.to_string());
                    changed = true;
                }
                Some(_) if live => {}
                _ => {
                    if let (Some(ep), true) = (&ap.endpoint, obs.is_some()) {
                        repin_endpoint(&interface, &ap.public_key, ep).await;
                    }
                }
            }
            let port = if live {
                match &ap.endpoint {
                    Some(ep) => port_for_endpoint(ep).await,
                    None => None,
                }
            } else {
                None
            };
            if ap.port != port {
                ap.port = port;
                changed = true;
            }
            if ap.live != live {
                ap.live = live;
                changed = true;
                crate::activity::log(
                    "access-point",
                    if live { "up" } else { "dark" },
                    live,
                    &format!(
                        "Access point '{}' is {}",
                        ap.name,
                        if live { "in contact" } else { "out of contact" }
                    ),
                    None,
                );
            }
            if live {
                ap.last_seen = now_unix as i64;
            }
        }
        let persist_due = self
            .last_persist
            .is_none_or(|t| t.elapsed() > PERSIST_EVERY);
        if changed || (registry.iter().any(|s| s.live) && persist_due) {
            if let Err(e) = access_points::persist_registry(&registry).await {
                tracing::error!("liveness: registry not saved: {e}");
            }
            self.last_persist = Some(Instant::now());
        }
        drop(_guard);

        let observations = match crate::sync::tick(&registry, &mut self.pusher).await {
            Ok(observations) if observations.is_empty() => return,
            Ok(observations) => observations,
            Err(e) => {
                tracing::warn!("sync: tick failed: {e}");
                return;
            }
        };
        let _guard = access_points::REGISTRY_LOCK.lock().await;
        let mut fresh = access_points::load_registry();
        let before = fresh.clone();
        let mut merged = false;
        for observation in observations {
            merged |= observation.merge(&mut fresh);
        }
        if merged {
            match access_points::persist_registry(&fresh).await {
                Ok(()) => {
                    for ap in crate::sync::began_needing_update(&before, &fresh) {
                        crate::activity::record_ap_needs_update(&ap.name);
                    }
                }
                Err(e) => tracing::error!("liveness: registry not saved: {e}"),
            }
        }
    }
}

// ── Access point ────────────────────────────────────────────────────────────

/// Behind the generation the main router announced for this long, an access
/// point that serves goes dark.
pub const BEHIND_LIMIT: Duration = THRESHOLD;

static TUNNEL_LIVE: AtomicBool = AtomicBool::new(false);

/// What an access point's status reports: whether its tunnel is live, and
/// whether it is dark.
pub fn ap_status() -> (bool, Option<bool>) {
    (
        TUNNEL_LIVE.load(Ordering::Relaxed),
        Some(!crate::ap::serving()),
    )
}

/// One reading of what decides whether an access point may serve.
#[derive(Clone, Copy, Debug, Default)]
pub struct ApReading {
    /// The management tunnel receives traffic.
    pub live: bool,
    /// This firmware cannot read the main router's payload format.
    pub needs_update: bool,
    /// The generation the main router announced since contact resumed; 0 before.
    pub announced: u64,
    /// The generation this access point applied last.
    pub applied: u64,
}

/// When an access point may serve. It serves only while its tunnel has been
/// live for [`RESUME_AFTER`], the main router has announced its generation
/// since contact resumed and this access point has applied it, and its
/// firmware reads the payload format. It goes dark as soon as the tunnel is
/// dark, the format is unreadable, or it has been behind the announced
/// generation for [`BEHIND_LIMIT`]. It starts dark. A failed transition leaves
/// runtime state uncertain until another write succeeds.
#[derive(Debug, Default)]
pub struct ApGate {
    serving: bool,
    previous: bool,
    unconfirmed: bool,
    live_since: Option<Instant>,
    behind_since: Option<Instant>,
}

impl ApGate {
    pub fn serving(&self) -> bool {
        self.serving
    }

    /// The desired state when changed or still unconfirmed.
    pub fn step(&mut self, r: &ApReading, now: Instant) -> Option<bool> {
        if r.live {
            self.live_since.get_or_insert(now);
        } else {
            self.live_since = None;
        }
        let behind = r.announced == 0 || r.applied < r.announced;
        if behind {
            self.behind_since.get_or_insert(now);
        } else {
            self.behind_since = None;
        }
        let held =
            |since: Option<Instant>, d: Duration| since.is_some_and(|t| now.duration_since(t) >= d);
        let serve = r.live
            && !r.needs_update
            && if self.serving {
                !held(self.behind_since, BEHIND_LIMIT)
            } else {
                !behind && held(self.live_since, RESUME_AFTER)
            };
        (serve != self.serving || self.unconfirmed).then(|| {
            self.previous = self.serving;
            self.serving = serve;
            self.unconfirmed = false;
            serve
        })
    }

    /// A failed transition requires reconciliation even when the desired state reverses.
    pub fn revert(&mut self) {
        self.serving = self.previous;
        self.unconfirmed = true;
    }
}

const INTERRUPTIONS_KEPT: usize = 32;

/// Ended interruptions of the current adoption in this daemon.
#[derive(Debug)]
struct Outages {
    instance: String,
    next_seq: u64,
    open: Option<(Instant, InterruptionCause)>,
    ended: VecDeque<(u64, Instant, Duration, InterruptionCause)>,
}

impl Outages {
    fn new(instance: String, open: Option<(Instant, InterruptionCause)>) -> Self {
        Self {
            instance,
            next_seq: 1,
            open,
            ended: VecDeque::new(),
        }
    }

    /// Retains the cause that first darkened the access point.
    fn record(&mut self, serve: bool, cause: InterruptionCause, now: Instant) {
        if !serve {
            self.open.get_or_insert((now, cause));
            return;
        }
        let Some((since, cause)) = self.open.take() else {
            return;
        };
        if self.ended.len() == INTERRUPTIONS_KEPT {
            self.ended.pop_front();
        }
        self.ended.push_back((
            self.next_seq,
            now,
            now.saturating_duration_since(since),
            cause,
        ));
        self.next_seq += 1;
    }

    fn report(&self, now: Instant) -> InterruptionReport {
        InterruptionReport {
            instance: self.instance.clone(),
            items: self
                .ended
                .iter()
                .map(|&(seq, ended, duration, cause)| Interruption {
                    seq,
                    ended_secs_ago: now.saturating_duration_since(ended).as_secs(),
                    duration_secs: duration.as_secs(),
                    cause,
                })
                .collect(),
        }
    }
}

static OUTAGES: Mutex<Option<Outages>> = Mutex::new(None);

/// Starts a record for this adoption. First adoption is not an interruption.
pub(crate) fn begin_outages(restart: Option<(Instant, InterruptionCause)>) {
    *OUTAGES.lock().unwrap() = Some(Outages::new(
        format!("{:032x}", rand::random::<u128>()),
        restart,
    ));
}

pub(crate) fn begin_restart_outage(first_start: bool, started: Instant) {
    begin_outages(Some(restart_outage(
        first_start,
        started,
        Instant::now(),
        crate::boot::uptime(),
    )));
}

fn restart_outage(
    first_start: bool,
    started: Instant,
    now: Instant,
    uptime: Duration,
) -> (Instant, InterruptionCause) {
    if first_start {
        (
            now.checked_sub(uptime).unwrap_or(started),
            InterruptionCause::Restart,
        )
    } else {
        (started, InterruptionCause::SoftwareRestart)
    }
}

pub(crate) fn clear_outages() {
    *OUTAGES.lock().unwrap() = None;
}

/// Records a confirmed serving transition under STATE_LOCK.
pub(crate) fn record_serving_transition(serve: bool, cause: InterruptionCause) {
    if let Some(outages) = OUTAGES.lock().unwrap().as_mut() {
        outages.record(serve, cause, Instant::now());
    }
}

/// Ended interruptions still available in this daemon's record.
pub fn interruption_report(now: Instant) -> InterruptionReport {
    OUTAGES
        .lock()
        .unwrap()
        .as_ref()
        .map_or_else(InterruptionReport::default, |o| o.report(now))
}

fn dark_cause(r: &ApReading) -> InterruptionCause {
    if r.needs_update {
        InterruptionCause::NeedsUpdate
    } else if r.live {
        InterruptionCause::NotApplied
    } else {
        InterruptionCause::LostMainRouter
    }
}

#[derive(Default)]
struct ApSide {
    main_key: Option<String>,
    monitor: Monitor,
    gate: ApGate,
    /// UCI has been written dark since this side started.
    settled: bool,
}

impl ApSide {
    fn reset(&mut self) {
        *self = Self::default();
        TUNNEL_LIVE.store(false, Ordering::Relaxed);
    }

    async fn tick(&mut self, role: &access_points::RoleMarker) {
        let Some(main_key) = role.main_key.as_deref() else {
            return;
        };
        if self.main_key.as_deref() != Some(main_key) {
            self.reset();
            self.main_key = Some(main_key.to_owned());
        }
        if !self.settled {
            match crate::ap::set_serving(main_key, false, InterruptionCause::NotApplied).await {
                Ok(()) => self.settled = true,
                Err(e) => {
                    tracing::error!("liveness: could not write dark: {e}");
                    return;
                }
            }
        }
        let now = Instant::now();
        if let Some(main) = role.main_address.as_deref() {
            probe(main);
        }
        let obs = observe_interface(crate::mgmt_tunnel::MAIN_INTERFACE).await;
        let live = self.monitor.observe(obs.as_ref(), now, unix_now());
        TUNNEL_LIVE.store(live, Ordering::Relaxed);
        if !live {
            crate::control::forget_main_generation();
        }
        let reading = ApReading {
            live,
            needs_update: crate::ap::needs_update(),
            announced: crate::control::main_generation(),
            applied: if crate::ap::needs_sync() {
                0
            } else {
                role.generation
            },
        };
        let Some(serve) = self.gate.step(&reading, now) else {
            return;
        };
        let cause = dark_cause(&reading);
        if let Err(e) = crate::ap::set_serving(main_key, serve, cause).await {
            tracing::error!("liveness: could not write the serving state: {e}");
            self.gate.revert();
            return;
        }
        log_gate(serve, cause);
    }
}

fn log_gate(serve: bool, cause: InterruptionCause) {
    let message = if serve {
        "The main router is back: Wi-Fi on and access ports restored"
    } else {
        match cause {
            InterruptionCause::NeedsUpdate => "The main router's configuration needs newer firmware: Wi-Fi off and access ports cut until this access point is updated",
            InterruptionCause::NotApplied => "Configuration from the main router is not applied: Wi-Fi off and access ports cut until it is",
            _ => "Lost the main router: Wi-Fi off and access ports cut until it is back",
        }
    };
    if serve {
        tracing::info!("liveness: {message}");
    } else {
        tracing::warn!("liveness: {message}");
    }
    crate::activity::log(
        "access-point",
        if serve { "resumed" } else { "dark" },
        serve,
        message,
        None,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_access_point_numbers_its_completed_interruptions() {
        let t0 = Instant::now() + Duration::from_secs(1000);
        let restart = restart_outage(true, t0, t0, Duration::from_secs(20));
        let mut o = Outages::new("boot-1".into(), Some(restart));
        assert!(o.report(t0).items.is_empty());
        o.record(
            true,
            InterruptionCause::LostMainRouter,
            t0 + Duration::from_secs(17),
        );
        o.record(
            false,
            InterruptionCause::LostMainRouter,
            t0 + Duration::from_secs(100),
        );
        o.record(
            false,
            InterruptionCause::NotApplied,
            t0 + Duration::from_secs(105),
        );
        o.record(
            true,
            InterruptionCause::NotApplied,
            t0 + Duration::from_secs(130),
        );
        o.record(
            true,
            InterruptionCause::NotApplied,
            t0 + Duration::from_secs(140),
        );
        let report = o.report(t0 + Duration::from_secs(200));
        assert_eq!(report.instance, "boot-1");
        assert_eq!(
            report.items,
            [
                Interruption {
                    seq: 1,
                    ended_secs_ago: 183,
                    duration_secs: 37,
                    cause: InterruptionCause::Restart,
                },
                Interruption {
                    seq: 2,
                    ended_secs_ago: 70,
                    duration_secs: 30,
                    cause: InterruptionCause::LostMainRouter,
                },
            ]
        );
    }

    #[test]
    fn restart_timing_does_not_depend_on_when_the_main_router_first_polls() {
        let boot = Instant::now();
        let started = boot + Duration::from_secs(600);
        let sampled = started + Duration::from_secs(5);
        assert_eq!(
            restart_outage(true, started, sampled, Duration::from_secs(605)),
            (boot, InterruptionCause::Restart)
        );
        assert_eq!(
            restart_outage(false, boot, boot, Duration::from_secs(20)),
            (boot, InterruptionCause::SoftwareRestart)
        );
    }

    #[test]
    fn an_access_point_keeps_its_latest_interruptions() {
        let t0 = Instant::now();
        let mut o = Outages::new("x".into(), None);
        for i in 0..(INTERRUPTIONS_KEPT as u64 + 5) {
            let at = t0 + Duration::from_secs(i * 10);
            o.record(false, InterruptionCause::LostMainRouter, at);
            o.record(
                true,
                InterruptionCause::LostMainRouter,
                at + Duration::from_secs(1),
            );
        }
        let items = o.report(t0).items;
        assert_eq!(items.len(), INTERRUPTIONS_KEPT);
        assert_eq!(items.last().unwrap().seq, INTERRUPTIONS_KEPT as u64 + 5);
    }

    const DUMP: &str = "PRIV=\tPUB=\t51900\toff\n\
        APKEY=\tPSK=\t[fe80::1%br-lan.4094]:51899\t10.42.1.2/32\t1700000000\t1234\t5678\t25\n";

    #[test]
    fn dump_yields_the_peer() {
        let o = parse_dump(DUMP).unwrap();
        assert_eq!(o.endpoint.as_deref(), Some("[fe80::1%br-lan.4094]:51899"));
        assert_eq!((o.latest_handshake, o.rx_bytes), (1700000000, 1234));
        let none =
            parse_dump("PRIV=\tPUB=\t51900\toff\nK=\tP=\t(none)\t10.42.1.2/32\t0\t0\t0\t25\n")
                .unwrap();
        assert_eq!(none.endpoint, None);
        assert!(parse_dump("PRIV=\tPUB=\t51900\toff\n").is_none());
    }

    #[test]
    fn traffic_keeps_a_tunnel_live_and_silence_darkens_it() {
        let t0 = Instant::now();
        let mut m = Monitor::default();
        let mut o = Observation {
            endpoint: None,
            latest_handshake: 1_000_000,
            rx_bytes: 10,
        };
        // First sight with a fresh handshake counts.
        assert!(m.observe(Some(&o), t0, 1_000_050));
        // Silence past the threshold is dark.
        assert!(!m.observe(Some(&o), t0 + THRESHOLD, 1_000_100));
        // Received bytes bring it back.
        o.rx_bytes = 11;
        assert!(m.observe(Some(&o), t0 + THRESHOLD + TICK, 1_000_105));
        // A counter reset after an interface restart is still progress.
        o.rx_bytes = 1;
        assert!(m.observe(Some(&o), t0 + THRESHOLD + 2 * TICK, 1_000_110));
        // No interface at all is dead.
        assert!(!m.observe(None, t0 + THRESHOLD + 3 * TICK, 1_000_115));
    }

    #[test]
    fn a_stale_handshake_on_first_sight_is_not_live() {
        let mut m = Monitor::default();
        let o = Observation {
            endpoint: None,
            latest_handshake: 1_000_000,
            rx_bytes: 99,
        };
        assert!(!m.observe(Some(&o), Instant::now(), 1_000_000 + HANDSHAKE_FRESH));
        let never = Observation::default();
        assert!(!Monitor::default().observe(Some(&never), Instant::now(), 5));
    }

    #[test]
    fn endpoint_neighbour_and_fdb_resolve_to_a_port() {
        assert_eq!(
            endpoint_host("[fe80::1%br-lan.4094]:51899"),
            Some(("fe80::1", Some("br-lan.4094")))
        );
        assert_eq!(endpoint_host("10.0.0.2:51899"), Some(("10.0.0.2", None)));
        let neigh = "fe80::2 FAILED\nfe80::1 lladdr 02:00:00:00:00:01 router STALE\n";
        assert_eq!(
            neighbour_mac(neigh, "fe80::1").as_deref(),
            Some("02:00:00:00:00:01")
        );
        assert_eq!(neighbour_mac(neigh, "fe80::2"), None);
        let fdb = "02:00:00:00:00:01 dev eth0 vlan 4094 master br-lan \n\
                   18:66:96:a2:62:8c dev br-lan vlan 4094 master br-lan permanent\n";
        assert_eq!(fdb_port(fdb, "02:00:00:00:00:01").as_deref(), Some("eth0"));
        assert_eq!(fdb_port(fdb, "18:66:96:a2:62:8c"), None);
    }

    fn reading(live: bool, announced: u64, applied: u64) -> ApReading {
        ApReading {
            live,
            needs_update: false,
            announced,
            applied,
        }
    }

    #[test]
    fn an_access_point_serves_only_once_contact_holds_and_it_has_caught_up() {
        let t0 = Instant::now();
        let mut g = ApGate::default();
        assert!(!g.serving(), "it starts dark");
        assert_eq!(g.step(&reading(true, 0, 5), t0), None);
        // A tunnel alone is not enough: nothing announced since contact resumed.
        assert_eq!(g.step(&reading(true, 0, 5), t0 + RESUME_AFTER * 3), None);
        // Announced but not applied.
        assert_eq!(g.step(&reading(true, 6, 5), t0 + RESUME_AFTER * 4), None);
        assert_eq!(
            g.step(&reading(true, 6, 6), t0 + RESUME_AFTER * 5),
            Some(true)
        );
    }

    #[test]
    fn contact_must_hold_before_an_access_point_resumes() {
        let t0 = Instant::now();
        let mut g = ApGate::default();
        assert_eq!(g.step(&reading(true, 3, 3), t0), None);
        assert_eq!(g.step(&reading(true, 3, 3), t0 + TICK), None);
        assert_eq!(g.step(&reading(true, 3, 3), t0 + RESUME_AFTER), Some(true));
        // Losing the tunnel darkens at once.
        assert_eq!(
            g.step(&reading(false, 0, 3), t0 + RESUME_AFTER + TICK),
            Some(false)
        );
        // And the clock restarts when it comes back.
        let back = t0 + RESUME_AFTER + 2 * TICK;
        assert_eq!(g.step(&reading(true, 3, 3), back), None);
        assert_eq!(
            g.step(&reading(true, 3, 3), back + RESUME_AFTER),
            Some(true)
        );
    }

    #[test]
    fn an_access_point_left_behind_goes_dark() {
        let t0 = Instant::now();
        let mut g = ApGate::default();
        g.step(&reading(true, 3, 3), t0);
        assert_eq!(g.step(&reading(true, 3, 3), t0 + RESUME_AFTER), Some(true));
        let bumped = t0 + RESUME_AFTER + TICK;
        // A new generation the access point has not applied yet: it keeps
        // serving while the push lands.
        assert_eq!(g.step(&reading(true, 4, 3), bumped), None);
        assert_eq!(g.step(&reading(true, 4, 3), bumped + TICK), None);
        // Still behind past the limit: dark.
        assert_eq!(
            g.step(&reading(true, 4, 3), bumped + BEHIND_LIMIT),
            Some(false)
        );
        // Applying it brings it back once contact has held.
        assert_eq!(
            g.step(&reading(true, 4, 4), bumped + BEHIND_LIMIT + TICK),
            Some(true)
        );
    }

    #[test]
    fn an_unreadable_payload_format_keeps_an_access_point_dark() {
        let t0 = Instant::now();
        let mut g = ApGate::default();
        let r = ApReading {
            needs_update: true,
            ..reading(true, 3, 3)
        };
        g.step(&r, t0);
        assert_eq!(g.step(&r, t0 + RESUME_AFTER * 2), None);
        assert!(!g.serving());
    }

    #[test]
    fn a_failed_write_keeps_the_previous_published_state() {
        let t0 = Instant::now();
        let mut g = ApGate::default();
        g.step(&reading(true, 3, 3), t0);
        assert_eq!(g.step(&reading(true, 3, 3), t0 + RESUME_AFTER), Some(true));
        g.revert();
        assert!(!g.serving());
        assert_eq!(
            g.step(&reading(true, 3, 3), t0 + RESUME_AFTER + TICK),
            Some(true),
            "retried on the next tick"
        );
    }

    #[test]
    fn a_failed_resume_is_reconciled_dark_after_contact_is_lost() {
        let t0 = Instant::now();
        let mut gate = ApGate::default();
        gate.step(&reading(true, 3, 3), t0);
        assert_eq!(
            gate.step(&reading(true, 3, 3), t0 + RESUME_AFTER),
            Some(true)
        );
        gate.revert();
        assert!(!gate.serving());

        let lost = reading(false, 0, 3);
        assert_eq!(gate.step(&lost, t0 + RESUME_AFTER + TICK), Some(false));
        gate.revert();
        assert!(!gate.serving());
        assert_eq!(gate.step(&lost, t0 + RESUME_AFTER + 2 * TICK), Some(false));
        assert_eq!(gate.step(&lost, t0 + RESUME_AFTER + 3 * TICK), None);
    }

    #[test]
    fn a_learned_endpoint_follows_the_backhaul() {
        assert_eq!(
            rescope_endpoint("[fe80::1%br-lan.4094]:51899", "br-lan.4093").as_deref(),
            Some("[fe80::1%br-lan.4093]:51899")
        );
        assert_eq!(
            rescope_endpoint("[fe80::1%br-lan.4094]:51899", "br-lan.4094"),
            None
        );
        assert_eq!(rescope_endpoint("10.0.0.2:51899", "br-lan.4094"), None);
    }
}
