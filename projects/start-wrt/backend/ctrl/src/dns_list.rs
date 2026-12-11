use std::net::IpAddr;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uciedit::{Configs, TypedSection};

use crate::dns::DnsServer;
use crate::prelude::*;

pub const WAN_LIST: &str = "wan";
const MAX_SERVERS: usize = 16;
const TIMEOUT_MS: std::ops::RangeInclusive<u32> = 100..=60_000;

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, visit_rs::VisitVariants,
)]
#[serde(rename_all = "snake_case")]
pub enum DnsMethod {
    #[default]
    Fastest,
    InOrder,
    Random,
}
rpc_toolkit::reflect_ts!(DnsMethod);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, visit_rs::VisitVariants)]
#[serde(rename_all = "snake_case")]
pub enum DnsTransport {
    Plain,
    Tls,
    Https,
    Dnscrypt,
}
rpc_toolkit::reflect_ts!(DnsTransport);

/// Anonymized DNSCrypt relays for a DNSCrypt server.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, visit_rs::VisitVariants,
)]
#[serde(rename_all = "snake_case")]
pub enum DnsRelayMode {
    /// Queries go to the server directly.
    #[default]
    Off,
    /// Any relay in DNSCrypt's signed relay list.
    Automatic,
    /// The relays in `relays`.
    Chosen,
}
rpc_toolkit::reflect_ts!(DnsRelayMode);

/// What a list's forwarder does with answers whose DNSSEC signatures fail.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, visit_rs::VisitVariants,
)]
#[serde(rename_all = "snake_case")]
pub enum DnsDnssec {
    /// Answers pass through unchecked.
    #[default]
    Off,
    /// Failed answers still reach the client, without the AD bit.
    Check,
    /// Failed answers become SERVFAIL.
    Enforce,
}
rpc_toolkit::reflect_ts!(DnsDnssec);

impl DnsDnssec {
    pub(crate) fn is_off(&self) -> bool {
        matches!(self, Self::Off)
    }
}

/// One upstream server of a DNS list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct DnsListServer {
    pub transport: DnsTransport,
    pub address: IpAddr,
    /// Name that a DoT or DoH server's certificate must carry. Unset, the certificate must carry the address.
    #[serde(default)]
    pub name: Option<String>,
    /// DoH request path. Unset is `/dns-query`.
    #[serde(default)]
    pub path: Option<String>,
    /// `sdns://` stamp of a DNSCrypt server, whose address it sets.
    #[serde(default)]
    pub stamp: Option<String>,
    #[serde(default)]
    pub relay_mode: DnsRelayMode,
    /// Relay stamps used when `relay_mode` is `chosen`.
    #[serde(default)]
    pub relays: Vec<String>,
    pub timeout_ms: u32,
    pub enabled: bool,
}
rpc_toolkit::reflect_ts!(DnsListServer);

impl DnsListServer {
    /// A profile override or VPN resolver, which carries only an address and a DoH flag.
    pub fn from_legacy(server: &DnsServer) -> Option<Self> {
        Some(Self {
            transport: if server.ssl {
                DnsTransport::Https
            } else {
                DnsTransport::Plain
            },
            address: server.address.parse().ok()?,
            name: None,
            path: None,
            stamp: None,
            relay_mode: DnsRelayMode::Off,
            relays: Vec::new(),
            timeout_ms: if server.ssl { 3000 } else { 2000 },
            enabled: true,
        })
    }
}

/// A profile's or VPN's own servers. Unset `enabled` keeps the servers unused.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct DnsList {
    pub enabled: bool,
    pub method: DnsMethod,
    #[serde(default)]
    pub dnssec: DnsDnssec,
    pub servers: Vec<DnsListServer>,
}
rpc_toolkit::reflect_ts!(DnsList);

/// The list of the profile on `interface`.
pub fn profile_list(interface: &str) -> String {
    format!("profile_{interface}")
}

/// The list of the VPN client on `interface`.
pub fn vpn_list(interface: &str) -> String {
    format!("vpn_{interface}")
}

