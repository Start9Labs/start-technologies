use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures_util::StreamExt;
use imbl_value::InternedString;
use rpc_toolkit::{Empty, HandlerArgs, RpcStream};
use serde::{Deserialize, Serialize};
use startos::registry::asset::RegistryAsset;
use startos::rpc_continuations::RevocationSubscription;
use startos::sign::commitment::blake3::Blake3Commitment;
use startos::util::future::NonDetachingJoinHandle;
use startos::util::io::create_file;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::OwnedMutexGuard;
use tokio_util::sync::CancellationToken;

use crate::continuations::{Guid, RpcContinuation, WebSocketPolicy};
use crate::prelude::*;
use crate::progress::{FullProgress, FullProgressTracker, ProgressUnits};
use crate::registry::device_info::DeviceInfo;
use crate::registry::os::{asset_for_platform, OsVersionInfo, SIG_CONTEXT};
use crate::registry::{self};
use crate::ServerContext;

#[cfg(test)]
pub(crate) mod tests;

#[derive(Debug, Deserialize, Serialize, clap::Parser, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
#[group(skip)]
pub struct UpdateSystemParams {
    #[arg(long)]
    pub registry: Option<String>,
    #[arg(long)]
    pub target_version: Option<String>,
    /// On a main router, updates its access points to the same version once it is back.
    #[arg(long)]
    #[serde(default)]
    pub update_access_points: bool,
    #[arg(skip)]
    #[visit(ts(skip))]
    #[serde(rename = "__Auth_signer")]
    pub signer: Option<InternedString>,
}
rpc_toolkit::reflect_ts!(UpdateSystemParams);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSystemRes {
    pub target: Option<String>,
    pub progress: Option<String>,
}
rpc_toolkit::reflect_ts!(UpdateSystemRes);

/// Uses the router's device identity for registry compatibility.
pub async fn fetch_versions(registry_url: &str) -> Result<BTreeMap<String, OsVersionInfo>, Error> {
    fetch_versions_for(registry_url, &DeviceInfo::load()?).await
}

async fn fetch_versions_for(
    registry_url: &str,
    device: &DeviceInfo,
) -> Result<BTreeMap<String, OsVersionInfo>, Error> {
    let device_info_header = device.to_header_value()?;
    let client = reqwest::Client::new();

    let params = serde_json::json!({
        "sourceVersion": device.os.version,
    });

    let result = registry::call_registry_rpc(
        &client,
        registry_url,
        "os.version.get",
        params,
        Some(device_info_header),
    )
    .await?;

    let versions: BTreeMap<String, OsVersionInfo> = serde_json::from_value(result)
        .map_err(|e| Error::other(format!("parsing registry version response: {e}")))?;

    Ok(versions)
}

pub type Asset = RegistryAsset<Blake3Commitment>;

/// The longest a mirror may go without sending.
const DOWNLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Divided across a mirror's addresses.
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

fn firmware_client(idle: Duration) -> Result<reqwest::Client, Error> {
    reqwest::Client::builder()
        .connect_timeout(DOWNLOAD_CONNECT_TIMEOUT)
        .read_timeout(idle)
        .build()
        .map_err(|e| Error::other(format!("building the firmware client: {e}")))
}

/// Held from an update's request until it fails, and from sysupgrade's
/// hand-off until the daemon exits.
pub(crate) static IN_FLIGHT: LazyLock<Arc<tokio::sync::Mutex<()>>> =
    LazyLock::new(Default::default);

/// Written only under [`begin_update`]; sysupgrade flashes it in place.
pub(crate) const IMAGE_PATH: &str = "/tmp/startwrt-update.bin";

/// Refuses while another firmware update on this router may still write or
/// flash its image.
pub(crate) fn begin_update() -> Result<OwnedMutexGuard<()>, Error> {
    crate::begin_exclusive(&IN_FLIGHT, "update")
}

/// Whether [`begin_update`] would refuse.
pub(crate) fn update_in_progress() -> bool {
    IN_FLIGHT.try_lock().is_err()
}

