//! Updates a main router's access points to its own version, one at a time.
//!
//! The main router fetches each image from its own update source, checks it,
//! keeps it in RAM for the sequence, and sends it over the tunnel; an access
//! point reaches nothing beyond the main router. The next flash waits for the
//! previous access point to report itself serving on the target version.
//! The queue lives in the registry (`update` on each entry), so the
//! Access Points page shows it, a request made while a sequence runs joins it,
//! and it survives a restart of the main router.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use tokio::time::Instant;

use crate::access_points::{
    self, AccessPoint, ApUpdate, ApUpdateStage, ApUpdateState, RouterRole, TunnelStatus,
};
use crate::prelude::*;

const POLL: Duration = Duration::from_secs(5);
/// How long a fresh turn waits for contact and a readable status.
const CONTACT_WAIT: Duration = Duration::from_secs(10 * 60);
/// How long the sequence waits for an access point to return to service.
const RETURN_WAIT: Duration = Duration::from_secs(15 * 60);
/// How long a main router stays up before it updates an access point.
const SETTLE: Duration = Duration::from_secs(3 * 60);
/// Where the images live during a sequence: tmpfs.
const IMAGE_DIR: &str = "/tmp/startwrt-fleet";
const REMOVED: &str = "removed from the main router";
const NOT_RECEIVED: &str = "the access point did not receive the image";

static RUNNING: Mutex<bool> = Mutex::new(false);

fn target() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// It cannot read the main router's payload, or it runs an older version than
/// `target`.
pub fn behind(ap: &AccessPoint, target: &str) -> bool {
    ap.needs_update
        || (!ap.version.is_empty()
            && crate::system::cmp_versions(&ap.version, target) == Ordering::Less)
}

/// Queued or updating.
fn pending(ap: &AccessPoint) -> bool {
    ap.update
        .as_ref()
        .is_some_and(|u| u.state != ApUpdateState::Failed)
}

fn queued(target: &str) -> Option<ApUpdate> {
    Some(ApUpdate {
        target: target.to_string(),
        state: ApUpdateState::Queued,
        message: None,
        stage: None,
    })
}

/// Marks `names`, or every access point behind `target` when empty, as queued.
/// One already queued or updating stays as it is. Returns the names it queued.
pub fn mark_queued(
    registry: &mut [AccessPoint],
    names: &[String],
    target: &str,
) -> Result<Vec<String>, Error> {
    for name in names {
        let Some(ap) = registry.iter().find(|s| s.name == *name) else {
            return Err(Error::new(
                eyre!("no adopted access point named '{name}'"),
                ErrorKind::NotFound,
            ));
        };
        if !behind(ap, target) {
            return Err(Error::new(
                eyre!(
                    "'{name}' runs v{}, not older than the main router's v{target}",
                    if ap.version.is_empty() {
                        "?"
                    } else {
                        &ap.version
                    }
                ),
                ErrorKind::InvalidRequest,
            ));
        }
    }
    let mut names_queued = Vec::new();
    for ap in registry.iter_mut() {
        let chosen = if names.is_empty() {
            behind(ap, target)
        } else {
            names.contains(&ap.name)
        };
        if !chosen || pending(ap) {
            continue;
        }
        ap.update = queued(target);
        names_queued.push(ap.name.clone());
    }
    Ok(names_queued)
}

/// Queues access points and runs the sequence unless one is running.
pub async fn start(names: Vec<String>) -> Result<Vec<String>, Error> {
    let target = target();
    let queued = {
        let _guard = access_points::REGISTRY_LOCK.lock().await;
        let mut registry = access_points::load_registry();
        let queued = mark_queued(&mut registry, &names, target)?;
        if !queued.is_empty() {
            access_points::persist_registry(&registry).await?;
        }
        queued
    };
    if !queued.is_empty() {
        crate::activity::log(
            "access-point",
            "update",
            true,
            &format!(
                "Queued to update to v{target}, one at a time: {}",
                queued.join(", ")
            ),
            None,
        );
        ensure_running();
    }
    Ok(queued)
}

/// Continues the queue at daemon start. After an update of the main router
/// with "also update access points", first queues every access point behind it.
pub fn resume() {
    let requested = crate::update::access_points_requested();
    if access_points::load_role().role != RouterRole::Main {
        if requested {
            crate::update::clear_pending_marker();
        }
        return;
    }
    if !requested {
        if access_points::load_registry().iter().any(pending) {
            ensure_running();
        }
        return;
    }
    std::thread::spawn(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("fleet update runtime")
            .block_on(async {
                match start(Vec::new()).await {
                    Ok(_) => crate::update::clear_pending_marker(),
                    Err(e) => tracing::warn!("fleet update: access points not queued: {e}"),
                }
                if access_points::load_registry().iter().any(pending) {
                    ensure_running();
                }
            });
    });
}

fn ensure_running() {
    {
        let mut running = RUNNING.lock().unwrap();
        if *running {
            return;
        }
        *running = true;
    }
    if let Err(e) = std::thread::Builder::new()
        .name("fleet-update".into())
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("fleet update runtime")
                .block_on(run());
        })
    {
        tracing::error!("fleet update: failed to start thread: {e}");
        *RUNNING.lock().unwrap() = false;
    }
}

fn next_pending(registry: &[AccessPoint]) -> Option<&AccessPoint> {
    registry
        .iter()
        .find(|s| {
            s.update
                .as_ref()
                .is_some_and(|u| u.state == ApUpdateState::Updating)
        })
        .or_else(|| registry.iter().find(|s| pending(s)))
}

fn failed(target: &str, message: String) -> Option<ApUpdate> {
    Some(ApUpdate {
        target: target.to_string(),
        state: ApUpdateState::Failed,
        message: Some(message),
        stage: None,
    })
}

/// What a sequence works through: the registry, the access points and the
/// activity log.
trait Fleet {
    /// One board's image for the sequence.
    type Image;

    fn registry(&self) -> Vec<AccessPoint>;
    /// Returns whether a transition was committed in one registry write.
    async fn edit_updates(
        &self,
        edit: impl FnOnce(&mut [AccessPoint]) -> bool,
    ) -> Result<bool, Error>;
    /// Returns once the main router has been up for [`SETTLE`].
    async fn settle(&self);
    async fn status(&self, addr: IpAddr, name: &str) -> Result<TunnelStatus, Error>;
    async fn image(
        &mut self,
        platform: &str,
        target: &str,
        from: &str,
    ) -> Result<Self::Image, String>;
    async fn order(&self, addr: IpAddr, target: &str, image: &Self::Image) -> Result<(), Error>;
    /// Returns `Ok` once the access point has checked the ordered image.
    async fn send_image(&self, addr: IpAddr, image: &Self::Image) -> Result<(), Error>;
    fn log(&self, success: bool, summary: &str, detail: Option<&str>);
    /// Whether the sequence may stop, with nothing queued.
    fn finish(&self) -> bool;
}

