use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use serde::Deserialize;

/// One forwarder instance: where it listens and the servers that it asks.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub listen: SocketAddr,
    /// Network device that every upstream socket is bound to.
    #[serde(default)]
    pub interface: Option<String>,
    pub method: Method,
    #[serde(default)]
    pub dnssec: Dnssec,
    pub servers: Vec<Server>,
}

/// What the forwarder does with an answer whose DNSSEC signatures fail.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dnssec {
    /// Answers pass through unchecked.
    #[default]
    Off,
    /// A failed answer still reaches the client, without the AD bit.
    Check,
    /// A failed answer becomes SERVFAIL.
    Enforce,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    Fastest,
    InOrder,
    Random,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    Plain,
    Tls,
    Https,
    Dnscrypt,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    pub transport: Transport,
    pub address: IpAddr,
    #[serde(default)]
    pub port: Option<u16>,
    /// Name that the server's certificate must carry. Unset, the certificate must carry the address.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    /// `sdns://` stamp of a DNSCrypt server.
    #[serde(default)]
    pub stamp: Option<String>,
    /// Anonymized DNSCrypt relay stamps. Empty sends to the server directly.
    #[serde(default)]
    pub relays: Vec<String>,
    pub timeout_ms: u64,
}

impl Server {
    pub fn socket_addr(&self) -> SocketAddr {
        if let Some(resolver) = self.resolver() {
            return resolver.addr;
        }
        let port = self.port.unwrap_or(match self.transport {
            Transport::Plain => 53,
            Transport::Tls => 853,
            Transport::Https | Transport::Dnscrypt => 443,
        });
        SocketAddr::new(self.address, port)
    }

    pub fn resolver(&self) -> Option<dnscrypt::Resolver> {
        dnscrypt::Resolver::from_stamp(self.stamp.as_deref()?).ok()
    }

    pub fn relays(&self) -> Vec<dnscrypt::Relay> {
        self.relays
            .iter()
            .filter_map(|stamp| dnscrypt::Relay::from_stamp(stamp).ok())
            .collect()
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms)
    }

    pub fn tls_name(&self) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| self.address.to_string())
    }

    pub fn path(&self) -> &str {
        self.path.as_deref().unwrap_or("/dns-query")
    }
}

impl Server {
    fn validate_dnscrypt(&self, addr: SocketAddr) -> Result<(), String> {
        if self.name.is_some() || self.path.is_some() || self.port.is_some() {
            return Err(format!(
                "{addr}: DNSCrypt servers take a stamp, not a name, path or port"
            ));
        }
        let stamp = self
            .stamp
            .as_deref()
            .ok_or_else(|| format!("{addr}: DNSCrypt servers need a stamp"))?;
        let resolver = dnscrypt::Resolver::from_stamp(stamp).map_err(|e| format!("{addr}: {e}"))?;
        if resolver.addr.ip() != self.address {
            return Err(format!(
                "{addr}: address must match the stamp's {}",
                resolver.addr
            ));
        }
        for relay in &self.relays {
            dnscrypt::Relay::from_stamp(relay).map_err(|e| format!("{addr}: relay {e}"))?;
        }
        Ok(())
    }
}

