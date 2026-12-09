use std::collections::VecDeque;
use std::ffi::OsString;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use hickory_server::net::runtime::TokioRuntimeProvider;
use hickory_server::resolver::config::{
    ConnectionConfig, LookupIpStrategy, NameServerConfig, ResolveHosts, ResolverConfig,
    ResolverOpts,
};
use hickory_server::resolver::Resolver;
use socket2::{Domain, Protocol, Socket, Type};

use crate::dns::SMARTDNS_TIME_PORT;

pub(super) fn main(args: VecDeque<OsString>) {
    let host = args.front().and_then(|arg| arg.to_str());
    let port = args
        .get(1)
        .and_then(|arg| arg.to_str())
        .and_then(|arg| arg.parse().ok());
    let (Some(host), Some(port)) = (host, port) else {
        std::process::exit(1);
    };
    let address = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()
        .and_then(|runtime| runtime.block_on(lookup(host, port)));
    let Some(address) = address else {
        std::process::exit(1);
    };
    println!("{address}");
}

async fn lookup(host: &str, port: u16) -> Option<IpAddr> {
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
    let resolver = Resolver::builder_with_config(config, TokioRuntimeProvider::default())
        .with_options(opts)
        .build()
        .ok()?;
    let found = tokio::time::timeout(Duration::from_secs(3), resolver.lookup_ip(host))
        .await
        .ok()?
        .ok()?;
    first_routable_peer(found.iter(), port)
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

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::net::{Ipv6Addr, UdpSocket};

    use super::*;

    #[test]
    fn an_unusable_first_address_does_not_mask_a_later_peer() {
        let unavailable = IpAddr::V4(Ipv4Addr::BROADCAST);
        let available = if UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).is_ok() {
            IpAddr::V6(Ipv6Addr::LOCALHOST)
        } else {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        };
        assert_eq!(
            first_routable_peer([unavailable, available].into_iter(), 123),
            Some(available)
        );
        assert_eq!(first_routable_peer([unavailable].into_iter(), 123), None);
    }
}
