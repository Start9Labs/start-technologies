use std::net::IpAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};
use uciedit::{parse_all, Arena, Configs};

use crate::dns_list::{
    self, DnsDnssec, DnsList, DnsListServer, DnsMethod, DnsRelayMode, DnsTransport,
};
use crate::prelude::*;
use crate::profiles::{UciProfile, DEFAULT_WAN_ZONE};

/// A server of a list saved before DNS lists, by the system or a profile. `ssl` selects DNS over HTTPS.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, visit_rs::VisitFields)]
pub struct DnsServer {
    pub address: String,
    pub ssl: bool,
}
rpc_toolkit::reflect_ts!(DnsServer);

pub const FORWARDER_SYSTEM_PORT: u16 = 5300;
pub const FORWARDER_DIR: &str = "/etc/startwrt-dnsfwd";
const FORWARDER_INIT: &str = "/etc/init.d/startwrt-dnsfwd";
/// The WAN's DHCP-supplied resolvers, written by netifd.
pub const ISP_RESOLV_FILE: &str = "/tmp/resolv.conf.d/resolv.conf.auto";
const ISP_TIMEOUT_MS: u32 = 2000;

pub fn forwarder_port_for_vlan(vlan_tag: u16) -> u16 {
    FORWARDER_SYSTEM_PORT + vlan_tag
}

/// One `startwrt-dnsfwd` instance.
pub struct ForwarderGroup {
    pub name: String,
    pub port: u16,
    pub method: DnsMethod,
    pub dnssec: DnsDnssec,
    pub servers: Vec<DnsListServer>,
    /// Interface the upstream sockets are bound to. Unset follows the main table.
    pub interface: Option<String>,
    /// Asks the ISP's resolvers when `servers` is empty.
    pub isp_fallback: bool,
}

/// Where a profile's DNS queries are resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileDns {
    /// The WAN's DHCP-supplied resolvers, through the system forwarder.
    Isp,
    /// The system forwarder.
    System,
    /// A per-profile forwarder, bound to the VPN interface when `via` is set.
    Group {
        servers: Vec<DnsListServer>,
        method: DnsMethod,
        dnssec: DnsDnssec,
        source: &'static str,
        via: Option<String>,
    },
}

impl ProfileDns {
    /// The `dns_source` reported for the profile.
    pub fn source(&self) -> &'static str {
        match self {
            Self::Group { source, .. } => source,
            Self::Isp | Self::System => "system",
        }
    }

    /// Whether the profile's port-53 traffic is redirected to its own dnsmasq.
    pub fn redirects(&self) -> bool {
        !matches!(self, Self::Isp)
    }
}

/// Resolves the DNS route of a profile with its own list `own`, in order: that list,
/// the VPN's list, then the system's. A VPN-routed profile never resolves through the
/// WAN-bound system forwarder or the ISP's resolvers.
pub fn profile_dns(cfgs: &Configs, outbound: &str, own: &DnsList) -> ProfileDns {
    let via = (outbound != DEFAULT_WAN_ZONE).then(|| outbound.to_string());
    let servers = own.active();
    if !servers.is_empty() {
        return ProfileDns::Group {
            servers,
            method: own.method,
            dnssec: own.dnssec,
            source: "custom",
            via,
        };
    }
    let Some(via) = via else {
        return if dns_list::read_list(cfgs, dns_list::WAN_LIST)
            .active()
            .is_empty()
        {
            ProfileDns::Isp
        } else {
            ProfileDns::System
        };
    };
    let vpn = crate::vpn_client::vpn_dns(cfgs, &via);
    ProfileDns::Group {
        servers: vpn.active(),
        method: vpn.method,
        dnssec: vpn.dnssec,
        source: "vpn",
        via: Some(via),
    }
}

/// Addresses asked in plain DNS through a VPN's tunnel.
pub fn tunnel_dns_servers(cfgs: &Configs, vpn_interface: &str) -> Vec<IpAddr> {
    match profile_dns(cfgs, vpn_interface, &DnsList::default()) {
        ProfileDns::Group { servers, .. } => servers.iter().map(|server| server.address).collect(),
        ProfileDns::Isp | ProfileDns::System => Vec::new(),
    }
}

