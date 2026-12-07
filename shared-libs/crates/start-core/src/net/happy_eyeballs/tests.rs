use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4};

use futures::FutureExt;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;

const STALLED: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), 9));
const STALLED_TOO: SocketAddr =
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 2), 9));
const REFUSED: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 3), 9));
const V6: SocketAddr = SocketAddr::new(std::net::IpAddr::V6(Ipv6Addr::LOCALHOST), 9);

pub(in crate::net) async fn echo_round_trip(
    sock: &mut (impl AsyncRead + AsyncWrite + Unpin),
) -> Result<(), Error> {
    sock.write_all(b"hello")
        .await
        .with_kind(ErrorKind::Network)?;
    let mut buf = [0u8; 5];
    sock.read_exact(&mut buf)
        .await
        .with_kind(ErrorKind::Network)?;
    assert_eq!(&buf, b"hello");
    Ok(())
}

fn resolved(
    addrs: impl IntoIterator<Item = SocketAddr>,
) -> impl Stream<Item = Result<Vec<SocketAddr>, Error>> {
    futures::stream::iter([Ok(addrs.into_iter().collect())])
}

async fn answer_after(delay: Duration, addrs: Vec<SocketAddr>) -> Result<Vec<SocketAddr>, Error> {
    tokio::time::sleep(delay).await;
    Ok(addrs)
}

