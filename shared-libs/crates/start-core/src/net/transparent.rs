//! Source-preserving transparent egress for the SNI demux and the tunnel DNS relay.
//!
//! Upstream sockets bind the client address. Policy routing returns backend
//! replies to the local transparent socket without terminating TLS.

use std::net::{SocketAddr, SocketAddrV4};

use tokio::net::{TcpSocket, TcpStream, UdpSocket};
use tokio::process::Command;

#[cfg(target_os = "linux")]
use crate::net::utils::default_keepalive;
use crate::prelude::*;
use crate::util::Invoke;

/// Firewall mark for transparent reply diversion.
pub const DIVERT_MARK: u32 = 0x0054_0001;
/// Default policy-routing table for diverted replies. Above StartWRT's
/// VLAN-tag table range.
pub const DIVERT_TABLE: u32 = 5344;

/// Host-specific reply-diversion policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DivertConfig {
    /// Routing table for the local-delivery default route.
    pub route_table: u32,
    /// Priority of the fwmark policy rule.
    pub rule_priority: u32,
    /// Whether matching preserves unrelated firewall-mark bits.
    pub masked_fwmark: bool,
    /// Whether this process manages the nftables marking rule.
    pub manage_nft: bool,
}

impl Default for DivertConfig {
    fn default() -> Self {
        DivertConfig {
            route_table: DIVERT_TABLE,
            rule_priority: crate::net::DIVERT_RULE_PRIORITY,
            masked_fwmark: false,
            manage_nft: true,
        }
    }
}

static DIVERT_CONFIG: std::sync::OnceLock<DivertConfig> = std::sync::OnceLock::new();

/// Installs diversion policy before first use.
/// Returns the rejected value when policy was already installed.
pub fn set_divert_config(cfg: DivertConfig) -> Result<(), DivertConfig> {
    DIVERT_CONFIG.set(cfg)
}

fn divert_config() -> &'static DivertConfig {
    DIVERT_CONFIG.get_or_init(DivertConfig::default)
}

fn fwmark_arg(cfg: &DivertConfig) -> String {
    if cfg.masked_fwmark {
        format!("{DIVERT_MARK:#x}/{DIVERT_MARK:#x}")
    } else {
        format!("{DIVERT_MARK:#x}")
    }
}

/// False when the kernel lacks IPv6.
fn loopback_ipv6_enabled() -> bool {
    std::fs::read_to_string("/proc/sys/net/ipv6/conf/lo/disable_ipv6")
        .is_ok_and(|disabled| disabled.trim() != "1")
}

/// Nftables rules marking transparent-socket replies for local delivery.
pub fn divert_mark_rule() -> String {
    [
        divert_mark_rule_family("ip"),
        divert_mark_rule_family("ip6"),
    ]
    .concat()
}

fn divert_mark_rule_family(family: &str) -> String {
    format!(
        "add rule {family} startos mangle_prerouting meta l4proto tcp socket transparent 1 meta mark set {DIVERT_MARK:#010x} comment \"sni-divert\"\n"
    )
}

/// Opens an unbound socket configured for source-preserving egress.
/// Both addresses must use the same IP family.
#[cfg(target_os = "linux")]
pub fn transparent_socket(client: SocketAddr, target: SocketAddr) -> std::io::Result<TcpSocket> {
    let sock = match (client, target) {
        (SocketAddr::V4(_), SocketAddr::V4(_)) => {
            let sock = TcpSocket::new_v4()?;
            socket2::SockRef::from(&sock).set_ip_transparent_v4(true)?;
            sock
        }
        (SocketAddr::V6(_), SocketAddr::V6(_)) => {
            let sock = TcpSocket::new_v6()?;
            socket2::SockRef::from(&sock).set_ip_transparent_v6(true)?;
            sock
        }
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("transparent egress needs one family: client {client}, target {target}"),
            ));
        }
    };
    {
        let sref = socket2::SockRef::from(&sock);
        sref.set_reuse_address(true)?;
        if let Err(e) = sref.set_tcp_keepalive(&default_keepalive()) {
            tracing::debug!("transparent egress keepalive: {e}");
        }
    }
    Ok(sock)
}

