//! Access point adoption over the backhaul.
//!
//! A main router announces itself on the backhaul VLAN of its trunk ports with
//! an IPv6 link-local multicast. A candidate — a firmware image with no password
//! yet, or an access point no main router has adopted — answers with its
//! identity on its WAN port, or on its backhaul VLAN once it has been an access
//! point, which puts it on the main router's candidate list. The admin then
//! picks it and types its secret at the main router; the [`proof`] exchange runs
//! over the same link-local segment and, on success, both sides provision the
//! tunnel the main router dictated with the keys the exchange pinned and the
//! pre-shared key it derived. Nothing here crosses a router: link-local traffic
//! is confined to one segment.
//!
//! [`main_router`] is the adopting side, [`candidate`] the side being adopted.
//! The candidate accepts datagrams from that one port; the main router accepts
//! offers only from a candidate it has sent a hello to.

mod candidate;
mod main_router;
mod proof;

use std::net::{Ipv6Addr, SocketAddr, SocketAddrV6};

use imbl_value::Value;
pub use proof::{generate_code, Secret, TunnelSpec, ATTEMPT_LIMIT, CODE_LEN, COOLDOWN};
use proof::{Accept, Confirm, Hello, Offer, Reject};
use rpc_toolkit::{from_fn_async, from_fn_async_local, HandlerExt, ParentHandler};
use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;

use crate::access_points::{self, RouterRole};
use crate::prelude::*;
use crate::utils::HandlerExtSerde;
use crate::{CliContext, CtrlContext};

/// UDP port both sides listen on, link-local only.
pub const PORT: u16 = 8719;
const MAX_DATAGRAM: usize = 4096;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", content = "body", rename_all = "camelCase")]
enum Message {
    Announce,
    Present(Present),
    Hello(Hello),
    Offer(Offer),
    Confirm(Confirm),
    Accept(Accept),
    /// The main router has recorded the access point; the candidate may switch.
    Done,
    Reject(Reject),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Present {
    access_point_key: String,
    version: String,
    has_sticker: bool,
    /// What the router reports, to tell waiting routers apart.
    model: String,
    lan_mac: String,
    /// The public key of the management tunnel it holds, while a main router
    /// has adopted it; that main router does not list it as waiting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    adopted_key: Option<String>,
}

/// Starts the side of adoption this router's role calls for. A main router
/// announces and listens for candidates; an access point waits to be adopted
/// for as long as it is in the role, and so does a firmware image with no
/// password yet: a fresh or reset router that hears a main router on its uplink
/// joins it instead of becoming one. Once such a router gets a password it
/// stops waiting and starts announcing.
pub fn start() {
    match side(
        access_points::load_role().role,
        crate::adopt::is_image_install(),
        has_no_password(),
    ) {
        Side::Candidate => candidate::start(),
        Side::Main => spawn(|| async {
            candidate::remove_candidate_firewall_rule().await;
            run_main().await;
        }),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Side {
    Main,
    Candidate,
}

/// A package install is a candidate only in the access point role.
fn side(role: RouterRole, image_install: bool, no_password: bool) -> Side {
    match role {
        RouterRole::AccessPoint => Side::Candidate,
        RouterRole::Main if image_install && no_password => Side::Candidate,
        RouterRole::Main => Side::Main,
    }
}

/// Runs one side of adoption on a thread of its own: uciedit's `Arena` is
/// held across awaits (!Send).
fn spawn<F>(task: impl FnOnce() -> F + Send + 'static)
where
    F: std::future::Future<Output = ()>,
{
    if let Err(e) = std::thread::Builder::new()
        .name("adoption".into())
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("adoption runtime")
                .block_on(task())
        })
    {
        tracing::error!("adoption: failed to start its thread: {e}");
    }
}

async fn run_main() {
    if let Err(e) = main_router::run().await {
        tracing::error!("adoption: main router listener failed: {e}");
    }
}

pub(crate) fn has_no_password() -> bool {
    crate::auth::get_shadow_hash(std::path::Path::new(crate::auth::SHADOW_PATH), "root")
        .ok()
        .flatten()
        .is_none()
}

/// Whether this router may be adopted: an access point no main router holds,
/// one whose main router has been out of contact long enough to darken it,
/// or a firmware image that has no password. An access point removed while out
/// of contact never hears that it was, so it stays adoptable while dark.
fn adoptable() -> bool {
    let role = access_points::load_role();
    match role.role {
        RouterRole::AccessPoint => !role.is_adopted() || !crate::liveness::ap_status().0,
        RouterRole::Main => {
            side(
                role.role,
                crate::adopt::is_image_install(),
                has_no_password(),
            ) == Side::Candidate
        }
    }
}

async fn bind() -> Result<UdpSocket, Error> {
    let sock = socket2::Socket::new(
        socket2::Domain::IPV6,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )
    .with_kind(ErrorKind::Network)?;
    sock.set_only_v6(true).with_kind(ErrorKind::Network)?;
    sock.set_reuse_address(true).with_kind(ErrorKind::Network)?;
    sock.set_nonblocking(true).with_kind(ErrorKind::Network)?;
    sock.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, PORT)).into())
        .with_kind(ErrorKind::Network)?;
    UdpSocket::from_std(sock.into()).with_kind(ErrorKind::Network)
}