/// The requested version, or else the newest offered, with its signature-checked
/// image for the device's platform. `None` when nothing newer is offered.
async fn select(
    registry: &str,
    target: Option<&str>,
    device: &DeviceInfo,
) -> Result<Option<(String, Asset)>, Error> {
    let platform = &device.os.platform;
    let versions = fetch_versions_for(registry, device).await?;
    let (target_ver, version_info) = match target {
        Some(target) => {
            let info = versions
                .get(target)
                .ok_or_else(|| Error::other(format!("requested version {target} not available")))?;
            (target.to_string(), info)
        }
        None => match versions
            .iter()
            .max_by(|(a, _), (b, _)| crate::system::cmp_versions(a, b))
        {
            Some((ver, info)) => (ver.clone(), info),
            None => return Ok(None),
        },
    };
    let asset = asset_for_platform(version_info, platform)
        .ok_or_else(|| {
            Error::other(format!(
                "no asset for platform '{platform}' in version {target_ver}"
            ))
        })?
        .clone();
    asset.validate_all(SIG_CONTEXT, None)?;
    Ok(Some((target_ver, asset)))
}

/// Selects a signature-checked image offered to this board and source version.
pub(crate) async fn image_asset(
    registry: &str,
    target: &str,
    platform: &str,
    from: &str,
) -> Result<Asset, Error> {
    let device = DeviceInfo::for_router(from, platform);
    let (_, asset) = select(registry, Some(target), &device)
        .await?
        .ok_or_else(|| Error::other(format!("requested version {target} not available")))?;
    Ok(asset)
}

pub(crate) async fn download_image(asset: &Asset, dst: &Path) -> Result<(), Error> {
    download_firmware(&firmware_client(DOWNLOAD_IDLE_TIMEOUT)?, asset, dst, |_| {}).await
}

/// Flashes an image already checked against its commitment. `Ok` once procd
/// has taken it.
pub async fn flash(path: &Path, target: &str, in_flight: OwnedMutexGuard<()>) -> Result<(), Error> {
    crate::activity::log(
        "system",
        "update",
        true,
        &format!("Applying update to v{target}"),
        None,
    );
    sysupgrade(path, target, false, in_flight).await
}

/// Revoking the requesting key ends observation on both transports.
/// Canceling observation does not cancel an accepted update.
/// Refuses while another update is in progress.
pub async fn update_system(
    args: HandlerArgs<ServerContext, UpdateSystemParams, Empty, FullProgress>,
) -> Result<UpdateSystemRes, Error> {
    if !crate::adopt::is_image_install() {
        return Err(Error::other(
            "this router does not run a StartWRT firmware image — update the startwrt \
             package with `apk add` instead",
        ));
    }
    start_image_update(args).await
}