#[cfg(not(target_os = "linux"))]
pub fn transparent_socket(_client: SocketAddr, _target: SocketAddr) -> std::io::Result<TcpSocket> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "IP_TRANSPARENT transparent egress is Linux-only",
    ))
}

/// Opens an upstream connection bound to the client source address.
/// Both addresses must use the same IP family.
pub async fn transparent_connect(
    client: SocketAddr,
    target: SocketAddr,
) -> std::io::Result<TcpStream> {
    let sock = transparent_socket(client, target)?;
    sock.bind(client)?;
    sock.connect(target).await
}

/// Opens a UDP socket bound to the client source address and connected to the target.
/// Replies reach it once [`ensure_udp_divert_infra`] has run.
#[cfg(target_os = "linux")]
pub fn transparent_udp(client: SocketAddrV4, target: SocketAddrV4) -> std::io::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};

    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    // IP_TRANSPARENT must precede bind.
    sock.set_ip_transparent_v4(true)?;
    sock.set_nonblocking(true)?;
    sock.bind(&SocketAddr::V4(client).into())?;
    sock.connect(&SocketAddr::V4(target).into())?;
    UdpSocket::from_std(sock.into())
}

/// Unsupported non-Linux implementation for cross-platform builds.
#[cfg(not(target_os = "linux"))]
pub fn transparent_udp(_client: SocketAddrV4, _target: SocketAddrV4) -> std::io::Result<UdpSocket> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "IP_TRANSPARENT transparent egress is Linux-only",
    ))
}

/// Nftables comment identifying the IPv4 UDP reply-marking rule.
const UDP_DIVERT_COMMENT: &str = "udp-divert";

fn udp_divert_mark_rule() -> String {
    format!(
        "add rule ip startos mangle_prerouting meta l4proto udp socket transparent 1 meta mark set {DIVERT_MARK:#010x} comment \"{UDP_DIVERT_COMMENT}\"\n"
    )
}

/// Reconciles [`ensure_divert_infra`] plus the IPv4 UDP marking rule.
/// Returns whether any missing rule was restored.
pub async fn ensure_udp_divert_infra() -> Result<bool, Error> {
    let mut repaired = ensure_divert_infra().await?;
    if !divert_config().manage_nft {
        return Ok(repaired);
    }
    let _guard = DIVERT_ASSERT.lock().await;
    let chain = Command::new("nft")
        .args(["list", "chain", "ip", "startos", "mangle_prerouting"])
        .invoke(ErrorKind::Network)
        .await
        .unwrap_or_default();
    if !String::from_utf8_lossy(&chain).contains(UDP_DIVERT_COMMENT) {
        Command::new("nft")
            .args(["-f", "-"])
            .input(Some(&mut std::io::Cursor::new(udp_divert_mark_rule())))
            .invoke(ErrorKind::Network)
            .await?;
        repaired = true;
    }
    Ok(repaired)
}

/// Whether installed diversion covers IPv6. `None` until installed.
static DIVERT_INFRA_IPV6: tokio::sync::Mutex<Option<bool>> = tokio::sync::Mutex::const_new(None);

/// Installs diversion unless it already covers every enabled family.
pub async fn ensure_divert_infra_once() -> Result<(), Error> {
    let mut covers_ipv6 = DIVERT_INFRA_IPV6.lock().await;
    if *covers_ipv6 != Some(true) {
        let ipv6 = loopback_ipv6_enabled();
        if *covers_ipv6 != Some(ipv6) {
            divert_infra(ipv6).await?;
            *covers_ipv6 = Some(ipv6);
        }
    }
    Ok(())
}

