//! The router's tracked connections, read and deleted through `conntrack`.

use std::net::IpAddr;

use ipnet::IpNet;

use crate::invoke::Invoke;
use crate::prelude::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Connection {
    pub original_source: IpAddr,
    pub original_destination: IpAddr,
    /// The destination after DNAT.
    pub reply_source: IpAddr,
}

/// The live network state the WAN blackout evaluator acts on.
pub(crate) trait Flows {
    /// The `interface` list of `ubus call network.interface dump`.
    async fn interfaces(&self) -> Result<serde_json::Value, Error>;
    async fn connections(&self) -> Result<Vec<Connection>, Error>;
    /// Deletes entries matching the original addresses and reply source.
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

    async fn connections(&self) -> Result<Vec<Connection>, Error> {
        let mut connections = Vec::new();
        for family in ["ipv4", "ipv6"] {
            let output = tokio::process::Command::new("conntrack")
                .args(["-L", "-f", family])
                .invoke(ErrorKind::Network.into())
                .await?;
            connections.extend(parse_connections(&String::from_utf8_lossy(&output)));
        }
        Ok(connections)
    }

    async fn delete(&self, connections: &[Connection]) -> Result<(), Error> {
        let mut batch = std::io::Cursor::new(delete_batch(connections).into_bytes());
        tokio::process::Command::new("conntrack")
            .args(["--load-file", "/dev/stdin"])
            .input(Some(&mut batch))
            .invoke(ErrorKind::Network.into())
            .await?;
        Ok(())
    }
}

/// A line that matches nothing leaves the batch running.
fn delete_batch(connections: &[Connection]) -> String {
    connections
        .iter()
        .map(|connection| {
            let Connection {
                original_source,
                original_destination,
                reply_source,
            } = connection;
            let family = if original_source.is_ipv4() { "ipv4" } else { "ipv6" };
            format!(
                "-D -f {family} -s {original_source} -d {original_destination} -r {reply_source}\n"
            )
        })
        .collect()
}

fn parse_connections(listing: &str) -> Vec<Connection> {
    listing
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let mut address = |prefix: &str| -> Option<IpAddr> {
                fields.find_map(|field| field.strip_prefix(prefix))?.parse().ok()
            };
            Some(Connection {
                original_source: address("src=")?,
                original_destination: address("dst=")?,
                reply_source: address("src=")?,
            })
        })
        .collect()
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

/// Reads the networks under `key` of an interface's dump entry.
pub(crate) fn prefixes(interface: &serde_json::Value, key: &str) -> Vec<IpNet> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connections_keep_the_translated_destination() {
        let listing = "\
tcp      6 7439 ESTABLISHED src=192.168.101.20 dst=192.168.2.20 sport=47856 dport=443 packets=15 bytes=4601 src=192.168.1.30 dst=192.168.101.20 sport=443 dport=47856 packets=14 bytes=2914 [ASSURED] mark=0 use=1
icmpv6   58 29 src=fd00:0:0:65::20 dst=2606:4700::1111 type=128 code=0 id=7 src=2606:4700::1111 dst=fd00:0:0:65::20 type=129 code=0 id=7 mark=0 use=1
conntrack v1.4.8 (conntrack-tools): 2 flow entries have been shown.
";
        assert_eq!(
            parse_connections(listing),
            [
                Connection {
                    original_source: "192.168.101.20".parse().unwrap(),
                    original_destination: "192.168.2.20".parse().unwrap(),
                    reply_source: "192.168.1.30".parse().unwrap(),
                },
                Connection {
                    original_source: "fd00:0:0:65::20".parse().unwrap(),
                    original_destination: "2606:4700::1111".parse().unwrap(),
                    reply_source: "2606:4700::1111".parse().unwrap(),
                },
            ],
        );
    }

    #[test]
    fn delete_batch_filters_on_the_translated_destination_in_each_family() {
        let connections = [
            Connection {
                original_source: "192.168.101.20".parse().unwrap(),
                original_destination: "192.168.2.20".parse().unwrap(),
                reply_source: "192.168.1.30".parse().unwrap(),
            },
            Connection {
                original_source: "fd00:0:0:65::20".parse().unwrap(),
                original_destination: "2606:4700::1111".parse().unwrap(),
                reply_source: "2606:4700::1111".parse().unwrap(),
            },
        ];
        assert_eq!(
            delete_batch(&connections),
            "-D -f ipv4 -s 192.168.101.20 -d 192.168.2.20 -r 192.168.1.30\n\
             -D -f ipv6 -s fd00:0:0:65::20 -d 2606:4700::1111 -r 2606:4700::1111\n",
        );
    }

    #[test]
    fn interface_dump_yields_networks_and_router_addresses() {
        let interface = serde_json::json!({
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
            ["192.168.101.1", "fd00:0:0:66::1", "2001:db8:0:65::1"]
                .map(|a| a.parse::<IpAddr>().unwrap()),
        );
        assert_eq!(
            prefixes(&interface, "ipv6-prefix"),
            ["2001:db8::/56".parse::<IpNet>().unwrap()],
        );
    }
}
