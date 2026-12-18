//! Sets the clock when a wrong clock fails Secure (DoH) system DNS.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use hickory_server::net::runtime::TokioRuntimeProvider;
use hickory_server::resolver::config::{
    ConnectionConfig, LookupIpStrategy, NameServerConfig, ResolveHosts, ResolverConfig,
    ResolverOpts,
};
use hickory_server::resolver::Resolver;
use socket2::{Domain, Protocol, Socket, Type};
use uciedit::openwrt::Timeserver;
use uciedit::{parse_all, Arena, Configs};

use crate::dns::{get_system_dns_servers, serves_time_group, SMARTDNS_TIME_PORT};
use crate::prelude::*;

const NTPD: &str = "/usr/sbin/ntpd";
const NTP_PORT: u16 = 123;
const CHECK_INTERVAL: Duration = Duration::from_secs(30);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);
const UNCHECKED_LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);
/// `ntpd -q` gives up by itself within a minute.
const NTPD_TIMEOUT: Duration = Duration::from_secs(90);

/// Runs until ntpd reports a valid time or this sets the clock.
pub async fn run() {
    while !Path::new(crate::auth::TIME_VALID_PATH).exists() {
        match bootstrap(Path::new("/etc/config"), &SystemNet).await {
            Ok(true) => return,
            Ok(false) => {}
            Err(e) => tracing::warn!("Clock bootstrap could not read the NTP settings: {e}"),
        }
        tokio::time::sleep(CHECK_INTERVAL).await;
    }
}

trait Net {
    async fn resolves(&self, names: &[String]) -> bool;
    async fn resolve_unchecked(&self, names: &[String]) -> Vec<IpAddr>;
    async fn set_clock(&self, peers: &[IpAddr]) -> bool;
}

/// Sets the clock when the NTP servers resolve only through the time group.
/// Returns whether it set the clock.
async fn bootstrap(uci_root: &Path, net: &impl Net) -> Result<bool, Error> {
    let names = {
        let arena = Arena::new();
        let cfgs = parse_all(uci_root, &arena, &["startwrt", "system"]).await?;
        unchecked_time_servers(&cfgs)
    };
    if names.is_empty() || net.resolves(&names).await {
        return Ok(false);
    }
    let peers = net.resolve_unchecked(&names).await;
    if peers.is_empty() {
        return Ok(false);
    }
    Ok(net.set_clock(&peers).await)
}

/// sysntpd's servers. Empty unless SmartDNS serves the time group.
fn unchecked_time_servers(cfgs: &Configs) -> Vec<String> {
    if !serves_time_group(&get_system_dns_servers(cfgs)) {
        return Vec::new();
    }
    cfgs["system"]
        .sections
        .iter()
        .filter(|section| section.name().as_deref() == Some("ntp"))
        .filter_map(|section| section.get::<Timeserver>().ok())
        .filter(|ntp| ntp.enabled != Some(false))
        .flat_map(|ntp| ntp.server)
        .collect()
}

struct SystemNet;

impl Net for SystemNet {
    async fn resolves(&self, names: &[String]) -> bool {
        let lookups = names.iter().map(|name| {
            tokio::time::timeout(
                LOOKUP_TIMEOUT,
                tokio::net::lookup_host((name.as_str(), NTP_PORT)),
            )
        });
        futures::future::join_all(lookups)
            .await
            .into_iter()
            .any(|found| {
                found.is_ok_and(|found| found.is_ok_and(|mut found| found.next().is_some()))
            })
    }

    async fn resolve_unchecked(&self, names: &[String]) -> Vec<IpAddr> {
        let mut udp = ConnectionConfig::udp();
        let mut tcp = ConnectionConfig::tcp();
        udp.port = SMARTDNS_TIME_PORT;
        tcp.port = SMARTDNS_TIME_PORT;
        let config = ResolverConfig::from_parts(
            None,
            Vec::new(),
            vec![NameServerConfig::new(
                Ipv4Addr::LOCALHOST.into(),
                true,
                vec![udp, tcp],
            )],
        );
        let mut opts = ResolverOpts::default();
        opts.attempts = 1;
        opts.ip_strategy = LookupIpStrategy::Ipv4AndIpv6;
        opts.use_hosts_file = ResolveHosts::Never;
        let Ok(resolver) = Resolver::builder_with_config(config, TokioRuntimeProvider::default())
            .with_options(opts)
            .build()
        else {
            return Vec::new();
        };
        let lookups = names.iter().map(|name| {
            tokio::time::timeout(UNCHECKED_LOOKUP_TIMEOUT, resolver.lookup_ip(name.as_str()))
        });
        let mut peers = Vec::new();
        for found in futures::future::join_all(lookups).await {
            let Ok(Ok(found)) = found else {
                continue;
            };
            if let Some(peer) = first_routable_peer(found.iter(), NTP_PORT) {
                if !peers.contains(&peer) {
                    peers.push(peer);
                }
            }
        }
        peers
    }

