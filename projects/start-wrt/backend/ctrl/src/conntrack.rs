//! The router's live forwarding state: its tracked connections, its routes and
//! fw4's loaded ruleset.

use std::collections::BTreeMap;
use std::io;
use std::net::IpAddr;

use ipnet::IpNet;
use nix::errno::Errno;
use nix::sys::socket::SockProtocol;

use crate::invoke::Invoke;
use crate::netlink;
use crate::prelude::*;

const NFNL_SUBSYS_CTNETLINK: u16 = 1;
const IPCTNL_MSG_CT_GET: u16 = 1;
const IPCTNL_MSG_CT_DELETE: u16 = 2;
const CTA_TUPLE_ORIG: u16 = 1;
const CTA_TUPLE_REPLY: u16 = 2;
const CTA_ID: u16 = 12;
const CTA_ZONE: u16 = 18;
const CTA_TUPLE_IP: u16 = 1;
const CTA_IP_V4_SRC: u16 = 1;
const CTA_IP_V4_DST: u16 = 2;
const CTA_IP_V6_SRC: u16 = 3;
const CTA_IP_V6_DST: u16 = 4;
const RTA_DST: u16 = 1;
const RTA_SRC: u16 = 2;
const RTA_IIF: u16 = 3;
const RTA_OIF: u16 = 4;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Connection {
    pub original_source: IpAddr,
    pub original_destination: IpAddr,
    /// The destination after DNAT.
    pub reply_source: IpAddr,
    pub entry: Entry,
}

/// The ctnetlink request that deletes this one tracked connection.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Entry(Vec<u8>);

impl Entry {
    /// A delete request without a tuple flushes the whole table.
    fn names_a_tuple(&self) -> bool {
        self.0
            .get(4..)
            .is_some_and(|attributes| netlink::attribute(attributes, CTA_TUPLE_ORIG).is_some())
    }
}

/// The kernel's forwarding decision for a packet arriving on `input`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct RouteQuery {
    pub destination: IpAddr,
    pub source: IpAddr,
    pub input: String,
}

/// The live network state the WAN blackout evaluator acts on.
pub(crate) trait Flows {
    /// The `interface` list of `ubus call network.interface dump`.
    async fn interfaces(&self) -> Result<serde_json::Value, Error>;
    /// fw4's table, as `nft -j` lists it.
    async fn ruleset(&self) -> Result<serde_json::Value, Error>;
    async fn connections(&self) -> Result<Vec<Connection>, Error>;
    /// Each lookup's output device; `None` where the kernel would not forward it.
    async fn routes(&self, lookups: &[RouteQuery]) -> Result<Vec<Option<String>>, Error>;
    /// Connections already gone are skipped.
    async fn delete(&self, connections: &[Connection]) -> Result<(), Error>;
}

pub(crate) struct System;

impl Flows for System {
    async fn interfaces(&self) -> Result<serde_json::Value, Error> {
        let output = tokio::process::Command::new("ubus")
            .args(["call", "network.interface", "dump"])
            .invoke(ErrorKind::Network.into())
            .await?;
        let mut dump: serde_json::Value = serde_json::from_slice(&output)
            .map_err(|e| Error::new(eyre!("parsing interface dump: {e}"), ErrorKind::Network))?;
        Ok(dump
            .get_mut("interface")
            .map(serde_json::Value::take)
            .unwrap_or_default())
    }

    async fn ruleset(&self) -> Result<serde_json::Value, Error> {
        let output = tokio::process::Command::new("nft")
            .args(["-j", "list", "table", "inet", "fw4"])
            .invoke(ErrorKind::Network.into())
            .await?;
        serde_json::from_slice(&output)
            .map_err(|e| Error::new(eyre!("parsing the fw4 ruleset: {e}"), ErrorKind::Network))
    }

