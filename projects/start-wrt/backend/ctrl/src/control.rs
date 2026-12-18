//! The main router's RPC path to an access point, inside the management tunnel.
//!
//! The access point serves a small JSON-RPC API on its tunnel address: the
//! main router pushes the sync payload, reads status and inventory, orders and
//! sends a firmware image, and releases the access point on unpair. The access
//! point trusts a request by its source address alone: inside the tunnel,
//! WireGuard's cryptokey routing binds that address to the main router's key,
//! and the access point's firewall admits the port from the tunnel zone only.

use std::collections::HashMap;
use std::future::ready;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ConnectInfo;
use axum::response::IntoResponse;
use axum::routing::{post, put};
use axum::Router;
use clap::Parser;
use rpc_toolkit::{from_fn_async, from_fn_async_local, HandlerExt, ParentHandler, Server};
use serde::{Deserialize, Serialize};
use uciedit::{dump_all, parse_all, Arena};

use crate::access_points::{
    self, ApUpdate, ApUpdateState, ClientInfo, Inventory, PortInfo, RadioInfo, SyncSnapshot,
    TunnelStatus,
};
use crate::devices::FdbEntry;
use crate::prelude::*;
use crate::utils::DeserializeStdin;
use crate::ServerContext;

pub const PORT: u16 = 8720;
const PATH: &str = "/rpc";
const FIRMWARE_PATH: &str = "/firmware";
const TIMEOUT: Duration = Duration::from_secs(20);
/// Sending an image over the tunnel.
const FIRMWARE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

static RUNNING: Mutex<bool> = Mutex::new(false);
/// The main router's current generation, as its last status call since
/// contact resumed said it; 0 before one.
static MAIN_GENERATION: AtomicU64 = AtomicU64::new(0);
static FIRMWARE: Mutex<FirmwareTransfer> = Mutex::new(FirmwareTransfer::Idle);

/// The generation the main router announced since contact resumed; 0 before.
pub fn main_generation() -> u64 {
    MAIN_GENERATION.load(Ordering::Relaxed)
}

/// Contact is lost: what the main router announced before says nothing about
/// what it holds now.
pub fn forget_main_generation() {
    MAIN_GENERATION.store(0, Ordering::Relaxed);
}

fn main_address() -> Option<IpAddr> {
    access_points::load_role()
        .main_address
        .and_then(|a| a.parse().ok())
}

// ── Access point: server ────────────────────────────────────────────────────

fn tunnel_api() -> ParentHandler<ServerContext> {
    ParentHandler::new()
        .subcommand("apply", from_fn_async_local(apply).no_display())
        .subcommand("status", from_fn_async(status_handler).no_display())
        .subcommand("release", from_fn_async_local(release_handler).no_display())
        .subcommand("update", from_fn_async(update_handler).no_display())
}

#[instrument(skip_all)]
async fn apply(
    _ctx: ServerContext,
    DeserializeStdin(snapshot): DeserializeStdin<SyncSnapshot>,
) -> Result<(), Error> {
    crate::ap::apply_snapshot(&snapshot).await
}

#[derive(Debug, Default, Serialize, Deserialize, Parser, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct StatusParams {
    /// The main router's current generation, which the access point must have
    /// applied before it serves clients again.
    #[serde(default)]
    #[clap(long, default_value_t = 0)]
    pub main_generation: u64,
    /// The main router's payload format; one newer than this firmware reads
    /// darkens the access point until it is updated.
    #[serde(default)]
    #[clap(long, default_value_t = 0)]
    pub main_format: u32,
}
rpc_toolkit::reflect_ts!(StatusParams);