#[derive(Serialize)]
struct ForwarderConfig<'a> {
    listen: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    interface: Option<&'a str>,
    method: DnsMethod,
    #[serde(skip_serializing_if = "is_off")]
    dnssec: DnsDnssec,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    servers: Vec<ForwarderServer<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolv_file: Option<ForwarderResolvFile>,
}

#[derive(Serialize)]
struct ForwarderResolvFile {
    path: &'static str,
    timeout_ms: u32,
}

fn is_off(dnssec: &DnsDnssec) -> bool {
    *dnssec == DnsDnssec::Off
}

#[derive(Serialize)]
struct ForwarderServer<'a> {
    transport: DnsTransport,
    address: IpAddr,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stamp: Option<&'a str>,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    relays: &'a [String],
    timeout_ms: u32,
}

/// The `startwrt-dnsfwd` config file for one group, or none when no server can be used.
/// A server on automatic relays is left out while no relay is known.
pub fn forwarder_config(group: &ForwarderGroup, automatic_relays: &[String]) -> Option<String> {
    let isp = group.isp_fallback && group.servers.is_empty();
    let servers: Vec<_> = group
        .servers
        .iter()
        .filter_map(|s| {
            let relays = match s.relay_mode {
                DnsRelayMode::Off => &[][..],
                DnsRelayMode::Automatic if automatic_relays.is_empty() => return None,
                DnsRelayMode::Automatic => automatic_relays,
                DnsRelayMode::Chosen => &s.relays,
            };
            Some(ForwarderServer {
                transport: s.transport,
                address: s.address,
                name: s.name.as_deref(),
                path: s.path.as_deref(),
                stamp: s.stamp.as_deref(),
                relays,
                timeout_ms: s.timeout_ms,
            })
        })
        .collect();
    if servers.is_empty() && !isp {
        return None;
    }
    let config = ForwarderConfig {
        listen: format!("127.0.0.1:{}", group.port),
        interface: group.interface.as_deref(),
        method: group.method,
        dnssec: group.dnssec,
        servers,
        resolv_file: isp.then_some(ForwarderResolvFile {
            path: ISP_RESOLV_FILE,
            timeout_ms: ISP_TIMEOUT_MS,
        }),
    };
    let mut json = serde_json::to_string_pretty(&config).expect("serializable");
    json.push('\n');
    Some(json)
}

/// Parse a list of JSON-encoded DnsServer entries from UCI.
pub fn parse_dns_server_list(entries: &[String]) -> Vec<DnsServer> {
    entries
        .iter()
        .filter_map(|s| serde_json::from_str(s).ok())
        .collect()
}

/// Collects every forwarder instance (system + per-profile) from the current config.
pub fn collect_forwarder_groups(cfgs: &Configs) -> Vec<ForwarderGroup> {
    let mut groups = Vec::new();

    let wan = dns_list::read_list(cfgs, dns_list::WAN_LIST);
    groups.push(ForwarderGroup {
        name: "system".into(),
        port: FORWARDER_SYSTEM_PORT,
        method: wan.method,
        dnssec: wan.dnssec,
        servers: wan.active(),
        interface: None,
        isp_fallback: true,
    });

    for section in &cfgs["startwrt"].sections {
        let Ok(profile) = section.get::<UciProfile>() else {
            continue;
        };
        let outbound = profile.outbound.as_deref().unwrap_or(DEFAULT_WAN_ZONE);
        let own = dns_list::read_list(cfgs, &dns_list::profile_list(&profile.interface));
        if let ProfileDns::Group {
            servers,
            method,
            dnssec,
            via,
            ..
        } = profile_dns(cfgs, outbound, &own)
        {
            groups.push(ForwarderGroup {
                name: format!("profile_{}", profile.interface),
                port: forwarder_port_for_vlan(profile.vlan_tag),
                method,
                dnssec,
                servers,
                interface: via,
                isp_fallback: false,
            });
        }
    }

    groups
}

/// Collects the forwarder instances from the UCI configs under `uci_root`.
pub async fn load_forwarder_groups(
    uci_root: impl AsRef<Path>,
) -> Result<Vec<ForwarderGroup>, Error> {
    let arena = Arena::new();
    let cfgs = parse_all(uci_root.as_ref(), &arena, &["startwrt", "network"]).await?;
    Ok(collect_forwarder_groups(&cfgs))
}

