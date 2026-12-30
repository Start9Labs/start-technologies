use std::future::Future;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::time::Duration;
use std::{fmt, io};

use hickory_net::runtime::iocompat::AsyncIoTokioAsStd;
use hickory_net::runtime::{RuntimeProvider, TokioHandle, TokioRuntimeProvider, TokioTime};
use socket2::{Domain, Socket, Type};
use tokio::net::{TcpSocket, TcpStream, UdpSocket};

use crate::config::InterfaceName;

/// Opens each upstream socket on the configured device. A failed bind fails the socket.
#[derive(Clone, Default)]
pub struct BoundProvider {
    runtime: TokioRuntimeProvider,
    device: Option<InterfaceName>,
}

impl BoundProvider {
    pub fn new(device: Option<InterfaceName>) -> Self {
        Self {
            runtime: TokioRuntimeProvider::new(),
            device,
        }
    }

    fn socket(&self, addr: SocketAddr, kind: Type) -> io::Result<Socket> {
        let socket = Socket::new(Domain::for_address(addr), kind, None)?;
        if let Some(device) = &self.device {
            socket.bind_device(Some(device.as_bytes()))?;
        }
        socket.set_nonblocking(true)?;
        Ok(socket)
    }

    fn udp(&self, local: SocketAddr) -> io::Result<UdpSocket> {
        let socket = self.socket(local, Type::DGRAM)?;
        socket.bind(&local.into())?;
        UdpSocket::from_std(socket.into())
    }

    fn tcp(&self, peer: SocketAddr) -> io::Result<TcpSocket> {
        let socket = self.socket(peer, Type::STREAM)?;
        socket.set_tcp_nodelay(true)?;
        Ok(TcpSocket::from_std_stream(socket.into()))
    }
}

impl fmt::Debug for BoundProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundProvider")
            .field("device", &self.device)
            .finish()
    }
}

impl dnscrypt::Sockets for BoundProvider {
    fn udp(&self, peer: SocketAddr) -> io::Result<UdpSocket> {
        let local: SocketAddr = if peer.is_ipv4() {
            (Ipv4Addr::UNSPECIFIED, 0).into()
        } else {
            (Ipv6Addr::UNSPECIFIED, 0).into()
        };
        BoundProvider::udp(self, local)
    }

    fn tcp(&self, peer: SocketAddr) -> io::Result<TcpSocket> {
        BoundProvider::tcp(self, peer)
    }
}

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

impl RuntimeProvider for BoundProvider {
    type Handle = TokioHandle;
    type Timer = TokioTime;
    type Udp = UdpSocket;
    type Tcp = AsyncIoTokioAsStd<TcpStream>;

    fn create_handle(&self) -> Self::Handle {
        self.runtime.create_handle()
    }

    fn connect_tcp(
        &self,
        server_addr: SocketAddr,
        bind_addr: Option<SocketAddr>,
        timeout: Option<Duration>,
    ) -> Pin<Box<dyn Send + Future<Output = io::Result<Self::Tcp>>>> {
        let provider = self.clone();
        Box::pin(async move {
            let socket = provider.tcp(server_addr)?;
            if let Some(bind_addr) = bind_addr {
                socket.bind(bind_addr)?;
            }
            match tokio::time::timeout(
                timeout.unwrap_or(CONNECT_TIMEOUT),
                socket.connect(server_addr),
            )
            .await
            {
                Ok(stream) => Ok(AsyncIoTokioAsStd(stream?)),
                Err(_) => Err(io::ErrorKind::TimedOut.into()),
            }
        })
    }

    fn bind_udp(
        &self,
        local_addr: SocketAddr,
        _server_addr: SocketAddr,
    ) -> Pin<Box<dyn Send + Future<Output = io::Result<Self::Udp>>>> {
        let provider = self.clone();
        Box::pin(async move { provider.udp(local_addr) })
    }
}
