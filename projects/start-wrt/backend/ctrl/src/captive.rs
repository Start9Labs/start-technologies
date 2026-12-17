use std::fs;
use std::future::ready;
use std::io;
use std::net::IpAddr;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::extract::Request;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Router;
use futures::{Stream, TryStreamExt};
use inotify::{EventMask, Inotify, WatchMask};
use startos::net::http::request_authority;
use tokio::io::AsyncWriteExt;

use crate::prelude::*;
use crate::ssl::ROUTER_HOSTNAME;

const CAPTIVE_CONF_NAME: &str = "captive-portal.conf";
const CAPTIVE_LOCK_PATH: &str = "/var/lock/startwrt-captive.lock";

fn captive_content(lan: std::net::Ipv4Addr) -> String {
    format!("address=/#/{lan}\naddress=/#/::\ndhcp-option=114,http://{lan}/\n")
}

/// The LAN's address, else the factory default.
async fn lan_address() -> std::net::Ipv4Addr {
    let lan = async {
        let bytes = uciedit::read_all("/etc/config", &["network"]).await.ok()?;
        let arena = uciedit::Arena::new();
        let cfgs = bytes.parse(&arena).ok()?;
        crate::profiles::get_lan_ip(&cfgs)
    };
    lan.await.unwrap_or(std::net::Ipv4Addr::new(192, 168, 0, 1))
}

/// Caches configured DNS hijacking, independently of dnsmasq process availability.
static ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Outside `inet fw4`, which fw4 reloads replace.
const BLOCK_RULESET: &str = "\
table inet startwrt_captive
delete table inet startwrt_captive
table inet startwrt_captive {
\tchain forward {
\t\ttype filter hook forward priority filter - 10; policy accept;
\t\tmeta l4proto tcp reject with tcp reset
\t\treject with icmpx type admin-prohibited
\t}
\tchain dstnat {
\t\ttype nat hook prerouting priority dstnat - 10; policy accept;
\t\tmeta l4proto { tcp, udp } th dport 53 redirect to :53
\t}
}
";

const UNBLOCK_RULESET: &str = "\
table inet startwrt_captive
delete table inet startwrt_captive
";

/// Includes the configured LAN instance while its process is restarting.
fn find_dnsmasq_conf_dir() -> Result<(String, String), Error> {
    lan_instance(crate::devices::generated_dnsmasq_instance_option(
        "conf-dir",
    ))
    .ok_or_else(|| {
        Error::new(
            eyre!("no dnsmasq conf-dir found in /var/etc/dnsmasq.conf.*"),
            ErrorKind::NotFound,
        )
    })
}

/// The LAN profile's instance, else OpenWrt's unnamed one, which serves the
/// LAN while no profile instance exists.
fn lan_instance(mut instances: Vec<(String, String)>) -> Option<(String, String)> {
    instances.sort_by_key(|(name, _)| match name.as_str() {
        "dns_lan" => 0,
        name if name.starts_with("cfg") => 1,
        _ => 2,
    });
    instances.into_iter().next()
}

fn active_instances(instances: Vec<(String, String)>) -> Vec<(String, String)> {
    instances
        .into_iter()
        .filter(|(_, dir)| Path::new(dir).join(CAPTIVE_CONF_NAME).exists())
        .collect()
}

/// Includes a drop-in left on the previous LAN-serving instance.
pub fn is_captive_portal_active() -> bool {
    !active_instances(crate::devices::generated_dnsmasq_instance_option(
        "conf-dir",
    ))
    .is_empty()
}

pub async fn enable_captive_portal() -> Result<(), Error> {
    let _lock = startos::util::FileLock::new(CAPTIVE_LOCK_PATH, true).await?;
    apply_ruleset(BLOCK_RULESET).await?;
    enable_dns_hijack().await
}

