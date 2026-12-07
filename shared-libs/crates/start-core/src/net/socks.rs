use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;

use fast_socks5::client::{Config as ClientConfig, Socks5Stream};
use fast_socks5::server::Socks5ServerProtocol;
use fast_socks5::util::target_addr::TargetAddr;
use fast_socks5::{ReplyError, Socks5Command};
use tokio::net::{TcpListener, TcpStream};

use crate::HOST_IP;
use crate::net::happy_eyeballs::connect_domain;
use crate::net::mdns::resolve_mdns;
use crate::prelude::*;
use crate::util::actor::background::BackgroundJobQueue;
use crate::util::future::NonDetachingJoinHandle;

pub const DEFAULT_SOCKS_LISTEN: SocketAddr = SocketAddr::V4(SocketAddrV4::new(
    Ipv4Addr::new(HOST_IP[0], HOST_IP[1], HOST_IP[2], HOST_IP[3]),
    1080,
));

/// Requires the user-installable `tor` service to be running.
const TOR_PROXY: (&str, u16) = ("tor.startos", 9050);

/// Routes `.onion` through Tor and `.local` through Avahi; other names use libc resolution.
async fn connect_target(addr: TargetAddr) -> Result<TcpStream, Error> {
    match addr {
        TargetAddr::Domain(domain, port) if domain.ends_with(".onion") => Ok(
            Socks5Stream::connect(TOR_PROXY, domain, port, ClientConfig::default())
                .await
                .with_kind(ErrorKind::Network)?
                .get_socket(),
        ),
        TargetAddr::Domain(domain, port) if domain.ends_with(".local") => {
            let ip = resolve_mdns(&domain).await?;
            TcpStream::connect((ip, port))
                .await
                .with_kind(ErrorKind::Network)
        }
        TargetAddr::Domain(domain, port) => connect_domain(domain, port).await,
        TargetAddr::Ip(addr) => TcpStream::connect(addr).await.with_kind(ErrorKind::Network),
    }
}

pub struct SocksController {
    _thread: NonDetachingJoinHandle<()>,
}
impl SocksController {
    pub fn new(listen: SocketAddr) -> Result<Self, Error> {
        Ok(Self {
            _thread: tokio::spawn(async move {
                let listener;
                loop {
                    if let Some(l) = TcpListener::bind(listen)
                        .await
                        .with_kind(ErrorKind::Network)
                        .log_err()
                    {
                        listener = l;
                        break;
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                let (bg, mut runner) = BackgroundJobQueue::new();
                runner
                    .run_while(async {
                        loop {
                            match listener.accept().await {
                                Ok((stream, _)) => {
                                    bg.add_job(async move {
                                        if let Err(e) = async {
                                            let (proto, cmd, target) =
                                                Socks5ServerProtocol::accept_no_auth(stream)
                                                    .await
                                                    .with_kind(ErrorKind::Network)?
                                                    .read_command()
                                                    .await
                                                    .with_kind(ErrorKind::Network)?;

                                            if cmd != Socks5Command::TCPConnect {
                                                proto
                                                    .reply_error(&ReplyError::CommandNotSupported)
                                                    .await
                                                    .with_kind(ErrorKind::Network)?;
                                                return Ok(());
                                            }

                                            match connect_target(target).await {
                                                Ok(mut target) => {
                                                    if let Err(e) = socket2::SockRef::from(&target)
                                                        .set_keepalive(true)
                                                    {
                                                        tracing::error!(
                                                            "Failed to set tcp keepalive: {e}"
                                                        );
                                                        tracing::debug!("{e:?}");
                                                    }
                                                    let mut sock = proto
                                                        .reply_success(SocketAddr::new(
                                                            Ipv4Addr::UNSPECIFIED.into(),
                                                            0,
                                                        ))
                                                        .await
                                                        .with_kind(ErrorKind::Network)?;
                                                    tokio::io::copy_bidirectional(
                                                        &mut sock,
                                                        &mut target,
                                                    )
                                                    .await
                                                    .with_kind(ErrorKind::Network)?;
                                                }
                                                Err(e) => {
                                                    tracing::debug!(
                                                        "SOCKS5 target connection failed: {e:?}"
                                                    );
                                                    proto
                                                        .reply_error(&ReplyError::HostUnreachable)
                                                        .await
                                                        .with_kind(ErrorKind::Network)?;
                                                }
                                            }

                                            Ok::<_, Error>(())
                                        }
                                        .await
                                        {
                                            tracing::trace!("SOCKS5 Stream Error: {e}");
                                            tracing::trace!("{e:?}");
                                        }
                                    });
                                }
                                Err(e) => {
                                    tracing::error!("SOCKS5 TCP Accept Error: {e}");
                                    tracing::debug!("{e:?}");
                                }
                            }
                        }
                    })
                    .await;
            })
            .into(),
        })
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::net::happy_eyeballs::tests::{echo_round_trip, echo_server};

    async fn start_proxy() -> Result<(SocketAddr, SocksController), Error> {
        let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .with_kind(ErrorKind::Network)?;
        let listen = probe.local_addr().with_kind(ErrorKind::Network)?;
        drop(probe);
        let ctrl = SocksController::new(listen)?;
        for _ in 0..50 {
            if TcpStream::connect(listen).await.is_ok() {
                return Ok((listen, ctrl));
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err(Error::new(
            color_eyre::eyre::eyre!("socks proxy did not come up"),
            ErrorKind::Network,
        ))
    }

    #[tokio::test]
    async fn connect_proxies_traffic_to_the_target() -> Result<(), Error> {
        let target = echo_server().await?;
        let (listen, _ctrl) = start_proxy().await?;

        let mut sock = Socks5Stream::connect(
            listen,
            target.ip().to_string(),
            target.port(),
            ClientConfig::default(),
        )
        .await
        .with_kind(ErrorKind::Network)?;
        echo_round_trip(&mut sock).await
    }

    #[tokio::test]
    async fn hostname_connect_proxies_traffic_to_the_target() -> Result<(), Error> {
        let target = echo_server().await?;
        let (listen, _ctrl) = start_proxy().await?;
        let mut sock = Socks5Stream::connect(
            listen,
            "localhost".to_owned(),
            target.port(),
            ClientConfig::default(),
        )
        .await
        .with_kind(ErrorKind::Network)?;
        echo_round_trip(&mut sock).await
    }

    #[tokio::test]
    async fn unreachable_target_is_refused_not_hung() -> Result<(), Error> {
        let dead = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .with_kind(ErrorKind::Network)?;
        let addr = dead.local_addr().with_kind(ErrorKind::Network)?;
        drop(dead);
        let (listen, _ctrl) = start_proxy().await?;

        assert!(
            Socks5Stream::connect(
                listen,
                addr.ip().to_string(),
                addr.port(),
                ClientConfig::default(),
            )
            .await
            .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn bind_and_udp_associate_are_rejected() -> Result<(), Error> {
        let (listen, _ctrl) = start_proxy().await?;
        for cmd in [Socks5Command::TCPBind, Socks5Command::UDPAssociate] {
            let label = format!("{cmd:?}");
            assert!(
                Socks5Stream::connect_raw(
                    cmd,
                    listen,
                    Ipv4Addr::LOCALHOST.to_string(),
                    9,
                    None,
                    ClientConfig::default(),
                )
                .await
                .is_err(),
                "{label} should be refused"
            );
        }
        Ok(())
    }
}
