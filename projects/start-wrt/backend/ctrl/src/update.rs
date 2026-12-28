use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::time::Duration;

use futures_util::StreamExt;
use http::HeaderValue;
use imbl_value::InternedString;
use rpc_toolkit::{Empty, HandlerArgs, RpcStream};
use serde::{Deserialize, Serialize};
use startos::registry::asset::RegistryAsset;
use startos::rpc_continuations::RevocationSubscription;
use startos::sign::commitment::blake3::Blake3Commitment;
use startos::util::io::create_file;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::continuations::{Guid, RpcContinuation, WebSocketPolicy};
use crate::prelude::*;
use crate::progress::{FullProgress, FullProgressTracker, ProgressUnits};
use crate::registry::device_info::DeviceInfo;
use crate::registry::os::{asset_for_platform, OsVersionInfo, SIG_CONTEXT};
use crate::registry::{self};
use crate::ServerContext;

pub(crate) mod package;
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
    let device_info = DeviceInfo::load()?.to_header_value()?;
    let params = serde_json::json!({
        "sourceVersion": env!("CARGO_PKG_VERSION"),
    });
    registry_versions(registry_url, params, Some(device_info)).await
}

/// The release notes the registry lists for a version, whatever its platforms.
pub async fn release_notes(registry_url: &str) -> Result<BTreeMap<String, String>, Error> {
    let versions = registry_versions(registry_url, serde_json::json!({}), None).await?;
    Ok(versions
        .into_iter()
        .map(|(version, info)| (version, release_notes_of(info)))
        .collect())
}

/// The release notes a registry version shows in the UI.
pub fn release_notes_of(info: OsVersionInfo) -> String {
    info.release_notes.localized_for(Some("en_US"), None)
}

async fn registry_versions(
    registry_url: &str,
    params: serde_json::Value,
    device_info: Option<HeaderValue>,
) -> Result<BTreeMap<String, OsVersionInfo>, Error> {
    let result = registry::call_registry_rpc(
        &reqwest::Client::new(),
        registry_url,
        "os.version.get",
        params,
        device_info,
    )
    .await?;
    serde_json::from_value(result)
        .map_err(|e| Error::other(format!("parsing registry version response: {e}")))
}

/// Revoking the requesting key ends observation on both transports.
/// Canceling observation does not cancel an accepted update.
/// Refuses while another update request is in progress.
pub async fn update_system(
    args: HandlerArgs<ServerContext, UpdateSystemParams, Empty, FullProgress>,
) -> Result<UpdateSystemRes, Error> {
    if crate::adopt::is_image_install() {
        start_image_update(args).await
    } else if crate::adopt::is_package_install() {
        start_package_update(args).await
    } else {
        Err(Error::other(
            "this host runs neither a StartWRT firmware image nor the startwrt package",
        ))
    }
}

