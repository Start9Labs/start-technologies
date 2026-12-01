use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use futures_util::StreamExt;
use imbl_value::InternedString;
use rpc_toolkit::{Empty, HandlerArgs, RpcStream};
use serde::{Deserialize, Serialize};
use startos::middleware::auth::session::{SecureSession, SessionContext};
use startos::registry::asset::RegistryAsset;
use startos::rpc_continuations::RevocationSubscription;
use startos::sign::commitment::blake3::Blake3Commitment;
use startos::util::io::create_file;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::continuations::{Guid, RpcContinuation, WebSocketPolicy};
use crate::error::Error;
use crate::progress::{FullProgress, FullProgressTracker, ProgressUnits};
use crate::registry::device_info::DeviceInfo;
use crate::registry::os::{asset_for_platform, OsVersionInfo, SIG_CONTEXT};
use crate::registry::{self};
use crate::ServerContext;

#[cfg(test)]
mod tests;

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

/// Downloads another router's image of a version, checked against its
/// signatures and commitment: what a main router pushes to an access point.
pub async fn fetch_image(
    registry: &str,
    target: &str,
    platform: &str,
    from: &str,
    dst: &Path,
) -> Result<Asset, Error> {
    let device = DeviceInfo::for_router(from, platform);
    let (_, asset) = select(registry, Some(target), &device)
        .await?
        .ok_or_else(|| Error::other(format!("requested version {target} not available")))?;
    download_firmware(&reqwest::Client::new(), &asset, dst, |_| {}).await?;
    Ok(asset)
}

/// Flashes an image already checked against its commitment; returns only if
/// sysupgrade did not reboot.
pub async fn flash(path: &Path, target: &str) -> Result<(), Error> {
    crate::activity::log(
        "system",
        "update",
        true,
        &format!("Applying update to v{target}"),
        None,
    );
    sysupgrade(path, target, false).await
}

/// Revoking the requesting key ends observation on both transports.
/// Canceling observation does not cancel an accepted update.
pub async fn update_system(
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
    let client = reqwest::Client::new();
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
                legacy_progress_continuation(subscription, ctx.secure_session().cloned(), tracker),
            )
            .await;
        Some(guid.to_string())
    };

    Ok(UpdateSystemRes {
        target: Some(target_ver),
        progress,
    })
}

const PROGRESS_INTERVAL: Duration = Duration::from_millis(300);

fn legacy_progress_continuation(
    subscription: RevocationSubscription,
    secure: Option<SecureSession>,
    tracker: FullProgressTracker,
) -> RpcContinuation {
    RpcContinuation::ws_authed(
        subscription,
        WebSocketPolicy::Authenticated,
        secure,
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

// Must match `keep.d/startwrt` in `build/stage-files.sh`.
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

fn clear_pending_marker() {
    let _ = std::fs::remove_file(PENDING_UPDATE_MARKER);
}

/// Whether this boot follows an update [`check_pending_update_marker`] has
/// yet to confirm.
pub fn update_pending() -> bool {
    Path::new(PENDING_UPDATE_MARKER).exists()
}

/// Logs a pending update's boot outcome in Activity during daemon startup.
pub fn check_pending_update_marker() {
    let (target, access_points) = match std::fs::read_to_string(PENDING_UPDATE_MARKER) {
        Ok(s) => parse_marker(&s),
        Err(_) => return,
    };
    let current = env!("CARGO_PKG_VERSION");
    if target == current {
        if access_points {
            crate::fleet_update::after_main_update();
        }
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
    clear_pending_marker();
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
    download_phase: &mut crate::progress::PhaseProgressTrackerHandle,
    verify_phase: &mut crate::progress::PhaseProgressTrackerHandle,
    apply_phase: &mut crate::progress::PhaseProgressTrackerHandle,
) -> Result<(), Error> {
    let firmware_path = Path::new("/tmp/firmware.bin");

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
    sysupgrade(firmware_path, target_ver, access_points).await?;
    apply_phase.complete();

    Ok(())
}

/// Returns only if sysupgrade did not reboot.
async fn sysupgrade(path: &Path, target_ver: &str, access_points: bool) -> Result<(), Error> {
    write_pending_marker(target_ver, access_points);
    // `sysupgrade` must survive cancellation of the daemon's update task.
    let status = Command::new("sysupgrade").arg(path).status().await;
    clear_pending_marker();
    let status = status.map_err(|e| Error::other(format!("spawning sysupgrade: {e}")))?;
    if !status.success() {
        return Err(Error::other(format!(
            "sysupgrade exited with code {}",
            status.code().unwrap_or(-1)
        )));
    }
    Ok(())
}
