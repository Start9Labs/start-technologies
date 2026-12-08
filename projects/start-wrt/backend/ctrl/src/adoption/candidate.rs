//! The side being adopted: a fresh router or an unadopted access point listens
//! on its uplink for a main router, answers its announcements, proves itself
//! once the main router has, and becomes its access point.

use std::net::{Ipv6Addr, SocketAddr, SocketAddrV6};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;
use uciedit::openwrt::{FirewallRule, FirewallTarget, NetworkInterface};
use uciedit::{dump_all, parse_all, Arena, Configs};

use super::proof::{self, b64, generate_code, AttemptGuard, Responder, Secret};
use super::{
    adoptable, bind, encode, from_peer, if_index, parse_ip, read_trimmed, Message, Present,
    MAX_DATAGRAM, PORT,
};
use crate::access_points::{self, RouterRole};
use crate::prelude::*;
use crate::wg::WgKey;
use crate::ServerContext;

/// The WAN rule a fresh router opens to hear a main router.
const CANDIDATE_RULE_NAME: &str = "Allow-Adoption-WAN";
const CANDIDATE_RULE_SECTION: &str = "startwrt_adoption";
/// Retained until factory reset; a dark access point has no setup page.
const CODE_PATH: &str = "/etc/startwrt/adoption-code.json";

/// How the candidate listener ended.
enum CandidateEnd {
    Adopted,
    /// A fresh router got a password and is a main router now.
    BecameMain,
}

/// Once, for the life of the daemon. An access point listens again with a
/// fresh key after each adoption.
pub(super) fn start() {
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if STARTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    super::spawn(|| async {
        loop {
            match run_candidate().await {
                Ok(CandidateEnd::Adopted) => continue,
                Ok(CandidateEnd::BecameMain) => break super::run_main().await,
                Err(e) => {
                    tracing::error!("adoption: candidate listener failed: {e}");
                    tokio::time::sleep(ADOPTABLE_CHECK_EVERY * 6).await;
                }
            }
        }
    });
}

/// The public key of the management tunnel this router holds, if adopted.
fn adopted_key() -> Option<String> {
    if !access_points::load_role().is_adopted() {
        return None;
    }
    let arena = Arena::new();
    let file = std::fs::File::open("/etc/config/network").ok()?;
    let network = uciedit::Config::parse_io(&arena, file).ok()?;
    let wg = network
        .sections
        .iter()
        .find(|s| s.name().as_deref() == Some(crate::mgmt_tunnel::MAIN_INTERFACE))?
        .get::<crate::vpn_server::WgInterface>()
        .ok()?;
    let key = WgKey::try_from(wg.private_key.as_str()).ok()?;
    Some(b64(key.public_key().as_bytes()))
}

struct CandidateState {
    code: Option<String>,
    has_sticker: bool,
    device: String,
    heard: Option<Instant>,
}

/// A main router announcing within this long ago is still there.
const HEARD_FRESH: Duration = Duration::from_secs(15);

static CANDIDATE: Mutex<Option<CandidateState>> = Mutex::new(None);

/// What the pre-adoption page shows.
#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct CodeResponse {
    /// Listening for a main router.
    pub waiting: bool,
    /// The sticker Wi-Fi password is the secret; no code is shown.
    pub has_sticker: bool,
    pub code: Option<String>,
    /// A main router announced itself on the port it listens on.
    pub heard_main: bool,
    /// A cable with a link is in that port.
    pub link: bool,
    /// The router has a default route.
    pub internet: bool,
}
rpc_toolkit::reflect_ts!(CodeResponse);

/// Answered without a session, so it reports nothing once the router has a
/// password.
#[instrument(skip_all)]
pub async fn code(_ctx: ServerContext) -> Result<CodeResponse, Error> {
    let shown = !access_points::load_role().is_adopted() && super::has_no_password();
    let state = CANDIDATE
        .lock()
        .unwrap()
        .as_ref()
        .filter(|_| shown)
        .map(|s| {
            (
                s.has_sticker,
                s.code.clone(),
                s.device.clone(),
                s.heard.is_some_and(|t| t.elapsed() < HEARD_FRESH),
            )
        });
    Ok(match state {
        Some((has_sticker, code, device, heard_main)) => CodeResponse {
            waiting: true,
            has_sticker,
            code,
            heard_main,
            link: carrier(&device),
            internet: default_route().await,
        },
        None => CodeResponse {
            waiting: false,
            has_sticker: false,
            code: None,
            heard_main: false,
            link: false,
            internet: false,
        },
    })
}