/// One image per board and version for the sequence, fetched when the first
/// access point on that board needs it.
struct Images {
    registry: String,
    dir: PathBuf,
    fetched: BTreeMap<(String, String), PathBuf>,
}

impl Images {
    /// A kept image is reused only while it still matches its commitment.
    async fn get(
        &mut self,
        platform: &str,
        target: &str,
        from: &str,
    ) -> Result<(crate::update::Asset, PathBuf), String> {
        let asset = crate::update::image_asset(&self.registry, target, platform, from)
            .await
            .map_err(|e| format!("selecting the image for {platform}: {:#}", e.source))?;
        let key = (platform.to_string(), target.to_string());
        if let Some(path) = self.fetched.get(&key) {
            if asset.commitment.verify_file(path).await.is_ok() {
                return Ok((asset, path.clone()));
            }
        }
        let file: String = platform
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let path = self.dir.join(format!("{target}-{file}.bin"));
        tokio::fs::create_dir_all(&self.dir)
            .await
            .map_err(|e| format!("{}: {e}", self.dir.display()))?;
        crate::update::download_image(&asset, &path)
            .await
            .map_err(|e| format!("fetching the image for {platform}: {:#}", e.source))?;
        self.fetched.insert(key, path.clone());
        Ok((asset, path))
    }
}

impl Drop for Images {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The registry on disk and the access points over their tunnels.
struct Live {
    images: Images,
}

impl Fleet for Live {
    type Image = (crate::update::Asset, PathBuf);

    fn registry(&self) -> Vec<AccessPoint> {
        access_points::load_registry()
    }

    async fn edit_updates(
        &self,
        edit: impl FnOnce(&mut [AccessPoint]) -> bool,
    ) -> Result<bool, Error> {
        let _guard = access_points::REGISTRY_LOCK.lock().await;
        let mut registry = access_points::load_registry();
        if !edit(&mut registry) {
            return Ok(false);
        }
        access_points::persist_registry(&registry).await?;
        Ok(true)
    }

    async fn settle(&self) {
        tokio::time::sleep(SETTLE.saturating_sub(crate::boot::uptime())).await;
    }

    async fn status(&self, addr: IpAddr, _name: &str) -> Result<TunnelStatus, Error> {
        crate::control::status(addr, crate::sync::current_generation()).await
    }

    async fn image(
        &mut self,
        platform: &str,
        target: &str,
        from: &str,
    ) -> Result<Self::Image, String> {
        self.images.get(platform, target, from).await
    }

    async fn order(
        &self,
        addr: IpAddr,
        target: &str,
        (asset, _): &Self::Image,
    ) -> Result<(), Error> {
        crate::control::update(addr, target, asset).await
    }

    async fn send_image(&self, addr: IpAddr, (_, image): &Self::Image) -> Result<(), Error> {
        crate::control::send_firmware(addr, image).await
    }

    fn log(&self, success: bool, summary: &str, detail: Option<&str>) {
        crate::activity::log("access-point", "update", success, summary, detail);
    }