async fn start_image_update(
    HandlerArgs {
        context: ctx,
        params:
            UpdateSystemParams {
                registry,
                target_version,
                update_access_points,
                signer,
            },
        rpc_stream,
        ..
    }: HandlerArgs<ServerContext, UpdateSystemParams, Empty, FullProgress>,
) -> Result<UpdateSystemRes, Error> {
    let in_flight = crate::begin_exclusive(&ctx.system_update, "update")?;
    let none = |rpc_stream: Option<RpcStream<FullProgress>>| {
        if let Some(stream) = rpc_stream {
            let _ = stream.close(Ok::<_, Error>(()));
        }
        Ok(UpdateSystemRes {
            target: None,
            progress: None,
        })
    };
    let registry = registry.unwrap_or_else(|| {
        crate::system::read_registry_url()
            .unwrap_or_else(|| crate::system::DEFAULT_REGISTRY_URL.to_string())
    });

    let Some((target_ver, asset)) =
        select(&registry, target_version.as_deref(), &DeviceInfo::load()?).await?
    else {
        return none(rpc_stream);
    };

    let tracker = FullProgressTracker::new();
    let mut download_phase = tracker.add_phase("Downloading firmware".into(), Some(100));
    // Configure totals and units after starting the phase.
    download_phase.start();
    download_phase.set_units(Some(ProgressUnits::Bytes));
    download_phase.set_total(asset.commitment.size);
    let mut verify_phase = tracker.add_phase("Verifying integrity".into(), Some(10));
    let mut apply_phase = tracker.add_phase("Applying update".into(), Some(1));

    let subscription = startos::auth::continuation_subscription(&ctx, signer).await?;
    let client = firmware_client(DOWNLOAD_IDLE_TIMEOUT)?;
    let target_ver_for_task = target_ver.clone();
    let tracker_for_task = tracker.clone();
    let done = tokio::spawn(async move {
        let tracker = tracker_for_task;
        let target_ver = target_ver_for_task;
        let result = do_update(
            &client,
            asset,
            &target_ver,
            update_access_points,
            in_flight,
            &mut download_phase,
            &mut verify_phase,
            &mut apply_phase,
        )
        .await;

        match &result {
            Ok(()) => {
                tracing::info!("Update to {target_ver} initiated successfully");
                tracker.complete();
            }
            Err(e) => {
                tracing::error!("Update to {target_ver} failed: {e}");
                crate::activity::log(
                    "system",
                    "update",
                    false,
                    &format!("Update to v{target_ver} failed"),
                    Some(&e.to_string()),
                );
                tracker.fail();
            }
        }
        result
    });

    let progress = if let Some(stream) = rpc_stream {
        subscription.forward_stream(
            stream,
            progress_until_done(tracker, done).map(|item| item.map_err(startos::Error::from)),
        );
        None
    } else {
        let guid = Guid::new();
        ctx.continuations
            .add(
                guid.clone(),
                legacy_progress_continuation(subscription, tracker),
            )
            .await;
        Some(guid.to_string())
    };

    Ok(UpdateSystemRes {
        target: Some(target_ver),
        progress,
    })
}

/// Starts an update over the encrypted session and renders its progress stream.
pub async fn cli_update_system(
    HandlerArgs {
        context,
        parent_method,
        method,
        raw_params,
        ..
    }: HandlerArgs<crate::CliContext, UpdateSystemParams>,
) -> Result<(), Error> {
    let method = parent_method
        .into_iter()
        .chain(method)
        .collect::<Vec<_>>()
        .join(".");
    let response = context
        .stream::<startos::progress::FullProgress, ()>(&method, raw_params)
        .await?;
    let result: UpdateSystemRes = imbl_value::from_value(response.initial)
        .map_err(|e| Error::new(e, crate::error::ErrorKind::Deserialization))?;
    match result.target {
        None => {
            response.items.finish().await?;
            println!("No updates available");
        }
        Some(version) => {
            startos::progress::with_cli_progress(
                response.items,
                &format!("Updating to v{version}"),
            )
            .await?;
            println!("Update complete; restart to apply it");
        }
    }
    Ok(())
}

const PROGRESS_INTERVAL: Duration = Duration::from_millis(300);

fn legacy_progress_continuation(
    subscription: RevocationSubscription,
    tracker: FullProgressTracker,
) -> RpcContinuation {
    RpcContinuation::ws_authed(
        subscription,
        WebSocketPolicy::Authenticated,
        move |mut ws| async move {
            let stream = tracker.stream(Some(PROGRESS_INTERVAL));
            tokio::pin!(stream);
            while let Some(progress) = stream.next().await {
                let json = match serde_json::to_string(&progress) {
                    Ok(j) => j,
                    Err(_) => break,
                };
                if ws
                    .send(axum::extract::ws::Message::Text(json.into()))
                    .await
                    .is_err()
                {
                    break;
                }
                if progress.overall.is_complete() {
                    break;
                }
            }
            let _ = ws.send(axum::extract::ws::Message::Close(None)).await;
        },
        Duration::from_secs(600),
    )
}