#[instrument(skip_all)]
async fn status_handler(_ctx: ServerContext, p: StatusParams) -> Result<TunnelStatus, Error> {
    if p.main_generation > 0 {
        MAIN_GENERATION.store(p.main_generation, Ordering::Relaxed);
    }
    if p.main_format > 0 {
        crate::ap::check_format(p.main_format);
    }
    let role = access_points::load_role();
    let (tunnel_live, dark) = crate::liveness::ap_status();
    let uplink = role.uplink.unwrap_or_default();
    Ok(TunnelStatus {
        generation: role.generation,
        needs_sync: crate::ap::needs_sync(),
        tunnel_live,
        dark,
        inventory: inventory(&uplink),
        clients: clients(&uplink).await,
        version: env!("CARGO_PKG_VERSION").to_string(),
        format: access_points::SYNC_FORMAT,
        needs_update: crate::ap::needs_update(),
        update: FIRMWARE
            .lock()
            .unwrap()
            .status(crate::update::update_in_progress()),
        platform: crate::registry::device_info::detect_platform(),
        interruptions: crate::liveness::interruption_report(Instant::now()),
    })
}

/// The main router's firmware order: the version, and the image's signed
/// metadata from the main router's update source.
#[derive(Clone, Debug, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct FirmwareOrder {
    pub target_version: String,
    pub asset: crate::update::Asset,
}
rpc_toolkit::reflect_ts!(FirmwareOrder);

enum FirmwareTransfer {
    Idle,
    Ordered(Arc<FirmwareOrder>),
    Applying(Arc<FirmwareOrder>),
    Failed { target: String, message: String },
}

impl FirmwareTransfer {
    fn take_order(&mut self) -> Option<Arc<FirmwareOrder>> {
        let Self::Ordered(order) = self else {
            return None;
        };
        let order = Arc::clone(order);
        *self = Self::Applying(order.clone());
        Some(order)
    }

    /// A queued order is replaceable while the update lock is free.
    fn status(&self, in_flight: bool) -> Option<ApUpdate> {
        let (target, state, message) = match self {
            Self::Idle => return None,
            Self::Ordered(order) | Self::Applying(order) if in_flight => {
                (&order.target_version, ApUpdateState::Updating, None)
            }
            Self::Ordered(order) => (&order.target_version, ApUpdateState::Queued, None),
            Self::Applying(order) => (
                &order.target_version,
                ApUpdateState::Failed,
                Some("the firmware transfer was interrupted".into()),
            ),
            Self::Failed { target, message } => {
                (target, ApUpdateState::Failed, Some(message.clone()))
            }
        };
        Some(ApUpdate {
            target: target.clone(),
            state,
            message,
            stage: None,
        })
    }

    fn fail(&mut self, order: &Arc<FirmwareOrder>, message: &str) {
        if matches!(self, Self::Applying(active) if Arc::ptr_eq(active, order)) {
            *self = Self::Failed {
                target: order.target_version.clone(),
                message: message.to_owned(),
            };
        }
    }
}

/// Accepts a signed order unless an earlier image may still be flashing.
#[instrument(skip_all)]
async fn update_handler(
    _ctx: ServerContext,
    DeserializeStdin(order): DeserializeStdin<FirmwareOrder>,
) -> Result<(), Error> {
    order
        .asset
        .validate_all(crate::registry::os::SIG_CONTEXT, None)?;
    let mut transfer = FIRMWARE.lock().unwrap();
    if crate::update::update_in_progress() {
        return Err(Error::new(
            eyre!("an update is already running"),
            ErrorKind::InvalidRequest,
        ));
    }
    *transfer = FirmwareTransfer::Ordered(Arc::new(order));
    Ok(())
}

