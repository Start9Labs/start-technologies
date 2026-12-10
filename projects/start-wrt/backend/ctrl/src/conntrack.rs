//! The router's tracked connections, read and ended over ctnetlink.

use std::io;

use nix::errno::Errno;
use nix::sys::socket::SockProtocol;

use crate::netlink;
use crate::prelude::*;

const NFNL_SUBSYS_CTNETLINK: u16 = 1;
const IPCTNL_MSG_CT_GET: u16 = 1;
const IPCTNL_MSG_CT_DELETE: u16 = 2;
const CTA_TUPLE_ORIG: u16 = 1;
const CTA_ID: u16 = 12;
const CTA_TUPLE_MASTER: u16 = 14;
const CTA_ZONE: u16 = 18;
const CTA_LABELS: u16 = 22;
const CTA_TUPLE_IP: u16 = 1;
const CTA_TUPLE_PROTO: u16 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Connection {
    /// `AF_INET` or `AF_INET6`.
    pub family: u8,
    /// Bit n is `ct label` n.
    pub labels: u128,
    pub original: Tuple,
    /// The original tuple of the connection that expected this one.
    pub master: Option<Tuple>,
    pub entry: Entry,
}

/// A tuple's addresses and protocol fields, as the kernel encodes them.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Tuple {
    ip: Vec<u8>,
    proto: Vec<u8>,
}

/// The ctnetlink request that deletes this one tracked connection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Entry(Vec<u8>);

impl Entry {
    /// A delete request without a tuple flushes the whole table.
    fn names_a_tuple(&self) -> bool {
        self.0
            .get(4..)
            .is_some_and(|attributes| netlink::attribute(attributes, CTA_TUPLE_ORIG).is_some())
    }
}

pub(crate) async fn connections() -> Result<Vec<Connection>, Error> {
    blocking(|| {
        let mut socket = netlink::Socket::open(SockProtocol::NetlinkNetFilter)?;
        let entries = socket.request(
            ctnetlink(IPCTNL_MSG_CT_GET),
            true,
            &[libc::AF_UNSPEC as u8, 0, 0, 0],
        )??;
        Ok(entries
            .iter()
            .filter_map(|entry| parse_entry(entry))
            .collect())
    })
    .await
}

/// Connections already gone are skipped.
pub(crate) async fn delete(entries: Vec<Entry>) -> Result<(), Error> {
    blocking(move || {
        let mut socket = netlink::Socket::open(SockProtocol::NetlinkNetFilter)?;
        let mut failure = None;
        for entry in entries.iter().filter(|entry| entry.names_a_tuple()) {
            match socket.request(ctnetlink(IPCTNL_MSG_CT_DELETE), false, &entry.0)? {
                Ok(_) | Err(Errno::ENOENT) => {}
                Err(errno) => failure = failure.or(Some(errno)),
            }
        }
        failure.map_or(Ok(()), |errno| Err(errno.into()))
    })
    .await
}

async fn blocking<T: Send + 'static>(
    exchange: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T, Error> {
    tokio::task::spawn_blocking(exchange)
        .await
        .map_err(|e| Error::new(eyre!("{e}"), ErrorKind::Network))?
        .map_err(|e| Error::new(eyre!("netlink: {e}"), ErrorKind::Network))
}

fn ctnetlink(message: u16) -> u16 {
    NFNL_SUBSYS_CTNETLINK << 8 | message
}

/// Reads one entry of a ctnetlink dump.
fn parse_entry(payload: &[u8]) -> Option<Connection> {
    let family = *payload.first()?;
    let attributes = payload.get(4..)?;
    let original = netlink::attribute(attributes, CTA_TUPLE_ORIG)?;
    let mut request = vec![family, 0, 0, 0];
    netlink::push_raw(&mut request, original.raw);
    for kind in [CTA_ZONE, CTA_ID] {
        if let Some(attribute) = netlink::attribute(attributes, kind) {
            netlink::push_raw(&mut request, attribute.raw);
        }
    }
    Some(Connection {
        family,
        labels: netlink::attribute(attributes, CTA_LABELS)
            .and_then(|labels| <[u8; 16]>::try_from(labels.value).ok())
            // nft stores label n as bit n of a host-order integer.
            .map_or(0, u128::from_ne_bytes),
        original: tuple(original.value)?,
        master: netlink::attribute(attributes, CTA_TUPLE_MASTER)
            .and_then(|master| tuple(master.value)),
        entry: Entry(request),
    })
}