    fn finish(&self) -> bool {
        let mut running = RUNNING.lock().unwrap();
        if next_pending(&self.registry()).is_some() {
            return false;
        }
        *running = false;
        true
    }
}

async fn run() {
    let target = target();
    let mut fleet = Live {
        images: Images {
            registry: crate::system::read_registry_url()
                .unwrap_or_else(|| crate::system::DEFAULT_REGISTRY_URL.to_string()),
            dir: PathBuf::from(IMAGE_DIR),
            fetched: BTreeMap::new(),
        },
    };
    sequence(&mut fleet, target).await;
}

fn same_turn(ap: &AccessPoint, selected: &AccessPoint) -> bool {
    ap.name == selected.name && ap.public_key == selected.public_key && pending(ap)
}

fn set_update(
    registry: &mut [AccessPoint],
    selected: &AccessPoint,
    update: Option<ApUpdate>,
) -> bool {
    let Some(ap) = registry.iter_mut().find(|ap| same_turn(ap, selected)) else {
        return false;
    };
    ap.update = update;
    true
}

fn halt_updates(
    registry: &mut [AccessPoint],
    selected: &AccessPoint,
    target: &str,
    message: &str,
) -> bool {
    if !registry.iter().any(|ap| same_turn(ap, selected)) {
        return false;
    }
    for ap in registry.iter_mut().filter(|ap| pending(ap)) {
        let reason = if same_turn(ap, selected) {
            message.to_owned()
        } else {
            format!("not started: '{}' did not come back", selected.name)
        };
        ap.update = failed(target, reason);
    }
    true
}

/// The queue must record a transition before sending or advancing.
async fn checkpoint<F: Fleet>(fleet: &F, edit: impl Fn(&mut [AccessPoint]) -> bool) -> bool {
    loop {
        match fleet.edit_updates(&edit).await {
            Ok(committed) => return committed,
            Err(e) => tracing::error!("fleet update: registry not saved: {e}"),
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Reconciles interrupted updates before starting another access point.
async fn sequence<F: Fleet>(fleet: &mut F, target: &str) {
    let mut settled = false;
    loop {
        let Some(ap) = next_pending(&fleet.registry()).cloned() else {
            if fleet.finish() {
                return;
            }
            continue;
        };
        if !settled {
            fleet.settle().await;
            settled = true;
        }
        let name = &ap.name;
        match update_one(fleet, &ap, target).await {
            Ok(()) => {
                if checkpoint(fleet, |registry| set_update(registry, &ap, None)).await {
                    fleet.log(true, &format!("Access point '{name}' runs v{target}"), None);
                }
            }
            Err(Stop::Skip(message)) => {
                checkpoint(fleet, |registry| {
                    set_update(registry, &ap, failed(target, message.clone()))
                })
                .await;
                fleet.log(
                    false,
                    &format!("Access point '{name}' was not updated"),
                    Some(&message),
                );
            }
            Err(Stop::Halt(message)) => {
                if checkpoint(fleet, |registry| {
                    halt_updates(registry, &ap, target, &message)
                })
                .await
                {
                    fleet.log(
                        false,
                        &format!(
                            "Access point '{name}' did not return to service on v{target}; the access points after it were not updated"
                        ),
                        Some(&message),
                    );
                }
            }
        }
    }
}

/// On the main router's version or newer, and able to read its configuration.
fn caught_up(version: &str, needs_update: bool, target: &str) -> bool {
    !needs_update && crate::system::cmp_versions(version, target) != Ordering::Less
}

fn serving(status: &TunnelStatus) -> bool {
    status.tunnel_live && status.dark == Some(false) && !status.needs_sync
}

enum Stop {
    /// Nothing changed on it; the sequence moves on.
    Skip(String),
    /// It may be down; the sequence stops.
    Halt(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Upload {
    NotAttempted,
    MayHaveStarted,
}

async fn update_one<F: Fleet>(
    fleet: &mut F,
    selected: &AccessPoint,
    target: &str,
) -> Result<(), Stop> {
    let name = &selected.name;
    let deadline = Instant::now() + CONTACT_WAIT;
    let (addr, recovering, status) = loop {
        let Some(ap) = fleet
            .registry()
            .into_iter()
            .find(|ap| same_turn(ap, selected))
        else {
            return Err(Stop::Skip(REMOVED.into()));
        };
        let recovering = ap
            .update
            .as_ref()
            .is_some_and(|u| u.state == ApUpdateState::Updating);
        if Instant::now() >= deadline {
            return Err(Stop::Skip("out of contact".into()));
        }
        let addr = ap.mgmt_address.parse::<IpAddr>().ok();
        if let Some(addr) = addr.filter(|_| ap.live || recovering) {
            let status = tokio::time::timeout_at(deadline, fleet.status(addr, name))
                .await
                .ok()
                .and_then(Result::ok);
            if recovering || status.is_some() {
                break (addr, recovering, status);
            }
        }
        tokio::time::sleep_until((Instant::now() + POLL).min(deadline)).await;
    };
    let Some(status) = status else {
        return await_return(fleet, selected, addr, target, Upload::MayHaveStarted).await;
    };
    let at_target = caught_up(&status.version, status.needs_update, target);
    if at_target && (!recovering || serving(&status)) {
        return Ok(());
    }
    let updating = status
        .update
        .as_ref()
        .is_some_and(|u| u.state == ApUpdateState::Updating);
    if at_target || updating {
        return await_return(fleet, selected, addr, target, Upload::MayHaveStarted).await;
    }
    let no_prior_upload = !recovering
        && status
            .update
            .as_ref()
            .is_none_or(|update| update.state == ApUpdateState::Failed);
    let state = if recovering {
        ApUpdateState::Updating
    } else {
        ApUpdateState::Queued
    };
    report_stage(
        fleet,
        selected,
        staged(target, state, ApUpdateStage::Downloading),
    )
    .await;
    let image = match fleet.image(&status.platform, target, &status.version).await {
        Ok(image) => image,
        Err(message) if recovering => {
            fleet.log(
                false,
                &format!("Could not prepare a replacement image for access point '{name}'"),
                Some(&message),
            );
            return await_return(fleet, selected, addr, target, Upload::MayHaveStarted).await;
        }
        Err(message) => return Err(Stop::Skip(message)),
    };
    let dispatch = checkpoint(fleet, |registry| {
        set_update(
            registry,
            selected,
            staged(target, ApUpdateState::Updating, ApUpdateStage::Sending),
        )
    })
    .await;
    if !dispatch {
        return Err(Stop::Skip(REMOVED.into()));
    }
    let (upload, error) = match fleet.order(addr, target, &image).await {
        Ok(()) => (
            Upload::MayHaveStarted,
            fleet.send_image(addr, &image).await.err(),
        ),
        Err(e) if no_prior_upload => (Upload::NotAttempted, Some(e)),
        Err(e) => (Upload::MayHaveStarted, Some(e)),
    };
    if let Some(e) = error {
        fleet.log(
            false,
            &format!("Access point '{name}' image delivery is unconfirmed"),
            Some(&format!("{:#}", e.source)),
        );
    }
    await_return(fleet, selected, addr, target, upload).await
}

fn staged(target: &str, state: ApUpdateState, stage: ApUpdateStage) -> Option<ApUpdate> {
    Some(ApUpdate {
        target: target.to_string(),
        state,
        message: None,
        stage: Some(stage),
    })
}

async fn report_stage<F: Fleet>(fleet: &F, ap: &AccessPoint, update: Option<ApUpdate>) {
    if let Err(e) = fleet
        .edit_updates(|registry| set_update(registry, ap, update))
        .await
    {
        tracing::warn!("fleet update: progress not saved: {e}");
    }
}

/// Queued does not settle a potentially in-flight upload.
async fn await_return<F: Fleet>(
    fleet: &F,
    ap: &AccessPoint,
    addr: IpAddr,
    target: &str,
    upload: Upload,
) -> Result<(), Stop> {
    let deadline = Instant::now() + RETURN_WAIT;
    let mut shown = None;
    loop {
        tokio::time::sleep(POLL).await;
        if !fleet
            .registry()
            .iter()
            .any(|current| same_turn(current, ap))
        {
            return Err(Stop::Skip(REMOVED.into()));
        }
        let stage = match fleet.status(addr, &ap.name).await {
            Ok(status) if caught_up(&status.version, status.needs_update, target) => {
                if serving(&status) {
                    return Ok(());
                }
                ApUpdateStage::Restarting
            }
            Ok(status) => match status.update {
                None
                | Some(ApUpdate {
                    state: ApUpdateState::Queued,
                    ..
                }) if upload == Upload::NotAttempted => {
                    return Err(Stop::Skip(NOT_RECEIVED.into()));
                }
                Some(update) => match update.state {
                    ApUpdateState::Queued => ApUpdateStage::Sending,
                    ApUpdateState::Updating => ApUpdateStage::Installing,
                    ApUpdateState::Failed => {
                        return Err(Stop::Skip(
                            update.message.unwrap_or_else(|| "the update failed".into()),
                        ));
                    }
                },
                None if status.needs_update => {
                    return Err(Stop::Halt(format!(
                        "restarted on v{} and still cannot read the main router's configuration",
                        status.version
                    )));
                }
                None => {
                    return Err(Stop::Halt(format!(
                        "restarted on v{} instead of v{target}",
                        status.version
                    )));
                }
            },
            Err(_) => ApUpdateStage::Restarting,
        };
        if Instant::now() >= deadline {
            return Err(Stop::Halt(format!(
                "did not return to service on v{target}"
            )));
        }
        if shown != Some(stage) {
            shown = Some(stage);
            report_stage(fleet, ap, staged(target, ApUpdateState::Updating, stage)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

    use super::*;

    fn ap(name: &str, version: &str) -> AccessPoint {
        AccessPoint {
            name: name.into(),
            version: version.into(),
            ..Default::default()
        }
    }

    #[test]
    fn behind_means_older_or_unable_to_read() {
        assert!(behind(&ap("a", "1.3.0"), "1.3.1"));
        assert!(!behind(&ap("a", "1.3.1"), "1.3.1"));
        assert!(!behind(&ap("a", "1.4.0"), "1.3.1"));
        assert!(!behind(&ap("a", ""), "1.3.1"));
        let mut s = ap("a", "1.3.1");
        s.needs_update = true;
        assert!(behind(&s, "1.3.1"));
    }

    #[test]
    fn caught_up_needs_the_version_and_a_readable_configuration() {
        assert!(caught_up("1.3.1", false, "1.3.1"));
        assert!(caught_up("1.4.0", false, "1.3.1"));
        assert!(!caught_up("1.3.0", false, "1.3.1"));
        assert!(!caught_up("1.3.1", true, "1.3.1"));
    }

    #[test]
    fn all_queues_only_those_behind_and_not_already_pending() {
        let mut reg = vec![ap("a", "1.3.0"), ap("b", "1.3.1"), ap("c", "1.2.0")];
        reg[2].update = Some(ApUpdate {
            target: "1.3.1".into(),
            state: ApUpdateState::Updating,
            message: None,
            stage: None,
        });
        let q = mark_queued(&mut reg, &[], "1.3.1").unwrap();
        assert_eq!(q, vec!["a"]);
        assert_eq!(reg[0].update.as_ref().unwrap().state, ApUpdateState::Queued);
        assert!(reg[1].update.is_none());
        assert_eq!(
            reg[2].update.as_ref().unwrap().state,
            ApUpdateState::Updating
        );
        // A failed one is queued again.
        reg[2].update.as_mut().unwrap().state = ApUpdateState::Failed;
        assert_eq!(mark_queued(&mut reg, &[], "1.3.1").unwrap(), vec!["c"]);
    }

    #[test]
    fn an_old_turn_cannot_mutate_the_replacements_update() {
        let selected = AccessPoint {
            public_key: "old".into(),
            update: staged(TO, ApUpdateState::Updating, ApUpdateStage::Sending),
            ..ap("a", FROM)
        };
        let mut registry = [AccessPoint {
            public_key: "new".into(),
            update: queued(TO),
            ..ap("a", FROM)
        }];
        assert!(!set_update(&mut registry, &selected, None));
        assert!(!halt_updates(
            &mut registry,
            &selected,
            TO,
            "did not return"
        ));
        assert_eq!(registry[0].update, queued(TO));
    }

    #[test]
    fn a_named_access_point_must_exist_and_be_behind() {
        let mut reg = vec![ap("a", "1.3.0"), ap("b", "1.3.1")];
        assert!(mark_queued(&mut reg, &["x".into()], "1.3.1").is_err());
        assert!(mark_queued(&mut reg, &["b".into()], "1.3.1").is_err());
        assert!(reg.iter().all(|s| s.update.is_none()));
        assert_eq!(
            mark_queued(&mut reg, &["a".into()], "1.3.1").unwrap(),
            vec!["a"]
        );
    }

    /// How a simulated access point behaves once ordered to update.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Script {
        Good,
        FailsBeforeReboot,
        RejectsImage,
        ResponseLost,
        DelayedUpload,
        WaitingForImage,
        OrderLost,
        OrderReplyLost,
        ComesBackOld,
        ComesBackUnreadable,
        NeverServes,
        NeverReturns,
        OutOfContact,
        /// Unpaired once its image is sent.
        Unpaired,
        /// Unreachable for [`BLIP`] once the main router has settled.
        TunnelBlip,
        /// Live by handshake, its status never readable.
        Unreadable,
        LateStatus,
    }

    /// Writing the image before the reboot, then the reboot itself.
    const FLASH: Duration = Duration::from_secs(10);
    const REBOOT: Duration = Duration::from_secs(60);
    const DARK_AFTER_BOOT: Duration = Duration::from_secs(30);
    const BLIP: Duration = Duration::from_secs(30);

    struct SimAp {
        name: String,
        addr: IpAddr,
        platform: String,
        script: Script,
    }

    struct Sim {
        registry: Mutex<Vec<AccessPoint>>,
        aps: Vec<SimAp>,
        orders: Mutex<Vec<String>>,
        delivered: Mutex<Vec<(String, Instant)>>,
        returned: Mutex<BTreeMap<String, Instant>>,
        broken_platforms: Vec<String>,
        log: Mutex<Vec<(bool, String, Option<String>)>>,
        booted: Instant,
        /// Each stage shown, in order, by name.
        stages: Mutex<Vec<(String, ApUpdateStage)>>,
        failure_commits: Mutex<Vec<Vec<String>>>,
        fail_next_send_commit: AtomicBool,
    }

    const FROM: &str = "1.3.0";
    const TO: &str = "1.3.1";

    impl Sim {
        fn new(aps: &[(&str, &str, Script)]) -> Self {
            let mut registry = Vec::new();
            let mut sims = Vec::new();
            for (i, (name, platform, script)) in aps.iter().enumerate() {
                let addr: IpAddr = format!("10.42.{}.2", i + 1).parse().unwrap();
                registry.push(AccessPoint {
                    name: name.to_string(),
                    mgmt_address: addr.to_string(),
                    version: FROM.into(),
                    live: *script != Script::OutOfContact,
                    ..Default::default()
                });
                sims.push(SimAp {
                    name: name.to_string(),
                    addr,
                    platform: platform.to_string(),
                    script: *script,
                });
            }
            mark_queued(&mut registry, &[], TO).unwrap();
            Sim {
                registry: Mutex::new(registry),
                aps: sims,
                orders: Mutex::new(Vec::new()),
                delivered: Mutex::new(Vec::new()),
                returned: Mutex::new(BTreeMap::new()),
                broken_platforms: Vec::new(),
                log: Mutex::new(Vec::new()),
                booted: Instant::now(),
                stages: Mutex::new(Vec::new()),
                failure_commits: Mutex::new(Vec::new()),
                fail_next_send_commit: AtomicBool::new(false),
            }
        }

        fn ap(&self, addr: IpAddr) -> &SimAp {
            self.aps.iter().find(|a| a.addr == addr).unwrap()
        }

        fn cut_off(&self, ap: &SimAp) -> bool {
            match ap.script {
                Script::Unreadable => true,
                Script::TunnelBlip => Instant::now() < self.booted + SETTLE + BLIP,
                _ => false,
            }
        }

        fn delivered_at(&self, name: &str) -> Option<Instant> {
            self.delivered
                .lock()
                .unwrap()
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, t)| *t)
        }

        fn update_of(&self, name: &str) -> Option<ApUpdate> {
            self.registry
                .lock()
                .unwrap()
                .iter()
                .find(|s| s.name == name)
                .unwrap()
                .update
                .clone()
        }

        fn failure(&self, name: &str) -> Option<String> {
            self.update_of(name)
                .filter(|u| u.state == ApUpdateState::Failed)
                .and_then(|u| u.message)
        }

        fn delivered_names(&self) -> Vec<String> {
            self.delivered
                .lock()
                .unwrap()
                .iter()
                .map(|(n, _)| n.clone())
                .collect()
        }

        /// Each image went out only once the one before it was back.
        fn assert_one_at_a_time(&self) {
            let delivered = self.delivered.lock().unwrap();
            let returned = self.returned.lock().unwrap();
            for pair in delivered.windows(2) {
                if let Some(back) = returned.get(&pair[0].0) {
                    assert!(
                        pair[1].1 >= *back,
                        "{} started before {} was back",
                        pair[1].0,
                        pair[0].0
                    );
                }
            }
        }
    }

    fn unreachable() -> Error {
        Error::new(eyre!("no route to host"), ErrorKind::Network)
    }

    impl Fleet for Sim {
        type Image = String;

        fn registry(&self) -> Vec<AccessPoint> {
            self.registry.lock().unwrap().clone()
        }

        async fn edit_updates(
            &self,
            edit: impl FnOnce(&mut [AccessPoint]) -> bool,
        ) -> Result<bool, Error> {
            let mut registry = self.registry.lock().unwrap();
            let mut next = registry.clone();
            if !edit(&mut next) {
                return Ok(false);
            }
            if next
                .iter()
                .any(|ap| ap.update.as_ref().and_then(|u| u.stage) == Some(ApUpdateStage::Sending))
                && self
                    .fail_next_send_commit
                    .swap(false, AtomicOrdering::SeqCst)
            {
                return Err(Error::new(
                    eyre!("registry not saved"),
                    ErrorKind::Filesystem,
                ));
            }
            let mut failures = Vec::new();
            for (ap, old) in next.iter().zip(registry.iter()) {
                if ap.update == old.update {
                    continue;
                }
                if let Some(update) = &ap.update {
                    if let Some(stage) = update.stage {
                        self.stages.lock().unwrap().push((ap.name.clone(), stage));
                    }
                    if update.state == ApUpdateState::Failed {
                        failures.push(ap.name.clone());
                    }
                }
            }
            if !failures.is_empty() {
                self.failure_commits.lock().unwrap().push(failures);
            }
            *registry = next;
            Ok(true)
        }

        async fn settle(&self) {
            tokio::time::sleep_until(self.booted + SETTLE).await;
        }

        async fn status(&self, addr: IpAddr, _name: &str) -> Result<TunnelStatus, Error> {
            let ap = self.ap(addr);
            if self.cut_off(ap) {
                return Err(unreachable());
            }
            if ap.script == Script::LateStatus {
                if Instant::now() < self.booted + SETTLE + CONTACT_WAIT - POLL {
                    return Err(unreachable());
                }
                tokio::time::sleep(POLL * 2).await;
            }
            let mut status = TunnelStatus {
                version: FROM.into(),
                platform: ap.platform.clone(),
                ..Default::default()
            };
            if ap.script == Script::RejectsImage {
                status.update = failed(TO, "refused the image".into());
                return Ok(status);
            }
            let Some(at) = self.delivered_at(&ap.name) else {
                if ap.script == Script::WaitingForImage
                    || self.orders.lock().unwrap().contains(&ap.name)
                {
                    status.update = queued(TO);
                }
                return Ok(status);
            };
            let Some(elapsed) = Instant::now().checked_duration_since(at) else {
                status.update = queued(TO);
                return Ok(status);
            };
            let updating = Some(ApUpdate {
                target: TO.into(),
                state: ApUpdateState::Updating,
                message: None,
                stage: None,
            });
            if ap.script == Script::FailsBeforeReboot {
                status.update = if elapsed < FLASH {
                    updating
                } else {
                    failed(TO, "sysupgrade: image check failed".into())
                };
                return Ok(status);
            }
            if elapsed < FLASH {
                status.update = updating;
                return Ok(status);
            }
            if elapsed < FLASH + REBOOT
                || matches!(ap.script, Script::NeverReturns | Script::Unpaired)
            {
                return Err(unreachable());
            }
            match ap.script {
                Script::ComesBackOld => {}
                Script::ComesBackUnreadable => {
                    status.version = TO.into();
                    status.needs_update = true;
                }
                _ => status.version = TO.into(),
            }
            status.tunnel_live = true;
            let dark = elapsed < FLASH + REBOOT + DARK_AFTER_BOOT
                || matches!(ap.script, Script::NeverServes);
            status.dark = Some(dark);
            if !dark {
                self.returned
                    .lock()
                    .unwrap()
                    .entry(ap.name.clone())
                    .or_insert_with(Instant::now);
            }
            Ok(status)
        }

        async fn image(
            &mut self,
            platform: &str,
            _target: &str,
            from: &str,
        ) -> Result<String, String> {
            assert_eq!(from, FROM, "registry lookup must use the reported version");
            if self.broken_platforms.iter().any(|p| p == platform) {
                return Err(format!("fetching the image for {platform}: 404 Not Found"));
            }
            Ok(platform.to_string())
        }

        async fn order(&self, addr: IpAddr, target: &str, _image: &String) -> Result<(), Error> {
            assert_eq!(target, TO);
            let ap = self.ap(addr);
            assert!(self
                .update_of(&ap.name)
                .is_some_and(|u| u.state == ApUpdateState::Updating));
            if ap.script == Script::OrderLost || self.cut_off(ap) {
                return Err(unreachable());
            }
            self.orders.lock().unwrap().push(ap.name.clone());
            if ap.script == Script::OrderReplyLost {
                return Err(unreachable());
            }
            Ok(())
        }

        async fn send_image(&self, addr: IpAddr, image: &String) -> Result<(), Error> {
            let ap = self.ap(addr);
            assert_eq!(*image, ap.platform, "wrong board's image");
            assert_ne!(ap.script, Script::OrderReplyLost, "no order response");
            if ap.script == Script::RejectsImage {
                return Err(Error::new(
                    eyre!("{addr} refused the image: 400 Bad Request: the image does not match its commitment"),
                    ErrorKind::Network,
                ));
            }
            let mut arrives_at = Instant::now();
            if ap.script == Script::DelayedUpload {
                arrives_at += POLL * 2;
            }
            self.delivered
                .lock()
                .unwrap()
                .push((ap.name.clone(), arrives_at));
            if ap.script == Script::Unpaired {
                let name = ap.name.clone();
                self.registry.lock().unwrap().retain(|s| s.name != name);
            }
            if matches!(ap.script, Script::ResponseLost | Script::DelayedUpload) {
                return Err(unreachable());
            }
            Ok(())
        }

        fn log(&self, success: bool, summary: &str, detail: Option<&str>) {
            self.log
                .lock()
                .unwrap()
                .push((success, summary.into(), detail.map(Into::into)));
        }

        fn finish(&self) -> bool {
            next_pending(&self.registry()).is_none()
        }
    }

    const K1: &str = "spacemit,k1-x";
    const X86: &str = "x86-64";

    async fn simulate(sim: &mut Sim) -> Duration {
        let start = Instant::now();
        sequence(sim, TO).await;
        Instant::now() - start
    }

    #[tokio::test(start_paused = true)]
    async fn five_access_points_update_one_at_a_time() {
        use Script::*;
        let mut sim = Sim::new(&[
            ("a", K1, Good),
            ("b", K1, Good),
            ("c", X86, Good),
            ("d", K1, Good),
            ("e", X86, Good),
        ]);
        let took = simulate(&mut sim).await;
        assert_eq!(sim.delivered_names(), ["a", "b", "c", "d", "e"]);
        sim.assert_one_at_a_time();
        for name in ["a", "b", "c", "d", "e"] {
            assert_eq!(sim.update_of(name), None, "{name}");
        }
        let log = sim.log.lock().unwrap();
        assert_eq!(log.len(), 5);
        assert!(log
            .iter()
            .all(|(ok, summary, _)| *ok && summary.ends_with("runs v1.3.1")));
        assert!(took >= 5 * (FLASH + REBOOT + DARK_AFTER_BOOT));
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_sending_checkpoint_delays_delivery_until_it_is_saved() {
        let mut sim = Sim::new(&[("a", K1, Script::Good)]);
        sim.fail_next_send_commit
            .store(true, AtomicOrdering::SeqCst);
        simulate(&mut sim).await;
        assert!(sim.delivered_at("a").unwrap() >= sim.booted + SETTLE + POLL);
        assert_eq!(sim.delivered_names(), ["a"]);
        assert_eq!(sim.update_of("a"), None);
    }

    #[tokio::test(start_paused = true)]
    async fn an_update_shows_each_stage_in_order() {
        let mut sim = Sim::new(&[("a", K1, Script::Good)]);
        simulate(&mut sim).await;
        use ApUpdateStage::*;
        let stages: Vec<ApUpdateStage> = sim.stages.lock().unwrap().iter().map(|s| s.1).collect();
        assert_eq!(stages, [Downloading, Sending, Installing, Restarting]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failure_that_leaves_the_access_point_unchanged_skips_it() {
        use Script::*;
        let mut sim = Sim::new(&[
            ("a", K1, Good),
            ("b", K1, FailsBeforeReboot),
            ("c", K1, OutOfContact),
            ("d", K1, RejectsImage),
            ("e", K1, Good),
        ]);
        let took = simulate(&mut sim).await;
        assert_eq!(sim.update_of("a"), None);
        assert_eq!(
            sim.failure("b").as_deref(),
            Some("sysupgrade: image check failed")
        );
        assert_eq!(sim.failure("c").as_deref(), Some("out of contact"));
        assert!(sim.failure("d").unwrap().contains("refused the image"));
        assert_eq!(sim.update_of("e"), None);
        assert_eq!(sim.delivered_names(), ["a", "b", "e"]);
        sim.assert_one_at_a_time();
        assert!(took >= CONTACT_WAIT);
    }

    #[tokio::test(start_paused = true)]
    async fn one_back_on_the_old_version_stops_the_rest() {
        use Script::*;
        let mut sim = Sim::new(&[
            ("a", K1, Good),
            ("b", K1, ComesBackOld),
            ("c", K1, Good),
            ("d", K1, Good),
        ]);
        simulate(&mut sim).await;
        assert_eq!(sim.update_of("a"), None);
        assert_eq!(
            sim.failure("b").as_deref(),
            Some("restarted on v1.3.0 instead of v1.3.1")
        );
        for name in ["c", "d"] {
            assert_eq!(
                sim.failure(name).as_deref(),
                Some("not started: 'b' did not come back")
            );
        }
        assert_eq!(sim.delivered_names(), ["a", "b"]);
    }

    #[tokio::test(start_paused = true)]
    async fn one_back_unable_to_read_the_configuration_stops_the_rest() {
        use Script::*;
        let mut sim = Sim::new(&[("a", K1, ComesBackUnreadable), ("b", K1, Good)]);
        simulate(&mut sim).await;
        assert!(sim
            .failure("a")
            .unwrap()
            .contains("still cannot read the main router's configuration"));
        assert_eq!(
            sim.failure("b").as_deref(),
            Some("not started: 'a' did not come back")
        );
        assert_eq!(sim.delivered_names(), ["a"]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_access_point_still_dark_on_the_target_version_stops_the_queue_atomically() {
        let mut sim = Sim::new(&[("a", K1, Script::NeverServes), ("b", K1, Script::Good)]);
        simulate(&mut sim).await;
        assert_eq!(sim.delivered_names(), ["a"]);
        assert_eq!(
            sim.failure_commits.lock().unwrap().as_slice(),
            &[vec!["a".to_owned(), "b".to_owned()]]
        );
        assert_eq!(
            sim.failure("a").as_deref(),
            Some("did not return to service on v1.3.1")
        );
        assert_eq!(
            sim.failure("b").as_deref(),
            Some("not started: 'a' did not come back")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn one_that_never_returns_stops_the_rest_after_the_wait() {
        use Script::*;
        let mut sim = Sim::new(&[("a", K1, NeverReturns), ("b", K1, Good)]);
        let took = simulate(&mut sim).await;
        assert_eq!(
            sim.failure("a").as_deref(),
            Some("did not return to service on v1.3.1")
        );
        assert_eq!(
            sim.failure("b").as_deref(),
            Some("not started: 'a' did not come back")
        );
        assert_eq!(sim.delivered_names(), ["a"]);
        assert!(took >= RETURN_WAIT);
        let log = sim.log.lock().unwrap();
        assert!(log[0]
            .1
            .contains("the access points after it were not updated"));
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_sent_until_the_main_router_has_settled() {
        let mut sim = Sim::new(&[("a", K1, Script::Good)]);
        simulate(&mut sim).await;
        assert!(sim.delivered_at("a").unwrap() >= sim.booted + SETTLE);
    }

    #[tokio::test(start_paused = true)]
    async fn one_a_restart_left_updating_returns_before_the_next_starts() {
        use Script::*;
        let mut sim = Sim::new(&[("a", K1, Good), ("b", K1, Good)]);
        sim.delivered
            .lock()
            .unwrap()
            .push(("a".into(), Instant::now()));
        sim.registry.lock().unwrap()[0].update = Some(ApUpdate {
            target: TO.into(),
            state: ApUpdateState::Updating,
            message: None,
            stage: None,
        });
        simulate(&mut sim).await;
        assert_eq!(sim.delivered_names(), ["a", "b"]);
        assert_eq!(sim.update_of("a"), None);
        assert_eq!(sim.update_of("b"), None);
    }

    #[tokio::test(start_paused = true)]
    async fn resuming_sends_the_image_after_an_order_without_delivery() {
        let mut sim = Sim::new(&[("a", K1, Script::WaitingForImage), ("b", K1, Script::Good)]);
        sim.registry.lock().unwrap()[0].update =
            staged(TO, ApUpdateState::Updating, ApUpdateStage::Sending);
        simulate(&mut sim).await;
        assert_eq!(sim.delivered_names(), ["a", "b"]);
        assert!(sim.returned.lock().unwrap().contains_key("a"));
        sim.assert_one_at_a_time();
    }

    #[tokio::test(start_paused = true)]
    async fn resuming_the_queue_does_not_treat_a_new_version_as_serving() {
        let mut sim = Sim::new(&[("a", K1, Script::Good), ("b", K1, Script::Good)]);
        let ready_to_resume = sim.booted + SETTLE;
        sim.delivered
            .lock()
            .unwrap()
            .push(("a".into(), ready_to_resume - FLASH - REBOOT));
        {
            let mut registry = sim.registry.lock().unwrap();
            registry[0].version = TO.into();
            registry[0].dark = Some(true);
            registry[0].update = staged(TO, ApUpdateState::Updating, ApUpdateStage::Restarting);
        }
        simulate(&mut sim).await;
        assert_eq!(sim.delivered_names(), ["a", "b"]);
        assert!(sim.delivered_at("b").unwrap() >= ready_to_resume + DARK_AFTER_BOOT);
        sim.assert_one_at_a_time();
    }

    #[tokio::test(start_paused = true)]
    async fn a_lost_delivery_response_waits_for_the_access_point_to_return() {
        let mut sim = Sim::new(&[("a", K1, Script::ResponseLost), ("b", K1, Script::Good)]);
        simulate(&mut sim).await;
        assert_eq!(sim.delivered_names(), ["a", "b"]);
        sim.assert_one_at_a_time();
        assert_eq!(sim.update_of("a"), None);
        assert_eq!(sim.update_of("b"), None);
    }

    #[tokio::test(start_paused = true)]
    async fn an_order_whose_image_never_arrived_is_skipped_without_waiting() {
        let mut sim = Sim::new(&[("a", K1, Script::OrderReplyLost), ("b", K1, Script::Good)]);
        let took = simulate(&mut sim).await;
        assert_eq!(sim.delivered_names(), ["b"]);
        assert_eq!(sim.failure("a").as_deref(), Some(NOT_RECEIVED));
        assert_eq!(sim.update_of("b"), None);
        assert!(took < RETURN_WAIT);
    }

    #[tokio::test(start_paused = true)]
    async fn an_order_that_never_arrived_skips_without_halting() {
        let mut sim = Sim::new(&[("a", K1, Script::OrderLost), ("b", K1, Script::Good)]);
        let took = simulate(&mut sim).await;
        assert_eq!(sim.delivered_names(), ["b"]);
        assert_eq!(sim.failure("a").as_deref(), Some(NOT_RECEIVED));
        assert_eq!(sim.update_of("b"), None);
        assert!(took < RETURN_WAIT);
    }

    #[tokio::test(start_paused = true)]
    async fn a_status_lost_at_the_start_of_a_turn_waits_for_contact() {
        let mut sim = Sim::new(&[("a", K1, Script::TunnelBlip), ("b", K1, Script::Good)]);
        simulate(&mut sim).await;
        assert_eq!(sim.delivered_names(), ["a", "b"]);
        assert!(sim.delivered_at("a").unwrap() >= sim.booted + SETTLE + BLIP);
        assert_eq!(sim.update_of("a"), None);
        assert_eq!(sim.update_of("b"), None);
        assert!(sim.log.lock().unwrap().iter().all(|(ok, _, _)| *ok));
        sim.assert_one_at_a_time();
    }

    #[tokio::test(start_paused = true)]
    async fn one_whose_status_stays_unreadable_is_skipped_before_anything_is_sent() {
        let mut sim = Sim::new(&[("a", K1, Script::Unreadable), ("b", K1, Script::Good)]);
        let took = simulate(&mut sim).await;
        assert_eq!(sim.failure("a").as_deref(), Some("out of contact"));
        assert!(!sim
            .stages
            .lock()
            .unwrap()
            .iter()
            .any(|(name, _)| name == "a"));
        assert_eq!(sim.delivered_names(), ["b"]);
        assert_eq!(sim.update_of("b"), None);
        assert!(took >= CONTACT_WAIT);
        assert!(took < CONTACT_WAIT + RETURN_WAIT);
    }

    #[tokio::test(start_paused = true)]
    async fn a_status_reply_after_the_contact_deadline_does_not_start_the_turn() {
        let mut sim = Sim::new(&[("a", K1, Script::LateStatus), ("b", K1, Script::Good)]);
        simulate(&mut sim).await;
        assert_eq!(sim.failure("a").as_deref(), Some("out of contact"));
        assert_eq!(sim.delivered_names(), ["b"]);
    }

    #[tokio::test(start_paused = true)]
    async fn preflight_status_overrides_the_registry_version() {
        for cached_version in ["1.2.0", TO] {
            let mut sim = Sim::new(&[("a", K1, Script::Good)]);
            sim.registry.lock().unwrap()[0].version = cached_version.into();
            simulate(&mut sim).await;
            assert_eq!(sim.delivered_names(), ["a"]);
            assert_eq!(sim.update_of("a"), None);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_recovering_access_point_with_unreadable_status_holds_the_turn() {
        let mut sim = Sim::new(&[("a", K1, Script::Unreadable), ("b", K1, Script::Good)]);
        sim.registry.lock().unwrap()[0].update =
            staged(TO, ApUpdateState::Updating, ApUpdateStage::Sending);
        simulate(&mut sim).await;
        assert!(sim.delivered_names().is_empty());
        assert_eq!(
            sim.failure("b").as_deref(),
            Some("not started: 'a' did not come back")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_queued_observation_does_not_release_an_uncertain_upload() {
        let mut sim = Sim::new(&[("a", K1, Script::DelayedUpload), ("b", K1, Script::Good)]);
        simulate(&mut sim).await;
        assert_eq!(sim.delivered_names(), ["a", "b"]);
        assert!(sim.returned.lock().unwrap().contains_key("a"));
        sim.assert_one_at_a_time();
        assert_eq!(sim.update_of("a"), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_replacement_order_does_not_release_a_recovering_turn() {
        let mut sim = Sim::new(&[("a", K1, Script::OrderReplyLost), ("b", K1, Script::Good)]);
        sim.registry.lock().unwrap()[0].update =
            staged(TO, ApUpdateState::Updating, ApUpdateStage::Sending);
        simulate(&mut sim).await;
        assert!(sim.delivered_names().is_empty());
        assert_eq!(
            sim.failure("b").as_deref(),
            Some("not started: 'a' did not come back")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_refetch_does_not_release_an_interrupted_upload() {
        let mut sim = Sim::new(&[("a", X86, Script::DelayedUpload), ("b", K1, Script::Good)]);
        sim.broken_platforms.push(X86.into());
        sim.registry.lock().unwrap()[0].update =
            staged(TO, ApUpdateState::Updating, ApUpdateStage::Sending);
        sim.delivered
            .lock()
            .unwrap()
            .push(("a".into(), sim.booted + SETTLE + POLL * 2));
        simulate(&mut sim).await;
        assert_eq!(sim.delivered_names(), ["a", "b"]);
        assert_eq!(sim.update_of("a"), None);
        assert!(sim.returned.lock().unwrap().contains_key("a"));
        sim.assert_one_at_a_time();
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_refetch_does_not_skip_a_return_on_old_firmware() {
        let mut sim = Sim::new(&[("a", X86, Script::ComesBackOld), ("b", K1, Script::Good)]);
        sim.broken_platforms.push(X86.into());
        sim.registry.lock().unwrap()[0].update =
            staged(TO, ApUpdateState::Updating, ApUpdateStage::Sending);
        sim.delivered
            .lock()
            .unwrap()
            .push(("a".into(), sim.booted + SETTLE - FLASH - REBOOT));
        simulate(&mut sim).await;
        assert_eq!(sim.delivered_names(), ["a"]);
        assert_eq!(
            sim.failure("a").as_deref(),
            Some("restarted on v1.3.0 instead of v1.3.1")
        );
        assert_eq!(
            sim.failure("b").as_deref(),
            Some("not started: 'a' did not come back")
        );
        assert_eq!(
            sim.failure_commits.lock().unwrap().as_slice(),
            &[vec!["a".to_owned(), "b".to_owned()]]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn one_unpaired_while_updating_is_skipped_and_the_rest_continue() {
        use Script::*;
        let mut sim = Sim::new(&[("a", K1, Unpaired), ("b", K1, Good)]);
        let took = simulate(&mut sim).await;
        assert_eq!(sim.delivered_names(), ["a", "b"]);
        assert!(sim.registry().iter().all(|s| s.name != "a"));
        assert_eq!(sim.update_of("b"), None);
        assert!(took < RETURN_WAIT);
        let log = sim.log.lock().unwrap();
        assert_eq!(log[0].2.as_deref(), Some(REMOVED));
    }

    async fn registry_serving(
        platform: &str,
        target: &str,
    ) -> (
        Images,
        crate::update::Asset,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
        tempfile::TempDir,
        startos::util::future::NonDetachingJoinHandle<()>,
    ) {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use axum::routing::{get, post};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let asset =
            crate::update::tests::asset(vec![format!("{base}/firmware").parse().unwrap()]).await;
        let info = serde_json::to_value(crate::registry::os::OsVersionInfo {
            source_version: "*".parse().unwrap(),
            squashfs: BTreeMap::from([(platform.into(), asset.clone())]),
            ..Default::default()
        })
        .unwrap();
        let target = target.to_string();
        let downloads = std::sync::Arc::new(AtomicUsize::new(0));
        let counted = downloads.clone();
        let router = axum::Router::new()
            .route(
                "/firmware",
                get(move || {
                    counted.fetch_add(1, Ordering::SeqCst);
                    async { crate::update::tests::FIRMWARE }
                }),
            )
            .route(
                "/rpc/v0",
                post(move |axum::Json(request): axum::Json<serde_json::Value>| {
                    let result = if request["params"]["sourceVersion"] == "1.2.0" {
                        serde_json::json!({})
                    } else {
                        serde_json::Value::Object(serde_json::Map::from_iter([(
                            target.clone(),
                            info.clone(),
                        )]))
                    };
                    async move {
                        axum::Json(serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": request["id"],
                            "result": result,
                        }))
                    }
                }),
            );
        let server =
            startos::util::future::NonDetachingJoinHandle::from(tokio::spawn(async move {
                axum::serve(listener, router).await.unwrap();
            }));
        let dir = tempfile::tempdir().unwrap();
        let images = Images {
            registry: base,
            dir: dir.path().join("images"),
            fetched: BTreeMap::new(),
        };
        (images, asset, downloads, dir, server)
    }

    #[tokio::test]
    async fn a_kept_image_that_no_longer_matches_is_fetched_again() {
        use std::sync::atomic::Ordering;

        let (mut images, asset, downloads, _dir, _server) = registry_serving(K1, TO).await;
        let (_, path) = images.get(K1, TO, FROM).await.unwrap();
        images.get(K1, TO, FROM).await.unwrap();
        assert_eq!(downloads.load(Ordering::SeqCst), 1);

        std::fs::write(&path, b"tampered").unwrap();
        let (_, again) = images.get(K1, TO, FROM).await.unwrap();
        assert_eq!(downloads.load(Ordering::SeqCst), 2);
        asset.commitment.verify_file(&again).await.unwrap();
    }

    #[tokio::test]
    async fn cached_bytes_do_not_bypass_source_version_eligibility() {
        use std::sync::atomic::Ordering;

        let (mut images, _, downloads, _dir, _server) = registry_serving(K1, TO).await;
        assert!(images.get(K1, TO, "1.2.0").await.is_err());
        images.get(K1, TO, FROM).await.unwrap();
        assert!(images.get(K1, TO, "1.2.0").await.is_err());
        images.get(K1, TO, FROM).await.unwrap();
        assert_eq!(downloads.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn images_are_kept_per_version() {
        let (mut images, _, _, _dir, _server) = registry_serving(K1, TO).await;
        images.get(K1, TO, FROM).await.unwrap();
        assert!(images.get(K1, "1.3.2", FROM).await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_board_without_an_image_is_skipped_and_the_rest_continue() {
        use Script::*;
        let mut sim = Sim::new(&[("a", X86, Good), ("b", K1, Good), ("c", X86, Good)]);
        sim.broken_platforms = vec![X86.into()];
        simulate(&mut sim).await;
        assert!(sim.failure("a").unwrap().contains("404 Not Found"));
        assert_eq!(sim.update_of("b"), None);
        assert!(sim.failure("c").unwrap().contains("404 Not Found"));
        assert_eq!(sim.delivered_names(), ["b"]);
    }
}