fn carrier(device: &str) -> bool {
    std::fs::read_to_string(format!("/sys/class/net/{device}/carrier"))
        .is_ok_and(|c| c.trim() == "1")
}

async fn default_route() -> bool {
    for family in ["-4", "-6"] {
        let out = tokio::process::Command::new("ip")
            .args([family, "route", "show", "default"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .await;
        if out.is_ok_and(|o| o.status.success() && !o.stdout.trim_ascii().is_empty()) {
            return true;
        }
    }
    false
}

fn wan_device(cfgs: &Configs<'_>) -> Option<String> {
    cfgs["network"]
        .sections
        .iter()
        .find(|s| s.name().as_deref() == Some(crate::wan::WAN_INTERFACE))
        .and_then(|s| s.get::<NetworkInterface>().ok())
        .map(|i| i.device)
        .filter(|d| !d.is_empty())
}

/// Where a candidate listens: its WAN port on a fresh router, the backhaul
/// VLAN on one that has been an access point and was released. The second
/// is `false`: the backhaul zone already admits adoption.
fn candidate_device(cfgs: &Configs<'_>) -> Option<(String, bool)> {
    if let Some(wan) = wan_device(cfgs) {
        return Some((wan, true));
    }
    crate::backhaul::interface_device(cfgs, crate::backhaul::BACKHAUL_INTERFACE)
        .map(|device| (device, false))
}

fn ensure_candidate_firewall_rule(cfgs: &mut Configs<'_>) -> Result<bool, Error> {
    let exists = cfgs["firewall"]
        .sections
        .iter()
        .any(|s| s.name().as_deref() == Some(CANDIDATE_RULE_SECTION));
    if exists {
        return Ok(false);
    }
    let rule = FirewallRule {
        name: CANDIDATE_RULE_NAME.to_string(),
        src: crate::wan::WAN_INTERFACE.to_string(),
        src_ip: Some("fe80::/10".to_string()),
        dest_port: Some(PORT.to_string()),
        proto: vec!["udp".to_string()],
        target: FirewallTarget::ACCEPT,
        family: Some("ipv6".to_string()),
        ..Default::default()
    };
    cfgs["firewall"].append(&rule, Some(CANDIDATE_RULE_SECTION))?;
    Ok(true)
}

/// The candidate's secret, whether it is the sticker password, and the code
/// its page shows. An unreadable EEPROM falls back to a code.
async fn candidate_secret(
    sticker: Result<Option<String>, Error>,
    code_path: &str,
) -> Result<(Secret, bool, Option<String>), Error> {
    match sticker {
        Ok(Some(p)) => Ok((Secret::new(p), true, None)),
        failed => {
            if let Err(e) = failed {
                tracing::warn!("adoption: sticker password unreadable, showing a code: {e}");
            }
            let c: String = match tokio::fs::read_to_string(code_path).await {
                Ok(saved) => serde_json::from_str(&saved).map_err(|e| {
                    Error::new(eyre!("read adoption code: {e}"), ErrorKind::Serialization)
                })?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let code = generate_code();
                    access_points::persist_json(code_path, &code).await?;
                    code
                }
                Err(e) => {
                    return Err(Error::new(
                        eyre!("read adoption code: {e}"),
                        ErrorKind::Filesystem,
                    ))
                }
            };
            Ok((Secret::new(c.clone()), false, Some(c)))
        }
    }
}

async fn run_candidate() -> Result<CandidateEnd, Error> {
    let (secret, has_sticker, code) =
        candidate_secret(crate::eeprom::read_wifi_password(), CODE_PATH).await?;
    let (wan, lan_mac) = {
        let arena = Arena::new();
        let mut cfgs = parse_all("/etc/config", &arena, &["network", "firewall"]).await?;
        let bridge = crate::ethernet::find_lan_bridge(&cfgs)?
            .map(|d| d.name)
            .unwrap_or_else(|| crate::ethernet::DEFAULT_LAN_BRIDGE.to_string());
        let lan_mac = std::fs::read_to_string("/etc/board.json")
            .ok()
            .and_then(|b| first_lan_port(&b))
            .map_or_else(
                || read_trimmed(&format!("/sys/class/net/{bridge}/address")),
                |port| read_trimmed(&format!("/sys/class/net/{port}/address")),
            )
            .to_uppercase();
        let (device, on_wan) = candidate_device(&cfgs).ok_or_else(|| {
            Error::new(
                eyre!("neither a WAN device nor a backhaul is configured"),
                ErrorKind::Network,
            )
        })?;
        if on_wan && ensure_candidate_firewall_rule(&mut cfgs)? {
            dump_all("/etc/config", cfgs).await?;
            let _ = crate::run_quiet_async(
                tokio::process::Command::new("/etc/init.d/firewall").arg("reload"),
            )
            .await;
        }
        (device, lan_mac)
    };
    let socket = bind().await?;
    let key = WgKey::generate();
    let mut responder = Responder::new(secret, key.public_key());
    let mut guard = AttemptGuard::default();
    let present = Present {
        access_point_key: b64(key.public_key().as_bytes()),
        version: env!("CARGO_PKG_VERSION").to_string(),
        has_sticker,
        model: read_trimmed("/tmp/sysinfo/model"),
        lan_mac,
        adopted_key: None,
    };
    *CANDIDATE.lock().unwrap() = Some(CandidateState {
        code,
        has_sticker,
        device: wan.clone(),
        heard: None,
    });
    tracing::info!("adoption: waiting for a main router on {wan}, port {PORT}");

    let mut buf = vec![0u8; MAX_DATAGRAM];
    // A main router whose proof verified, until it says it has recorded us.
    let mut verified: Option<(SocketAddrV6, proof::AdoptedBy)> = None;
    loop {
        let Received::Message(msg, src) = next_message(&socket, &mut buf, &wan, adoptable).await
        else {
            if access_points::load_role().role == RouterRole::AccessPoint {
                verified = None;
                continue;
            }
            tracing::info!(
                "adoption: this router has a password now; no longer waiting to be adopted"
            );
            *CANDIDATE.lock().unwrap() = None;
            remove_candidate_firewall_rule().await;
            return Ok(CandidateEnd::BecameMain);
        };
        let now = Instant::now();
        let reply = match msg {
            Message::Announce => {
                if let Some(s) = CANDIDATE.lock().unwrap().as_mut() {
                    s.heard = Some(now);
                }
                Message::Present(Present {
                    adopted_key: adopted_key(),
                    ..present.clone()
                })
            }
            Message::Hello(h) => {
                verified = None;
                match responder.respond(&h, &mut guard, now) {
                    Ok(o) => Message::Offer(o),
                    Err(r) => Message::Reject(r),
                }
            }
            Message::Confirm(c) => match responder.confirm(&c, &mut guard, now) {
                Ok((accept, by)) => {
                    verified = Some((src, by));
                    Message::Accept(accept)
                }
                Err(r) => {
                    tracing::warn!("adoption: refused a main router at {}: {r}", src.ip());
                    Message::Reject(r)
                }
            },
            Message::Reject(_) => {
                verified = None;
                continue;
            }
            Message::Done => {
                let Some((from, by)) = verified.take_if(|(from, _)| *from == src) else {
                    continue;
                };
                let endpoint = format!("{}%{}", from.ip(), wan);
                match adopt_self(&key, &by, from.ip()).await {
                    Ok(()) => {
                        crate::activity::log(
                            "access-point",
                            "adopted",
                            true,
                            &format!(
                                "Adopted by the main router at {endpoint} as '{}'",
                                by.tunnel.access_point
                            ),
                            None,
                        );
                        tracing::info!("adoption: adopted by {endpoint}; listener stopping");
                        return Ok(CandidateEnd::Adopted);
                    }
                    Err(e) => {
                        tracing::error!("adoption: provisioning after adoption failed: {e}");
                        crate::activity::log(
                            "access-point",
                            "adopted",
                            false,
                            "Adoption succeeded but provisioning failed",
                            Some(&e.to_string()),
                        );
                        continue;
                    }
                }
            }
            _ => continue,
        };
        if let Err(e) = socket.send_to(&encode(&reply), src).await {
            tracing::debug!("adoption: reply to {}: {e}", src.ip());
        }
    }
}

/// How often a candidate rechecks whether it is still adoptable while no main
/// router is sending.
const ADOPTABLE_CHECK_EVERY: Duration = Duration::from_secs(5);

enum Received {
    Message(Message, SocketAddrV6),
    NotAdoptable,
}

/// The next message from a link-local peer on `wan`, or `NotAdoptable` once
/// `adoptable` turns false, whether or not anything arrives.
async fn next_message(
    socket: &UdpSocket,
    buf: &mut [u8],
    wan: &str,
    adoptable: impl Fn() -> bool,
) -> Received {
    loop {
        let received = tokio::time::timeout(ADOPTABLE_CHECK_EVERY, socket.recv_from(buf)).await;
        if !adoptable() {
            return Received::NotAdoptable;
        }
        let Ok(Ok((n, SocketAddr::V6(src)))) = received else {
            continue;
        };
        if !from_peer(&src, if_index(wan)) {
            continue;
        }
        if let Ok(msg) = serde_json::from_slice::<Message>(&buf[..n]) {
            return Received::Message(msg, src);
        }
    }
}

/// Takes down the WAN rule a fresh router opened to hear a main router.
pub(super) async fn remove_candidate_firewall_rule() {
    match remove_candidate_rule_at(std::path::Path::new("/etc/config")).await {
        Ok(true) => {
            let _ = crate::run_quiet_async(
                tokio::process::Command::new("/etc/init.d/firewall").arg("reload"),
            )
            .await;
        }
        Ok(false) => {}
        Err(e) => tracing::error!("adoption: WAN adoption rule not removed: {e}"),
    }
}

/// Whether the rule was there to remove.
async fn remove_candidate_rule_at(root: &std::path::Path) -> Result<bool, Error> {
    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(root, &arena, &["firewall"]).await?;
        let before = cfgs["firewall"].sections.len();
        cfgs["firewall"]
            .sections
            .retain(|s| s.name().as_deref() != Some(CANDIDATE_RULE_SECTION));
        if cfgs["firewall"].sections.len() == before {
            return Ok(false);
        }
        match dump_all(root, cfgs).await {
            Err(uciedit::Error::Conflict { .. }) if retries > 0 => retries -= 1,
            Err(e) => return Err(e.into()),
            Ok(()) => return Ok(true),
        }
    }
}

