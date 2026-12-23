use std::future::Future;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, Ordering};

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{from_fn_with_state, Next};
use axum::response::IntoResponse;
use axum::Router;
use color_eyre::eyre::eyre;
use startos::net::web_server::TcpMetadata;

use crate::bins::daemon::WebserverListener;
use crate::lan::LAN_INTERFACE;
use crate::peer::{route_device, Network, PeerNetworks};
use crate::reservations::profile_of;
use crate::{CtrlContext, Error, ErrorKind, ServerContext};

pub(crate) fn restrict_plain_http(router: Router, ctx: ServerContext) -> Router {
    router.layer(from_fn_with_state(
        ctx,
        |State(ctx): State<ServerContext>, req: Request, next: Next| async move {
            let tcp = req.extensions().get::<TcpMetadata>().copied();
            if req.extensions().get::<WebserverListener>() == Some(&WebserverListener::Http)
                && !admits(&ctx, tcp).await
            {
                return StatusCode::FORBIDDEN.into_response();
            }
            next.run(req).await
        },
    ))
}

/// IPv4 management stays restricted when SNI rules outlive their listeners.
pub(crate) async fn admits(ctx: &impl CtrlContext, tcp: Option<TcpMetadata>) -> bool {
    let Some(tcp) = tcp else { return false };
    let IpAddr::V4(peer) = tcp.peer_addr.ip().to_canonical() else {
        // SNI admission rules are IPv4-only.
        return true;
    };
    if peer.is_loopback() {
        return true;
    }
    admits_ipv4(ctx, peer).await.unwrap_or_else(|e| {
        tracing::warn!("reading IPv4 management access policy failed: {e}");
        false
    })
}

async fn admits_ipv4(ctx: &impl CtrlContext, peer: Ipv4Addr) -> Result<bool, Error> {
    admits_ipv4_routed(ctx, peer, crate::adopt::guest_flag(), |peer| {
        route_device(peer.into())
    })
    .await
}

