//! Error type returned by every fallible operation in this crate.

use std::net::SocketAddr;
use std::{fmt, io};

/// Errors that can occur while resolving through `DNSCrypt`.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The domain name cannot be encoded as a DNS name.
    InvalidDomain(&'static str),
    /// A DNS stamp (`sdns://…`) is malformed or of the wrong kind.
    InvalidStamp(&'static str),
    /// The name is local or special-use (e.g. `.local`, `.onion`, a dotless
    /// name) and is never sent to a public resolver.
    LocalName,
    /// A UDP or TCP operation failed or timed out.
    Network(io::Error),
    /// The resolver returned no certificate that is correctly signed and
    /// currently valid.
    InvalidCertificate,
    /// No session could be established with any configured resolver.
    ///
    /// Holds each contacted resolver's address and the reason it failed.
    AllResolversFailed(Vec<(SocketAddr, Self)>),
    /// Poly1305 authentication of an encrypted response failed.
    ///
    /// This indicates tampered or corrupted data and should be treated as a
    /// security event.
    AuthenticationFailure,
    /// The resolver answered, but with no A or AAAA record for the name.
    NoRecord,
    /// The resolver could not answer and returned this failure RCODE
    /// (e.g. 2 for SERVFAIL, 5 for REFUSED).
    ServerFailure(u8),
    /// A protocol invariant was violated (e.g. wrong magic bytes, nonce
    /// mismatch, or a malformed packet).
    Protocol(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDomain(reason) => write!(f, "invalid domain name: {reason}"),
            Self::InvalidStamp(reason) => write!(f, "invalid DNS stamp: {reason}"),
            Self::LocalName => write!(f, "local name is never sent to a public resolver"),
            Self::Network(e) => write!(f, "DNSCrypt network error: {e}"),
            Self::InvalidCertificate => write!(f, "no valid DNSCrypt certificate"),
            Self::AllResolversFailed(failures) => {
                write!(f, "all DNSCrypt resolvers failed")?;
                for (addr, e) in failures {
                    write!(f, "; {addr}: {e}")?;
                }
                Ok(())
            }
            Self::AuthenticationFailure => {
                write!(f, "DNSCrypt authentication failure (Poly1305 tag mismatch)")
            }
            Self::NoRecord => write!(f, "no A or AAAA record found"),
            Self::ServerFailure(rcode) => write!(f, "resolver failed the query (RCODE {rcode})"),
            Self::Protocol(reason) => write!(f, "DNSCrypt protocol error: {reason}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Network(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Network(e)
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;

    use super::*;

    #[test]
    fn test_all_resolvers_failed_lists_every_failure_and_network_keeps_source() {
        let addr = SocketAddr::from(([127, 0, 0, 1], rand::random()));
        let err = Error::AllResolversFailed(vec![
            (addr, Error::InvalidCertificate),
            (addr, Error::Network(io::ErrorKind::TimedOut.into())),
        ]);
        assert_eq!(
            err.to_string(),
            format!(
                "all DNSCrypt resolvers failed; {addr}: no valid DNSCrypt certificate; \
                 {addr}: DNSCrypt network error: timed out"
            )
        );
        assert!(err.source().is_none());
        assert!(Error::from(io::Error::other("x")).source().is_some());
    }
}
