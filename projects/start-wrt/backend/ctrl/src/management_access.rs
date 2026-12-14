use std::future::Future;
use std::net::{IpAddr, Ipv4Addr};

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{from_fn_with_state, Next};
use axum::response::IntoResponse;
use axum::Router;
use color_eyre::eyre::eyre;
use startos::net::web_server::TcpMetadata;
use uciedit::Arena;

use crate::bins::daemon::WebserverListener;
use crate::lan::LAN_INTERFACE;
use crate::peer::{network_behind, route_device, Network};
use crate::profiles::Lookup;
use crate::reservations::{profile_networks, profile_of};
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
    admits_ipv4_routed(ctx, peer, |peer| route_device(peer.into())).await
}

/// A peer outside every profile subnet takes its route device's access.
async fn admits_ipv4_routed<R: Future<Output = Option<String>>>(
    ctx: &impl CtrlContext,
    peer: Ipv4Addr,
    route: impl FnOnce(Ipv4Addr) -> R,
) -> Result<bool, Error> {
    const POLICY: &[&str] = &["network", "startwrt"];
    // Configured subnets keep peers blocked while their bridge is recreated.
    {
        let bytes = uciedit::read_all(ctx.uci_root(), POLICY).await?;
        let arena = Arena::new();
        let cfgs = bytes.parse(&arena)?;
        let lookup = Lookup::parse(ctx.clone(), &cfgs)?;
        if let Some(profile) = profile_of(&profile_networks(&cfgs, &lookup), peer) {
            return Ok(profile.interface == LAN_INTERFACE);
        }
    }
    let device = route(peer)
        .await
        .ok_or_else(|| Error::new(eyre!("no route back to {peer}"), ErrorKind::Network))?;
    let bytes = uciedit::read_all(ctx.uci_root(), POLICY).await?;
    let arena = Arena::new();
    Ok(match network_behind(&bytes.parse(&arena)?, &device)? {
        Network::Profile(interface) | Network::Vpn(interface) => interface == LAN_INTERFACE,
        Network::Router | Network::Wan => true,
        Network::Unknown => !device.starts_with("br-"),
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

    #[tokio::test]
    async fn a_peer_off_every_profile_subnet_takes_its_route_devices_access() {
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
",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("network"),
            "\
config interface 'lan'
\toption device 'br-lan'
\toption proto 'static'
\toption ipaddr '192.168.0.1'
\toption netmask '255.255.255.0'
config interface 'guest'
\toption device 'br-lan.101'
\toption proto 'static'
\toption ipaddr '192.168.101.1'
\toption netmask '255.255.255.0'
config interface 'wg_lan'
\toption proto 'wireguard'
config interface 'wg_guest'
\toption proto 'wireguard'
config interface 'wan'
\toption device 'eth1'
\toption proto 'dhcp'
",
        )
        .unwrap();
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
            ("198.51.100.8", "wg_out", true),
            ("203.0.113.7", "lo", true),
            ("192.168.101.50", "br-lan", false),
        ] {
            let routed = admits_ipv4_routed(&ctx, peer.parse().unwrap(), |_| async {
                Some(device.to_string())
            })
            .await
            .unwrap();
            assert_eq!(routed, admitted, "{peer} via {device}");
        }
        let unrouted = admits_ipv4_routed(&ctx, "10.50.0.5".parse().unwrap(), |_| async { None });
        assert!(unrouted.await.is_err());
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