/// Becoming an access point: the uplink joins the bridge, the main router's
/// link-local endpoint is reached through the backhaul VLAN from here on, and
/// the management tunnel dials it.
async fn adopt_self(key: &WgKey, by: &proof::AdoptedBy, main_ip: &Ipv6Addr) -> Result<(), Error> {
    let _guard = crate::ap::STATE_LOCK.lock().await;
    let t = &by.tunnel;
    let endpoint;
    let uplink;
    {
        let arena = Arena::new();
        let mut cfgs = parse_all(
            "/etc/config",
            &arena,
            &["network", "firewall", "dhcp", "wireless", "system"],
        )
        .await?;
        // A released access point has no WAN; its uplink is on record.
        uplink = crate::ap::uplink_from_wan(&cfgs)
            .or_else(|| access_points::load_role().uplink)
            .ok_or_else(|| Error::new(eyre!("no uplink port known"), ErrorKind::Network))?;
        crate::ap::write_base_layout(&mut cfgs, &uplink, &Default::default())?;
        crate::ap::write_released(&mut cfgs, &uplink)?;
        let device = crate::backhaul::interface_device(&cfgs, crate::backhaul::BACKHAUL_INTERFACE)
            .ok_or_else(|| Error::new(eyre!("no backhaul written"), ErrorKind::Network))?;
        endpoint = format!("{main_ip}%{device}");
        crate::mgmt_tunnel::provision_ap_end(
            &mut cfgs,
            &arena,
            &crate::mgmt_tunnel::ApEnd {
                access_point_addr: parse_ip(&t.access_point_tunnel_addr)?,
                main_addr: parse_ip(&t.main_tunnel_addr)?,
                main_public_key: &b64(by.main_key.as_bytes()),
                main_endpoint_host: &endpoint,
                main_endpoint_port: t.main_listen_port,
                preshared_key: &b64(&by.preshared_key),
                private_key: &b64(key.as_ref()),
            },
        )?;
        dump_all("/etc/config", cfgs).await?;
    }
    let mut role = access_points::load_role();
    role.role = RouterRole::AccessPoint;
    role.main_endpoint = Some(endpoint);
    role.main_key = Some(b64(by.main_key.as_bytes()));
    role.main_address = Some(t.main_tunnel_addr.clone());
    role.name = Some(t.access_point.clone());
    role.uplink = Some(uplink.clone());
    role.generation = 0;
    access_points::persist_role(&role).await?;
    if let Err(e) = crate::ap::lock_blank_root(std::path::Path::new(crate::auth::SHADOW_PATH)).await
    {
        tracing::error!("adoption: blank root password not locked: {e}");
    }
    if let Err(e) = crate::ap::sync_committed_bridge_filters(&uplink).await {
        tracing::error!("adoption: bridge filters not written: {e}");
    }
    match crate::ap::reload_all().await {
        Ok(()) => crate::ap::record_serving(false),
        Err(e) => tracing::error!("adoption: service reload failed: {e}"),
    }
    let _ =
        crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/sysntpd").arg("restart"))
            .await;
    crate::control::start();
    Ok(())
}

