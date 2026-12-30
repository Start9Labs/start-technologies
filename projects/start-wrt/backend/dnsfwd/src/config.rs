use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;

/// One forwarder instance: where it listens and the servers that it asks.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Loopback endpoint shared by UDP and TCP; requires a fixed port.
    pub listen: SocketAddr,
    /// Network device that every upstream socket is bound to.
    #[serde(default)]
    pub interface: Option<InterfaceName>,
    pub method: Method,
    #[serde(default)]
    pub servers: Vec<Server>,
    /// Takes the servers from a resolv.conf file in place of `servers`.
    #[serde(default)]
    pub resolv_file: Option<ResolvFile>,
}

/// Plain DNS servers named by the `nameserver` lines of a resolv.conf file.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvFile {
    pub path: PathBuf,
    pub timeout_ms: u64,
}

impl ResolvFile {
    /// Plain DNS servers in file order, retaining netifd's link-local interface scopes.
    pub fn servers(&self, text: &str) -> Vec<Server> {
        let mut servers = Vec::new();
        for line in text.lines() {
            let mut words = line.split_whitespace();
            if words.next() != Some("nameserver") {
                continue;
            }
            let Some((address, scope)) = words.next().and_then(nameserver_address) else {
                continue;
            };
            let server = Server {
                transport: Transport::Plain,
                address,
                port: None,
                name: None,
                path: None,
                timeout_ms: self.timeout_ms,
                scope,
            };
            if !servers.contains(&server) {
                servers.push(server);
            }
        }
        servers
    }
}

fn nameserver_address(word: &str) -> Option<(IpAddr, Option<InterfaceName>)> {
    let Some((address, scope)) = word.split_once('%') else {
        return Some((word.parse().ok()?, None));
    };
    let address: Ipv6Addr = address.parse().ok()?;
    if !address.is_unicast_link_local() {
        return None;
    }
    Some((address.into(), Some(scope.to_owned().try_into().ok()?)))
}

/// A Linux interface name suitable for socket binding.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct InterfaceName(Arc<str>);

impl TryFrom<String> for InterfaceName {
    type Error = String;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        if name.is_empty() || name.len() >= 16 || name.as_bytes().contains(&0) {
            return Err(format!("invalid interface name {name:?}"));
        }
        Ok(Self(name.into()))
    }
}

impl InterfaceName {
    pub(crate) fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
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
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    pub transport: Transport,
    pub address: IpAddr,
    #[serde(default)]
    pub port: Option<u16>,
    /// Name that the server's certificate must carry.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    pub timeout_ms: u64,
    #[serde(skip)]
    pub(crate) scope: Option<InterfaceName>,
}

impl Server {
    pub fn socket_addr(&self) -> SocketAddr {
        let port = self.port.unwrap_or(match self.transport {
            Transport::Plain => 53,
            Transport::Tls => 853,
            Transport::Https => 443,
        });
        SocketAddr::new(self.address, port)
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms)
    }

    pub fn path(&self) -> &str {
        self.path.as_deref().unwrap_or("/dns-query")
    }
}