/// Plain servers on the addresses that a WireGuard config's `DNS =` line names.
pub fn plain_list(addresses: &[IpAddr]) -> DnsList {
    DnsList {
        enabled: !addresses.is_empty(),
        method: DnsMethod::default(),
        dnssec: DnsDnssec::Off,
        servers: addresses
            .iter()
            .map(|&address| DnsListServer {
                transport: DnsTransport::Plain,
                address,
                name: None,
                path: None,
                stamp: None,
                relay_mode: DnsRelayMode::Off,
                relays: Vec::new(),
                timeout_ms: 2000,
                enabled: true,
            })
            .collect(),
    }
}

/// Cloudflare's 1.1.1.1 over DoT, or its IPv6 address for a tunnel without IPv4.
pub fn tunnel_default(ipv4: bool) -> DnsList {
    let address = if ipv4 {
        IpAddr::from([1, 1, 1, 1])
    } else {
        IpAddr::from([0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111])
    };
    DnsList {
        enabled: true,
        method: DnsMethod::default(),
        dnssec: DnsDnssec::Off,
        servers: vec![DnsListServer {
            transport: DnsTransport::Tls,
            address,
            name: Some("cloudflare-dns.com".into()),
            path: None,
            stamp: None,
            relay_mode: DnsRelayMode::Off,
            relays: Vec::new(),
            timeout_ms: 3000,
            enabled: true,
        }],
    }
}

impl DnsList {
    /// The servers that queries go to, or none when the list is off.
    pub fn active(&self) -> Vec<DnsListServer> {
        if !self.enabled {
            return Vec::new();
        }
        self.servers.iter().filter(|s| s.enabled).cloned().collect()
    }

    /// Sets each DNSCrypt server's address from its stamp, then validates the list.
    pub fn checked(mut self) -> Result<Self, Error> {
        self.normalize();
        self.validate()?;
        Ok(self)
    }

    /// Sets each DNSCrypt server's address from its stamp.
    pub fn normalize(&mut self) {
        for s in &mut self.servers {
            if let Some(resolver) = s
                .stamp
                .as_deref()
                .and_then(|stamp| dnscrypt::Resolver::from_stamp(stamp).ok())
            {
                s.address = resolver.addr.ip();
            }
        }
    }