/// The board's first wired LAN port. Unlike the bridge, it keeps its MAC
/// address whichever role the router is in.
fn first_lan_port(board_json: &str) -> Option<String> {
    let board: serde_json::Value = serde_json::from_str(board_json).ok()?;
    let lan = &board["network"]["lan"];
    let mut ports = lan["ports"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str())
        .chain(lan["device"].as_str());
    ports
        .find(|p| !p.starts_with("wlan") && !p.starts_with("phy"))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_mac_comes_from_the_first_wired_lan_port() {
        let ports =
            r#"{"network":{"lan":{"ports":["wlan0","eth0","eth1"]},"wan":{"device":"eth2"}}}"#;
        assert_eq!(first_lan_port(ports).as_deref(), Some("eth0"));
        let device = r#"{"network":{"lan":{"device":"eth1"}}}"#;
        assert_eq!(first_lan_port(device).as_deref(), Some("eth1"));
        assert_eq!(first_lan_port(r#"{"network":{}}"#), None);
        assert_eq!(first_lan_port("not json"), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_password_ends_waiting_with_no_main_router_sending() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut buf = vec![0u8; MAX_DATAGRAM];
        let checks = std::sync::atomic::AtomicUsize::new(0);
        let adoptable = || checks.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 2;
        let received = tokio::time::timeout(
            ADOPTABLE_CHECK_EVERY * 4,
            next_message(&socket, &mut buf, "lo", adoptable),
        )
        .await
        .expect("a silent uplink must not keep a router with a password waiting");
        assert!(matches!(received, Received::NotAdoptable));
        assert_eq!(checks.into_inner(), 3);
    }

    #[tokio::test]
    async fn candidate_rule_is_added_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("network"), "").unwrap();
        std::fs::write(
            dir.path().join("firewall"),
            "config zone\n\toption name 'wan'\n\tlist network 'wan'\n\toption input 'REJECT'\n\
             \toption output 'ACCEPT'\n\toption forward 'REJECT'\n",
        )
        .unwrap();
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "firewall"])
            .await
            .unwrap();
        assert!(ensure_candidate_firewall_rule(&mut cfgs).unwrap());
        assert!(!ensure_candidate_firewall_rule(&mut cfgs).unwrap());
        let rule = cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| s.get::<FirewallRule>().ok())
            .find(|r| r.name == CANDIDATE_RULE_NAME)
            .unwrap();
        assert_eq!(rule.src, "wan");
        assert_eq!(rule.dest_port.as_deref(), Some("8719"));
        assert_eq!(rule.family.as_deref(), Some("ipv6"));
    }

    #[tokio::test]
    async fn the_candidate_rule_is_removed_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("network"), "").unwrap();
        std::fs::write(dir.path().join("firewall"), "").unwrap();
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "firewall"])
            .await
            .unwrap();
        assert!(ensure_candidate_firewall_rule(&mut cfgs).unwrap());
        dump_all(dir.path(), cfgs).await.unwrap();
        assert!(remove_candidate_rule_at(dir.path()).await.unwrap());
        assert!(!remove_candidate_rule_at(dir.path()).await.unwrap());
        let firewall = std::fs::read_to_string(dir.path().join("firewall")).unwrap();
        assert!(!firewall.contains(CANDIDATE_RULE_NAME), "{firewall}");
    }

    #[tokio::test]
    async fn a_generated_code_survives_listener_restarts_and_readoption() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("adoption-code.json");
        let path = path.to_str().unwrap();
        let (_, has_sticker, code) = candidate_secret(
            Err(Error::new(eyre!("no EEPROM"), ErrorKind::Filesystem)),
            path,
        )
        .await
        .unwrap();
        assert!(!has_sticker);
        assert_eq!(code.as_ref().map(|c| c.len()), Some(super::super::CODE_LEN));
        let (_, has_sticker, sticker_code) = candidate_secret(Ok(Some("sticker".into())), path)
            .await
            .unwrap();
        assert!(has_sticker && sticker_code.is_none());
        let (_, has_sticker, again) = candidate_secret(Ok(None), path).await.unwrap();
        assert!(!has_sticker);
        assert_eq!(again, code);
    }

    #[tokio::test]
    async fn wan_device_resolves_from_configs() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("network"),
            "config interface 'wan'\n\toption device 'eth1'\n\toption proto 'dhcp'\n\n\
             config interface 'lan'\n\toption device 'br-lan.1'\n\toption proto 'static'\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("firewall"),
            "config zone\n\toption name 'lan'\n\tlist network 'lan'\n\toption input 'ACCEPT'\n\
             \toption output 'ACCEPT'\n\toption forward 'ACCEPT'\n",
        )
        .unwrap();
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["network", "firewall"])
            .await
            .unwrap();
        assert_eq!(wan_device(&cfgs).as_deref(), Some("eth1"));
    }
}
