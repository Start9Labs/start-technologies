use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use futures_util::StreamExt;
use imbl_value::InternedString;
use rpc_toolkit::{Empty, HandlerArgs, RpcStream};
use serde::{Deserialize, Serialize};
use startos::registry::asset::RegistryAsset;
use startos::rpc_continuations::RevocationSubscription;
use startos::sign::commitment::blake3::Blake3Commitment;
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
    let device_info = DeviceInfo::load()?;
    let device_info_header = device_info.to_header_value()?;
    let client = reqwest::Client::new();

    let current_version = env!("CARGO_PKG_VERSION");
    let params = serde_json::json!({
        "sourceVersion": current_version,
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

/// Revoking the requesting key ends observation on both transports.
/// Canceling observation does not cancel an accepted update.
/// Refuses while another update request is in progress.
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
    let platform = DeviceInfo::load()?.os.platform;
    let registry = registry.unwrap_or_else(|| {
        crate::system::read_registry_url()
            .unwrap_or_else(|| crate::system::DEFAULT_REGISTRY_URL.to_string())
    });

    let versions = fetch_versions(&registry).await?;

    if versions.is_empty() {
        return none(rpc_stream);
    }

    let (target_ver, version_info) = if let Some(ref target) = target_version {
        let info = versions
            .get(target)
            .ok_or_else(|| Error::other(format!("requested version {target} not available")))?;
        (target.clone(), info)
    } else {
        let Some((ver, info)) = versions
            .iter()
            .max_by(|(a, _), (b, _)| crate::system::cmp_versions(a, b))
        else {
            return none(rpc_stream);
        };
        (ver.clone(), info)
    };

    let asset = asset_for_platform(version_info, &platform)
        .ok_or_else(|| {
            Error::other(format!(
                "no asset for platform '{platform}' in version {target_ver}"
            ))
        })?
        .clone();

    asset.validate_all(SIG_CONTEXT, None)?;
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
    let shutdown = ctx.shutdown.clone();
    let done = tokio::spawn(async move {
        let tracker = tracker_for_task;
        let target_ver = target_ver_for_task;
        let result = do_update(
            &client,
            asset,
            &target_ver,
            in_flight,
            &shutdown,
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
            println!("Firmware update started. Wait for the router to restart.");
        }
    }
    Ok(())
}

const PROGRESS_INTERVAL: Duration = Duration::from_millis(300);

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

fn write_pending_marker(target_ver: &str) {
    if let Some(dir) = Path::new(PENDING_UPDATE_MARKER).parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(PENDING_UPDATE_MARKER, target_ver) {
        tracing::warn!("failed to write pending-update marker: {e}");
    }
}

fn clear_pending_marker(marker: &Path) {
    let _ = std::fs::remove_file(marker);
}

/// Whether this boot follows an update [`check_pending_update_marker`] has
/// yet to confirm.
pub fn update_pending() -> bool {
    Path::new(PENDING_UPDATE_MARKER).exists()
}

/// Logs a pending update's boot outcome in Activity during daemon startup.
pub fn check_pending_update_marker() {
    let target = match std::fs::read_to_string(PENDING_UPDATE_MARKER) {
        Ok(s) => s.trim().to_string(),
        Err(_) => return,
    };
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
    clear_pending_marker(Path::new(PENDING_UPDATE_MARKER));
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
    asset: RegistryAsset<Blake3Commitment>,
    target_ver: &str,
    in_flight: OwnedMutexGuard<()>,
    shutdown: &CancellationToken,
    download_phase: &mut crate::progress::PhaseProgressTrackerHandle,
    verify_phase: &mut crate::progress::PhaseProgressTrackerHandle,
    apply_phase: &mut crate::progress::PhaseProgressTrackerHandle,
) -> Result<(), Error> {
    // Written only while holding `system_update`; sysupgrade flashes it in place.
    let firmware_path = Path::new("/tmp/startwrt-update.bin");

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
    write_pending_marker(target_ver);
    // `sysupgrade` must survive cancellation of the daemon's update task.
    let mut sysupgrade = Command::new("sysupgrade");
    sysupgrade.arg(firmware_path);
    run_sysupgrade(
        sysupgrade,
        Path::new(PENDING_UPDATE_MARKER),
        in_flight,
        shutdown,
    )
    .await?;
    apply_phase.complete();

    Ok(())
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
    clear_pending_marker(marker);
    drop(in_flight);
    Err(error)
}
