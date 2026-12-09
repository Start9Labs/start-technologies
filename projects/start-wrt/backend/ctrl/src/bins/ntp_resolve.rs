use std::collections::VecDeque;
use std::ffi::OsString;
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use hickory_server::net::runtime::TokioRuntimeProvider;
use hickory_server::resolver::config::{
    ConnectionConfig, LookupIpStrategy, NameServerConfig, ResolveHosts, ResolverConfig,
    ResolverOpts,
};
use hickory_server::resolver::Resolver;

use crate::dns::SMARTDNS_TIME_PORT;

pub(super) fn main(args: VecDeque<OsString>) {
    let Some(host) = args.front().and_then(|arg| arg.to_str()) else {
        std::process::exit(1);
    };
    let address = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()
        .and_then(|runtime| runtime.block_on(lookup(host)));
    let Some(address) = address else {
        std::process::exit(1);
    };
    println!("{address}");
}

async fn lookup(host: &str) -> Option<IpAddr> {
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
    found.iter().next()
}