impl Config {
    pub fn parse(json: &str) -> Result<Self, String> {
        let config: Self = serde_json::from_str(json).map_err(|e| e.to_string())?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), String> {
        if self.servers.is_empty() {
            return Err("no servers".into());
        }
        if let Some(interface) = &self.interface {
            // IFNAMSIZ less its terminating NUL.
            if interface.is_empty() || interface.len() > 15 {
                return Err(format!("invalid interface name {interface:?}"));
            }
        }
        for server in &self.servers {
            let addr = server.socket_addr();
            if !(1..=60_000).contains(&server.timeout_ms) {
                return Err(format!("{addr}: timeout_ms must be 1 to 60000"));
            }
            if server.transport == Transport::Dnscrypt {
                server.validate_dnscrypt(addr)?;
                continue;
            }
            if server.stamp.is_some() || !server.relays.is_empty() {
                return Err(format!(
                    "{addr}: only DNSCrypt servers take a stamp or relays"
                ));
            }
            match server.transport {
                Transport::Plain if server.name.is_some() || server.path.is_some() => {
                    return Err(format!("{addr}: plain servers take no name or path"));
                }
                Transport::Tls if server.path.is_some() => {
                    return Err(format!("{addr}: TLS servers take no path"));
                }
                Transport::Tls | Transport::Https if server.name.as_deref() == Some("") => {
                    return Err(format!("{addr}: name must not be empty"));
                }
                Transport::Https if !server.path().starts_with('/') => {
                    return Err(format!("{addr}: path must start with /"));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_transport_with_default_ports() {
        let config = Config::parse(
            r#"{
                "listen": "127.0.0.1:5301",
                "interface": "wg0",
                "method": "in_order",
                "servers": [
                    { "transport": "plain", "address": "1.1.1.1", "timeout_ms": 2000 },
                    { "transport": "tls", "address": "9.9.9.9", "name": "dns.quad9.net", "timeout_ms": 3000 },
                    { "transport": "https", "address": "2606:4700:4700::1111", "name": "cloudflare-dns.com", "timeout_ms": 3000 }
                ]
            }"#,
        )
        .unwrap();
        assert_eq!(config.method, Method::InOrder);
        assert_eq!(config.interface.as_deref(), Some("wg0"));
        let ports: Vec<_> = config
            .servers
            .iter()
            .map(|s| s.socket_addr().port())
            .collect();
        assert_eq!(ports, [53, 853, 443]);
        assert_eq!(config.servers[2].path(), "/dns-query");
    }

    #[test]
    fn servers_without_a_name_are_checked_against_their_address() {
        let config = Config::parse(
            r#"{
                "listen": "127.0.0.1:5301",
                "method": "fastest",
                "servers": [{ "transport": "tls", "address": "1.1.1.1", "timeout_ms": 2000 }]
            }"#,
        )
        .unwrap();
        assert_eq!(config.servers[0].tls_name(), "1.1.1.1");
    }

    #[test]
    fn rejects_invalid_configs() {
        let config = |method: &str, servers: &str| {
            Config::parse(&format!(
                r#"{{ "listen": "127.0.0.1:5301", "method": "{method}", "servers": [{servers}] }}"#
            ))
        };
        let plain = r#"{ "transport": "plain", "address": "1.1.1.1", "timeout_ms": 2000 }"#;
        assert!(config("random", plain).is_ok());
        for (method, servers) in [
            ("random", ""),
            ("sometimes", plain),
            (
                "random",
                r#"{ "transport": "https", "address": "1.1.1.1", "name": "", "timeout_ms": 2000 }"#,
            ),
            (
                "random",
                r#"{ "transport": "plain", "address": "1.1.1.1", "name": "x", "timeout_ms": 2000 }"#,
            ),
            (
                "random",
                r#"{ "transport": "tls", "address": "9.9.9.9", "name": "x", "path": "/q", "timeout_ms": 2000 }"#,
            ),
            (
                "random",
                r#"{ "transport": "https", "address": "1.1.1.1", "name": "x", "path": "q", "timeout_ms": 2000 }"#,
            ),
            (
                "random",
                r#"{ "transport": "plain", "address": "1.1.1.1", "timeout_ms": 0 }"#,
            ),
            (
                "random",
                r#"{ "transport": "plain", "address": "1.1.1.1", "timeout_ms": 2000, "extra": 1 }"#,
            ),
        ] {
            assert!(config(method, servers).is_err(), "{method} {servers}");
        }
        let long_interface = Config::parse(&format!(
            r#"{{ "listen": "127.0.0.1:5301", "interface": "{}", "method": "random", "servers": [{plain}] }}"#,
            "x".repeat(16)
        ));
        assert!(long_interface.is_err());
    }

    const QUAD9: &str = "sdns://AQMAAAAAAAAADDkuOS45Ljk6ODQ0MyBnyEe4yHWM0SAkVUO-dWdG3zTfHYTAC4xHA2jfgh2GPhkyLmRuc2NyeXB0LWNlcnQucXVhZDkubmV0";
    const RELAY: &str = "sdns://gQ4xMzcuNzQuMjIzLjIzNA";

    fn dnscrypt(address: &str, stamp: &str, extra: &str) -> Result<Config, String> {
        Config::parse(&format!(
            r#"{{ "listen": "127.0.0.1:5301", "method": "fastest", "servers": [
                {{ "transport": "dnscrypt", "address": "{address}", "stamp": "{stamp}", "timeout_ms": 2000{extra} }}
            ] }}"#
        ))
    }

    #[test]
    fn dnscrypt_servers_take_their_address_and_port_from_the_stamp() {
        let config = dnscrypt("9.9.9.9", QUAD9, &format!(r#", "relays": ["{RELAY}"]"#)).unwrap();
        let server = &config.servers[0];
        assert_eq!(server.socket_addr(), "9.9.9.9:8443".parse().unwrap());
        assert_eq!(server.relays().len(), 1);
        assert_eq!(
            server.resolver().unwrap().provider_name,
            "2.dnscrypt-cert.quad9.net"
        );
    }

    #[test]
    fn rejects_invalid_dnscrypt_servers() {
        assert!(dnscrypt("1.1.1.1", QUAD9, "").is_err(), "address differs");
        assert!(dnscrypt("9.9.9.9", "sdns://AAAA", "").is_err(), "bad stamp");
        assert!(dnscrypt("9.9.9.9", QUAD9, r#", "name": "x""#).is_err());
        assert!(dnscrypt("9.9.9.9", QUAD9, r#", "port": 53"#).is_err());
        assert!(dnscrypt("9.9.9.9", QUAD9, r#", "relays": ["sdns://AAAA"]"#).is_err());
        assert!(
            Config::parse(
                r#"{ "listen": "127.0.0.1:5301", "method": "fastest", "servers": [
                { "transport": "dnscrypt", "address": "9.9.9.9", "timeout_ms": 2000 }
            ] }"#
            )
            .is_err(),
            "no stamp"
        );
        assert!(Config::parse(&format!(
            r#"{{ "listen": "127.0.0.1:5301", "method": "fastest", "servers": [
                {{ "transport": "plain", "address": "9.9.9.9", "stamp": "{QUAD9}", "timeout_ms": 2000 }}
            ] }}"#
        ))
        .is_err(), "stamp on a plain server");
    }
}
