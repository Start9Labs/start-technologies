//! Which gateway carries the router's own connections, and so those of every
//! profile without a gateway of its own.

use std::collections::BTreeSet;
use std::net::IpAddr;

use rpc_toolkit::{from_fn_async_local, HandlerExt, ParentHandler};
use serde::{Deserialize, Serialize};
use tracing::instrument;
use uciedit::openwrt::{NetworkRule, NetworkRule6};
use uciedit::{dump_all, parse_all, Arena, Config, Configs, TypedSection};

use crate::dns::{self, DnsServer};
use crate::prelude::*;
use crate::profiles::{self, DEFAULT_WAN_ZONE};
use crate::utils::{DeserializeStdin, HandlerExtSerde};
use crate::CtrlContext;

const SECTION: &str = "system_outbound";

/// Stored for a profile pinned to the WAN. Releases before the system gateway
/// stored `wan` on every profile that had not chosen a VPN.
const PINNED_WAN: &str = "direct";

/// Set by `14-startwrt-router-outbound.nft` on the router's own connections.
const ROUTER_MARK: &str = "0x100/0x100";
/// After the VPN chain rules and before the DNAT-return rule.
const ROUTER_TABLE_PRIORITY: u32 = 96;
const ROUTER_REJECT_PRIORITY: u32 = 97;
const ROUTER_RULE_PREFIX: &str = "router_outbound";

#[derive(Debug, Default, TypedSection)]
#[uci(ty = "system_outbound")]
struct UciSystemOutbound {
    /// An outbound VPN's interface. Unset is the WAN.
    #[uci(default)]
    gateway: Option<String>,
    /// JSON-encoded `DnsServer`s for the router's own lookups alone.
    #[uci(default)]
    dns: Vec<String>,
}

/// The router's outbound settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct SystemOutbound {
    /// "wan" or an outbound VPN's interface. Profiles without a gateway of their
    /// own use it too.
    pub gateway: String,
    /// Servers for the router's own lookups, reached through `gateway`. Empty
    /// uses the gateway's DNS. Profiles never use them.
    pub dns: Vec<DnsServer>,
}
rpc_toolkit::reflect_ts!(SystemOutbound);

pub fn outbound<C: CtrlContext>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "get",
            from_fn_async_local(get::<C>).with_display_serializable(),
        )
        .subcommand("set", from_fn_async_local(set::<C>).no_display())
}

fn stored(startwrt: &Config<'_>) -> UciSystemOutbound {
    startwrt
        .sections
        .iter()
        .find(|section| section.name().as_deref() == Some(SECTION))
        .and_then(|section| section.get().ok())
        .unwrap_or_default()
}

pub(crate) fn system(startwrt: &Config<'_>) -> SystemOutbound {
    let stored = stored(startwrt);
    SystemOutbound {
        gateway: stored.gateway.unwrap_or_else(|| DEFAULT_WAN_ZONE.into()),
        dns: dns::parse_dns_server_list(&stored.dns),
    }
}

/// The gateway that carries a profile's traffic, given the one it chose.
pub(crate) fn effective(startwrt: &Config<'_>, chosen: Option<&str>) -> String {
    chosen.map_or_else(|| system(startwrt).gateway, str::to_owned)
}

/// The gateway a stored profile chose. None follows the system gateway.
pub(crate) fn from_stored(outbound: Option<&str>) -> Option<String> {
    match outbound {
        None | Some(DEFAULT_WAN_ZONE) => None,
        Some(PINNED_WAN) => Some(DEFAULT_WAN_ZONE.into()),
        Some(vpn) => Some(vpn.into()),
    }
}

pub(crate) fn to_stored(chosen: Option<&str>) -> Option<String> {
    chosen.map(|gateway| match gateway {
        DEFAULT_WAN_ZONE => PINNED_WAN.into(),
        vpn => vpn.into(),
    })
}