#[tokio::test(start_paused = true)]
async fn ipv4_connects_after_resolution_delay_without_waiting_for_aaaa() -> Result<(), Error> {
    let started = Instant::now();
    let target = connect_each(
        resolve_families(futures::future::pending(), async { Ok(vec![STALLED]) }),
        |addr| std::future::ready(Ok(addr)),
    )
    .await?;
    assert_eq!(target, STALLED);
    assert_eq!(started.elapsed(), RESOLUTION_DELAY);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn ipv6_connects_without_waiting_for_a() -> Result<(), Error> {
    let started = Instant::now();
    let target = connect_each(
        resolve_families(async { Ok(vec![V6]) }, futures::future::pending()),
        |addr| std::future::ready(Ok(addr)),
    )
    .await?;
    assert_eq!(target, V6);
    assert_eq!(started.elapsed(), Duration::ZERO);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn ipv6_arriving_during_resolution_delay_is_preferred() -> Result<(), Error> {
    let started = Instant::now();
    let delay = Duration::from_millis(30);
    let target = connect_each(
        resolve_families(answer_after(delay, vec![V6]), async { Ok(vec![STALLED]) }),
        |addr| std::future::ready(Ok(addr)),
    )
    .await?;
    assert_eq!(target, V6);
    assert_eq!(started.elapsed(), delay);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn resolution_delay_begins_when_a_arrives() -> Result<(), Error> {
    let started = Instant::now();
    let delay = Duration::from_millis(100);
    connect_each(
        resolve_families(
            futures::future::pending(),
            answer_after(delay, vec![STALLED]),
        ),
        |addr| std::future::ready(Ok(addr)),
    )
    .await?;
    assert_eq!(started.elapsed(), delay + RESOLUTION_DELAY);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn negative_or_failed_aaaa_releases_ipv4_without_the_remaining_delay() -> Result<(), Error> {
    for ipv6 in [
        Ok(Vec::new()),
        Err(Error::new(eyre!("AAAA failed"), ErrorKind::Network)),
    ] {
        let started = Instant::now();
        let delay = Duration::from_millis(10);
        let target = connect_each(
            resolve_families(
                async {
                    tokio::time::sleep(delay).await;
                    ipv6
                },
                async { Ok(vec![STALLED]) },
            ),
            |addr| std::future::ready(Ok(addr)),
        )
        .await?;
        assert_eq!(target, STALLED);
        assert_eq!(started.elapsed(), delay);
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn late_aaaa_precedes_remaining_ipv4_and_preserves_attempt_spacing() -> Result<(), Error> {
    let started = Instant::now();
    let mut starts = Vec::new();
    let target = connect_each(
        resolve_families(answer_after(Duration::from_millis(100), vec![V6]), async {
            Ok(vec![STALLED, STALLED_TOO])
        }),
        |addr| {
            starts.push((addr, started.elapsed()));
            if addr == V6 {
                std::future::ready(Ok(addr)).boxed()
            } else {
                futures::future::pending().boxed()
            }
        },
    )
    .await?;
    assert_eq!(target, V6);
    assert_eq!(
        starts,
        [
            (STALLED, RESOLUTION_DELAY),
            (V6, RESOLUTION_DELAY + CONNECT_ATTEMPT_DELAY)
        ]
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn late_a_precedes_remaining_ipv6() -> Result<(), Error> {
    let started = Instant::now();
    let mut starts = Vec::new();
    let target = connect_each(
        resolve_families(
            async { Ok(vec![V6, SocketAddr::new(Ipv6Addr::LOCALHOST.into(), 10)]) },
            answer_after(Duration::from_millis(100), vec![STALLED]),
        ),
        |addr| {
            starts.push((addr, started.elapsed()));
            if addr == STALLED {
                std::future::ready(Ok(addr)).boxed()
            } else {
                futures::future::pending().boxed()
            }
        },
    )
    .await?;
    assert_eq!(target, STALLED);
    assert_eq!(
        starts,
        [(V6, Duration::ZERO), (STALLED, CONNECT_ATTEMPT_DELAY)]
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn ready_answers_alternate_families_and_preserve_each_familys_order() -> Result<(), Error> {
    let second_v6 = SocketAddr::new(Ipv6Addr::LOCALHOST.into(), 10);
    let mut starts = Vec::new();
    let target = connect_each(
        resolve_families(async { Ok(vec![V6, second_v6]) }, async {
            Ok(vec![STALLED, STALLED_TOO])
        }),
        |addr| {
            starts.push(addr);
            std::future::ready(if addr == STALLED_TOO {
                Ok(addr)
            } else {
                Err(std::io::ErrorKind::ConnectionRefused.into())
            })
        },
    )
    .await?;
    assert_eq!(target, STALLED_TOO);
    assert_eq!(starts, [V6, STALLED, second_v6, STALLED_TOO]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn late_scoped_ipv6_can_connect_after_ipv4_fails() -> Result<(), Error> {
    let scoped_v6: SocketAddr = "[fe80::1%2]:9".parse().unwrap();
    let mut attempts = Vec::new();
    let target = connect_each(
        resolve_families(
            answer_after(Duration::from_secs(1), vec![scoped_v6]),
            async { Ok(vec![REFUSED]) },
        ),
        |addr| {
            attempts.push(addr);
            std::future::ready(if addr == scoped_v6 {
                Ok(addr)
            } else {
                Err(std::io::ErrorKind::ConnectionRefused.into())
            })
        },
    )
    .await?;
    assert_eq!(target, scoped_v6);
    assert_eq!(attempts, [REFUSED, scoped_v6]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn all_resolution_failures_return_an_error() {
    let error = || Error::new(eyre!("lookup failed"), ErrorKind::Network);
    let result = connect_each(
        resolve_families(async { Err(error()) }, async { Err(error()) }),
        |_| std::future::ready(Ok(())),
    )
    .await;
    assert!(result.is_err());
    assert!(
        connect_each(resolved([]), |_| std::future::ready(Ok(())))
            .await
            .is_err()
    );
}

#[tokio::test(start_paused = true)]
async fn success_drops_unfinished_resolution() -> Result<(), Error> {
    let (sender, receiver) = tokio::sync::oneshot::channel::<()>();
    connect_each(
        resolve_families(
            async move {
                let _sender = sender;
                futures::future::pending().await
            },
            async { Ok(vec![STALLED]) },
        ),
        |addr| std::future::ready(Ok(addr)),
    )
    .await?;
    assert!(receiver.await.is_err());
    Ok(())
}

#[tokio::test]
async fn system_lookup_preserves_family_and_requested_port() -> Result<(), Error> {
    for (host, family, ip) in [
        (
            "127.0.0.1",
            libc::AF_INET,
            std::net::IpAddr::V4(Ipv4Addr::LOCALHOST),
        ),
        (
            "::1",
            libc::AF_INET6,
            std::net::IpAddr::V6(Ipv6Addr::LOCALHOST),
        ),
    ] {
        assert_eq!(
            lookup_tcp_addrs(host.to_owned(), 1234, family).await?,
            vec![SocketAddr::new(ip, 1234)]
        );
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn the_second_attempt_starts_one_delay_after_a_stalled_first() -> Result<(), Error> {
    let target = echo_server().await?;
    let started = Instant::now();
    let mut starts = Vec::new();
    let mut sock = connect_each(resolved([STALLED, target]), |addr| {
        starts.push((addr, started.elapsed()));
        if addr == STALLED {
            futures::future::pending().boxed()
        } else {
            TcpStream::connect(addr).boxed()
        }
    })
    .await?;
    assert_eq!(
        starts,
        [(STALLED, Duration::ZERO), (target, CONNECT_ATTEMPT_DELAY)]
    );
    echo_round_trip(&mut sock).await
}

#[tokio::test(start_paused = true)]
async fn stalled_attempts_do_not_hold_up_the_next() -> Result<(), Error> {
    let target = echo_server().await?;
    let started = Instant::now();
    let mut starts = Vec::new();
    let mut sock = connect_each(resolved([STALLED, STALLED_TOO, target]), |addr| {
        starts.push((addr, started.elapsed()));
        if addr == target {
            TcpStream::connect(addr).boxed()
        } else {
            futures::future::pending().boxed()
        }
    })
    .await?;
    assert_eq!(
        starts,
        [
            (STALLED, Duration::ZERO),
            (STALLED_TOO, CONNECT_ATTEMPT_DELAY),
            (target, 2 * CONNECT_ATTEMPT_DELAY),
        ]
    );
    echo_round_trip(&mut sock).await
}

#[tokio::test(start_paused = true)]
async fn a_failure_starts_the_next_attempt_at_once() -> Result<(), Error> {
    let target = echo_server().await?;
    let started = Instant::now();
    let mut starts = Vec::new();
    let mut sock = connect_each(resolved([STALLED, REFUSED, target]), |addr| {
        starts.push((addr, started.elapsed()));
        if addr == STALLED {
            futures::future::pending().boxed()
        } else if addr == REFUSED {
            async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                Err(std::io::ErrorKind::ConnectionRefused.into())
            }
            .boxed()
        } else {
            TcpStream::connect(addr).boxed()
        }
    })
    .await?;
    assert_eq!(
        starts,
        [
            (STALLED, Duration::ZERO),
            (REFUSED, CONNECT_ATTEMPT_DELAY),
            (target, CONNECT_ATTEMPT_DELAY + Duration::from_millis(100)),
        ]
    );
    echo_round_trip(&mut sock).await
}

pub(in crate::net) async fn echo_server() -> Result<SocketAddr, Error> {
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .with_kind(ErrorKind::Network)?;
    let addr = l.local_addr().with_kind(ErrorKind::Network)?;
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 64];
                while let Ok(n) = s.read(&mut buf).await {
                    if n == 0 || s.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    Ok(addr)
}