fn config_files(groups: &[ForwarderGroup]) -> Vec<(String, String)> {
    let relays = crate::dnscrypt_lists::automatic_relays();
    groups
        .iter()
        .filter_map(|g| Some((format!("{}.json", g.name), forwarder_config(g, &relays)?)))
        .collect()
}

async fn current_files() -> Vec<(String, String)> {
    let mut files = Vec::new();
    let Ok(mut dir) = tokio::fs::read_dir(FORWARDER_DIR).await else {
        return files;
    };
    while let Ok(Some(entry)) = dir.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".json") {
            let content = tokio::fs::read_to_string(entry.path())
                .await
                .unwrap_or_default();
            files.push((name, content));
        }
    }
    files.sort();
    files
}

/// Writes one config file per instance, removes the rest, and reloads the forwarders.
///
/// Borrows no `!Send` types across `.await`, so it can be called from `Send` futures.
pub async fn apply_forwarders(groups: Vec<ForwarderGroup>) -> Result<(), Error> {
    let wanted = config_files(&groups);
    tokio::fs::create_dir_all(FORWARDER_DIR).await?;
    for (name, _) in current_files().await {
        if !wanted.iter().any(|(n, _)| *n == name) {
            tokio::fs::remove_file(Path::new(FORWARDER_DIR).join(name)).await?;
        }
    }
    for (name, content) in &wanted {
        let path = Path::new(FORWARDER_DIR).join(name);
        let tmp = path.with_extension("json.tmp");
        tokio::fs::write(&tmp, content).await?;
        tokio::fs::rename(&tmp, &path).await?;
    }
    reload_forwarders().await;
    Ok(())
}

/// Restarts the instances whose config changed and stops those whose file is gone.
pub async fn reload_forwarders() {
    let _ =
        crate::run_quiet_async(tokio::process::Command::new(FORWARDER_INIT).arg("reload")).await;
}