/// Flashes the ordered image after checking its commitment.
/// Refuses while an earlier image may still be written or flashed.
async fn firmware_handler(body: axum::body::Body) -> axum::response::Response {
    use axum::http::StatusCode;

    let in_flight = match crate::update::begin_update() {
        Ok(in_flight) => in_flight,
        Err(e) => return (StatusCode::CONFLICT, format!("{:#}", e.source)).into_response(),
    };
    let order = FIRMWARE.lock().unwrap().take_order();
    let Some(order) = order else {
        return (StatusCode::CONFLICT, "no update ordered").into_response();
    };
    let path = std::path::Path::new(crate::update::IMAGE_PATH);
    if let Err(e) = receive_firmware(body, &order.asset, path).await {
        let message = format!("{:#}", e.source);
        update_failed(&order, &message);
        return (StatusCode::BAD_REQUEST, message).into_response();
    }
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("update runtime")
            .block_on(async {
                if let Err(e) = crate::update::flash(path, &order.target_version, in_flight).await {
                    update_failed(&order, &format!("{:#}", e.source));
                }
            });
    });
    StatusCode::NO_CONTENT.into_response()
}

async fn receive_firmware(
    body: axum::body::Body,
    asset: &crate::update::Asset,
    path: &std::path::Path,
) -> Result<(), Error> {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;

    let mut file = tokio::fs::File::create(path)
        .await
        .with_kind(ErrorKind::Filesystem)?;
    let mut stream = body.into_data_stream();
    let mut size = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk =
            chunk.map_err(|e| Error::new(eyre!("receiving the image: {e}"), ErrorKind::Network))?;
        size += chunk.len() as u64;
        if size > asset.commitment.size {
            return Err(Error::new(
                eyre!("the image is larger than ordered"),
                ErrorKind::InvalidRequest,
            ));
        }
        file.write_all(&chunk)
            .await
            .with_kind(ErrorKind::Filesystem)?;
    }
    file.flush().await.with_kind(ErrorKind::Filesystem)?;
    drop(file);
    asset.commitment.verify_file(path).await?;
    Ok(())
}

fn update_failed(order: &Arc<FirmwareOrder>, message: &str) {
    FIRMWARE.lock().unwrap().fail(order, message);
    let target = &order.target_version;
    tracing::error!("control: update to {target} failed: {message}");
    crate::activity::log(
        "system",
        "update",
        false,
        &format!("Update to v{target} failed"),
        Some(message),
    );
}

/// Answers first; the release tears the tunnel down a moment later.
#[instrument(skip_all)]
async fn release_handler(_ctx: ServerContext) -> Result<(), Error> {
    std::thread::spawn(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("release runtime")
            .block_on(async {
                tokio::time::sleep(Duration::from_millis(300)).await;
                match release_self().await {
                    Ok(()) => {
                        tracing::info!(
                            "control: released by the main router; waiting to be adopted"
                        )
                    }
                    Err(e) => tracing::error!("control: release failed: {e}"),
                }
            });
    });
    Ok(())
}

/// Listens on an adopted access point. Idempotent across re-adoptions.
pub fn start() {
    if !access_points::load_role().is_adopted() {
        return;
    }
    {
        let mut running = RUNNING.lock().unwrap();
        if *running {
            return;
        }
        *running = true;
    }
    // Apply and release rewrite UCI and hold a uciedit `Arena` across awaits.
    if let Err(e) = std::thread::Builder::new()
        .name("control".into())
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("control runtime")
                .block_on(async {
                    if let Err(e) = serve().await {
                        tracing::error!("control: tunnel API failed: {e}");
                    }
                });
            *RUNNING.lock().unwrap() = false;
        })
    {
        tracing::error!("control: failed to start thread: {e}");
        *RUNNING.lock().unwrap() = false;
    }
}

async fn serve() -> Result<(), Error> {
    let ctx = ServerContext::default();
    let server = Server::new(move || ready(Ok(ctx.clone())), tunnel_api()).for_http();
    let app = Router::new()
        .route(PATH, post(server))
        .route(FIRMWARE_PATH, put(firmware_handler))
        .layer(axum::middleware::from_fn(only_the_main_router));
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], PORT)))
        .await
        .with_kind(ErrorKind::Network)?;
    tracing::info!("control: tunnel API listening on port {PORT}");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .with_kind(ErrorKind::Network)
}