/// Yields snapshots through the final one, then the update's failure, if any.
fn progress_until_done(
    tracker: FullProgressTracker,
    done: tokio::task::JoinHandle<Result<(), Error>>,
) -> impl futures::Stream<Item = Result<FullProgress, Error>> + Send + 'static {
    tracker.stream(Some(PROGRESS_INTERVAL)).map(Ok).chain(
        futures::stream::once(async move {
            done.await
                .map_err(|e| Error::other(format!("update task failed: {e}")))
                .and_then(std::convert::identity)
        })
        .filter_map(|result| async move { result.err().map(Err) }),
    )
}

// Must match `backend/files/lib/upgrade/keep.d/startwrt`.
const PENDING_UPDATE_MARKER: &str = "/etc/startwrt/pending-update";

/// The marker's line asking the main router to then update its access points.
const ACCESS_POINTS_LINE: &str = "access-points";

fn write_pending_marker(target_ver: &str, access_points: bool) {
    if let Some(dir) = Path::new(PENDING_UPDATE_MARKER).parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let content = if access_points {
        format!("{target_ver}\n{ACCESS_POINTS_LINE}\n")
    } else {
        target_ver.to_string()
    };
    if let Err(e) = std::fs::write(PENDING_UPDATE_MARKER, content) {
        tracing::warn!("failed to write pending-update marker: {e}");
    }
}

/// Forgets the update this boot followed.
pub fn clear_pending_marker() {
    let _ = std::fs::remove_file(PENDING_UPDATE_MARKER);
}

/// Whether this boot follows an update [`check_pending_update_marker`] has
/// yet to confirm.
pub fn update_pending() -> bool {
    Path::new(PENDING_UPDATE_MARKER).exists()
}

/// Whether this boot follows an update whose access points are yet to be
/// queued to follow it.
pub fn access_points_requested() -> bool {
    std::fs::read_to_string(PENDING_UPDATE_MARKER)
        .is_ok_and(|s| requests_access_points(&s, env!("CARGO_PKG_VERSION")))
}

/// Logs a pending update's boot outcome in Activity during daemon startup.
/// A marker asking for the access points stays until
/// [`crate::fleet_update::resume`] has queued them.
pub fn check_pending_update_marker() {
    let Ok(content) = std::fs::read_to_string(PENDING_UPDATE_MARKER) else {
        return;
    };
    let (target, _) = parse_marker(&content);
    let current = env!("CARGO_PKG_VERSION");
    if target == current {
        crate::activity::log(
            "system",
            "update",
            true,
            &format!("Updated to v{current}"),
            None,
        );
    } else {
        crate::activity::log(
            "system",
            "update",
            false,
            &format!("Update to v{target} failed: booted v{current}"),
            Some("version mismatch after reboot"),
        );
    }
    if !requests_access_points(&content, current) {
        clear_pending_marker();
    }
}

/// Whether the marker asks for the access points to follow the version booted.
fn requests_access_points(content: &str, current: &str) -> bool {
    let (target, access_points) = parse_marker(content);
    access_points && target == current
}

/// The target version, and whether the access points follow.
fn parse_marker(content: &str) -> (String, bool) {
    let mut lines = content.lines().map(str::trim);
    let target = lines.next().unwrap_or_default().to_string();
    (target, lines.any(|l| l == ACCESS_POINTS_LINE))
}

async fn download_firmware(
    client: &reqwest::Client,
    asset: &RegistryAsset<Blake3Commitment>,
    path: &Path,
    mut on_progress: impl FnMut(u64),
) -> Result<(), Error> {
    let mut last_error = None;
    for url in &asset.urls {
        let mut response = match client.get(url.clone()).send().await {
            Ok(response) if response.status().is_success() => response,
            Ok(response) => {
                last_error = Some(format!("HTTP {} from {}", response.status(), url));
                continue;
            }
            Err(error) => {
                last_error = Some(format!("request to {} failed: {}", url, error));
                continue;
            }
        };
        let file = create_file(path).await?;
        let mut writer = asset.commitment.verifying_writer(file);
        let mut written = 0;
        while let Some(chunk) = response.chunk().await? {
            writer.write_all(&chunk).await?;
            written += chunk.len() as u64;
            on_progress(written);
        }
        let mut file = writer.verify().await?;
        file.flush().await?;
        file.sync_all().await?;
        return Ok(());
    }
    Err(Error::other(format!(
        "all asset URLs failed; last error: {}",
        last_error.unwrap_or_else(|| "no URLs".to_string())
    )))
}