    async fn set_clock(&self, peers: &[IpAddr]) -> bool {
        let mut ntpd = tokio::process::Command::new(NTPD);
        ntpd.args(["-n", "-q"]).kill_on_drop(true);
        for peer in peers {
            ntpd.arg("-p").arg(peer.to_string());
        }
        match tokio::time::timeout(NTPD_TIMEOUT, crate::run_quiet_async(&mut ntpd)).await {
            Ok(Ok(status)) if status.success() => {
                tracing::warn!(
                    "Set the clock from {peers:?}: system DNS could not resolve the NTP servers"
                );
                true
            }
            Ok(Ok(status)) => {
                tracing::debug!("ntpd could not set the clock from {peers:?} ({status})");
                false
            }
            Ok(Err(e)) => {
                tracing::warn!("Could not run ntpd: {e}");
                false
            }
            Err(_) => false,
        }
    }
}

fn first_routable_peer(mut candidates: impl Iterator<Item = IpAddr>, port: u16) -> Option<IpAddr> {
    candidates.find(|&ip| {
        let address = SocketAddr::new(ip, port);
        // UDP connect checks the route without sending a packet.
        Socket::new(
            Domain::for_address(address),
            Type::DGRAM,
            Some(Protocol::UDP),
        )
        .and_then(|socket| socket.connect(&address.into()))
        .is_ok()
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::net::Ipv6Addr;

    use super::*;

    const DOH: &str =
        "config system_dns system_dns\n\tlist servers '{\"address\":\"1.1.1.1\",\"ssl\":true}'\n";
    const PLAIN: &str =
        "config system_dns system_dns\n\tlist servers '{\"address\":\"9.9.9.9\",\"ssl\":false}'\n";
    const NTP: &str = "config timeserver 'ntp'\n\toption enabled '1'\n\tlist server '0.openwrt.pool.ntp.org'\n\tlist server '1.openwrt.pool.ntp.org'\n";

    #[derive(Default)]
    struct FakeNet {
        resolves: bool,
        unchecked: Vec<IpAddr>,
        calls: RefCell<Vec<String>>,
    }

    impl Net for FakeNet {
        async fn resolves(&self, names: &[String]) -> bool {
            self.calls.borrow_mut().push(format!("resolves {names:?}"));
            self.resolves
        }

        async fn resolve_unchecked(&self, names: &[String]) -> Vec<IpAddr> {
            self.calls.borrow_mut().push(format!("unchecked {names:?}"));
            self.unchecked.clone()
        }

        async fn set_clock(&self, peers: &[IpAddr]) -> bool {
            self.calls.borrow_mut().push(format!("set_clock {peers:?}"));
            true
        }
    }

    async fn bootstrap_with(startwrt: &str, system: &str, net: &FakeNet) -> bool {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("startwrt"), startwrt).unwrap();
        std::fs::write(dir.path().join("system"), system).unwrap();
        bootstrap(dir.path(), net).await.unwrap()
    }

    #[tokio::test]
    async fn doh_sets_the_clock_through_the_time_group_when_ordinary_lookups_fail() {
        let peer = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 123));
        let net = FakeNet {
            unchecked: vec![peer],
            ..Default::default()
        };
        assert!(bootstrap_with(DOH, NTP, &net).await);
        let names = r#"["0.openwrt.pool.ntp.org", "1.openwrt.pool.ntp.org"]"#;
        assert_eq!(
            *net.calls.borrow(),
            [
                format!("resolves {names}"),
                format!("unchecked {names}"),
                format!("set_clock [{peer}]"),
            ]
        );
    }

    #[tokio::test]
    async fn the_clock_is_left_to_sysntpd_while_ordinary_lookups_work() {
        let net = FakeNet {
            resolves: true,
            unchecked: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            ..Default::default()
        };
        assert!(!bootstrap_with(DOH, NTP, &net).await);
        assert_eq!(net.calls.borrow().len(), 1);
    }

    #[tokio::test]
    async fn nothing_is_looked_up_without_doh_or_enabled_ntp() {
        let disabled = NTP.replace("enabled '1'", "enabled '0'");
        for (startwrt, system) in [(PLAIN, NTP), ("", NTP), (DOH, disabled.as_str()), (DOH, "")] {
            let net = FakeNet {
                unchecked: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
                ..Default::default()
            };
            assert!(!bootstrap_with(startwrt, system, &net).await);
            assert!(net.calls.borrow().is_empty(), "{startwrt:?} {system:?}");
        }
    }

    #[tokio::test]
    async fn ntpd_waits_for_a_resolved_peer() {
        let net = FakeNet::default();
        assert!(!bootstrap_with(DOH, NTP, &net).await);
        assert!(!net
            .calls
            .borrow()
            .iter()
            .any(|call| call.starts_with("set_clock")));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_unusable_first_address_does_not_mask_a_later_peer() {
        let unavailable = IpAddr::V4(Ipv4Addr::BROADCAST);
        let available = if std::net::UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).is_ok() {
            IpAddr::V6(Ipv6Addr::LOCALHOST)
        } else {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        };
        assert_eq!(
            first_routable_peer([unavailable, available].into_iter(), NTP_PORT),
            Some(available)
        );
        assert_eq!(
            first_routable_peer([unavailable].into_iter(), NTP_PORT),
            None
        );
    }
}