fn tuple(nest: &[u8]) -> Option<Tuple> {
    Some(Tuple {
        ip: netlink::attribute(nest, CTA_TUPLE_IP)?.value.to_vec(),
        proto: netlink::attribute(nest, CTA_TUPLE_PROTO)?.value.to_vec(),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::net::IpAddr;

    use super::*;
    use crate::netlink::NLA_F_NESTED;

    const CTA_IP_V4_SRC: u16 = 1;
    const CTA_IP_V4_DST: u16 = 2;
    const CTA_IP_V6_SRC: u16 = 3;
    const CTA_IP_V6_DST: u16 = 4;
    const CTA_TUPLE_REPLY: u16 = 2;
    const CTA_TUPLE_ZONE: u16 = 3;
    const CTA_STATUS: u16 = 3;

    fn nested(kind: u16, children: &[(u16, &[u8])]) -> Vec<u8> {
        let mut value = Vec::new();
        for (kind, child) in children {
            netlink::push_attribute(&mut value, *kind, child);
        }
        let mut attribute = Vec::new();
        netlink::push_attribute(&mut attribute, kind | NLA_F_NESTED, &value);
        attribute
    }

    fn octets(address: IpAddr) -> Vec<u8> {
        match address {
            IpAddr::V4(address) => address.octets().to_vec(),
            IpAddr::V6(address) => address.octets().to_vec(),
        }
    }

    /// A tuple nest of `kind` from `source` port 47856 to `destination` port 443.
    pub(crate) fn tuple_nest(
        kind: u16,
        source: &str,
        destination: &str,
        extra: &[Vec<u8>],
    ) -> Vec<u8> {
        let (source, destination): (IpAddr, IpAddr) =
            (source.parse().unwrap(), destination.parse().unwrap());
        let (source_kind, destination_kind) = if source.is_ipv4() {
            (CTA_IP_V4_SRC, CTA_IP_V4_DST)
        } else {
            (CTA_IP_V6_SRC, CTA_IP_V6_DST)
        };
        let ip = nested(
            CTA_TUPLE_IP,
            &[
                (source_kind, &octets(source)),
                (destination_kind, &octets(destination)),
            ],
        );
        let proto = nested(
            CTA_TUPLE_PROTO,
            &[
                (1, &[6]),
                (2, &47856u16.to_be_bytes()),
                (3, &443u16.to_be_bytes()),
            ],
        );
        let mut value = [ip, proto].concat();
        for attribute in extra {
            value.extend(attribute);
        }
        let mut attribute = Vec::new();
        netlink::push_attribute(&mut attribute, kind | NLA_F_NESTED, &value);
        attribute
    }

    pub(crate) fn labels(bits: &[u8]) -> Vec<u8> {
        let value = bits.iter().fold(0u128, |labels, bit| labels | (1 << bit));
        let mut attribute = Vec::new();
        netlink::push_attribute(&mut attribute, CTA_LABELS, &value.to_ne_bytes());
        attribute
    }

    pub(crate) fn id(value: u32) -> Vec<u8> {
        let mut attribute = Vec::new();
        netlink::push_attribute(&mut attribute, CTA_ID, &value.to_be_bytes());
        attribute
    }

    pub(crate) fn connection(family: i32, attributes: &[Vec<u8>]) -> Connection {
        let payload = [vec![family as u8, 0, 0, 0], attributes.concat()].concat();
        parse_entry(&payload).unwrap()
    }

    #[test]
    fn a_dumped_entry_yields_its_labels_tuple_and_own_delete_request() {
        let original = tuple_nest(CTA_TUPLE_ORIG, "192.168.101.20", "1.1.1.1", &[]);
        let reply = tuple_nest(CTA_TUPLE_REPLY, "1.1.1.1", "192.168.2.20", &[]);
        let mut status = Vec::new();
        netlink::push_attribute(&mut status, CTA_STATUS, &0x19au32.to_be_bytes());
        let header = [libc::AF_INET as u8, 0, 0, 0];
        let payload = [
            &header[..],
            &original,
            &reply,
            &status,
            &labels(&[127, 126]),
            &id(0x1234_5678),
        ]
        .concat();

        let connection = parse_entry(&payload).unwrap();
        assert_eq!(connection.family, libc::AF_INET as u8);
        assert_eq!(connection.labels, (1u128 << 127) | (1 << 126));
        assert_eq!(connection.master, None);
        assert_eq!(
            connection.entry.0,
            [&header[..], &original, &id(0x1234_5678)].concat()
        );
        assert!(connection.entry.names_a_tuple());
    }

    #[test]
    fn an_unlabelled_entry_reads_no_labels() {
        let connection = connection(
            libc::AF_INET6,
            &[tuple_nest(
                CTA_TUPLE_ORIG,
                "fd00:0:0:65::20",
                "2606:4700::1111",
                &[],
            )],
        );
        assert_eq!(connection.family, libc::AF_INET6 as u8);
        assert_eq!(connection.labels, 0);
    }

    #[test]
    fn a_master_tuple_matches_its_masters_original_tuple_whatever_its_zone() {
        let mut zone = Vec::new();
        netlink::push_attribute(&mut zone, CTA_TUPLE_ZONE, &0u16.to_be_bytes());
        let master = connection(
            libc::AF_INET,
            &[tuple_nest(
                CTA_TUPLE_ORIG,
                "192.168.101.20",
                "1.1.1.1",
                &[zone],
            )],
        );
        let expected = connection(
            libc::AF_INET,
            &[
                tuple_nest(CTA_TUPLE_ORIG, "1.1.1.1", "192.168.101.20", &[]),
                tuple_nest(CTA_TUPLE_MASTER, "192.168.101.20", "1.1.1.1", &[]),
            ],
        );
        assert_eq!(expected.master.as_ref(), Some(&master.original));
        assert_ne!(expected.original, master.original);
    }

    #[test]
    fn only_a_request_naming_a_tuple_is_sent() {
        assert!(!Entry::default().names_a_tuple());
        assert!(!Entry(vec![libc::AF_INET as u8, 0, 0, 0]).names_a_tuple());
    }
}
