use std::collections::VecDeque;
use std::future::Future;
use std::net::SocketAddr;
use std::time::Duration;

use futures::stream::FuturesUnordered;
use futures::{Stream, StreamExt};
use tokio::net::TcpStream;
use tokio::time::Instant;

use crate::net::dns::lookup_tcp_addrs;
use crate::prelude::*;

const CONNECT_ATTEMPT_DELAY: Duration = Duration::from_millis(250);
const RESOLUTION_DELAY: Duration = Duration::from_millis(50);

/// Late addresses remain eligible until a TCP connection succeeds.
pub(crate) async fn connect_domain(domain: String, port: u16) -> Result<TcpStream, Error> {
    connect_each(
        resolve_families(
            lookup_tcp_addrs(domain.clone(), port, libc::AF_INET6),
            lookup_tcp_addrs(domain, port, libc::AF_INET),
        ),
        |addr| TcpStream::connect(addr),
    )
    .await
}

/// RFC 8305: IPv4 waits briefly for a preferred IPv6 answer.
fn resolve_families(
    ipv6: impl Future<Output = Result<Vec<SocketAddr>, Error>>,
    ipv4: impl Future<Output = Result<Vec<SocketAddr>, Error>>,
) -> impl Stream<Item = Result<Vec<SocketAddr>, Error>> {
    async_stream::stream! {
        tokio::pin!(ipv6, ipv4);
        tokio::select! {
            biased;
            result = &mut ipv6 => {
                yield result;
                yield ipv4.await;
            }
            result = &mut ipv4 => {
                match tokio::time::timeout(RESOLUTION_DELAY, &mut ipv6).await {
                    Ok(ipv6) => {
                        yield ipv6;
                        yield result;
                    }
                    Err(_) => {
                        yield result;
                        yield ipv6.await;
                    }
                }
            }
        }
    }
}

async fn connect_each<S, F, Fut, T>(resolutions: S, mut connect: F) -> Result<T, Error>
where
    S: Stream<Item = Result<Vec<SocketAddr>, Error>>,
    F: FnMut(SocketAddr) -> Fut,
    Fut: Future<Output = std::io::Result<T>>,
{
    let resolutions = resolutions.fuse();
    tokio::pin!(resolutions);
    let mut pending = [VecDeque::new(), VecDeque::new()];
    let mut next_family = 1;
    let mut attempts = FuturesUnordered::new();
    let mut last_err = None;
    let next_attempt = tokio::time::sleep(Duration::ZERO);
    tokio::pin!(next_attempt);
    loop {
        tokio::select! {
            biased;
            Some(result) = resolutions.next() => match result {
                Ok(addrs) => {
                    for addr in addrs {
                        pending[usize::from(addr.is_ipv6())].push_back(addr);
                    }
                }
                Err(e) => last_err = Some(e),
            },
            Some(res) = attempts.next() => match res {
                Ok(stream) => return Ok(stream),
                Err(e) => {
                    last_err = Some(Error::new(e, ErrorKind::Network));
                    next_attempt.as_mut().reset(Instant::now());
                }
            },
            _ = &mut next_attempt, if pending.iter().any(|q| !q.is_empty()) => {
                let family = if pending[next_family].is_empty() { 1 - next_family } else { next_family };
                if let Some(addr) = pending[family].pop_front() {
                    attempts.push(connect(addr));
                }
                next_family = 1 - family;
                next_attempt.as_mut().reset(Instant::now() + CONNECT_ATTEMPT_DELAY);
            }
            else => break,
        }
    }
    Err(last_err
        .unwrap_or_else(|| Error::new(eyre!("no address to connect to"), ErrorKind::Network)))
}

#[cfg(test)]
pub(super) mod tests;
