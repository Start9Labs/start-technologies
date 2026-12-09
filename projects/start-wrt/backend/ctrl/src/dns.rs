use std::net::IpAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};
use uciedit::{parse_all, Arena, Configs};

use crate::prelude::*;
use crate::profiles::{UciProfile, DEFAULT_WAN_ZONE};

/// A single DNS server entry with protocol info.
/// `ssl: false` = plain UDP on port 53.
/// `ssl: true`  = DNS-over-HTTPS via SmartDNS (`server-https`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, visit_rs::VisitFields)]
pub struct DnsServer {
    pub address: String,
    pub ssl: bool,
}
rpc_toolkit::reflect_ts!(DnsServer);

/// SmartDNS bind port constants.
pub const SMARTDNS_SYSTEM_PORT: u16 = 5300;
pub const SMARTDNS_CONF_PATH: &str = "/etc/smartdns/smartdns.conf";

/// The sysntpd fallback uses this listener directly, outside dnsmasq's cache.
pub(crate) const SMARTDNS_TIME_PORT: u16 = SMARTDNS_SYSTEM_PORT - 1;
const SMARTDNS_TIME_GROUP: &str = "time";

/// Compute the SmartDNS port for a profile's VLAN tag.
pub fn smartdns_port_for_vlan(vlan_tag: u16) -> u16 {
    SMARTDNS_SYSTEM_PORT + vlan_tag
}

/// The dnsmasq `server` entry that forwards to the system SmartDNS group.
pub fn system_dnsmasq_upstream() -> String {
    format!("127.0.0.1#{SMARTDNS_SYSTEM_PORT}")
}

/// A SmartDNS server group with its bind address and upstream servers.
pub struct SmartDnsGroup {
    pub name: String,
    pub port: u16,
    pub servers: Vec<DnsServer>,
    /// Interface the upstream sockets are bound to. Unset follows the main table.
    pub interface: Option<String>,
}

/// Where a profile's DNS queries are resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileDns {
    /// The WAN's DHCP-supplied resolvers, through the main dnsmasq.
    Isp,
    /// The system SmartDNS group.
    System,
    /// A per-profile SmartDNS group, bound to the VPN interface when `via` is set.
    Group {
        servers: Vec<DnsServer>,
        source: &'static str,
        via: Option<String>,
    },
    /// The VPN's own resolvers, forwarded by dnsmasq through its interface.
    Vpn { servers: Vec<String>, via: String },
}

impl ProfileDns {
    /// The `dns_source` reported for the profile.
    pub fn source(&self) -> &'static str {
        match self {
            Self::Group { source, .. } => source,
            Self::Vpn { .. } => "vpn",
            Self::Isp | Self::System => "system",
        }
    }

    /// Whether the profile's port-53 traffic is redirected to its own dnsmasq.
    pub fn redirects(&self) -> bool {
        !matches!(self, Self::Isp)
    }
}

/// Resolves a profile's DNS route. A VPN-routed profile never resolves through
/// SmartDNS's WAN-bound system group.
pub fn profile_dns(cfgs: &Configs, outbound: &str, dns_override: &[DnsServer]) -> ProfileDns {
    let via = (outbound != DEFAULT_WAN_ZONE).then(|| outbound.to_string());
    if !dns_override.is_empty() {
        return ProfileDns::Group {
            servers: dns_override.to_vec(),
            source: "custom",
            via,
        };
    }
    let system = get_system_dns_servers(cfgs);
    let Some(via) = via else {
        return if system.is_empty() {
            ProfileDns::Isp
        } else {
            ProfileDns::System
        };
    };
    let servers = vpn_dns_servers(cfgs, &via);
    if !servers.is_empty() {
        return ProfileDns::Vpn { servers, via };
    }
    let (servers, source) = if system.is_empty() {
        (fallback_dns_servers(), "fallback")
    } else {
        (system, "system")
    };
    ProfileDns::Group {
        servers,
        source,
        via: Some(via),
    }
}

