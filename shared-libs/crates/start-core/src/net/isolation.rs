//! Ties the container bridge's and WireGuard gateways' addresses to their own
//! interfaces.
//!
//! Linux delivers a packet to any local address whatever interface it arrives
//! on, and DNAT acts on it the same way. Without this table, a LAN device that
//! routes the bridge or a tunnel subnet through the server reaches the
//! listeners and port forwards bound to those addresses.
//!
//! Invariant: a packet reaches an address of the container bridge or of a
//! WireGuard gateway, or a destination routed out the bridge or a container's
//! veth, only when it arrives on that interface, on the bridge, on a container's
//! veth, or on loopback. Addresses of
//! LAN-type gateways remain reachable from every interface. Any other local
//! address is unreachable from other interfaces, including before its gateway
//! is first observed.

use std::collections::BTreeSet;
use std::fmt::Write;
use std::net::IpAddr;

use imbl::OrdMap;
use tokio::process::Command;

use crate::GatewayId;
use crate::db::model::public::{NetworkInterfaceInfo, NetworkInterfaceType};
use crate::lxc::slot::VETH_PREFIX;
use crate::net::forward::START9_BRIDGE_IFACE;
use crate::prelude::*;
use crate::util::Invoke;
use crate::util::sync::Watch;

const TABLE: &str = "startos_isolation";