/// Rewrites the forwarder configs from UCI when they differ. sysupgrade does not keep them.
pub async fn heal_forwarders(uci_root: impl AsRef<Path>) -> Result<(), Error> {
    let groups = load_forwarder_groups(uci_root).await?;
    let mut wanted = config_files(&groups);
    wanted.sort();
    if current_files().await == wanted {
        return Ok(());
    }
    apply_forwarders(groups).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(transport: DnsTransport, address: &str, name: Option<&str>) -> DnsListServer {
        DnsListServer {
            transport,
            address: address.parse().unwrap(),
            name: name.map(String::from),
            path: None,
            stamp: None,
            relay_mode: DnsRelayMode::Off,
            relays: Vec::new(),
            timeout_ms: 3000,
            enabled: true,
        }
    }

    #[test]
    fn test_forwarder_port_for_vlan() {
        assert_eq!(forwarder_port_for_vlan(1), 5301);
        assert_eq!(forwarder_port_for_vlan(101), 5401);
        assert_eq!(forwarder_port_for_vlan(0), 5300);
    }

    #[test]
    fn test_forwarder_config_output_exact() {
        let group = ForwarderGroup {
            name: "profile_guest".into(),
            port: 5401,
            method: DnsMethod::InOrder,
            dnssec: DnsDnssec::Enforce,
            interface: Some("wg_proton".into()),
            isp_fallback: false,
            servers: vec![
                server(DnsTransport::Plain, "9.9.9.9", None),
                server(DnsTransport::Tls, "1.1.1.1", Some("cloudflare-dns.com")),
                DnsListServer {
                    path: Some("/dns-query".into()),
                    ..server(
                        DnsTransport::Https,
                        "116.202.176.26",
                        Some("doh.libredns.gr"),
                    )
                },
            ],
        };
        let expected = r#"{
  "listen": "127.0.0.1:5401",
  "interface": "wg_proton",
  "method": "in_order",
  "dnssec": "enforce",
  "servers": [
    {
      "transport": "plain",
      "address": "9.9.9.9",
      "timeout_ms": 3000
    },
    {
      "transport": "tls",
      "address": "1.1.1.1",
      "name": "cloudflare-dns.com",
      "timeout_ms": 3000
    },
    {
      "transport": "https",
      "address": "116.202.176.26",
      "name": "doh.libredns.gr",
      "path": "/dns-query",
      "timeout_ms": 3000
    }
  ]
}
"#;
        assert_eq!(forwarder_config(&group, &[]).unwrap(), expected);
    }

    #[test]
    fn test_forwarder_config_without_interface() {
        let group = ForwarderGroup {
            name: "system".into(),
            port: 5300,
            method: DnsMethod::Fastest,
            dnssec: DnsDnssec::Off,
            interface: None,
            isp_fallback: true,
            servers: vec![server(DnsTransport::Https, "8.8.8.8", None)],
        };
        let conf = forwarder_config(&group, &[]).unwrap();
        assert!(!conf.contains("interface"));
        assert!(!conf.contains("dnssec"));
        assert!(conf.contains(r#""method": "fastest""#));
        assert!(!conf.contains("name"));
    }

    #[test]
    fn test_a_group_without_servers_asks_the_isp() {
        let group = ForwarderGroup {
            name: "system".into(),
            port: 5300,
            method: DnsMethod::Fastest,
            dnssec: DnsDnssec::Off,
            interface: None,
            isp_fallback: true,
            servers: vec![],
        };
        let expected = r#"{
  "listen": "127.0.0.1:5300",
  "method": "fastest",
  "resolv_file": {
    "path": "/tmp/resolv.conf.d/resolv.conf.auto",
    "timeout_ms": 2000
  }
}
"#;
        assert_eq!(forwarder_config(&group, &[]).unwrap(), expected);

        let vpn = ForwarderGroup {
            name: "profile_guest".into(),
            port: 5401,
            method: DnsMethod::Fastest,
            dnssec: DnsDnssec::Off,
            interface: Some("wg_proton".into()),
            isp_fallback: false,
            servers: vec![],
        };
        assert_eq!(
            forwarder_config(&vpn, &[]),
            None,
            "a VPN's forwarder never asks the ISP"
        );
    }

    #[test]
    fn test_legacy_servers_become_plain_or_doh() {
        let legacy = parse_dns_server_list(&[
            r#"{"address":"1.1.1.1","ssl":false}"#.to_string(),
            r#"{"address":"8.8.8.8","ssl":true}"#.to_string(),
            "not json".to_string(),
        ]);
        let servers: Vec<_> = legacy
            .iter()
            .filter_map(DnsListServer::from_legacy)
            .collect();
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[0].transport, DnsTransport::Plain);
        assert_eq!(servers[0].timeout_ms, 2000);
        assert_eq!(servers[1].transport, DnsTransport::Https);
        assert_eq!(servers[1].name, None);
    }

    const QUAD9: &str = "sdns://AQMAAAAAAAAADDkuOS45Ljk6ODQ0MyBnyEe4yHWM0SAkVUO-dWdG3zTfHYTAC4xHA2jfgh2GPhkyLmRuc2NyeXB0LWNlcnQucXVhZDkubmV0";
    const RELAY: &str = "sdns://gRAxOTguNy41OC4yMjc6NDQz";

    fn dnscrypt(relay_mode: DnsRelayMode, relays: &[&str]) -> ForwarderGroup {
        ForwarderGroup {
            name: "system".into(),
            port: 5300,
            method: DnsMethod::Fastest,
            dnssec: DnsDnssec::Off,
            interface: None,
            isp_fallback: true,
            servers: vec![DnsListServer {
                stamp: Some(QUAD9.into()),
                relay_mode,
                relays: relays.iter().map(|r| r.to_string()).collect(),
                ..server(DnsTransport::Dnscrypt, "9.9.9.9", None)
            }],
        }
    }

    #[test]
    fn test_dnscrypt_servers_carry_their_stamp_and_relays() {
        let direct = forwarder_config(&dnscrypt(DnsRelayMode::Off, &[]), &[RELAY.into()]).unwrap();
        assert!(direct.contains(&format!(r#""stamp": "{QUAD9}""#)));
        assert!(!direct.contains("relays"));

        let chosen = forwarder_config(&dnscrypt(DnsRelayMode::Chosen, &[RELAY]), &[]).unwrap();
        assert!(chosen.contains(RELAY));

        let automatic = dnscrypt(DnsRelayMode::Automatic, &[]);
        assert!(forwarder_config(&automatic, &[RELAY.into()])
            .unwrap()
            .contains(RELAY));
        assert_eq!(
            forwarder_config(&automatic, &[]),
            None,
            "automatic relays never fall back to sending directly"
        );
    }
}