/// Managed off-subnet peers require an identified route device.
async fn admits_ipv4_routed<R: Future<Output = Option<String>>>(
    ctx: &impl CtrlContext,
    peer: Ipv4Addr,
    guest_mode: &AtomicBool,
    route: impl FnOnce(Ipv4Addr) -> R,
) -> Result<bool, Error> {
    let networks = PeerNetworks::read(ctx).await?;
    // The stock firewall governs unadopted installs without profiles.
    let unadopted = guest_mode.load(Ordering::Relaxed) && !networks.has_profile_config;
    if unadopted || networks.awaits_admin {
        return Ok(true);
    }
    // Configured non-Admin subnets stay blocked during bridge changes.
    if let Some(profile) = profile_of(&networks.profiles, peer) {
        return Ok(profile.interface == LAN_INTERFACE);
    }
    let device = route(peer)
        .await
        .ok_or_else(|| Error::new(eyre!("no route back to {peer}"), ErrorKind::Network))?;
    Ok(match networks.behind(&device) {
        Network::Profile(profile) | Network::Vpn(profile) => profile.interface == LAN_INTERFACE,
        Network::Router | Network::Wan => true,
        Network::Unknown => false,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use rpc_toolkit::Context;

    use super::*;

    #[derive(Clone)]
    struct TestContext(PathBuf);

    impl Context for TestContext {}

    impl CtrlContext for TestContext {
        fn uci_root(&self) -> PathBuf {
            self.0.clone()
        }

        fn effectful(&self) -> bool {
            false
        }
    }

    fn accepted(peer: &str) -> Option<TcpMetadata> {
        Some(TcpMetadata {
            peer_addr: peer.parse().unwrap(),
            local_addr: "203.0.113.7:443".parse().unwrap(),
        })
    }

    #[tokio::test]
    async fn management_rejects_guest_without_a_demux_listener() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        std::fs::write(
            dir.path().join("startwrt"),
            "\
config profile 'lan'
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '1'
config profile 'guest'
\toption fullname 'Guest'
\toption interface 'guest'
\toption vlan_tag '101'
",
        )
        .unwrap();
        for subnet in [101, 102] {
            std::fs::write(
                dir.path().join("network"),
                format!(
                    "\
config interface 'lan'
\toption device 'br-lan'
\toption proto 'static'
\toption ipaddr '192.168.0.1'
\toption netmask '255.255.255.0'
config interface 'guest'
\toption device 'br-lan.101'
\toption proto 'static'
\toption ipaddr '192.168.{subnet}.1'
\toption netmask '255.255.255.0'
"
                ),
            )
            .unwrap();
            assert!(admits(&ctx, accepted("192.168.0.50:55000")).await);
            let guest = accepted(&format!("[::ffff:192.168.{subnet}.50]:55000"));
            assert!(!admits(&ctx, guest).await);
        }
    }

    const ADMIN_PROFILE: &str = "\
config profile 'lan'
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '1'
";
    const ROUTER_NETWORKS: &str = "\
config interface 'lan'
\toption device 'br-lan'
\toption proto 'static'
\toption ipaddr '192.168.0.1'
\toption netmask '255.255.255.0'
config interface 'wan'
\toption device 'eth1'
\toption proto 'dhcp'
";

    #[tokio::test]
    async fn stock_management_uses_the_stock_firewall_until_profiles_are_configured() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        let policy = dir.path().join("startwrt");
        let network = dir.path().join("network");
        let guest_mode = AtomicBool::new(true);
        let peer = Ipv4Addr::new(192, 168, 0, 50);
        let stock_lan = |_| async { Some("br-lan".into()) };
        std::fs::write(&policy, "config install 'install'\n\toption mode 'apk'\n").unwrap();
        std::fs::write(&network, ROUTER_NETWORKS).unwrap();
        assert!(admits_ipv4_routed(&ctx, peer, &guest_mode, stock_lan)
            .await
            .unwrap());

        std::fs::write(&policy, ADMIN_PROFILE).unwrap();
        std::fs::write(&network, "").unwrap();
        assert!(!admits_ipv4_routed(&ctx, peer, &guest_mode, stock_lan)
            .await
            .unwrap());

        std::fs::write(&network, ROUTER_NETWORKS).unwrap();
        let unmanaged = Ipv4Addr::new(192, 168, 2, 50);
        let other_bridge = |_| async { Some("br-other".into()) };
        for guest in [true, false] {
            guest_mode.store(guest, Ordering::Relaxed);
            assert!(
                admits_ipv4_routed(&ctx, peer, &guest_mode, stock_lan)
                    .await
                    .unwrap(),
                "Admin, guest mode {guest}"
            );
            assert!(
                !admits_ipv4_routed(&ctx, unmanaged, &guest_mode, other_bridge)
                    .await
                    .unwrap(),
                "unknown bridge, guest mode {guest}"
            );
        }
    }

    #[tokio::test]
    async fn a_peer_off_every_profile_subnet_takes_its_route_devices_access() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        let policy = dir.path().join("startwrt");
        let network = dir.path().join("network");
        std::fs::write(
            &policy,
            format!(
                "{ADMIN_PROFILE}config profile 'guest'
\toption fullname 'Guest'
\toption interface 'guest'
\toption vlan_tag '101'
config vpn_server
\toption interface 'wg_lan'
\toption profile_interface 'lan'
\toption label 'Home'
\toption listen_port '51820'
\toption endpoint 'vpn.example.com'
config vpn_server
\toption interface 'wg_guest'
\toption profile_interface 'guest'
\toption label 'Visitors'
\toption listen_port '51821'
\toption endpoint 'vpn.example.com'
"
            ),
        )
        .unwrap();
        std::fs::write(
            &network,
            format!(
                "{ROUTER_NETWORKS}config interface 'guest'
\toption device 'br-lan.101'
\toption proto 'static'
\toption ipaddr '192.168.101.1'
\toption netmask '255.255.255.0'
config interface 'wg_lan'
\toption proto 'wireguard'
config interface 'wg_guest'
\toption proto 'wireguard'
"
            ),
        )
        .unwrap();
        let guest_mode = AtomicBool::new(false);
        for (peer, device, admitted) in [
            ("10.50.0.5", "br-lan.101", false),
            ("10.60.0.5", "br-lan", true),
            ("10.0.0.50", "br-lan", true),
            ("192.168.150.50", "br-lan.101", false),
            ("10.70.0.5", "br-lan.300", false),
            ("10.8.1.2", "wg_guest", false),
            ("10.8.0.2", "wg_lan", true),
            ("198.51.100.7", "eth1", true),
            ("198.51.100.7", "pppoe-wan", true),
            ("198.51.100.8", "wg_out", false),
            ("203.0.113.7", "lo", true),
            ("192.168.101.50", "br-lan", false),
        ] {
            let routed = admits_ipv4_routed(&ctx, peer.parse().unwrap(), &guest_mode, |_| async {
                Some(device.to_string())
            })
            .await
            .unwrap();
            assert_eq!(routed, admitted, "{peer} via {device}");
        }
        let peer = "10.50.0.5".parse().unwrap();
        assert!(
            admits_ipv4_routed(&ctx, peer, &guest_mode, |_| async { None })
                .await
                .is_err()
        );

        std::fs::write(network, ROUTER_NETWORKS).unwrap();
        std::fs::write(policy, ADMIN_PROFILE).unwrap();
        for peer in ["192.168.101.50", "10.8.1.2"] {
            let retired_vpn =
                admits_ipv4_routed(&ctx, peer.parse().unwrap(), &guest_mode, |_| async {
                    Some("wg_guest".into())
                });
            assert!(!retired_vpn.await.unwrap(), "{peer} via retired VPN");
        }
    }

    #[tokio::test]
    async fn an_unreadable_profile_policy_keeps_loopback_recovery() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("network")).unwrap();
        let ctx = TestContext(dir.path().to_path_buf());
        assert!(!admits(&ctx, accepted("192.168.101.50:55000")).await);
        assert!(admits(&ctx, accepted("127.0.0.1:55000")).await);
    }
}