pub(crate) fn rewrite_router_rules(cfgs: &mut Configs) -> Result<(), Error> {
    cfgs["network"].sections.retain(|section| {
        !section
            .name()
            .is_some_and(|name| name.starts_with(ROUTER_RULE_PREFIX))
    });
    let gateway = system(&cfgs["startwrt"]).gateway;
    if gateway == DEFAULT_WAN_ZONE {
        return Ok(());
    }
    let table = crate::vpn_client::routing_table(cfgs, &gateway).ok_or_else(|| {
        Error::new(
            eyre!("outbound VPN {gateway} has no routing table"),
            ErrorKind::NotFound,
        )
    })?;
    let mark = Some(ROUTER_MARK.to_string());
    let unreachable = Some("unreachable".to_string());
    // Marked traffic must not consult WAN routes in the main table.
    // Two reject priorities keep one installed while netifd replaces its rules.
    let rules = [
        ("table", Some(table), None, ROUTER_TABLE_PRIORITY),
        ("block", None, unreachable.clone(), ROUTER_REJECT_PRIORITY),
        (
            "block_backup",
            None,
            unreachable,
            ROUTER_REJECT_PRIORITY + 1,
        ),
    ];
    for (role, lookup, action, priority) in rules {
        cfgs["network"].append(
            &NetworkRule {
                mark: mark.clone(),
                lookup,
                action: action.clone(),
                priority: Some(priority),
                ..Default::default()
            },
            Some(&format!("{ROUTER_RULE_PREFIX}_{role}")),
        )?;
        cfgs["network"].append(
            &NetworkRule6 {
                mark: mark.clone(),
                lookup,
                action,
                priority: Some(priority),
                ..Default::default()
            },
            Some(&format!("{ROUTER_RULE_PREFIX}6_{role}")),
        )?;
    }
    Ok(())
}

#[derive(TypedSection)]
#[uci(ty = "timeserver")]
struct TimeServer {
    #[uci(default)]
    server: Vec<String>,
}

/// Names resolved over the WAN whatever gateway the router uses: the time
/// servers, and the servers of the VPNs that connect over the WAN. A tunnel
/// needs its server's address and a correct clock before it can come up.
pub(crate) fn wan_resolved_names(cfgs: &Configs) -> BTreeSet<String> {
    cfgs["system"]
        .sections
        .iter()
        .filter_map(|section| section.get::<TimeServer>().ok())
        .flat_map(|time| time.server)
        .chain(crate::vpn_client::wan_connected_server_hosts(cfgs))
        .filter(|name| name.parse::<IpAddr>().is_err() && !name.contains(['/', '#', '@']))
        .collect()
}

#[instrument(skip_all)]
pub async fn get<C: CtrlContext>(ctx: C) -> Result<SystemOutbound, Error> {
    let arena = Arena::new();
    let cfgs = uciedit::read_all(ctx.uci_root(), &["startwrt"])
        .await?
        .parse(&arena)?;
    Ok(system(&cfgs["startwrt"]))
}

fn set_config<C: CtrlContext>(
    ctx: &C,
    cfgs: &mut Configs,
    req: &SystemOutbound,
) -> Result<(), Error> {
    crate::vpn_client::guard_outbound_available(cfgs, &req.gateway)?;

    profiles::upsert_named(
        &mut cfgs["startwrt"],
        SECTION,
        &UciSystemOutbound {
            gateway: (req.gateway != DEFAULT_WAN_ZONE).then(|| req.gateway.clone()),
            dns: dns::serialize_dns_server_list(&req.dns),
        },
    )?;
    profiles::reapply_followers(ctx, cfgs)?;
    if req.gateway != DEFAULT_WAN_ZONE {
        profiles::ensure_vpn_outbound_zone(cfgs, &req.gateway)?;
    }
    profiles::cleanup_orphaned_vpn_zones(cfgs);
    rewrite_router_rules(cfgs)?;
    profiles::rewrite_all_dns_forwarding(cfgs)
}