static DIVERT_ASSERT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Reconciles policy-routing and optional nftables rules.
/// Returns whether any missing rule was restored.
pub async fn ensure_divert_infra() -> Result<bool, Error> {
    divert_infra(loopback_ipv6_enabled()).await
}

async fn divert_infra(ipv6: bool) -> Result<bool, Error> {
    let _guard = DIVERT_ASSERT.lock().await;
    let cfg = divert_config();
    let mut repaired = false;
    let table = cfg.route_table.to_string();
    let priority = cfg.rule_priority.to_string();
    let fwmark = fwmark_arg(cfg);

    let families = [("-4", "0.0.0.0/0", "ip")]
        .into_iter()
        .chain(ipv6.then_some(("-6", "::/0", "ip6")));
    for (flag, default_route, family) in families {
        Command::new("ip")
            .args([
                flag,
                "route",
                "replace",
                "local",
                default_route,
                "dev",
                "lo",
                "table",
                &table,
            ])
            .invoke(ErrorKind::Network)
            .await?;

        // Divert replies before per-interface symmetric-return rules.
        let rules = Command::new("ip")
            .args([flag, "rule", "list"])
            .invoke(ErrorKind::Network)
            .await
            .unwrap_or_default();
        if !String::from_utf8_lossy(&rules).contains(&format!("lookup {table}")) {
            Command::new("ip")
                .args([
                    flag, "rule", "add", "fwmark", &fwmark, "lookup", &table, "priority", &priority,
                ])
                .invoke(ErrorKind::Network)
                .await?;
            repaired = true;
        }

        // Install marking only when the host firewall does not own it.
        if !cfg.manage_nft {
            continue;
        }
        let chain = Command::new("nft")
            .args(["list", "chain", family, "startos", "mangle_prerouting"])
            .invoke(ErrorKind::Network)
            .await
            .unwrap_or_default();
        if !String::from_utf8_lossy(&chain).contains("sni-divert") {
            Command::new("nft")
                .args(["-f", "-"])
                .input(Some(&mut std::io::Cursor::new(divert_mark_rule_family(
                    family,
                ))))
                .invoke(ErrorKind::Network)
                .await?;
            repaired = true;
        }
    }

    Ok(repaired)
}

/// Logs each repair and each change between re-assert success and failure.
pub struct DivertRepairLog {
    owner: &'static str,
    healthy: bool,
}

impl DivertRepairLog {
    pub fn new(owner: &'static str) -> Self {
        DivertRepairLog {
            owner,
            healthy: true,
        }
    }

    pub fn record(&mut self, reasserted: Result<bool, Error>) {
        let owner = self.owner;
        match &reasserted {
            Ok(true) => {
                tracing::warn!("{owner} reply-path divert infra was missing; re-installed")
            }
            Ok(false) if !self.healthy => {
                tracing::info!("{owner} reply-path divert re-assert recovered")
            }
            Err(e) if self.healthy => {
                tracing::warn!("{owner} reply-path divert re-assert failed: {e}")
            }
            _ => {}
        }
        self.healthy = reasserted.is_ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_matches_legacy_behavior() {
        let cfg = DivertConfig::default();
        assert_eq!(cfg.route_table, DIVERT_TABLE);
        assert_eq!(cfg.rule_priority, 49);
        assert_eq!(fwmark_arg(&cfg), format!("{DIVERT_MARK:#x}"));
        assert!(cfg.manage_nft);
    }

    #[test]
    fn udp_divert_rule_marks_transparent_udp_replies() {
        assert_eq!(
            udp_divert_mark_rule(),
            "add rule ip startos mangle_prerouting meta l4proto udp socket transparent 1 meta mark set 0x00540001 comment \"udp-divert\"\n"
        );
    }

    #[test]
    fn masked_fwmark_matches_or_set_marks() {
        let cfg = DivertConfig {
            masked_fwmark: true,
            ..DivertConfig::default()
        };
        assert_eq!(fwmark_arg(&cfg), "0x540001/0x540001");
    }
}
