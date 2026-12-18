//! Public view of a decrypted DNS response.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

use crate::packet;

/// A DNS record type (QTYPE/TYPE), such as [`RecordType::HTTPS`].
///
/// Any value can be queried; the constants cover common types.
///
/// ```
/// use dnscrypt::RecordType;
///
/// assert_eq!(RecordType::HTTPS, RecordType(65));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RecordType(pub u16);

impl RecordType {
    /// IPv4 address (RFC 1035).
    pub const A: Self = Self(1);
    /// Authoritative name server (RFC 1035).
    pub const NS: Self = Self(2);
    /// Canonical name (RFC 1035).
    pub const CNAME: Self = Self(5);
    /// Start of authority (RFC 1035).
    pub const SOA: Self = Self(6);
    /// Domain name pointer (RFC 1035).
    pub const PTR: Self = Self(12);
    /// Mail exchange (RFC 1035).
    pub const MX: Self = Self(15);
    /// Text strings (RFC 1035).
    pub const TXT: Self = Self(16);
    /// IPv6 address (RFC 3596).
    pub const AAAA: Self = Self(28);
    /// Service locator (RFC 2782).
    pub const SRV: Self = Self(33);
    /// Service binding (RFC 9460).
    pub const SVCB: Self = Self(64);
    /// HTTPS service binding, which also carries ECH configs (RFC 9460).
    pub const HTTPS: Self = Self(65);
    /// Certification authority authorization (RFC 8659).
    pub const CAA: Self = Self(257);
}

/// A decrypted and authenticated DNS response, returned by
/// [`Client::query`](crate::Client::query).
///
/// Its RCODE is always NOERROR (0) or NXDOMAIN (3); other codes are reported
/// as [`Error::ServerFailure`](crate::Error::ServerFailure). Cloning is cheap.
///
/// [`records`](Self::records) exposes each answer's raw RDATA. Names inside
/// RDATA (e.g. MX or CNAME targets) may be compressed; parse
/// [`as_bytes`](Self::as_bytes) with a full DNS library to expand them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response(Arc<[u8]>);

impl Response {
    pub(crate) fn new(message: Vec<u8>) -> Self {
        Self(message.into())
    }

    /// The response code: 0 (NOERROR) or 3 (NXDOMAIN).
    #[must_use]
    pub fn rcode(&self) -> u8 {
        packet::rcode(&self.0).unwrap_or_default()
    }

    /// Whether the resolver set the AD bit, i.e. validated the answer with
    /// DNSSEC.
    ///
    /// The resolver's verdict is trustworthy only because `DNSCrypt`
    /// authenticates the channel to it (RFC 4035 §4.9.3, RFC 6840 §5.7).
    /// It is not a local DNSSEC validation.
    #[must_use]
    pub fn authenticated_data(&self) -> bool {
        self.0.get(3).is_some_and(|flags| flags & 0x20 != 0)
    }

    /// The records of the answer section, in order.
    pub fn records(&self) -> impl Iterator<Item = Record<'_>> {
        packet::answers(&self.0)
    }

    /// The complete DNS message in wire format.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The lowest TTL in the answer section, or 0 if it is empty.
    pub(crate) fn min_ttl(&self) -> u32 {
        self.records().map(|r| r.ttl).min().unwrap_or(0)
    }
}

/// One answer record of a [`Response`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Record<'a> {
    /// The record type.
    pub rtype: RecordType,
    /// Time to live, in seconds.
    pub ttl: u32,
    /// The raw RDATA.
    pub rdata: &'a [u8],
}

impl Record<'_> {
    /// The address of an A or AAAA record, or `None` for any other record.
    #[must_use]
    pub fn ip(&self) -> Option<IpAddr> {
        match self.rtype {
            RecordType::A => <[u8; 4]>::try_from(self.rdata)
                .ok()
                .map(|v4| Ipv4Addr::from(v4).into()),
            RecordType::AAAA => <[u8; 16]>::try_from(self.rdata)
                .ok()
                .map(|v6| Ipv6Addr::from(v6).into()),
            _ => None,
        }
    }

    /// The character-strings of a TXT record joined together, or `None` for
    /// any other record. A string that overruns the RDATA ends the text.
    #[must_use]
    pub fn txt(&self) -> Option<Vec<u8>> {
        if self.rtype != RecordType::TXT {
            return None;
        }
        let mut txt = Vec::new();
        let mut rest = self.rdata;
        while let Some((&len, tail)) = rest.split_first() {
            let Some((chunk, tail)) = tail.split_at_checked(usize::from(len)) else {
                break;
            };
            txt.extend_from_slice(chunk);
            rest = tail;
        }
        Some(txt)
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::as_conversions
)]
mod tests {
    use super::*;
    use crate::packet::tests::{random_label, random_name};
    use crate::packet::{DomainName, build_query};
    use crate::testutil::build_response;

    #[test]
    fn test_records_expose_addresses_text_and_min_ttl() {
        let query = build_query(
            &DomainName::new(&random_name()).unwrap(),
            RecordType::A,
            rand::random(),
            0,
        );
        let v4: [u8; 4] = rand::random();
        let v6: [u8; 16] = rand::random();
        let ttls: [u32; 4] = rand::random();
        let (a, b) = (random_label(10), random_label(20));
        let txt = [
            [a.len() as u8].as_slice(),
            a.as_bytes(),
            &[b.len() as u8],
            b.as_bytes(),
        ]
        .concat();
        let response = Response::new(build_response(
            &query,
            &[
                (RecordType::CNAME, ttls[0], random_label(10).into_bytes()),
                (RecordType::A, ttls[1], v4.to_vec()),
                (RecordType::AAAA, ttls[2], v6.to_vec()),
                (RecordType::TXT, ttls[3], txt),
                (RecordType::A, u32::MAX, vec![1, 2, 3]), // wrong length
            ],
        ));

        let ips: Vec<_> = response.records().filter_map(|r| r.ip()).collect();
        assert_eq!(ips, [IpAddr::from(v4), IpAddr::from(v6)]);
        let texts: Vec<_> = response.records().filter_map(|r| r.txt()).collect();
        assert_eq!(texts, [format!("{a}{b}").into_bytes()]);
        assert_eq!(response.min_ttl(), *ttls.iter().min().unwrap());
        assert_eq!(response.rcode(), 0);
        assert_eq!(response.as_bytes().len(), response.0.len());
        assert!(response.authenticated_data());

        let overrun = Record {
            rtype: RecordType::TXT,
            ttl: 0,
            rdata: &[255, 0],
        };
        assert_eq!(overrun.txt(), Some(Vec::new()));
        assert_eq!(Response::new(query).min_ttl(), 0);
    }
}
