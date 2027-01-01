#[cfg(any(target_os = "macos", test))]
use std::io;
use std::net::Ipv4Addr;
#[cfg(any(target_os = "macos", test))]
use std::net::SocketAddr;
#[cfg(any(target_os = "macos", test))]
use std::time::Duration;

use color_eyre::eyre::eyre;
use reqwest::Url;
#[cfg(target_os = "macos")]
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use tokio::process::Command;

#[cfg(target_os = "macos")]
use crate::net::dns::lookup_tcp_addrs;
use crate::prelude::*;
use crate::util::Invoke;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn mdns_name(host: &str) -> Option<&str> {
    let host = host.trim_end_matches('.');
    host.ends_with(".local").then_some(host)
}

/// BLOCKING. Point a `*.local` URL at its resolved address, leaving every other URL alone.
///
/// The StartOS server certifies the address a client reaches it at.
#[cfg(target_os = "linux")]
pub fn pin_mdns_host(url: &mut Url) -> Result<(), Error> {
    let Some(hostname) = url.host_str().and_then(mdns_name) else {
        return Ok(());
    };
    let ip = resolve_system(hostname)?;
    url.set_ip_host(ip).map_err(|_| {
        Error::new(
            eyre!("Cannot point url at resolved address {ip}"),
            crate::ErrorKind::ParseUrl,
        )
    })
}

/// Leaves the authority intact for TLS and proxy-side DNS.
#[cfg(not(target_os = "linux"))]
pub fn pin_mdns_host(_url: &mut Url) -> Result<(), Error> {
    Ok(())
}

/// `getent` uses host NSS modules unavailable to statically linked musl.
#[cfg(target_os = "linux")]
fn resolve_system(hostname: &str) -> Result<std::net::IpAddr, Error> {
    let unresolved = || {
        Error::new(
            eyre!("Failed to resolve hostname: {hostname}"),
            crate::ErrorKind::Network,
        )
    };
    let output = std::process::Command::new("getent")
        .arg("ahosts")
        .arg(hostname)
        .output()
        .with_ctx(|_| (crate::ErrorKind::Network, "getent ahosts"))?;
    if !output.status.success() {
        return Err(unresolved());
    }
    String::from_utf8(output.stdout)?
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .find_map(|addr| addr.parse().ok())
        .ok_or_else(unresolved)
}

/// Retains IPv6 interface scopes for `.local` connections.
#[cfg(target_os = "macos")]
pub(crate) struct DarwinMdnsResolver;

#[cfg(target_os = "macos")]
impl Resolve for DarwinMdnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let host = name.as_str();
            let system = tokio::net::lookup_host((host.to_owned(), 0));
            if mdns_name(host).is_none() {
                return Ok(Box::new(system.await?) as Addrs);
            }

            let addrs = resolve_with_ipv4_fast_path(
                async { system.await.map(Iterator::collect) },
                lookup_tcp_addrs(host.to_owned(), 0, libc::AF_INET),
            )
            .await?;
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

/// Missing AAAA records can delay the system result by several seconds.
#[cfg(any(target_os = "macos", test))]
async fn resolve_with_ipv4_fast_path(
    system: impl Future<Output = io::Result<Vec<SocketAddr>>>,
    ipv4: impl Future<Output = Result<Vec<SocketAddr>, Error>>,
) -> io::Result<Vec<SocketAddr>> {
    const DUAL_STACK_GRACE: Duration = Duration::from_millis(250);

    tokio::pin!(system);
    tokio::select! {
        biased;
        result = &mut system => result,
        result = ipv4 => {
            match result {
                Ok(addrs) if !addrs.is_empty() => {
                    match tokio::time::timeout(DUAL_STACK_GRACE, system).await {
                        Ok(Ok(resolved)) if !resolved.is_empty() => Ok(resolved),
                        _ => Ok(addrs),
                    }
                }
                _ => system.await,
            }
        }
    }
}

pub async fn resolve_mdns(hostname: &str) -> Result<Ipv4Addr, Error> {
    Ok(String::from_utf8(
        Command::new("avahi-resolve-host-name")
            .kill_on_drop(true)
            .arg("-4")
            .arg(hostname)
            .invoke(crate::ErrorKind::Network)
            .await?,
    )?
    .split_once("\t")
    .ok_or_else(|| {
        Error::new(
            eyre!("Failed to resolve hostname: {}", hostname),
            crate::ErrorKind::Network,
        )
    })?
    .1
    .trim()
    .parse()?)
}

#[cfg(test)]
mod tests {
    use std::future::ready;

    use tokio::time::{Instant, sleep};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn slow_aaaa_does_not_hold_ipv4_candidates() {
        let addrs = [
            "192.0.2.1:0".parse().unwrap(),
            "192.0.2.2:0".parse().unwrap(),
        ];
        let start = Instant::now();
        let resolved = resolve_with_ipv4_fast_path(
            async {
                sleep(Duration::from_secs(5)).await;
                Ok(addrs.to_vec())
            },
            ready(Ok(addrs.to_vec())),
        )
        .await
        .unwrap();
        assert_eq!(resolved, addrs);
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_prompt_dual_stack_answer_keeps_scoped_ipv6_alongside_ipv4() {
        let v4 = "192.0.2.1:0".parse().unwrap();
        let v6 = "[fe80::1%2]:0".parse().unwrap();
        let resolved = resolve_with_ipv4_fast_path(
            async {
                sleep(Duration::from_millis(10)).await;
                Ok(vec![v6, v4])
            },
            ready(Ok(vec![v4])),
        )
        .await
        .unwrap();
        assert_eq!(resolved, [v6, v4]);
    }

    #[tokio::test(start_paused = true)]
    async fn no_ipv4_preserves_the_system_deadline_and_ipv6_scope() {
        let v6 = "[fe80::1%2]:0".parse().unwrap();
        let resolved = resolve_with_ipv4_fast_path(
            async {
                sleep(Duration::from_secs(2)).await;
                Ok(vec![v6])
            },
            ready(Err(Error::new(
                eyre!("No IPv4 answer"),
                crate::ErrorKind::Network,
            ))),
        )
        .await
        .unwrap();
        assert_eq!(resolved, [v6]);
    }
}