async fn enable_dns_hijack() -> Result<(), Error> {
    let (instance, dir) = find_dnsmasq_conf_dir()?;
    let conf = Path::new(&dir).join(CAPTIVE_CONF_NAME);

    if !Path::new(&dir).exists() {
        fs::create_dir_all(&dir)
            .map_err(|e| Error::new(eyre!("failed to create {dir}: {e}"), ErrorKind::Filesystem))?;
    }

    let content = captive_content(lan_address().await);
    let changed = fs::read_to_string(&conf).ok().as_deref() != Some(content.as_str());
    if changed {
        fs::write(&conf, content).map_err(|e| {
            Error::new(
                eyre!("failed to write {}: {e}", conf.display()),
                ErrorKind::Filesystem,
            )
        })?;
    }
    ACTIVE.store(true, Ordering::Relaxed);

    if changed {
        restart_dnsmasq(&instance).await?;
    }
    Ok(())
}

async fn disable_dns_hijack() -> Result<(), Error> {
    let active = active_instances(crate::devices::generated_dnsmasq_instance_option(
        "conf-dir",
    ));
    for (_, dir) in &active {
        let conf = Path::new(dir).join(CAPTIVE_CONF_NAME);
        fs::remove_file(&conf).map_err(|e| {
            Error::new(
                eyre!("failed to remove {}: {e}", conf.display()),
                ErrorKind::Filesystem,
            )
        })?;
    }
    ACTIVE.store(false, Ordering::Relaxed);
    for (instance, _) in active {
        restart_dnsmasq(&instance).await?;
    }
    Ok(())
}

pub fn is_admin_password_set() -> Result<bool, Error> {
    Ok(crate::auth::read_root_hash(Path::new(crate::auth::SHADOW_PATH))?.is_some())
}

/// In normal mode, the portal follows whether an admin password is configured.
pub async fn ensure_captive_portal_state() -> Result<(), Error> {
    let _lock = startos::util::FileLock::new(CAPTIVE_LOCK_PATH, true).await?;
    let password_set = is_admin_password_set()?;
    let active = is_captive_portal_active();

    ACTIVE.store(active, Ordering::Relaxed);

    if password_set {
        let unblocked = apply_ruleset(UNBLOCK_RULESET).await;
        if active {
            tracing::info!("admin password set, disabling captive portal");
            disable_dns_hijack().await?;
        }
        unblocked?;
    } else {
        apply_ruleset(BLOCK_RULESET).await?;
        if !active {
            tracing::info!("no admin password set, enabling captive portal");
        }
        enable_dns_hijack().await?;
    }

    Ok(())
}

fn shadow_writes(path: &Path) -> io::Result<impl Stream<Item = io::Result<()>>> {
    let name = path.file_name().unwrap().to_owned();
    let inotify = Inotify::init()?;
    // BusyBox keeps the previous shadow inode linked as a backup.
    inotify.watches().add(
        path.parent().unwrap(),
        WatchMask::CLOSE_WRITE | WatchMask::MOVED_TO,
    )?;
    let events = inotify.into_event_stream([0; 1024])?;
    Ok(events
        .try_filter(move |event| {
            ready(
                event.mask.contains(EventMask::Q_OVERFLOW)
                    || event.name.as_deref() == Some(name.as_os_str()),
            )
        })
        .map_ok(|_| ()))
}

async fn reconcile_or_log() {
    if let Err(e) = ensure_captive_portal_state().await {
        tracing::error!("captive portal reconciliation failed: {e}");
    }
}

/// Awaits the boot reconcile before following password writes in the background.
pub async fn start_following_admin_password() {
    let changes = shadow_writes(Path::new(crate::auth::SHADOW_PATH));
    reconcile_or_log().await;
    let changes = match changes {
        Ok(changes) => changes,
        Err(e) => {
            tracing::error!("failed to watch {}: {e}", crate::auth::SHADOW_PATH);
            return;
        }
    };
    tokio::spawn(async move {
        if let Err(e) = changes
            .try_for_each(|()| async {
                reconcile_or_log().await;
                Ok(())
            })
            .await
        {
            tracing::error!("watching {}: {e}", crate::auth::SHADOW_PATH);
        }
    });
}