/// Idempotent. Leaves the LAN address sets as they are.
fn table_script() -> String {
    format!(
        "add table inet {TABLE}
add chain inet {TABLE} prerouting {{ type filter hook prerouting priority mangle - 10; policy accept; }}
add set inet {TABLE} lan_v4 {{ type ipv4_addr; }}
add set inet {TABLE} lan_v6 {{ type ipv6_addr; }}
flush chain inet {TABLE} prerouting
add rule inet {TABLE} prerouting iifname {{ \"lo\", \"{START9_BRIDGE_IFACE}\" }} return
add rule inet {TABLE} prerouting iifname \"{VETH_PREFIX}*\" return
add rule inet {TABLE} prerouting fib daddr oifname \"{START9_BRIDGE_IFACE}\" drop
add rule inet {TABLE} prerouting fib daddr oifname \"{VETH_PREFIX}*\" drop
add rule inet {TABLE} prerouting fib daddr type != local return
add rule inet {TABLE} prerouting fib daddr . iif type local return
add rule inet {TABLE} prerouting ip daddr @lan_v4 return
add rule inet {TABLE} prerouting ip6 daddr @lan_v6 return
add rule inet {TABLE} prerouting drop
"
    )
}

/// Must complete before StartOS binds a listener or installs a forward.
pub async fn nft_ensure_isolation() -> Result<(), Error> {
    Command::new("nft")
        .arg(table_script())
        .invoke(ErrorKind::Network)
        .await?;
    Ok(())
}

/// Addresses of gateways whose interfaces may deliver to each other's
/// addresses. An interface of unknown type contributes none.
fn lan_addresses(ip_info: &OrdMap<GatewayId, NetworkInterfaceInfo>) -> BTreeSet<IpAddr> {
    ip_info
        .iter()
        .filter(|(id, _)| id.as_str() != START9_BRIDGE_IFACE)
        .filter_map(|(_, info)| info.ip_info.as_ref())
        .filter(|ip_info| {
            matches!(
                ip_info.device_type,
                Some(
                    NetworkInterfaceType::Ethernet
                        | NetworkInterfaceType::Wireless
                        | NetworkInterfaceType::Bridge
                )
            )
        })
        .flat_map(|ip_info| ip_info.subnets.iter().map(|subnet| subnet.addr()))
        .collect()
}

/// Replaces the LAN address sets in one transaction with the table itself.
fn lan_set_script(addrs: &BTreeSet<IpAddr>) -> String {
    let mut script = table_script();
    for (set, v4) in [("lan_v4", true), ("lan_v6", false)] {
        writeln!(script, "flush set inet {TABLE} {set}").unwrap();
        let elements = addrs
            .iter()
            .filter(|addr| addr.is_ipv4() == v4)
            .map(|addr| addr.to_string())
            .collect::<Vec<_>>();
        if !elements.is_empty() {
            writeln!(
                script,
                "add element inet {TABLE} {set} {{ {} }}",
                elements.join(", ")
            )
            .unwrap();
        }
    }
    script
}

const RETRY: std::time::Duration = std::time::Duration::from_secs(1);

/// Keeps the LAN address sets equal to the observed LAN-type addresses.
/// Never returns.
pub(crate) async fn sync_lan_addresses(
    mut ip_info: Watch<OrdMap<GatewayId, NetworkInterfaceInfo>>,
) {
    let mut applied = None;
    loop {
        let addrs = ip_info.peek_and_mark_seen(lan_addresses);
        if applied.as_ref() != Some(&addrs) {
            match Command::new("nft")
                .arg(lan_set_script(&addrs))
                .invoke(ErrorKind::Network)
                .await
            {
                Ok(_) => applied = Some(addrs),
                Err(e) => {
                    tracing::error!("failed to update LAN addresses for interface isolation: {e}");
                    tracing::debug!("{e:?}");
                    tokio::time::sleep(RETRY).await;
                    continue;
                }
            }
        }
        ip_info.changed().await;
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::sync::Arc;

    use imbl::OrdSet;
    use ipnet::IpNet;

    use super::*;
    use crate::db::model::public::IpInfo;

    fn gateway(
        name: &str,
        device_type: Option<NetworkInterfaceType>,
        subnets: &[&str],
    ) -> (GatewayId, NetworkInterfaceInfo) {
        (
            name.parse().unwrap(),
            NetworkInterfaceInfo {
                ip_info: Some(Arc::new(IpInfo {
                    name: name.into(),
                    device_type,
                    subnets: subnets
                        .iter()
                        .map(|s| s.parse::<IpNet>().unwrap())
                        .collect::<OrdSet<_>>(),
                    ..Default::default()
                })),
                ..Default::default()
            },
        )
    }

    fn fixture() -> OrdMap<GatewayId, NetworkInterfaceInfo> {
        [
            gateway(
                "eth0",
                Some(NetworkInterfaceType::Ethernet),
                &["192.168.1.2/24", "fd10::2/64"],
            ),
            gateway(
                "eth1",
                Some(NetworkInterfaceType::Wireless),
                &["192.168.2.2/24"],
            ),
            gateway(
                "wg0",
                Some(NetworkInterfaceType::Wireguard),
                &["10.9.0.2/24", "fd09::2/64"],
            ),
            gateway(
                START9_BRIDGE_IFACE,
                Some(NetworkInterfaceType::Bridge),
                &["172.16.0.1/16", "fd00:3::1/64"],
            ),
            gateway("tun0", None, &["10.8.0.2/24"]),
        ]
        .into_iter()
        .collect()
    }

    #[test]
    fn lan_addresses_exclude_tunnels_the_bridge_and_unknown_interfaces() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert_eq!(
            lan_addresses(&fixture()),
            BTreeSet::from([ip("192.168.1.2"), ip("fd10::2"), ip("192.168.2.2")])
        );
    }

    #[test]
    fn cross_interface_delivery_reaches_only_lan_addresses() {
        let unshare = |args: &[&str]| {
            let mut cmd = Command::new("unshare");
            cmd.arg("-rnm").args(args);
            cmd
        };
        if !unshare(&[
            "bash",
            "-c",
            "nft list ruleset && ip link show lo && command -v socat",
        ])
        .output()
        .is_ok_and(|o| o.status.success())
        {
            eprintln!("skipped: needs unprivileged user namespaces, nftables, iproute2, and socat");
            return;
        }
        let output = unshare(&["bash", "-c", include_str!("isolation_test.sh")])
            .env("BRIDGE", START9_BRIDGE_IFACE)
            .env("VETH", format!("{VETH_PREFIX}0"))
            .env("ISOLATION", table_script())
            .env("LAN_SET", lan_set_script(&lan_addresses(&fixture())))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
