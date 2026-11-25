//! [`Sockets`]: how a [`Client`](crate::Client) opens its network sockets.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::{fmt, io};

use tokio::net::{TcpSocket, UdpSocket};

/// Opens every socket that a [`Client`](crate::Client) sends through, to
/// resolvers and relays alike. Set with
/// [`ClientBuilder::sockets`](crate::ClientBuilder::sockets).
///
/// Implement it to bind sockets to a network interface, a source address or
/// a firewall mark. The client connects each returned socket to `peer`
/// itself, and never opens a socket any other way.
///
/// ```no_run
/// # #[cfg(target_os = "linux")]
/// # {
/// use std::io;
/// use std::net::SocketAddr;
/// use std::sync::Arc;
///
/// use dnscrypt::{Client, Sockets};
/// use tokio::net::{TcpSocket, UdpSocket};
///
/// /// Sends all `DNSCrypt` traffic out of `wg0`.
/// #[derive(Debug)]
/// struct Tunnel;
///
/// impl Sockets for Tunnel {
///     fn udp(&self, peer: SocketAddr) -> io::Result<UdpSocket> {
///         let socket = std::net::UdpSocket::bind(if peer.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
///         socket.set_nonblocking(true)?;
///         let socket = UdpSocket::from_std(socket)?;
///         socket.bind_device(Some(b"wg0"))?;
///         Ok(socket)
///     }
///
///     fn tcp(&self, peer: SocketAddr) -> io::Result<TcpSocket> {
///         let socket = if peer.is_ipv4() { TcpSocket::new_v4()? } else { TcpSocket::new_v6()? };
///         socket.bind_device(Some(b"wg0"))?;
///         Ok(socket)
///     }
/// }
///
/// let client = Client::builder().sockets(Arc::new(Tunnel)).build();
/// # }
/// ```
pub trait Sockets: fmt::Debug + Send + Sync {
    /// An unconnected UDP socket for an exchange with `peer`.
    ///
    /// Called from within the Tokio runtime.
    ///
    /// # Errors
    ///
    /// Any error setting up the socket, which fails the exchange with
    /// [`Error::Network`](crate::Error::Network).
    fn udp(&self, peer: SocketAddr) -> io::Result<UdpSocket>;

    /// An unconnected TCP socket for an exchange with `peer`.
    ///
    /// Called from within the Tokio runtime.
    ///
    /// # Errors
    ///
    /// Any error setting up the socket, which fails the exchange with
    /// [`Error::Network`](crate::Error::Network).
    fn tcp(&self, peer: SocketAddr) -> io::Result<TcpSocket>;
}

/// The default: an ephemeral port on the wildcard address of `peer`'s family.
#[derive(Debug)]
pub(crate) struct SystemSockets;

impl Sockets for SystemSockets {
    fn udp(&self, peer: SocketAddr) -> io::Result<UdpSocket> {
        let local: SocketAddr = if peer.is_ipv4() {
            (Ipv4Addr::UNSPECIFIED, 0).into()
        } else {
            (Ipv6Addr::UNSPECIFIED, 0).into()
        };
        let socket = std::net::UdpSocket::bind(local)?;
        socket.set_nonblocking(true)?;
        UdpSocket::from_std(socket)
    }

    fn tcp(&self, peer: SocketAddr) -> io::Result<TcpSocket> {
        if peer.is_ipv4() {
            TcpSocket::new_v4()
        } else {
            TcpSocket::new_v6()
        }
    }
}