/// Resolvers through a VPN's tunnel when neither the VPN nor the system names
/// any: Cloudflare's 1.1.1.1, by IPv4 and IPv6.
pub fn fallback_dns_servers() -> Vec<DnsServer> {
    ["1.1.1.1", "2606:4700:4700::1111"]
        .into_iter()
        .map(|address| DnsServer {
            address: address.into(),
            ssl: false,
        })
        .collect()
}

/// Addresses asked in plain DNS through a VPN's tunnel.
pub fn tunnel_dns_servers(cfgs: &Configs, vpn_interface: &str) -> Vec<IpAddr> {
    match profile_dns(cfgs, vpn_interface, &[]) {
        ProfileDns::Group { servers, .. } => servers
            .iter()
            .filter_map(|server| server.address.parse().ok())
            .collect(),
        ProfileDns::Vpn { servers, .. } => {
            servers.iter().filter_map(|ip| ip.parse().ok()).collect()
        }
        ProfileDns::Isp | ProfileDns::System => Vec::new(),
    }
}

/// The DNS servers of an outbound VPN that are IP addresses.
pub fn vpn_dns_servers(cfgs: &Configs, vpn_interface: &str) -> Vec<String> {
    crate::vpn_client::client_by_interface(cfgs, vpn_interface)
        .map(|meta| {
            meta.dns
                .into_iter()
                .filter(|s| s.parse::<IpAddr>().is_ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Generate the full `smartdns.conf` content from a list of groups.
pub fn generate_smartdns_conf(groups: &[SmartDnsGroup]) -> String {
    // Speed checks probe answer addresses through the main table, outside any tunnel.
    let mut conf = String::from("# Auto-generated by StartWRT. Do not edit.\nserver-name startwrt-smartdns\nlog-level warn\nspeed-check-mode none\n");

    for group in groups {
        conf.push('\n');
        for bind in ["bind", "bind-tcp"] {
            conf.push_str(&format!(
                "{bind} 127.0.0.1:{} -group {} -no-rule-addr -no-rule-nameserver -no-rule-ipset -no-rule-soa -no-dualstack-selection\n",
                group.port, group.name
            ));
        }
        let interface = group
            .interface
            .as_ref()
            .map(|i| format!(" -interface {i}"))
            .unwrap_or_default();
        let unchecked = if group.name == SMARTDNS_TIME_GROUP {
            " -no-check-certificate"
        } else {
            ""
        };
        for server in &group.servers {
            if server.ssl {
                conf.push_str(&format!(
                    "server-https https://{}/dns-query -group {} -exclude-default-group{interface}{unchecked}\n",
                    server.address, group.name
                ));
            } else {
                conf.push_str(&format!(
                    "server {} -group {} -exclude-default-group{interface}\n",
                    server.address, group.name
                ));
            }
        }
    }
    conf
}

/// Parse a list of JSON-encoded DnsServer entries from UCI.
pub fn parse_dns_server_list(entries: &[String]) -> Vec<DnsServer> {
    entries
        .iter()
        .filter_map(|s| serde_json::from_str(s).ok())
        .collect()
}

/// Serialize DnsServer entries to JSON strings for UCI storage.
pub fn serialize_dns_server_list(servers: &[DnsServer]) -> Vec<String> {
    servers
        .iter()
        .map(|s| serde_json::to_string(s).unwrap())
        .collect()
}

/// Read system DNS servers from the `system_dns` section in `/etc/config/startwrt`.
pub fn get_system_dns_servers(cfgs: &Configs) -> Vec<DnsServer> {
    use uciedit::openwrt::UciSystemDns;

    for section in &cfgs["startwrt"].sections {
        if let Ok(sys_dns) = section.get::<UciSystemDns>() {
            if section.name().as_deref() == Some("system_dns") {
                return parse_dns_server_list(&sys_dns.servers);
            }
        }
    }
    Vec::new()
}

/// Collect all SmartDNS groups from the current config.
pub fn collect_smartdns_groups(cfgs: &Configs) -> Vec<SmartDnsGroup> {
    let mut groups = Vec::new();

    let system_servers = get_system_dns_servers(cfgs);
    if !system_servers.is_empty() {
        let bootstrap = system_servers
            .iter()
            .any(|server| server.ssl)
            .then(|| SmartDnsGroup {
                name: SMARTDNS_TIME_GROUP.into(),
                port: SMARTDNS_TIME_PORT,
                servers: system_servers.clone(),
                interface: None,
            });
        groups.push(SmartDnsGroup {
            name: "system".into(),
            port: SMARTDNS_SYSTEM_PORT,
            servers: system_servers,
            interface: None,
        });
        groups.extend(bootstrap);
    }

    for section in &cfgs["startwrt"].sections {
        let Ok(profile) = section.get::<UciProfile>() else {
            continue;
        };
        let outbound = profile.outbound.as_deref().unwrap_or(DEFAULT_WAN_ZONE);
        let dns_override = parse_dns_server_list(&profile.dns_override);
        if let ProfileDns::Group { servers, via, .. } = profile_dns(cfgs, outbound, &dns_override) {
            groups.push(SmartDnsGroup {
                name: format!("profile_{}", profile.interface),
                port: smartdns_port_for_vlan(profile.vlan_tag),
                servers,
                interface: via,
            });
        }
    }

    groups
}

/// Collects the SmartDNS groups from the UCI configs under `uci_root`.
pub async fn load_smartdns_groups(uci_root: impl AsRef<Path>) -> Result<Vec<SmartDnsGroup>, Error> {
    let arena = Arena::new();
    let cfgs = parse_all(uci_root.as_ref(), &arena, &["startwrt", "network"]).await?;
    Ok(collect_smartdns_groups(&cfgs))
}

/// Write the SmartDNS config and restart the service from pre-collected groups.
///
/// This function does NOT borrow any `!Send` types (like `Arena` / `Configs`)
/// across `.await` points, so it can be called from `Send` futures.
pub async fn apply_smartdns_groups(groups: Vec<SmartDnsGroup>) -> Result<(), Error> {
    if groups.is_empty() {
        // Remove the config file so the init script's `[ -f "$CONF" ]` guard
        // prevents SmartDNS from starting. Without a bind directive, SmartDNS
        // defaults to 0.0.0.0:53 which steals port 53 from dnsmasq.
        let _ = tokio::fs::remove_file(SMARTDNS_CONF_PATH).await;
        let _ = crate::run_quiet_async(
            tokio::process::Command::new("/etc/init.d/smartdns").arg("stop"),
        )
        .await;
        return Ok(());
    }

    let conf = generate_smartdns_conf(&groups);
    tokio::fs::create_dir_all("/etc/smartdns").await?;
    tokio::fs::write(SMARTDNS_CONF_PATH, &conf).await?;
    let _ =
        crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/smartdns").arg("restart"))
            .await;
    Ok(())
}

/// Rewrites the SmartDNS config from UCI, restarting SmartDNS only when it differs.
/// sysupgrade does not keep the config file.
pub async fn heal_smartdns_conf(uci_root: impl AsRef<Path>) -> Result<(), Error> {
    let groups = load_smartdns_groups(uci_root).await?;
    let wanted = (!groups.is_empty()).then(|| generate_smartdns_conf(&groups));
    let current = tokio::fs::read_to_string(SMARTDNS_CONF_PATH).await.ok();
    if current == wanted {
        return Ok(());
    }
    apply_smartdns_groups(groups).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_smartdns_port_for_vlan() {
        assert_eq!(smartdns_port_for_vlan(1), 5301);
        assert_eq!(smartdns_port_for_vlan(101), 5401);
        assert_eq!(smartdns_port_for_vlan(0), 5300);
    }

    #[test]
    fn test_generate_smartdns_conf_single_group_mixed() {
        let groups = vec![SmartDnsGroup {
            name: "system".into(),
            port: 5300,
            interface: None,
            servers: vec![
                DnsServer {
                    address: "1.1.1.1".into(),
                    ssl: false,
                },
                DnsServer {
                    address: "8.8.8.8".into(),
                    ssl: true,
                },
            ],
        }];
        let conf = generate_smartdns_conf(&groups);
        assert!(conf.contains("bind 127.0.0.1:5300 -group system"));
        assert!(conf.contains("bind-tcp 127.0.0.1:5300 -group system"));
        assert!(conf.contains("server 1.1.1.1 -group system -exclude-default-group"));
        assert!(conf.contains(
            "server-https https://8.8.8.8/dns-query -group system -exclude-default-group"
        ));
    }

    #[test]
    fn test_generate_smartdns_conf_multiple_groups() {
        let groups = vec![
            SmartDnsGroup {
                name: "system".into(),
                port: 5300,
                interface: None,
                servers: vec![DnsServer {
                    address: "9.9.9.9".into(),
                    ssl: false,
                }],
            },
            SmartDnsGroup {
                name: "profile_guest".into(),
                port: 5401,
                interface: None,
                servers: vec![
                    DnsServer {
                        address: "1.1.1.1".into(),
                        ssl: false,
                    },
                    DnsServer {
                        address: "8.8.8.8".into(),
                        ssl: true,
                    },
                ],
            },
        ];
        let conf = generate_smartdns_conf(&groups);
        assert!(conf.contains("bind 127.0.0.1:5300 -group system"));
        assert!(conf.contains("server 9.9.9.9 -group system"));
        assert!(conf.contains("bind 127.0.0.1:5401 -group profile_guest"));
        assert!(conf.contains("server 1.1.1.1 -group profile_guest"));
        assert!(conf.contains("server-https https://8.8.8.8/dns-query -group profile_guest"));
    }

    #[test]
    fn test_generate_smartdns_conf_empty() {
        let groups: Vec<SmartDnsGroup> = vec![];
        let conf = generate_smartdns_conf(&groups);
        assert!(conf.contains("Auto-generated"));
        assert!(!conf.contains("bind"));
    }

    #[test]
    fn test_parse_dns_server_list() {
        let entries = vec![
            r#"{"address":"1.1.1.1","ssl":false}"#.to_string(),
            r#"{"address":"8.8.8.8","ssl":true}"#.to_string(),
        ];
        let servers = parse_dns_server_list(&entries);
        assert_eq!(servers.len(), 2);
        assert_eq!(
            servers[0],
            DnsServer {
                address: "1.1.1.1".into(),
                ssl: false
            }
        );
        assert_eq!(
            servers[1],
            DnsServer {
                address: "8.8.8.8".into(),
                ssl: true
            }
        );
    }

    #[test]
    fn test_parse_dns_server_list_invalid() {
        let entries = vec![
            "not json".to_string(),
            r#"{"address":"1.1.1.1","ssl":false}"#.to_string(),
        ];
        let servers = parse_dns_server_list(&entries);
        assert_eq!(servers.len(), 1);
        assert_eq!(
            servers[0],
            DnsServer {
                address: "1.1.1.1".into(),
                ssl: false
            }
        );
    }

    #[test]
    fn test_serialize_round_trip() {
        let servers = vec![
            DnsServer {
                address: "1.1.1.1".into(),
                ssl: false,
            },
            DnsServer {
                address: "8.8.8.8".into(),
                ssl: true,
            },
        ];
        let serialized = serialize_dns_server_list(&servers);
        let parsed = parse_dns_server_list(&serialized);
        assert_eq!(servers, parsed);
    }

    #[test]
    fn test_smartdns_conf_output_exact() {
        let groups = vec![
            SmartDnsGroup {
                name: "system".into(),
                port: 5300,
                interface: None,
                servers: vec![DnsServer {
                    address: "9.9.9.9".into(),
                    ssl: false,
                }],
            },
            SmartDnsGroup {
                name: "profile_guest".into(),
                port: 5401,
                interface: None,
                servers: vec![
                    DnsServer {
                        address: "1.1.1.1".into(),
                        ssl: false,
                    },
                    DnsServer {
                        address: "8.8.8.8".into(),
                        ssl: true,
                    },
                ],
            },
        ];
        let conf = generate_smartdns_conf(&groups);
        let expected = "\
# Auto-generated by StartWRT. Do not edit.
server-name startwrt-smartdns
log-level warn
speed-check-mode none

bind 127.0.0.1:5300 -group system -no-rule-addr -no-rule-nameserver -no-rule-ipset -no-rule-soa -no-dualstack-selection
bind-tcp 127.0.0.1:5300 -group system -no-rule-addr -no-rule-nameserver -no-rule-ipset -no-rule-soa -no-dualstack-selection
server 9.9.9.9 -group system -exclude-default-group

bind 127.0.0.1:5401 -group profile_guest -no-rule-addr -no-rule-nameserver -no-rule-ipset -no-rule-soa -no-dualstack-selection
bind-tcp 127.0.0.1:5401 -group profile_guest -no-rule-addr -no-rule-nameserver -no-rule-ipset -no-rule-soa -no-dualstack-selection
server 1.1.1.1 -group profile_guest -exclude-default-group
server-https https://8.8.8.8/dns-query -group profile_guest -exclude-default-group
";
        assert_eq!(conf, expected);
    }

    #[test]
    fn test_generate_smartdns_conf_binds_vpn_group_upstreams() {
        let groups = vec![SmartDnsGroup {
            name: "profile_guest".into(),
            port: 5401,
            servers: vec![
                DnsServer {
                    address: "1.1.1.1".into(),
                    ssl: false,
                },
                DnsServer {
                    address: "8.8.8.8".into(),
                    ssl: true,
                },
            ],
            interface: Some("wg_proton".into()),
        }];
        let conf = generate_smartdns_conf(&groups);
        assert!(conf.contains(
            "server 1.1.1.1 -group profile_guest -exclude-default-group -interface wg_proton\n"
        ));
        assert!(conf.contains(
            "server-https https://8.8.8.8/dns-query -group profile_guest -exclude-default-group -interface wg_proton\n"
        ));
    }

    #[tokio::test]
    async fn only_system_doh_creates_an_unchecked_time_listener() {
        let dir = tempfile::tempdir().unwrap();
        let profile = "\
config profile guest
\toption fullname 'Guest'
\toption interface 'guest'
\toption vlan_tag '101'
\tlist dns_override '{\"address\":\"1.0.0.1\",\"ssl\":true}'\n";
        let config_path = dir.path().join("startwrt");
        for (system, bootstrap) in [
            ("", false),
            ("\tlist servers '{\"address\":\"9.9.9.9\",\"ssl\":false}'\n", false),
            (
                "\tlist servers '{\"address\":\"9.9.9.9\",\"ssl\":false}'\n\tlist servers '{\"address\":\"1.1.1.1\",\"ssl\":true}'\n",
                true,
            ),
        ] {
            std::fs::write(
                &config_path,
                format!("{profile}\nconfig system_dns system_dns\n{system}"),
            )
            .unwrap();
            let groups = load_smartdns_groups(dir.path()).await.unwrap();
            let conf = generate_smartdns_conf(&groups);
            assert_eq!(
                conf.matches("-no-check-certificate").count(),
                usize::from(bootstrap)
            );
            assert_eq!(conf.contains("bind 127.0.0.1:5299 -group time "), bootstrap);
            assert!(conf.contains(
                "server-https https://1.0.0.1/dns-query -group profile_guest -exclude-default-group\n"
            ));
            if bootstrap {
                assert!(conf.contains("server 9.9.9.9 -group time -exclude-default-group\n"));
                assert!(conf.contains(
                    "server-https https://1.1.1.1/dns-query -group time -exclude-default-group -no-check-certificate\n"
                ));
                assert!(conf.contains(
                    "server-https https://1.1.1.1/dns-query -group system -exclude-default-group\n"
                ));
            }
        }
    }
}
