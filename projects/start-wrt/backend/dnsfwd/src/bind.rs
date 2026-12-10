use std::future::Future;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use std::{fmt, io};

use hickory_net::runtime::iocompat::AsyncIoTokioAsStd;
use hickory_net::runtime::{RuntimeProvider, TokioHandle, TokioRuntimeProvider, TokioTime};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::{TcpSocket, TcpStream, UdpSocket};

/// Opens every upstream socket bound to one network device, or unbound without one.
#[derive(Clone, Default)]
pub struct BoundProvider {
    runtime: TokioRuntimeProvider,
    device: Option<Arc<str>>,
}

impl BoundProvider {
    pub fn new(device: Option<&str>) -> Self {
        Self {
            runtime: TokioRuntimeProvider::new(),
            device: device.map(Arc::from),
        }
    }
}

impl fmt::Debug for BoundProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundProvider")
            .field("device", &self.device)
            .finish()
    }
}

fn tcp_socket(peer: SocketAddr, device: Option<&str>) -> io::Result<TcpSocket> {
    let socket = if peer.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    if let Some(device) = device {
        socket.bind_device(Some(device.as_bytes()))?;
    }
    Ok(socket)
}

fn udp_socket(local: SocketAddr, device: Option<&str>) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::for_address(local), Type::DGRAM, Some(Protocol::UDP))?;
    if let Some(device) = device {
        socket.bind_device(Some(device.as_bytes()))?;
    }
    socket.set_nonblocking(true)?;
    socket.bind(&local.into())?;
    UdpSocket::from_std(socket.into())
}

impl dnscrypt::Sockets for BoundProvider {
    fn udp(&self, peer: SocketAddr) -> io::Result<UdpSocket> {
        let local: SocketAddr = if peer.is_ipv4() {
            (Ipv4Addr::UNSPECIFIED, 0).into()
        } else {
            (Ipv6Addr::UNSPECIFIED, 0).into()
        };
        udp_socket(local, self.device.as_deref())
    }

    fn tcp(&self, peer: SocketAddr) -> io::Result<TcpSocket> {
        tcp_socket(peer, self.device.as_deref())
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
        let device = self.device.clone();
        Box::pin(async move {
            let socket = tcp_socket(server_addr, device.as_deref())?;
            if let Some(bind_addr) = bind_addr {
                socket.bind(bind_addr)?;
            }
            socket.set_nodelay(true)?;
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
        let device = self.device.clone();
        Box::pin(async move { udp_socket(local_addr, device.as_deref()) })
    }
}