async fn start_package_update(
    HandlerArgs {
        context: ctx,
        params:
            UpdateSystemParams {
                target_version,
                signer,
                ..
            },
        rpc_stream,
        ..
    }: HandlerArgs<ServerContext, UpdateSystemParams, Empty, FullProgress>,
) -> Result<UpdateSystemRes, Error> {
    let apk = package::Apk::system();
    package::update(&ctx, apk, target_version, signer, rpc_stream).await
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
    let platform = DeviceInfo::load()?.os.platform;
    let registry = registry.unwrap_or_else(crate::system::registry_url);

    let versions = fetch_versions(&registry).await?;

    if versions.is_empty() {
        return Ok(no_update(rpc_stream));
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
            return Ok(no_update(rpc_stream));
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

    let client = firmware_client(DOWNLOAD_IDLE_TIMEOUT)?;
    let version = target_ver.clone();
    let update = async move {
        let result = do_update(
            &client,
            asset,
            &version,
            &mut download_phase,
            &mut verify_phase,
            &mut apply_phase,
        )
        .await;
        (in_flight, result)
    };
    begin(&ctx, signer, rpc_stream, target_ver, tracker, update).await
}

/// Ends the progress stream of a request that found no update to install.
fn no_update(rpc_stream: Option<RpcStream<FullProgress>>) -> UpdateSystemRes {
    if let Some(stream) = rpc_stream {
        let _ = stream.close(Ok::<_, Error>(()));
    }
    UpdateSystemRes {
        target: None,
        progress: None,
    }
}

/// Runs an accepted update with its admission held through outcome recording.
async fn begin<Admission: Send + 'static>(
    ctx: &ServerContext,
    signer: Option<InternedString>,
    rpc_stream: Option<RpcStream<FullProgress>>,
    target_ver: String,
    tracker: FullProgressTracker,
    update: impl Future<Output = (Admission, Result<(), Error>)> + Send + 'static,
) -> Result<UpdateSystemRes, Error> {
    let subscription = startos::auth::continuation_subscription(ctx, signer).await?;
    let failed = Path::new(FAILED_UPDATE_MARKER);
    clear_marker(failed);
    let done = tokio::spawn(run_update(
        target_ver.clone(),
        tracker.clone(),
        failed,
        update,
    ));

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

async fn run_update<Admission>(
    target_ver: String,
    tracker: FullProgressTracker,
    failed: &Path,
    update: impl Future<Output = (Admission, Result<(), Error>)>,
) -> Result<(), Error> {
    let (_admission, result) = update.await;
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
            write_marker(failed, &target_ver);
            tracker.fail();
        }
    }
    result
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
    let info = context.call("system.info", imbl_value::json!({})).await?;
    // Firmware releases before package support omit the install mode.
    if info["imageInstall"].as_bool() == Some(false) {
        return Err(Error::other(
            "use Settings in the destination router's web UI, or run \
             `apk update && apk upgrade startwrt` on that router",
        ));
    }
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

/// Names the version the last failed update targeted, until another update starts.
const FAILED_UPDATE_MARKER: &str = "/run/startwrt/update-failed";

fn write_marker(marker: &Path, target_ver: &str) {
    if let Some(dir) = marker.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(marker, target_ver) {
        tracing::warn!("failed to write {}: {e}", marker.display());
    }
}

fn clear_marker(marker: &Path) {
    let _ = std::fs::remove_file(marker);
}

fn read_marker(marker: &Path) -> Option<String> {
    std::fs::read_to_string(marker)
        .ok()
        .map(|target| target.trim().to_owned())
}

/// The version the last failed update targeted, until another update starts.
pub fn failed_update() -> Option<String> {
    read_failed_update(Path::new(FAILED_UPDATE_MARKER))
}

fn read_failed_update(marker: &Path) -> Option<String> {
    read_marker(marker).filter(|target| crate::system::parse_version(target).is_some())
}

fn log_applying(target_ver: &str) {
    crate::activity::log(
        "system",
        "update",
        true,
        &format!("Applying update to v{target_ver}"),
        None,
    );
}

/// Whether a firmware update still needs its outcome recorded.
pub fn firmware_update_pending() -> bool {
    crate::adopt::is_image_install() && Path::new(PENDING_UPDATE_MARKER).exists()
}

/// Logs a pending update's outcome in Activity during daemon startup.
pub fn check_pending_update_marker() {
    settle_pending_update(
        Path::new(PENDING_UPDATE_MARKER),
        Path::new(FAILED_UPDATE_MARKER),
    );
}

fn settle_pending_update(pending: &Path, failed: &Path) {
    let Some(target) = read_marker(pending) else {
        return;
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
        let apk_output = crate::adopt::is_package_install()
            .then(|| package::Apk::system().last_output())
            .flatten()
            .map(|output| format!("apk upgrade: {output}"));
        crate::activity::log(
            "system",
            "update",
            false,
            &format!("Update to v{target} failed: running v{current}"),
            Some(
                apk_output
                    .as_deref()
                    .unwrap_or("version mismatch after the update"),
            ),
        );
        write_marker(failed, &target);
    }
    clear_marker(pending);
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
    log_applying(target_ver);
    let marker = Path::new(PENDING_UPDATE_MARKER);
    write_marker(marker, target_ver);
    // `sysupgrade` must survive cancellation of the daemon's update task.
    let status = Command::new("sysupgrade").arg(firmware_path).status().await;
    clear_marker(marker);
    let status = status.map_err(|e| Error::other(format!("spawning sysupgrade: {e}")))?;
    if !status.success() {
        return Err(Error::other(format!(
            "sysupgrade exited with code {}",
            status.code().unwrap_or(-1)
        )));
    }
    apply_phase.complete();

    Ok(())
}