async fn only_the_main_router(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if Some(peer.ip()) != main_address() {
        tracing::debug!("control: refused a request from {}", peer.ip());
        return axum::http::StatusCode::FORBIDDEN.into_response();
    }
    next.run(req).await
}

/// Back to a candidate: the tunnel goes, the base layout stays dark with the
/// former main router's keys gone, and the candidate listener answers the next
/// main router on the backhaul.
async fn release_self() -> Result<(), Error> {
    let _guard = crate::ap::STATE_LOCK.lock().await;
    let mut role = access_points::load_role();
    if let Some(uplink) = &role.uplink {
        crate::ap::release(uplink).await?;
    }
    {
        let arena = Arena::new();
        let mut cfgs = parse_all("/etc/config", &arena, &["network", "firewall", "system"]).await?;
        crate::mgmt_tunnel::remove_ap_end(&mut cfgs)?;
        dump_all("/etc/config", cfgs).await?;
    }
    role.main_key = None;
    role.main_endpoint = None;
    role.main_address = None;
    role.generation = 0;
    access_points::persist_role(&role).await?;
    forget_main_generation();
    crate::mgmt_tunnel::reload_services().await;
    crate::ap::reload_all().await?;
    crate::activity::log(
        "access-point",
        "released",
        true,
        "Released by the main router; waiting to be adopted again",
        None,
    );
    Ok(())
}

// ── Access point: inventory ─────────────────────────────────────────────────

/// `2g`, `5g` or `6g` for an `iw phy` band header.
pub fn band_name(header: &str) -> Option<&'static str> {
    match header.trim().trim_end_matches(':') {
        "Band 1" => Some("2g"),
        "Band 2" => Some("5g"),
        "Band 4" => Some("6g"),
        _ => None,
    }
}

/// The bands `iw phy <phy> info` lists.
pub fn parse_bands(info: &str) -> Vec<String> {
    info.lines()
        .filter_map(|l| band_name(l).map(str::to_string))
        .collect()
}

/// The phy a wireless-config `path` names: the base path's n-th phy, where
/// `+n` selects among several on one device.
pub fn phy_for_path(path: &str, phys_at: &dyn Fn(&str) -> Vec<String>) -> Option<String> {
    let (base, index) = match path.rsplit_once('+') {
        Some((b, i)) => (b, i.parse::<usize>().ok()?),
        None => (path, 0),
    };
    let mut phys = phys_at(base);
    phys.sort();
    phys.get(index).cloned()
}