/// Whether a datagram comes from the adoption port of a link-local peer on
/// the interface the listener serves.
fn from_peer(src: &SocketAddrV6, scope: Option<u32>) -> bool {
    src.ip().is_unicast_link_local() && src.port() == PORT && Some(src.scope_id()) == scope
}

fn read_trimmed(path: &str) -> String {
    std::fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn encode(m: &Message) -> Vec<u8> {
    serde_json::to_vec(m).expect("Message serializes")
}

fn if_index(name: &str) -> Option<u32> {
    nix::net::if_::if_nametoindex(name).ok()
}

fn if_name(index: u32) -> Option<String> {
    std::fs::read_dir("/sys/class/net").ok()?.find_map(|e| {
        let e = e.ok()?;
        let n = std::fs::read_to_string(e.path().join("ifindex")).ok()?;
        (n.trim().parse::<u32>().ok()? == index).then(|| e.file_name().into_string().ok())?
    })
}

pub fn adoption<C: CtrlContext>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "candidates",
            from_fn_async(main_router::candidates)
                .with_display_serializable()
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "adopt",
            from_fn_async_local(main_router::adopt)
                .with_display_serializable()
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "code",
            from_fn_async(candidate::code)
                .with_metadata("authenticated", Value::Bool(false))
                .with_display_serializable()
                .with_call_remote::<CliContext>(),
        )
}

fn parse_ip(s: &str) -> Result<std::net::IpAddr, Error> {
    s.parse().map_err(|_| {
        Error::new(
            eyre!("invalid tunnel address '{s}'"),
            ErrorKind::InvalidRequest,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_package_install_waits_to_be_adopted_only_in_the_access_point_role() {
        assert_eq!(side(RouterRole::Main, false, true), Side::Main);
        assert_eq!(side(RouterRole::Main, false, false), Side::Main);
        assert_eq!(side(RouterRole::AccessPoint, false, false), Side::Candidate);
        assert_eq!(side(RouterRole::Main, true, true), Side::Candidate);
        assert_eq!(side(RouterRole::Main, true, false), Side::Main);
        assert_eq!(side(RouterRole::AccessPoint, true, false), Side::Candidate);
    }

    #[test]
    fn only_the_adoption_port_of_a_link_local_peer_on_the_served_interface_counts() {
        let ll: Ipv6Addr = "fe80::1".parse().unwrap();
        assert!(from_peer(&SocketAddrV6::new(ll, PORT, 0, 7), Some(7)));
        assert!(!from_peer(&SocketAddrV6::new(ll, PORT, 0, 8), Some(7)));
        assert!(!from_peer(&SocketAddrV6::new(ll, PORT, 0, 7), None));
        assert!(!from_peer(&SocketAddrV6::new(ll, 40000, 0, 7), Some(7)));
        let global: Ipv6Addr = "2001:db8::1".parse().unwrap();
        assert!(!from_peer(&SocketAddrV6::new(global, PORT, 0, 7), Some(7)));
    }

    #[test]
    fn messages_are_adjacently_tagged() {
        let s = serde_json::to_string(&Message::Announce).unwrap();
        assert_eq!(s, r#"{"type":"announce"}"#);
        let r = Message::Reject(Reject::NoExchange);
        let s = serde_json::to_string(&r).unwrap();
        assert_eq!(s, r#"{"type":"reject","body":{"reason":"noExchange"}}"#);
        assert!(matches!(
            serde_json::from_str::<Message>(&s).unwrap(),
            Message::Reject(Reject::NoExchange)
        ));
    }
}