async fn do_update(
    client: &reqwest::Client,
    asset: Asset,
    target_ver: &str,
    access_points: bool,
    in_flight: OwnedMutexGuard<()>,
    download_phase: &mut crate::progress::PhaseProgressTrackerHandle,
    verify_phase: &mut crate::progress::PhaseProgressTrackerHandle,
    apply_phase: &mut crate::progress::PhaseProgressTrackerHandle,
) -> Result<(), Error> {
    let firmware_path = Path::new(IMAGE_PATH);

    download_firmware(client, &asset, firmware_path, |bytes_written| {
        download_phase.set_done(bytes_written);
    })
    .await?;
    download_phase.complete();

    verify_phase.start();
    asset.commitment.verify_file(firmware_path).await?;
    verify_phase.complete();

    apply_phase.start();
    crate::activity::log(
        "system",
        "update",
        true,
        &format!("Applying update to v{target_ver}"),
        None,
    );
    sysupgrade(firmware_path, target_ver, access_points, in_flight).await?;
    apply_phase.complete();

    Ok(())
}

/// `Ok` once procd has taken the image.
async fn sysupgrade(
    path: &Path,
    target_ver: &str,
    access_points: bool,
    in_flight: OwnedMutexGuard<()>,
) -> Result<(), Error> {
    write_pending_marker(target_ver, access_points);
    let (shutdown, _listener) = stop_signal();
    // `sysupgrade` must survive cancellation of the daemon's update task.
    let mut sysupgrade = Command::new("sysupgrade");
    sysupgrade.arg(path);
    run_sysupgrade(
        sysupgrade,
        Path::new(PENDING_UPDATE_MARKER),
        in_flight,
        &shutdown,
    )
    .await
}

/// Cancelled once the daemon receives SIGTERM or SIGINT, until the listener drops.
fn stop_signal() -> (CancellationToken, Option<NonDetachingJoinHandle<()>>) {
    use tokio::signal::unix::{signal, SignalKind};

    let shutdown = CancellationToken::new();
    let (Ok(mut term), Ok(mut int)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        return (shutdown, None);
    };
    let stop = shutdown.clone();
    let listener = tokio::spawn(async move {
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
        stop.cancel();
    });
    (shutdown, Some(listener.into()))
}

/// sysupgrade's exit when ubusd stops during its `ubus call`.
const UBUS_CONNECTION_FAILED: i32 = 246;
/// The longest a sysupgrade that lost ubusd waits for the daemon's shutdown.
const HANDOFF_GRACE: Duration = Duration::from_secs(2);

/// Treats a zero exit, or losing ubusd during the daemon's shutdown, as procd's hand-off.
/// A hand-off keeps the marker and holds the update lock until the daemon exits.
async fn run_sysupgrade(
    mut sysupgrade: Command,
    marker: &Path,
    in_flight: OwnedMutexGuard<()>,
    shutdown: &CancellationToken,
) -> Result<(), Error> {
    let error = match sysupgrade.status().await {
        Ok(status) => {
            if status.success()
                || (status.code() == Some(UBUS_CONNECTION_FAILED)
                    && tokio::time::timeout(HANDOFF_GRACE, shutdown.cancelled())
                        .await
                        .is_ok())
            {
                std::mem::forget(in_flight);
                return Ok(());
            }
            Error::other(format!(
                "sysupgrade exited with code {}",
                status.code().unwrap_or(-1)
            ))
        }
        Err(e) => Error::other(format!("spawning sysupgrade: {e}")),
    };
    let _ = std::fs::remove_file(marker);
    drop(in_flight);
    Err(error)
}