impl Config {
    pub fn parse(json: &str) -> Result<Self, String> {
        let config: Self = serde_json::from_str(json).map_err(|e| e.to_string())?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), String> {
        if !self.listen.ip().is_loopback() || self.listen.port() == 0 {
            return Err("listen must be a loopback address with a nonzero port".into());
        }
        match (&self.resolv_file, self.servers.is_empty()) {
            (None, true) => return Err("no servers".into()),
            (Some(_), false) => return Err("servers and resolv_file are exclusive".into()),
            (Some(file), true) if !(1..=60_000).contains(&file.timeout_ms) => {
                return Err("resolv_file: timeout_ms must be 1 to 60000".into());
            }
            _ => {}
        }
        for server in &self.servers {
            let addr = server.socket_addr();
            if !(1..=60_000).contains(&server.timeout_ms) {
                return Err(format!("{addr}: timeout_ms must be 1 to 60000"));
            }
            match server.transport {
                Transport::Plain if server.name.is_some() || server.path.is_some() => {
                    return Err(format!("{addr}: plain servers take no name or path"));
                }
                Transport::Tls if server.path.is_some() => {
                    return Err(format!("{addr}: TLS servers take no path"));
                }
                Transport::Tls | Transport::Https
                    if server.name.as_deref().is_none_or(str::is_empty) =>
                {
                    return Err(format!("{addr}: TLS and HTTPS servers need a name"));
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
        assert_eq!(config.interface.unwrap().as_bytes(), b"wg0");
        let ports: Vec<_> = config
            .servers
            .iter()
            .map(|s| s.socket_addr().port())
            .collect();
        assert_eq!(ports, [53, 853, 443]);
        assert_eq!(config.servers[2].path(), "/dns-query");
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
                r#"{ "transport": "tls", "address": "9.9.9.9", "timeout_ms": 2000 }"#,
            ),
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
    }

    #[test]
    fn requires_a_fixed_loopback_endpoint() {
        let config = |listen: &str| {
            Config::parse(&format!(
                r#"{{ "listen": "{listen}", "method": "in_order", "servers": [
                    {{ "transport": "plain", "address": "192.0.2.1", "timeout_ms": 1000 }}
                ] }}"#,
            ))
        };
        assert!(config("127.0.0.1:5301").is_ok());
        assert!(config("[::1]:5301").is_ok());
        for listen in ["0.0.0.0:5301", "[::]:5301", "127.0.0.1:0"] {
            assert!(config(listen).is_err(), "{listen}");
        }
    }

    #[test]
    fn a_resolv_file_replaces_the_server_list() {
        let config = |rest: &str| {
            Config::parse(&format!(
                r#"{{ "listen": "127.0.0.1:5300", "method": "in_order"{rest} }}"#
            ))
        };
        let file = r#""resolv_file": { "path": "/tmp/resolv.conf.d/resolv.conf.auto", "timeout_ms": 2000 }"#;
        let plain =
            r#""servers": [{ "transport": "plain", "address": "1.1.1.1", "timeout_ms": 2000 }]"#;
        assert!(config(&format!(", {file}")).is_ok());
        assert!(config("").is_err());
        assert!(config(&format!(", {file}, {plain}")).is_err());
        assert!(
            config(r#", "resolv_file": { "path": "/etc/resolv.conf", "timeout_ms": 0 }"#).is_err()
        );
    }

    #[test]
    fn reads_each_nameserver_and_scope_once() {
        let file = ResolvFile {
            path: "/tmp/resolv.conf.auto".into(),
            timeout_ms: 2000,
        };
        let servers = file.servers(
            "# Interface wan\nnameserver 192.0.2.53\nsearch lan\n  nameserver\t2001:db8::53\n\
             nameserver 192.0.2.53\nnameserver fe80::1%wan\nnameserver fe80::1%wan\n\
             nameserver fe80::1%wan2\nnameserver bogus\n",
        );
        let endpoints: Vec<_> = servers
            .iter()
            .map(|s| {
                (
                    s.socket_addr().to_string(),
                    s.scope.as_ref().map(InterfaceName::as_bytes),
                )
            })
            .collect();
        assert_eq!(
            endpoints,
            [
                ("192.0.2.53:53".into(), None),
                ("[2001:db8::53]:53".into(), None),
                ("[fe80::1]:53".into(), Some(b"wan".as_slice())),
                ("[fe80::1]:53".into(), Some(b"wan2".as_slice())),
            ]
        );
        assert!(servers
            .iter()
            .all(|s| s.transport == Transport::Plain && s.timeout_ms == 2000));
    }

    #[test]
    fn rejects_invalid_interface_names() {
        for name in ["", "1234567890123456", "invalid\0name"] {
            assert!(InterfaceName::try_from(name.to_owned()).is_err());
        }
    }
}
