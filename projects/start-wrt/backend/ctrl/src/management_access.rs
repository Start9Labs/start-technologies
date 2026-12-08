use std::net::{IpAddr, Ipv4Addr};

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{from_fn_with_state, Next};
use axum::response::IntoResponse;
use axum::Router;
use startos::net::web_server::TcpMetadata;
use uciedit::Arena;

use crate::bins::daemon::WebserverListener;
use crate::lan::LAN_INTERFACE;
use crate::port_control::{read_lan_addrs, LanAddr};
use crate::profiles::Lookup;
use crate::reservations::{profile_networks, profile_of};
use crate::{CtrlContext, Error, ServerContext};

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

/// Non-Admin profiles stay blocked while their bridges are recreated.
async fn admits_ipv4(ctx: &impl CtrlContext, peer: Ipv4Addr) -> Result<bool, Error> {
    let bytes = uciedit::read_all(ctx.uci_root(), &["network", "startwrt"]).await?;
    let admin_device = {
        let arena = Arena::new();
        let cfgs = bytes.parse(&arena)?;
        let lookup = Lookup::parse(ctx.clone(), &cfgs)?;
        let networks = profile_networks(&cfgs, &lookup);
        if let Some(profile) = profile_of(&networks, peer) {
            return Ok(profile.interface == LAN_INTERFACE);
        }
        networks
            .into_iter()
            .find(|profile| profile.interface == LAN_INTERFACE)
            .map(|profile| profile.device)
    };
    let live = read_lan_addrs().await?;
    Ok(admits_on_live_bridges(peer, admin_device.as_deref(), &live))
}

/// Secondary Admin subnets share the bridge's management access.
fn admits_on_live_bridges(peer: Ipv4Addr, admin: Option<&str>, bridges: &[LanAddr]) -> bool {
    bridges
        .iter()
        .filter(|addr| addr.network.contains(&peer))
        .all(|addr| Some(addr.device.as_str()) == admin)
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

    #[test]
    fn live_admission_follows_the_bridge_across_secondary_addresses() {
        let bridges = [
            ("br-lan", "192.168.0.1/24"),
            ("br-lan", "10.0.0.1/24"),
            ("br-lan.101", "192.168.101.1/24"),
        ]
        .map(|(device, network)| LanAddr {
            device: device.into(),
            network: network.parse().unwrap(),
        });
        let admin = Some("br-lan");
        for (peer, admitted) in [
            ("192.168.0.50", true),
            ("10.0.0.50", true),
            ("192.168.101.50", false),
            ("192.168.2.20", true),
        ] {
            assert_eq!(
                admits_on_live_bridges(peer.parse().unwrap(), admin, &bridges),
                admitted,
                "{peer}",
            );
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