/// `router.lan` and address literals name the router.
pub(crate) fn serves(host: &str) -> bool {
    host.eq_ignore_ascii_case(ROUTER_HOSTNAME)
        || host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(host)
            .parse::<IpAddr>()
            .is_ok()
}

/// Sends a request for any name but the router's own to `router.lan` while the
/// portal is active.
pub fn redirect_to_router(router: Router) -> Router {
    router.layer(axum::middleware::from_fn(
        |req: Request, next: Next| async move {
            match respond(is_active(), &req) {
                Some(response) => response,
                None => next.run(req).await,
            }
        },
    ))
}

fn respond(active: bool, req: &Request) -> Option<Response> {
    if !active || request_authority(req).is_some_and(|authority| serves(authority.host())) {
        return None;
    }
    Some(
        (
            http::StatusCode::FOUND,
            [(http::header::LOCATION, format!("http://{ROUTER_HOSTNAME}/"))],
        )
            .into_response(),
    )
}

async fn apply_ruleset(ruleset: &str) -> Result<(), Error> {
    let nft_err = |e: std::io::Error| Error::new(eyre!("nft: {e}"), ErrorKind::Network);
    let mut child = tokio::process::Command::new("nft")
        .args(["-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(nft_err)?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(ruleset.as_bytes()).await.map_err(nft_err)?;
    }
    let output = child.wait_with_output().await.map_err(nft_err)?;
    if !output.status.success() {
        return Err(Error::new(
            eyre!(
                "nft exited {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ),
            ErrorKind::Network,
        ));
    }
    Ok(())
}

/// Reload ignores the drop-in, which lies outside the generated config. A
/// restart without an instance unregisters dnsmasq's interface triggers.
async fn restart_dnsmasq(instance: &str) -> Result<(), Error> {
    let status = crate::run_quiet_async(
        tokio::process::Command::new("/etc/init.d/dnsmasq").args(["restart", instance]),
    )
    .await
    .map_err(|e| {
        Error::new(
            eyre!("failed to restart dnsmasq instance {instance}: {e}"),
            ErrorKind::Network,
        )
    })?;

    if !status.success() {
        return Err(Error::new(
            eyre!(
                "dnsmasq instance {instance} restart failed (exit {})",
                status.code().unwrap_or(-1)
            ),
            ErrorKind::Network,
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_portal_points_at_the_lan() {
        assert_eq!(
            super::captive_content(std::net::Ipv4Addr::new(192, 168, 10, 1)),
            "address=/#/192.168.10.1\naddress=/#/::\ndhcp-option=114,http://192.168.10.1/\n"
        );
    }

    use axum::body::Body;

    use super::*;

    #[tokio::test]
    async fn observes_replacements_without_the_old_inode_being_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let shadow = dir.path().join("shadow");
        let set = dir.path().join("shadow-set");
        let cleared = dir.path().join("shadow-cleared");
        fs::write(&shadow, "root::0:0:99999:7:::\n").unwrap();
        fs::write(&set, "root:$6$salt$hash:0:0:99999:7:::\n").unwrap();
        fs::write(&cleared, "root::0:0:99999:7:::\n").unwrap();
        let mut changes = std::pin::pin!(shadow_writes(&shadow).unwrap());

        for (i, replacement) in [set, cleared].into_iter().enumerate() {
            fs::hard_link(&shadow, dir.path().join(format!("shadow-{i}"))).unwrap();
            fs::rename(replacement, &shadow).unwrap();
            assert_eq!(
                tokio::time::timeout(std::time::Duration::from_secs(3), changes.try_next())
                    .await
                    .expect("shadow replacement did not wake the watch")
                    .unwrap(),
                Some(()),
            );
        }
    }

    #[test]
    fn dropins_remain_discoverable_when_the_lan_instance_changes() {
        let legacy = tempfile::tempdir().unwrap();
        let current = tempfile::tempdir().unwrap();
        let instances = vec![
            ("cfg01411c".into(), legacy.path().to_str().unwrap().into()),
            ("dns_lan".into(), current.path().to_str().unwrap().into()),
        ];
        let legacy_conf = legacy.path().join(CAPTIVE_CONF_NAME);
        let current_conf = current.path().join(CAPTIVE_CONF_NAME);
        fs::write(
            &legacy_conf,
            captive_content("192.168.0.1".parse().unwrap()),
        )
        .unwrap();
        assert_eq!(lan_instance(instances.clone()).unwrap().0, "dns_lan");
        assert_eq!(active_instances(instances.clone())[0].0, "cfg01411c");

        fs::write(
            &current_conf,
            captive_content("192.168.10.1".parse().unwrap()),
        )
        .unwrap();
        assert_eq!(active_instances(instances.clone()).len(), 2);
        fs::remove_file(legacy_conf).unwrap();
        assert_eq!(active_instances(instances.clone())[0].0, "dns_lan");
        fs::remove_file(current_conf).unwrap();
        assert!(active_instances(instances).is_empty());
    }

    fn request(uri: &str, host: Option<&str>) -> Request {
        let mut req = Request::builder().uri(uri).body(Body::empty()).unwrap();
        if let Some(host) = host {
            req.headers_mut()
                .insert(http::header::HOST, host.parse().unwrap());
        }
        req
    }

    #[test]
    fn the_hijack_targets_the_lan_instance_whatever_the_listing_order() {
        let inst = |name: &str| (name.to_string(), format!("/tmp/dnsmasq.{name}.d"));
        assert_eq!(
            lan_instance(vec![inst("dns_guest"), inst("cfg01411c"), inst("dns_lan")]),
            Some(inst("dns_lan"))
        );
        assert_eq!(
            lan_instance(vec![inst("dns_guest"), inst("cfg01411c")]),
            Some(inst("cfg01411c"))
        );
        assert_eq!(
            lan_instance(vec![inst("cfg01411c")]),
            Some(inst("cfg01411c"))
        );
        assert_eq!(lan_instance(Vec::new()), None);
    }

    #[test]
    fn the_router_is_served_by_name_and_by_address() {
        for host in [
            "router.lan",
            "ROUTER.LAN",
            "router.lan:80",
            "192.168.0.1",
            "192.168.0.1:443",
            "[fd12:3456:789a::1]",
            "[fd12:3456:789a::1]:443",
        ] {
            assert!(respond(true, &request("/", Some(host))).is_none(), "{host}");
        }
    }

    #[test]
    fn every_other_name_is_sent_to_the_router() {
        for host in [
            "apple.com",
            "captive.apple.com",
            "connectivitycheck.gstatic.com:80",
            "www.msftconnecttest.com",
        ] {
            let response = respond(true, &request("/hotspot-detect.html?x=1", Some(host))).unwrap();
            assert_eq!(response.status(), http::StatusCode::FOUND, "{host}");
            assert_eq!(
                response.headers()[http::header::LOCATION],
                "http://router.lan/",
                "{host}"
            );
        }
        assert!(respond(true, &request("/", None)).is_some());
    }

    #[test]
    fn an_absolute_uri_outranks_the_host_header() {
        assert!(respond(true, &request("http://router.lan/rpc/v1", None)).is_none());
        assert!(respond(true, &request("http://apple.com/", Some("router.lan"))).is_some());
    }

    #[test]
    fn an_inactive_portal_serves_every_name() {
        assert!(respond(false, &request("/", Some("apple.com"))).is_none());
        assert!(respond(false, &request("/", None)).is_none());
    }

    #[test]
    fn sni_follows_the_same_rule() {
        assert!(serves("router.lan"));
        assert!(serves("192.168.0.1"));
        assert!(!serves("apple.com"));
        assert!(!serves("lan"));
        assert!(!serves(""));
    }
}