    async fn connections(&self) -> Result<Vec<Connection>, Error> {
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

    async fn routes(&self, lookups: &[RouteQuery]) -> Result<Vec<Option<String>>, Error> {
        let lookups = lookups.to_vec();
        blocking(move || {
            let mut socket = netlink::Socket::open(SockProtocol::NetlinkRoute)?;
            let mut indexes = BTreeMap::new();
            let mut names = BTreeMap::new();
            let mut outputs = Vec::with_capacity(lookups.len());
            for lookup in &lookups {
                let input = *indexes
                    .entry(lookup.input.clone())
                    .or_insert_with(|| nix::net::if_::if_nametoindex(lookup.input.as_str()).ok());
                let output = match input {
                    Some(input) => socket
                        .request(
                            libc::RTM_GETROUTE as u16,
                            false,
                            &route_request(lookup, input),
                        )?
                        .ok()
                        .and_then(|replies| replies.iter().find_map(|reply| route_output(reply))),
                    None => None,
                };
                outputs.push(output.and_then(|output| {
                    names
                        .entry(output)
                        .or_insert_with(|| {
                            nix::net::if_::if_indextoname(output)
                                .ok()
                                .and_then(|name| name.into_string().ok())
                        })
                        .clone()
                }));
            }
            Ok(outputs)
        })
        .await
    }

    async fn delete(&self, connections: &[Connection]) -> Result<(), Error> {
        let entries: Vec<Entry> = connections.iter().map(|c| c.entry.clone()).collect();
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
    let (original_source, original_destination) = tuple_addresses(original.value)?;
    let (reply_source, _) =
        tuple_addresses(netlink::attribute(attributes, CTA_TUPLE_REPLY)?.value)?;
    let mut request = vec![family, 0, 0, 0];
    netlink::push_raw(&mut request, original.raw);
    for kind in [CTA_ZONE, CTA_ID] {
        if let Some(attribute) = netlink::attribute(attributes, kind) {
            netlink::push_raw(&mut request, attribute.raw);
        }
    }
    Some(Connection {
        original_source,
        original_destination,
        reply_source,
        entry: Entry(request),
    })
}

fn tuple_addresses(tuple: &[u8]) -> Option<(IpAddr, IpAddr)> {
    let ip = netlink::attribute(tuple, CTA_TUPLE_IP)?.value;
    let address = |kind| -> Option<IpAddr> {
        let value = netlink::attribute(ip, kind)?.value;
        match value.len() {
            4 => Some(IpAddr::from(<[u8; 4]>::try_from(value).ok()?)),
            16 => Some(IpAddr::from(<[u8; 16]>::try_from(value).ok()?)),
            _ => None,
        }
    };
    address(CTA_IP_V4_SRC)
        .zip(address(CTA_IP_V4_DST))
        .or_else(|| address(CTA_IP_V6_SRC).zip(address(CTA_IP_V6_DST)))
}

fn octets(address: IpAddr) -> Vec<u8> {
    match address {
        IpAddr::V4(address) => address.octets().to_vec(),
        IpAddr::V6(address) => address.octets().to_vec(),
    }
}

/// An `RTM_GETROUTE` for a packet arriving on the interface with index `input`.
fn route_request(lookup: &RouteQuery, input: u32) -> Vec<u8> {
    let (family, length) = if lookup.destination.is_ipv4() {
        (libc::AF_INET, 32)
    } else {
        (libc::AF_INET6, 128)
    };
    let mut request = vec![family as u8, length, length, 0, 0, 0, 0, 0];
    request.extend(0u32.to_ne_bytes());
    netlink::push_attribute(&mut request, RTA_DST, &octets(lookup.destination));
    netlink::push_attribute(&mut request, RTA_SRC, &octets(lookup.source));
    netlink::push_attribute(&mut request, RTA_IIF, &input.to_ne_bytes());
    request
}

/// The output interface index of an `RTM_NEWROUTE` reply.
fn route_output(reply: &[u8]) -> Option<u32> {
    let value = netlink::attribute(reply.get(12..)?, RTA_OIF)?.value;
    Some(u32::from_ne_bytes(value.try_into().ok()?))
}

fn entries<'a>(
    value: &'a serde_json::Value,
    key: &str,
) -> impl Iterator<Item = (IpAddr, &'a serde_json::Value)> {
    value[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| Some((entry["address"].as_str()?.parse().ok()?, &entry["mask"])))
}

fn prefixes(interface: &serde_json::Value, key: &str) -> Vec<IpNet> {
    entries(interface, key)
        .filter_map(|(address, mask)| {
            let mask = u8::try_from(mask.as_u64()?).ok()?;
            Some(IpNet::new(address, mask).ok()?.trunc())
        })
        .collect()
}

/// The networks an interface's addresses and assigned IPv6 prefixes span.
pub(crate) fn interface_networks(interface: &serde_json::Value) -> Vec<IpNet> {
    ["ipv4-address", "ipv6-address", "ipv6-prefix-assignment"]
        .into_iter()
        .flat_map(|key| prefixes(interface, key))
        .collect()
}

/// The router's own addresses on an interface.
pub(crate) fn interface_addresses(interface: &serde_json::Value) -> Vec<IpAddr> {
    let assigned = interface["ipv6-prefix-assignment"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|assignment| {
            assignment["local-address"]["address"]
                .as_str()?
                .parse()
                .ok()
        });
    entries(interface, "ipv4-address")
        .chain(entries(interface, "ipv6-address"))
        .map(|(address, _)| address)
        .chain(assigned)
        .collect()
}

/// The device fw4 matches an interface by.
pub(crate) fn interface_device(interface: &serde_json::Value) -> Option<&str> {
    interface["l3_device"]
        .as_str()
        .or_else(|| interface["device"].as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::netlink::NLA_F_NESTED;

    fn nested(kind: u16, children: &[(u16, &[u8])]) -> Vec<u8> {
        let mut value = Vec::new();
        for (kind, child) in children {
            netlink::push_attribute(&mut value, *kind, child);
        }
        let mut attribute = Vec::new();
        netlink::push_attribute(&mut attribute, kind | NLA_F_NESTED, &value);
        attribute
    }

    fn tuple(kind: u16, ip: Vec<u8>) -> Vec<u8> {
        let proto = nested(
            2,
            &[
                (1, &[6]),
                (2, &47856u16.to_be_bytes()),
                (3, &443u16.to_be_bytes()),
            ],
        );
        let mut value = ip;
        value.extend(proto);
        let mut attribute = Vec::new();
        netlink::push_attribute(&mut attribute, kind | NLA_F_NESTED, &value);
        attribute
    }

    fn addresses(source: IpAddr, destination: IpAddr) -> Vec<u8> {
        let (source_kind, destination_kind) = if source.is_ipv4() {
            (CTA_IP_V4_SRC, CTA_IP_V4_DST)
        } else {
            (CTA_IP_V6_SRC, CTA_IP_V6_DST)
        };
        nested(
            CTA_TUPLE_IP,
            &[
                (source_kind, &octets(source)),
                (destination_kind, &octets(destination)),
            ],
        )
    }

    fn address(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn a_dumped_entry_yields_its_addresses_and_its_own_delete_request() {
        let original = tuple(
            CTA_TUPLE_ORIG,
            addresses(address("192.168.101.20"), address("192.168.2.20")),
        );
        let reply = tuple(
            CTA_TUPLE_REPLY,
            addresses(address("192.168.1.30"), address("192.168.101.20")),
        );
        let mut status = Vec::new();
        netlink::push_attribute(&mut status, 3, &0x19au32.to_be_bytes());
        let mut id = Vec::new();
        netlink::push_attribute(&mut id, CTA_ID, &0x1234_5678u32.to_be_bytes());
        let header = [libc::AF_INET as u8, 0, 0, 0];
        let payload = [&header[..], &original, &reply, &status, &id].concat();

        let connection = parse_entry(&payload).unwrap();
        assert_eq!(connection.original_source, address("192.168.101.20"));
        assert_eq!(connection.original_destination, address("192.168.2.20"));
        assert_eq!(connection.reply_source, address("192.168.1.30"));
        assert_eq!(connection.entry.0, [&header[..], &original, &id].concat());
        assert!(connection.entry.names_a_tuple());
    }

    #[test]
    fn an_ipv6_entry_reads_sixteen_byte_addresses() {
        let (source, destination) = (address("fd00:0:0:65::20"), address("2606:4700::1111"));
        let payload = [
            &[libc::AF_INET6 as u8, 0, 0, 0][..],
            &tuple(CTA_TUPLE_ORIG, addresses(source, destination)),
            &tuple(CTA_TUPLE_REPLY, addresses(destination, source)),
        ]
        .concat();
        let connection = parse_entry(&payload).unwrap();
        assert_eq!(connection.original_source, source);
        assert_eq!(connection.original_destination, destination);
        assert_eq!(connection.reply_source, destination);
    }

    #[test]
    fn only_a_request_naming_a_tuple_is_sent() {
        assert!(!Entry::default().names_a_tuple());
        assert!(!Entry(vec![libc::AF_INET as u8, 0, 0, 0]).names_a_tuple());
    }

    #[test]
    fn route_lookups_carry_source_destination_and_input() {
        let lookup = RouteQuery {
            destination: address("1.1.1.1"),
            source: address("192.168.101.20"),
            input: "br-lan.101".into(),
        };
        let mut expected = vec![libc::AF_INET as u8, 32, 32, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        netlink::push_attribute(&mut expected, RTA_DST, &[1, 1, 1, 1]);
        netlink::push_attribute(&mut expected, RTA_SRC, &[192, 168, 101, 20]);
        netlink::push_attribute(&mut expected, RTA_IIF, &7u32.to_ne_bytes());
        assert_eq!(route_request(&lookup, 7), expected);

        let mut reply = vec![0; 12];
        netlink::push_attribute(&mut reply, RTA_DST, &[1, 1, 1, 1]);
        netlink::push_attribute(&mut reply, RTA_OIF, &3u32.to_ne_bytes());
        assert_eq!(route_output(&reply), Some(3));
        assert_eq!(route_output(&[0; 12]), None);
    }

    #[test]
    fn interface_dump_yields_networks_router_addresses_and_device() {
        let interface = serde_json::json!({
            "l3_device": "br-lan.101",
            "device": "br-lan",
            "ipv4-address": [{ "address": "192.168.101.1", "mask": 24 }],
            "ipv6-address": [{ "address": "fd00:0:0:66::1", "mask": 64 }],
            "ipv6-prefix-assignment": [{
                "address": "2001:db8:0:65::",
                "mask": 64,
                "local-address": { "address": "2001:db8:0:65::1", "mask": 64 },
            }],
            "ipv6-prefix": [{ "address": "2001:db8::", "mask": 56 }],
        });
        assert_eq!(
            interface_networks(&interface),
            ["192.168.101.0/24", "fd00:0:0:66::/64", "2001:db8:0:65::/64"]
                .map(|n| n.parse::<IpNet>().unwrap()),
        );
        assert_eq!(
            interface_addresses(&interface),
            ["192.168.101.1", "fd00:0:0:66::1", "2001:db8:0:65::1"].map(address),
        );
        assert_eq!(interface_device(&interface), Some("br-lan.101"));
        assert_eq!(
            interface_device(&serde_json::json!({ "device": "eth1" })),
            Some("eth1"),
        );
    }
}