#[instrument(skip_all)]
pub async fn set<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(req): DeserializeStdin<SystemOutbound>,
) -> Result<(), Error> {
    let mut retries = 4;
    loop {
        let arena = Arena::new();
        let mut cfgs = parse_all(ctx.uci_root(), &arena, profiles::DNS_FORWARDING_CONFIGS).await?;
        let result = match set_config(&ctx, &mut cfgs, &req) {
            Ok(()) => dump_all(ctx.uci_root(), cfgs).await.map_err(|e| match e {
                uciedit::Error::Conflict { .. } => None,
                e => Some(Error::from(e)),
            }),
            Err(e) => Err(Some(e)),
        };
        match result {
            Err(None) if retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(e) => {
                let e = e.unwrap_or_else(|| {
                    Error::new(
                        eyre!("The router's configuration kept changing"),
                        ErrorKind::UciEdit,
                    )
                });
                crate::activity::log(
                    "outbound",
                    "updated",
                    false,
                    "Failed to update the router's outbound traffic settings",
                    Some(&e.to_string()),
                );
                return Err(e);
            }
            Ok(()) => {}
        }
        if ctx.effectful() {
            let groups = dns::load_smartdns_groups(ctx.uci_root()).await?;
            dns::apply_smartdns_groups(groups).await?;
            // A reload leaves the prefixes of profiles whose IPv6 changed.
            profiles::reload_system_full().await?;
        }
        profiles::sync_schedule_crontab(&ctx).await;
        crate::activity::log(
            "outbound",
            "updated",
            true,
            &format!("Updated the router's outbound gateway: {}", req.gateway),
            None,
        );
        return Ok(());
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use tokio::runtime::Runtime;
    use uciedit::openwrt::FirewallForwarding;

    use super::*;
    use crate::profiles::{Profile, ProfileIdOpt};

    #[derive(Clone)]
    struct TestContext(PathBuf);

    impl rpc_toolkit::Context for TestContext {
        fn runtime(&self) -> Option<Arc<Runtime>> {
            None
        }
    }

    impl CtrlContext for TestContext {
        fn uci_root(&self) -> PathBuf {
            self.0.clone()
        }
        fn effectful(&self) -> bool {
            false
        }
    }

    /// Admin and Guest as an earlier release stored them, and one outbound VPN
    /// whose server is named by host.
    fn router() -> (tempfile::TempDir, TestContext) {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        write(
            "startwrt",
            "\
config profile 'lan'
\toption fullname 'Admin'
\toption interface 'lan'
\toption vlan_tag '1'
\toption outbound 'wan'
\toption lan_access 'all'

config profile 'guest'
\toption fullname 'Guest'
\toption interface 'guest'
\toption vlan_tag '101'
\toption outbound 'wan'
\toption lan_access 'same_profile'

config vpn_client
\toption interface 'wg_test'
\toption label 'Test'
\toption target 'Internet'
\toption chain_id '7'
\tlist dns '10.2.0.1'
",
        );
        write(
            "network",
            "\
config device
\toption name 'br-lan'
\toption type 'bridge'

config interface 'lan'
\toption device 'br-lan.1'
\toption proto 'static'
\toption ipaddr '192.168.0.1'
\toption netmask '255.255.255.0'

config interface 'guest'
\toption device 'br-lan.101'
\toption proto 'static'
\toption ipaddr '192.168.101.1'
\toption netmask '255.255.255.0'

config interface 'wan'
\toption device 'eth0'
\toption proto 'dhcp'

config interface 'wg_test'
\toption proto 'wireguard'
\toption private_key 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA='
\tlist addresses '10.2.0.2/32'

config wireguard_wg_test
\toption endpoint_host 'se.vpn.example'
",
        );
        write(
            "firewall",
            "\
config zone
\toption name 'lan'
\tlist network 'lan'
\toption input 'ACCEPT'
\toption output 'ACCEPT'
\toption forward 'ACCEPT'

config zone
\toption name 'wan'
\tlist network 'wan'
\toption input 'REJECT'
\toption output 'ACCEPT'
\toption forward 'REJECT'
\toption masq '1'
",
        );
        write(
            "dhcp",
            "\
config dnsmasq
\toption resolvfile '/tmp/resolv.conf.d/resolv.conf.auto'
\tlist server '/corp.example/10.0.0.53'

config dhcp 'lan'
\toption interface 'lan'
",
        );
        write(
            "system",
            "\
config timeserver 'ntp'
\tlist server '0.openwrt.pool.ntp.org'
\tlist server '192.0.2.123'
",
        );
        let ctx = TestContext(dir.path().to_path_buf());
        (dir, ctx)
    }

    fn system_via(gateway: &str) -> SystemOutbound {
        SystemOutbound {
            gateway: gateway.into(),
            dns: Vec::new(),
        }
    }

    async fn choose(ctx: &TestContext, req: SystemOutbound) {
        set(ctx.clone(), DeserializeStdin(req)).await.unwrap();
    }

    async fn pin_guest(ctx: &TestContext, gateway: Option<&str>) {
        let guest = ProfileIdOpt {
            fullname: None,
            interface: Some("guest".into()),
            vlan_tag: None,
        };
        let mut profile: Profile<ProfileIdOpt> =
            profiles::get(ctx.clone(), guest).await.unwrap().into();
        profile.outbound = gateway.map(str::to_owned);
        profiles::set(
            ctx.clone(),
            DeserializeStdin(profiles::ProfileSetRequest {
                profile,
                force: false,
            }),
        )
        .await
        .unwrap();
    }

    fn text(root: &Path, config: &str) -> String {
        std::fs::read_to_string(root.join(config)).unwrap()
    }

    async fn guest_egress(ctx: &TestContext) -> Vec<String> {
        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["firewall"])
            .await
            .unwrap();
        cfgs["firewall"]
            .sections
            .iter()
            .filter_map(|s| s.get::<FirewallForwarding>().ok())
            .filter(|f| f.src.contains("guest") && (f.dest == "wan" || f.dest.starts_with("vpn_")))
            .map(|f| f.dest)
            .collect()
    }

    /// The `server` entries of the router's own dnsmasq, and its `noresolv`.
    async fn router_upstreams(ctx: &TestContext) -> (Vec<String>, bool) {
        #[derive(TypedSection)]
        #[uci(ty = "dnsmasq")]
        struct Main {
            #[uci(default)]
            server: Vec<String>,
            #[uci(default)]
            noresolv: Option<String>,
        }
        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["dhcp"]).await.unwrap();
        let main = cfgs["dhcp"]
            .sections
            .iter()
            .find(|s| profiles::is_main_dnsmasq(s))
            .unwrap()
            .get::<Main>()
            .unwrap();
        (main.server, main.noresolv.is_some())
    }

    #[tokio::test]
    async fn profiles_follow_the_system_gateway_unless_pinned() {
        let (_dir, ctx) = router();
        pin_guest(&ctx, None).await;
        assert_eq!(guest_egress(&ctx).await, ["wan"]);

        choose(&ctx, system_via("wg_test")).await;
        assert_eq!(guest_egress(&ctx).await, ["vpn_wg_test"]);

        pin_guest(&ctx, Some("wan")).await;
        assert_eq!(guest_egress(&ctx).await, ["wan"]);

        choose(&ctx, system_via("wan")).await;
        choose(&ctx, system_via("wg_test")).await;
        assert_eq!(
            guest_egress(&ctx).await,
            ["wan"],
            "a pin outlives the system setting"
        );

        choose(&ctx, system_via("wan")).await;
        pin_guest(&ctx, Some("wg_test")).await;
        assert_eq!(guest_egress(&ctx).await, ["vpn_wg_test"]);
    }

    #[tokio::test]
    async fn an_earlier_release_s_direct_profile_follows_the_system_gateway() {
        let (_dir, ctx) = router();
        for gateway in ["wan", "wg_test"] {
            choose(&ctx, system_via(gateway)).await;
            for id in profiles::list(ctx.clone()).await.unwrap() {
                let profile = profiles::get(ctx.clone(), id.into()).await.unwrap();
                assert_eq!(profile.outbound, None);
                assert_eq!(profile.gateway, gateway);
            }
        }
        assert!(text(&ctx.0, "network").contains("prt_lan"));
    }

    #[tokio::test]
    async fn router_rules_exist_only_while_a_vpn_is_the_system_gateway() {
        let (_dir, ctx) = router();
        choose(&ctx, system_via("wg_test")).await;
        let arena = Arena::new();
        let cfgs = parse_all(ctx.uci_root(), &arena, &["network"])
            .await
            .unwrap();
        let rules = cfgs["network"]
            .sections
            .iter()
            .filter(|s| s.name().is_some_and(|n| n.starts_with(ROUTER_RULE_PREFIX)));
        let mut v4: Vec<_> = rules
            .clone()
            .filter_map(|s| s.get::<NetworkRule>().ok())
            .map(|r| (r.priority, r.mark, r.lookup, r.action))
            .collect();
        let mut v6: Vec<_> = rules
            .filter_map(|s| s.get::<NetworkRule6>().ok())
            .map(|r| (r.priority, r.mark, r.lookup, r.action))
            .collect();
        v4.sort();
        v6.sort();
        assert_eq!(v4, v6);
        let [(Some(table_priority), Some(mark), Some(6007), None), rejects @ ..] = v4.as_slice()
        else {
            panic!("The first rule must look up the VPN table: {v4:?}");
        };
        assert_eq!(mark.as_str(), ROUTER_MARK);
        assert!(!rejects.is_empty());
        for (priority, mark, lookup, action) in rejects {
            assert!(priority.is_some_and(|priority| priority > *table_priority));
            assert_eq!(mark.as_deref(), Some(ROUTER_MARK));
            assert_eq!(lookup, &None, "marked traffic cannot look up the main table");
            assert_eq!(action.as_deref(), Some("unreachable"));
        }
        assert!(text(&ctx.0, "firewall").contains("vpn_wg_test"));

        choose(&ctx, system_via("wan")).await;
        assert!(!text(&ctx.0, "network").contains(ROUTER_RULE_PREFIX));
        assert!(!text(&ctx.0, "firewall").contains("vpn_wg_test"));
    }

    #[tokio::test]
    async fn the_router_resolves_through_its_gateway_except_what_a_tunnel_needs_first() {
        let (_dir, ctx) = router();
        let untouched = router_upstreams(&ctx).await;
        choose(&ctx, system_via("wg_test")).await;
        let (servers, noresolv) = router_upstreams(&ctx).await;
        assert!(noresolv, "the ISP's resolvers answer nothing else");
        assert_eq!(
            servers,
            [
                "/corp.example/10.0.0.53",
                "10.2.0.1@wg_test",
                "/0.openwrt.pool.ntp.org/127.0.0.1#5298",
                "/se.vpn.example/127.0.0.1#5298",
            ]
        );
        assert!(text(&ctx.0, "dhcp").contains("option port '5298'"));

        choose(&ctx, system_via("wan")).await;
        assert_eq!(router_upstreams(&ctx).await, untouched);
        assert!(!text(&ctx.0, "dhcp").contains("5298"));
    }

    #[tokio::test]
    async fn router_static_dns_on_wan_does_not_override_time_or_vpn_bootstrap() {
        let (_dir, ctx) = router();
        choose(
            &ctx,
            SystemOutbound {
                gateway: "wan".into(),
                dns: vec![DnsServer {
                    address: "9.9.9.9".into(),
                    ssl: true,
                }],
            },
        )
        .await;
        let (servers, noresolv) = router_upstreams(&ctx).await;
        assert!(noresolv);
        for server in [
            "127.0.0.1#5299",
            "/0.openwrt.pool.ntp.org/127.0.0.1#5298",
            "/se.vpn.example/127.0.0.1#5298",
        ] {
            assert!(servers.iter().any(|s| s == server), "missing {server}");
        }
        assert!(text(&ctx.0, "dhcp").contains("option port '5298'"));
    }

    #[tokio::test]
    async fn startup_leaves_a_settled_dns_configuration_alone() {
        let (_dir, ctx) = router();
        choose(&ctx, system_via("wg_test")).await;
        let start = async || {
            profiles::heal_dns_forwarding(ctx.clone()).await.unwrap();
            crate::device_ident::ensure_uci_dhcpscript(ctx.uci_root())
                .await
                .unwrap()
        };
        start().await;
        start().await;
        let settled = text(&ctx.0, "dhcp");
        assert!(!start().await, "startup reloads dnsmasq on every boot");
        assert_eq!(text(&ctx.0, "dhcp"), settled);
    }

    #[tokio::test]
    async fn the_router_s_static_dns_is_its_own() {
        let (_dir, ctx) = router();
        let dns = vec![DnsServer {
            address: "9.9.9.9".into(),
            ssl: true,
        }];
        choose(
            &ctx,
            SystemOutbound {
                gateway: "wg_test".into(),
                dns: dns.clone(),
            },
        )
        .await;
        assert_eq!(get(ctx.clone()).await.unwrap().dns, dns);
        assert_eq!(router_upstreams(&ctx).await.0[1], "127.0.0.1#5299");

        let groups = dns::load_smartdns_groups(ctx.uci_root()).await.unwrap();
        assert_eq!(groups.len(), 1, "followers use the VPN's own DNS");
        assert_eq!(groups[0].port, 5299);
        assert_eq!(groups[0].interface.as_deref(), Some("wg_test"));
        assert!(text(&ctx.0, "dhcp").contains("10.2.0.1@wg_test"));
    }

    #[tokio::test]
    async fn an_unknown_gateway_changes_nothing() {
        let (_dir, ctx) = router();
        let before = text(&ctx.0, "startwrt");
        let err = set(ctx.clone(), DeserializeStdin(system_via("wg_gone")))
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
        assert_eq!(text(&ctx.0, "startwrt"), before);
    }
}