fn phys_under(base: &str) -> Vec<String> {
    std::fs::read_dir(format!("/sys/devices/platform/{base}/ieee80211"))
        .map(|d| {
            d.filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default()
}

fn radios() -> Vec<RadioInfo> {
    let out = std::process::Command::new("uci")
        .args(["-q", "show", "wireless"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let mut radios = Vec::new();
    for line in out.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let Some(name) = key
            .strip_prefix("wireless.")
            .and_then(|k| k.strip_suffix(".path"))
        else {
            continue;
        };
        let path = value.trim_matches('\'');
        let Some(phy) = phy_for_path(path, &phys_under) else {
            continue;
        };
        let info = std::process::Command::new("iw")
            .args(["phy", &phy, "info"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        radios.push(RadioInfo {
            name: name.to_string(),
            phy,
            bands: parse_bands(&info),
        });
    }
    radios
}

fn ports(uplink: &str) -> Vec<PortInfo> {
    let mut ports: Vec<PortInfo> = std::fs::read_dir("/sys/class/net")
        .map(|d| {
            d.filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| n.starts_with("eth") || n.starts_with("lan") || n.starts_with("wan"))
                .filter(|n| !n.contains('.') && !n.contains('@'))
                .map(|n| PortInfo {
                    link: std::fs::read_to_string(format!("/sys/class/net/{n}/carrier"))
                        .is_ok_and(|c| c.trim() == "1"),
                    uplink: n == uplink,
                    name: n,
                })
                .collect()
        })
        .unwrap_or_default();
    ports.sort_by(|a, b| a.name.cmp(&b.name));
    ports
}

pub fn inventory(uplink: &str) -> Inventory {
    Inventory {
        ports: ports(uplink),
        radios: radios(),
    }
}

/// Clients learned on the access point's Wi-Fi and Ethernet ports.
pub async fn clients(uplink: &str) -> Vec<ClientInfo> {
    let (wifi, _) = crate::devices::get_wifi_clients().await;
    clients_from_bridge(uplink, &wifi, crate::devices::get_bridge_fdb().await)
}

fn clients_from_bridge(
    uplink: &str,
    wifi: &HashMap<String, String>,
    fdb: HashMap<String, FdbEntry>,
) -> Vec<ClientInfo> {
    let mut out: Vec<ClientInfo> = fdb
        .into_iter()
        .filter(|(_, e)| e.port != uplink && !e.port.starts_with("br-"))
        .map(|(mac, e)| ClientInfo {
            via: ClientInfo::via_for_bridge_port(e.port, wifi.get(&mac).map(String::as_str)),
            mac,
            vlan: e.vlan,
        })
        .collect();
    out.sort_by(|a, b| a.mac.cmp(&b.mac));
    out
}

// ── Main router: client ─────────────────────────────────────────────────────

/// The peer's error with its own kind, prefixed with the call it answered.
fn remote_error(method: &str, addr: IpAddr, err: &serde_json::Value) -> Error {
    let err = match serde_json::from_value::<rpc_toolkit::yajrc::RpcError>(err.clone()) {
        Ok(rpc) => Error::from(rpc),
        Err(e) => Error::new(eyre!("unreadable error {err}: {e}"), ErrorKind::Network),
    };
    Error::new(eyre!("{method} at {addr}: {:#}", err.source), err.kind)
}

async fn call<T: serde::de::DeserializeOwned>(
    addr: IpAddr,
    method: &str,
    params: serde_json::Value,
) -> Result<T, Error> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(TIMEOUT)
        .build()
        .map_err(|e| Error::other(format!("tunnel client: {e}")))?;
    let url = format!("http://{}{PATH}", SocketAddr::new(addr, PORT));
    let body = serde_json::json!({ "jsonrpc": "2.0", "id": 0, "method": method, "params": params });
    let res = client
        .post(url)
        .header(http::header::CONTENT_TYPE, "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| Error::new(eyre!("{method} at {addr}: {e}"), ErrorKind::Network))?;
    let status = res.status();
    let value: serde_json::Value = res.json().await.map_err(|e| {
        Error::new(
            eyre!("{method} at {addr}: {status}: {e}"),
            ErrorKind::Network,
        )
    })?;
    if let Some(err) = value.get("error") {
        return Err(remote_error(method, addr, err));
    }
    serde_json::from_value(
        value
            .get("result")
            .cloned()
            .unwrap_or(serde_json::Value::Null),
    )
    .map_err(|e| {
        Error::new(
            eyre!("{method} at {addr}: bad result: {e}"),
            ErrorKind::Network,
        )
    })
}

pub async fn push(addr: IpAddr, snapshot: &SyncSnapshot) -> Result<(), Error> {
    call::<serde_json::Value>(addr, "apply", serde_json::to_value(snapshot).unwrap()).await?;
    Ok(())
}

pub async fn status(addr: IpAddr, main_generation: u64) -> Result<TunnelStatus, Error> {
    call(
        addr,
        "status",
        serde_json::json!({
            "mainGeneration": main_generation,
            "mainFormat": access_points::SYNC_FORMAT,
        }),
    )
    .await
}

/// Orders the access point at `addr` to take `target`'s image.
pub async fn update(addr: IpAddr, target: &str, asset: &crate::update::Asset) -> Result<(), Error> {
    call::<serde_json::Value>(
        addr,
        "update",
        serde_json::json!({ "targetVersion": target, "asset": asset }),
    )
    .await?;
    Ok(())
}

/// Sends the ordered image; `Ok` once the access point has checked it.
pub async fn send_firmware(addr: IpAddr, image: &std::path::Path) -> Result<(), Error> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(FIRMWARE_TIMEOUT)
        .build()
        .map_err(|e| Error::other(format!("tunnel client: {e}")))?;
    let file = tokio::fs::File::open(image)
        .await
        .with_kind(ErrorKind::Filesystem)?;
    let len = file
        .metadata()
        .await
        .with_kind(ErrorKind::Filesystem)?
        .len();
    let res = client
        .put(format!(
            "http://{}{FIRMWARE_PATH}",
            SocketAddr::new(addr, PORT)
        ))
        .header(http::header::CONTENT_LENGTH, len)
        .body(reqwest::Body::wrap_stream(
            tokio_util::io::ReaderStream::new(file),
        ))
        .send()
        .await
        .map_err(|e| {
            Error::new(
                eyre!("sending the image to {addr}: {e}"),
                ErrorKind::Network,
            )
        })?;
    if !res.status().is_success() {
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        return Err(Error::new(
            eyre!("{addr} refused the image: {status}: {text}"),
            ErrorKind::Network,
        ));
    }
    Ok(())
}

/// Tells the access point at `addr` that the main router has forgotten it.
/// `Ok(false)` when it did not answer: a dark access point learns the same from
/// its tunnel never coming back.
pub async fn release(addr: IpAddr) -> Result<bool, Error> {
    match tokio::time::timeout(
        Duration::from_secs(3),
        call::<serde_json::Value>(addr, "release", serde_json::json!({})),
    )
    .await
    {
        Ok(Ok(_)) => Ok(true),
        _ => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_error_keeps_the_peer_kind_and_details() {
        let addr: IpAddr = "10.42.1.2".parse().unwrap();
        let wire = serde_json::to_value(rpc_toolkit::yajrc::RpcError::from(Error::new(
            eyre!("no such profile"),
            ErrorKind::NotFound,
        )))
        .unwrap();
        let e = remote_error("apply", addr, &wire);
        assert_eq!(e.kind, ErrorKind::NotFound);
        assert_eq!(
            format!("{:#}", e.source),
            "apply at 10.42.1.2: no such profile"
        );
    }

    #[test]
    fn a_missing_station_report_does_not_turn_a_wireless_bridge_client_into_ethernet() {
        let fdb = crate::devices::parse_bridge_fdb(
            "02:00:00:00:00:01 dev phy0-ap0-guest vlan 20 master br-lan\n\
             02:00:00:00:00:02 dev eth0 vlan 20 master br-lan\n\
             02:00:00:00:00:03 dev phy0-ap1 vlan 30 master br-lan\n\
             02:00:00:00:00:04 dev eth1 vlan 20 master br-lan\n",
        );
        let wifi = HashMap::from([
            ("02:00:00:00:00:02".into(), "Wi-Fi 2.4GHz".into()),
            ("02:00:00:00:00:03".into(), "Wi-Fi 5GHz".into()),
        ]);
        let clients = clients_from_bridge("eth1", &wifi, fdb);
        assert_eq!(
            clients
                .iter()
                .map(|c| (c.mac.as_str(), c.via.as_str(), c.vlan))
                .collect::<Vec<_>>(),
            [
                ("02:00:00:00:00:01", "Wi-Fi", Some(20)),
                ("02:00:00:00:00:02", "eth0", Some(20)),
                ("02:00:00:00:00:03", "Wi-Fi 5GHz", Some(30)),
            ],
        );
    }

    #[test]
    fn bands_come_from_iw_headers() {
        let info = "Wiphy phy0\n\twiphy index: 0\n\tBand 1:\n\t\tCapabilities\n\tBand 2:\n\t\tHE Iftypes\n";
        assert_eq!(parse_bands(info), vec!["2g", "5g"]);
        assert_eq!(band_name("\tBand 4:"), Some("6g"));
        assert_eq!(band_name("Band 3:"), None);
    }

    #[test]
    fn a_path_selects_the_nth_phy_on_its_device() {
        let phys = |base: &str| -> Vec<String> {
            if base == "soc/pcie/0002:01:00.0" {
                vec!["phy1".into(), "phy0".into()]
            } else {
                Vec::new()
            }
        };
        assert_eq!(
            phy_for_path("soc/pcie/0002:01:00.0", &phys).as_deref(),
            Some("phy0")
        );
        assert_eq!(
            phy_for_path("soc/pcie/0002:01:00.0+1", &phys).as_deref(),
            Some("phy1")
        );
        assert_eq!(phy_for_path("soc/pcie/0002:01:00.0+2", &phys), None);
        assert_eq!(phy_for_path("soc/other", &phys), None);
    }

    #[tokio::test]
    async fn an_image_is_refused_while_an_earlier_one_may_still_be_flashing() {
        let order = FirmwareOrder {
            target_version: "1.3.1".into(),
            asset: crate::update::tests::asset(Vec::new()).await,
        };
        let ctx = ServerContext::default();
        update_handler(ctx.clone(), DeserializeStdin(order.clone()))
            .await
            .unwrap();
        let flashing = crate::update::begin_update().unwrap();
        let refused = update_handler(ctx, DeserializeStdin(order))
            .await
            .unwrap_err();
        assert_eq!(refused.kind, ErrorKind::InvalidRequest);
        let response = firmware_handler(axum::body::Body::from("image")).await;
        assert_eq!(response.status(), axum::http::StatusCode::CONFLICT);
        assert_eq!(
            FIRMWARE
                .lock()
                .unwrap()
                .status(crate::update::update_in_progress())
                .unwrap()
                .state,
            ApUpdateState::Updating
        );

        drop(flashing);
        let pending = std::mem::replace(&mut *FIRMWARE.lock().unwrap(), FirmwareTransfer::Idle);
        assert_eq!(pending.status(false).unwrap().state, ApUpdateState::Queued);
    }

    #[tokio::test]
    async fn a_received_image_reports_failure_if_it_loses_the_update_lock() {
        let order = Arc::new(FirmwareOrder {
            target_version: "1.3.1".into(),
            asset: crate::update::tests::asset(Vec::new()).await,
        });
        let mut transfer = FirmwareTransfer::Ordered(order);
        assert_eq!(transfer.status(false).unwrap().state, ApUpdateState::Queued);
        assert!(transfer.take_order().is_some());
        assert_eq!(
            transfer.status(true).unwrap().state,
            ApUpdateState::Updating
        );
        assert_eq!(transfer.status(false).unwrap().state, ApUpdateState::Failed);
    }

    #[tokio::test]
    async fn a_late_failure_cannot_replace_the_next_order() {
        let order = FirmwareOrder {
            target_version: "1.3.1".into(),
            asset: crate::update::tests::asset(Vec::new()).await,
        };
        let mut transfer = FirmwareTransfer::Ordered(Arc::new(order.clone()));
        let previous = transfer.take_order().unwrap();
        transfer = FirmwareTransfer::Ordered(Arc::new(order));
        let next = transfer.take_order().unwrap();
        transfer.fail(&previous, "failed");
        assert_eq!(
            transfer.status(true).unwrap().state,
            ApUpdateState::Updating
        );
        transfer.fail(&next, "current failure");
        assert_eq!(
            transfer.status(false).unwrap().message.as_deref(),
            Some("current failure")
        );
    }

    #[tokio::test]
    async fn release_reports_silence_as_false() {
        let t = std::time::Instant::now();
        let r = tokio::time::timeout(
            Duration::from_secs(6),
            release("127.0.0.1".parse().unwrap()),
        )
        .await
        .unwrap();
        assert!(matches!(r, Ok(false)), "{r:?}");
        assert!(t.elapsed() < Duration::from_secs(5));
    }
}