    pub fn validate(&self) -> Result<(), Error> {
        let invalid = |msg: String| Error::new(eyre!("{msg}"), ErrorKind::InvalidRequest);
        if self.servers.len() > MAX_SERVERS {
            return Err(invalid(format!("at most {MAX_SERVERS} servers")));
        }
        if self.enabled && !self.servers.iter().any(|s| s.enabled) {
            return Err(invalid("enable at least one server".into()));
        }
        for s in &self.servers {
            let addr = s.address;
            if !TIMEOUT_MS.contains(&s.timeout_ms) {
                return Err(invalid(format!("{addr}: timeout must be 100 to 60000 ms")));
            }
            if s.name
                .as_deref()
                .is_some_and(|n| n.trim().is_empty() || n.contains(char::is_whitespace))
            {
                return Err(invalid(format!("{addr}: invalid certificate name")));
            }
            if s.transport == DnsTransport::Dnscrypt {
                validate_dnscrypt(s).map_err(|e| invalid(format!("{addr}: {e}")))?;
                continue;
            }
            if s.stamp.is_some() || s.relay_mode != DnsRelayMode::Off || !s.relays.is_empty() {
                return Err(invalid(format!(
                    "{addr}: only DNSCrypt servers take a stamp or relays"
                )));
            }
            match s.transport {
                DnsTransport::Plain if s.name.is_some() || s.path.is_some() => {
                    return Err(invalid(format!(
                        "{addr}: plain servers take no name or path"
                    )));
                }
                DnsTransport::Tls if s.path.is_some() => {
                    return Err(invalid(format!("{addr}: DoT servers take no path")));
                }
                DnsTransport::Https
                    if s.path.as_deref().is_some_and(|p| {
                        !p.starts_with('/') || p.contains(char::is_whitespace)
                    }) =>
                {
                    return Err(invalid(format!("{addr}: path must start with /")));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn validate_dnscrypt(s: &DnsListServer) -> Result<(), String> {
    if s.name.is_some() || s.path.is_some() {
        return Err("DNSCrypt servers take a stamp, not a certificate name or path".into());
    }
    let stamp = s.stamp.as_deref().ok_or("DNSCrypt servers need a stamp")?;
    let resolver = dnscrypt::Resolver::from_stamp(stamp).map_err(|e| e.to_string())?;
    if resolver.addr.ip() != s.address {
        return Err(format!("address must match the stamp's {}", resolver.addr));
    }
    match s.relay_mode {
        DnsRelayMode::Chosen if s.relays.is_empty() => {
            return Err("choose at least one relay".into())
        }
        DnsRelayMode::Off | DnsRelayMode::Automatic if !s.relays.is_empty() => {
            return Err("relays are only kept when they are chosen".into());
        }
        _ => {}
    }
    for relay in &s.relays {
        dnscrypt::Relay::from_stamp(relay).map_err(|e| format!("relay: {e}"))?;
    }
    Ok(())
}

#[derive(Debug, TypedSection, Default)]
#[uci(ty = "dns_list")]
pub struct UciDnsList {
    #[uci(default)]
    pub enabled: bool,
    pub method: Option<String>,
    pub dnssec: Option<String>,
}

#[derive(Debug, TypedSection, Default)]
#[uci(ty = "dns_server")]
pub struct UciDnsServer {
    pub list: String,
    pub transport: String,
    pub address: String,
    pub name: Option<String>,
    pub path: Option<String>,
    pub stamp: Option<String>,
    pub relay_mode: Option<String>,
    #[uci(rename = "relay")]
    pub relays: Vec<String>,
    pub timeout: Option<String>,
    #[uci(default_value = true)]
    pub enabled: bool,
}

fn from_word<T: DeserializeOwned>(word: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(word.to_owned())).ok()
}

fn to_word<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(word)) => word,
        _ => unreachable!("unit variants serialize as strings"),
    }
}

/// Reads the list named `name`. Unreadable servers are skipped.
pub fn read_list(cfgs: &Configs, name: &str) -> DnsList {
    let mut list = DnsList::default();
    for section in &cfgs["startwrt"].sections {
        if let Ok(uci) = section.get::<UciDnsList>() {
            if section.name().as_deref() == Some(name) {
                list.enabled = uci.enabled;
                list.method = uci
                    .method
                    .as_deref()
                    .and_then(from_word)
                    .unwrap_or_default();
                list.dnssec = uci
                    .dnssec
                    .as_deref()
                    .and_then(from_word)
                    .unwrap_or_default();
            }
        } else if let Ok(uci) = section.get::<UciDnsServer>() {
            if uci.list != name {
                continue;
            }
            let (Some(transport), Ok(address)) = (from_word(&uci.transport), uci.address.parse())
            else {
                continue;
            };
            list.servers.push(DnsListServer {
                transport,
                address,
                name: uci.name,
                path: uci.path,
                stamp: uci.stamp,
                relay_mode: uci
                    .relay_mode
                    .as_deref()
                    .and_then(from_word)
                    .unwrap_or_default(),
                relays: uci.relays,
                timeout_ms: uci.timeout.and_then(|t| t.parse().ok()).unwrap_or(
                    if transport == DnsTransport::Plain {
                        2000
                    } else {
                        3000
                    },
                ),
                enabled: uci.enabled,
            });
        }
    }
    list
}

/// Writes the list named `name`, or removes it when it is off and has no servers.
pub fn save_list(cfgs: &mut Configs, name: &str, list: &DnsList) -> Result<(), Error> {
    if !list.enabled && list.servers.is_empty() {
        remove_list(cfgs, name);
        return Ok(());
    }
    write_list(cfgs, name, list)
}

/// Removes the list named `name` and its servers.
pub fn remove_list(cfgs: &mut Configs, name: &str) {
    cfgs["startwrt"].sections.retain(|s| {
        !((UciDnsList::is_type(&s.ty()) && s.name().as_deref() == Some(name))
            || s.get::<UciDnsServer>().is_ok_and(|s| s.list == name))
    });
}

/// Replaces the list named `name`, keeping its place among the sections.
pub fn write_list(cfgs: &mut Configs, name: &str, list: &DnsList) -> Result<(), Error> {
    let config = &mut cfgs["startwrt"];
    let ours = |s: &uciedit::Section| {
        (UciDnsList::is_type(&s.ty()) && s.name().as_deref() == Some(name))
            || s.get::<UciDnsServer>().is_ok_and(|s| s.list == name)
    };
    let at = config.sections.iter().position(ours);
    config.sections.retain(|s| !ours(s));
    let start = config.sections.len();
    config.append(
        &UciDnsList {
            enabled: list.enabled,
            method: Some(to_word(&list.method)),
            dnssec: (!list.dnssec.is_off()).then(|| to_word(&list.dnssec)),
        },
        Some(name),
    )?;
    for s in &list.servers {
        config.append(
            &UciDnsServer {
                list: name.to_owned(),
                transport: to_word(&s.transport),
                address: s.address.to_string(),
                name: s.name.clone(),
                path: s.path.clone(),
                stamp: s.stamp.clone(),
                relay_mode: (s.transport == DnsTransport::Dnscrypt).then(|| to_word(&s.relay_mode)),
                relays: s.relays.clone(),
                timeout: Some(s.timeout_ms.to_string()),
                enabled: s.enabled,
            },
            None,
        )?;
    }
    if let Some(at) = at {
        let added: Vec<_> = config.sections.drain(start..).collect();
        config.sections.splice(at..at, added);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use uciedit::{parse_all, Arena};

    use super::*;

    const QUAD9: &str = "sdns://AQMAAAAAAAAADDkuOS45Ljk6ODQ0MyBnyEe4yHWM0SAkVUO-dWdG3zTfHYTAC4xHA2jfgh2GPhkyLmRuc2NyeXB0LWNlcnQucXVhZDkubmV0";
    const RELAY: &str = "sdns://gRAxOTguNy41OC4yMjc6NDQz";

    fn dnscrypt(relay_mode: DnsRelayMode, relays: &[&str]) -> DnsListServer {
        DnsListServer {
            transport: DnsTransport::Dnscrypt,
            address: "0.0.0.0".parse().unwrap(),
            name: None,
            path: None,
            stamp: Some(QUAD9.into()),
            relay_mode,
            relays: relays.iter().map(|r| r.to_string()).collect(),
            timeout_ms: 3000,
            enabled: true,
        }
    }

    fn list(servers: Vec<DnsListServer>) -> DnsList {
        let mut list = DnsList {
            enabled: true,
            method: DnsMethod::InOrder,
            dnssec: DnsDnssec::Off,
            servers,
        };
        list.normalize();
        list
    }

    #[test]
    fn dnscrypt_servers_take_their_address_from_the_stamp() {
        let list = list(vec![dnscrypt(DnsRelayMode::Off, &[])]);
        assert_eq!(list.servers[0].address.to_string(), "9.9.9.9");
        list.validate().unwrap();
    }

    #[test]
    fn rejects_invalid_dnscrypt_servers() {
        let invalid = |server| list(vec![server]).validate().is_err();
        assert!(invalid(dnscrypt(DnsRelayMode::Chosen, &[])));
        assert!(invalid(dnscrypt(DnsRelayMode::Automatic, &[RELAY])));
        assert!(invalid(dnscrypt(DnsRelayMode::Chosen, &["sdns://AAAA"])));
        assert!(invalid(DnsListServer {
            stamp: Some("sdns://AAAA".into()),
            ..dnscrypt(DnsRelayMode::Off, &[])
        }));
        assert!(invalid(DnsListServer {
            name: Some("dns.quad9.net".into()),
            ..dnscrypt(DnsRelayMode::Off, &[])
        }));
        assert!(invalid(DnsListServer {
            transport: DnsTransport::Plain,
            ..dnscrypt(DnsRelayMode::Off, &[])
        }));
        assert!(!invalid(dnscrypt(DnsRelayMode::Chosen, &[RELAY])));
    }

    #[tokio::test]
    async fn dnscrypt_servers_round_trip_through_uci() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("startwrt"), "").unwrap();
        let saved = list(vec![
            dnscrypt(DnsRelayMode::Chosen, &[RELAY]),
            dnscrypt(DnsRelayMode::Automatic, &[]),
        ]);
        {
            let arena = Arena::new();
            let mut cfgs = parse_all(dir.path(), &arena, &["startwrt"]).await.unwrap();
            write_list(&mut cfgs, WAN_LIST, &saved).unwrap();
            uciedit::dump_all(dir.path(), cfgs).await.unwrap();
        }
        let arena = Arena::new();
        let cfgs = parse_all(dir.path(), &arena, &["startwrt"]).await.unwrap();
        assert_eq!(read_list(&cfgs, WAN_LIST), saved);
    }
}
