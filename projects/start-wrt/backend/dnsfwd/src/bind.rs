use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::time::Duration;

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

    /// None for a scope that conflicts with the configured egress.
    pub(crate) fn with_scope(&self, scope: Option<&InterfaceName>) -> Option<Self> {
        if self
            .device
            .as_ref()
            .zip(scope)
            .is_some_and(|(device, scope)| device != scope)
        {
            return None;
        }
        Some(Self {
            runtime: self.runtime.clone(),
            device: self.device.clone().or_else(|| scope.cloned()),
        })
    }

    fn socket(&self, addr: SocketAddr, kind: Type) -> io::Result<Socket> {
        let socket = Socket::new(Domain::for_address(addr), kind, None)?;
        if let Some(device) = &self.device {
            socket.bind_device(Some(device.as_bytes()))?;
        }
        socket.set_nonblocking(true)?;
        Ok(socket)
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
            let socket = provider.socket(server_addr, Type::STREAM)?;
            if let Some(bind_addr) = bind_addr {
                socket.bind(&bind_addr.into())?;
            }
            socket.set_tcp_nodelay(true)?;
            let socket = TcpSocket::from_std_stream(socket.into());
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
        Box::pin(async move {
            let socket = provider.socket(local_addr, Type::DGRAM)?;
            socket.bind(&local_addr.into())?;
            UdpSocket::from_std(socket.into())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resolver_scope_supplies_the_socket_device() {
        let scope = InterfaceName::try_from("lo".to_owned()).unwrap();
        let provider = BoundProvider::new(None).with_scope(Some(&scope)).unwrap();
        let socket = provider
            .socket("[::]:0".parse().unwrap(), Type::DGRAM)
            .unwrap();
        assert_eq!(socket.device().unwrap().as_deref(), Some(b"lo".as_slice()));
    }
}
