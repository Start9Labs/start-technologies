use std::path::Path;

use serde::Deserialize;
use serde_json::Value;
use tokio::process::Command;
use uciedit::openwrt::FirewallTarget;

use super::{keys_on_admin, AdminAccessPoint, AdminPaths, AdminPorts, WifiMembership};
use crate::invoke::Invoke;
use crate::lan::LAN_INTERFACE;
use crate::prelude::*;

pub(super) async fn has_direct_admin(paths: AdminPaths) -> Result<bool, Error> {
    let ethernet = match paths.ethernet {
        Some(ports) => has_admin_port(ports).await,
        None => Ok(false),
    };
    if matches!(ethernet, Ok(true)) || paths.wifi.is_empty() {
        return ethernet;
    }
    let Some(radios) = crate::wifi::settled_radio_interfaces().await else {
        return ethernet;
    };
    if paths.wifi.iter().any(|expected| {
        radios.get(&expected.radio).is_some_and(|radio| {
            radio
                .active()
                .any(|ap| matches_access_point(ap, expected, &paths.admin_vlan))
        })
    }) {
        Ok(true)
    } else {
        ethernet
    }
}

async fn has_admin_port(ports: AdminPorts) -> Result<bool, Error> {
    let live_members = crate::usb_ports::Sys::host().members(&ports.bridge);
    let mut members = ports
        .ports
        .iter()
        .filter(|port| live_members.contains(port))
        .peekable();
    if members.peek().is_none() {
        return Ok(false);
    }
    let Some(vlan) = ports.vlan else {
        return Ok(true);
    };
    let out = Command::new("bridge")
        .args(["-j", "vlan", "show"])
        .invoke(ErrorKind::Network.into())
        .await?;
    let bridge_ports: Vec<BridgePort> = serde_json::from_slice(&out).with_kind(ErrorKind::Network)?;
    Ok(members.any(|member| {
        bridge_ports
            .iter()
            .any(|port| &port.ifname == member && port.admits_untagged(vlan))
    }))
}

#[derive(Deserialize)]
struct BridgePort {
    ifname: String,
    #[serde(default)]
    vlans: Vec<BridgeVlan>,
}

impl BridgePort {
    fn admits_untagged(&self, vlan: u16) -> bool {
        self.vlans.iter().any(|entry| {
            entry.vlan == vlan
                && entry.flags.iter().any(|flag| flag == "PVID")
                && entry.flags.iter().any(|flag| flag == "Egress Untagged")
        })
    }
}

#[derive(Deserialize)]
struct BridgeVlan {
    vlan: u16,
    #[serde(default)]
    flags: Vec<String>,
}

fn matches_access_point(ap: &Value, expected: &AdminAccessPoint, admin: &str) -> bool {
    if ap["config"]["mode"].as_str() != Some("ap")
        || expected
            .section
            .as_deref()
            .is_some_and(|section| ap["section"].as_str() != Some(section))
    {
        return false;
    }
    let members = |kind| {
        ap[kind]
            .as_array()
            .into_iter()
            .flatten()
            .map(|section| wifi_membership(&section["config"]))
    };
    let keys = keys_on_admin(
        wifi_membership(&ap["config"]),
        members("vlans"),
        members("stations"),
        admin,
    );
    !keys.is_disjoint(&expected.keys)
}

fn wifi_membership(config: &Value) -> WifiMembership {
    let scalar = |name| {
        let value: &Value = &config[name];
        value
            .as_str()
            .map(str::to_owned)
            .or_else(|| value.as_u64().map(|n| n.to_string()))
    };
    WifiMembership {
        joins_lan: config["network"]
            .as_array()
            .is_some_and(|networks| networks.iter().any(|n| n.as_str() == Some(LAN_INTERFACE))),
        requires_vlan: scalar("dynamic_vlan").as_deref() == Some("2"),
        key: scalar("key"),
        vid: scalar("vid"),
    }
}

pub(super) async fn reload_firewall(inputs: Vec<(String, FirewallTarget)>) -> Result<(), Error> {
    crate::run_init_script(Path::new("/etc/init.d/firewall"), "reload").await?;
    // fw4 can return the include pass's status after nft rejects the transaction.
    let out = Command::new("nft")
        .args(["-j", "list", "table", "inet", "fw4"])
        .invoke(ErrorKind::Network.into())
        .await?;
    verify_zone_inputs(
        serde_json::from_slice(&out).with_kind(ErrorKind::Network)?,
        &inputs,
    )
}

pub(super) fn verify_zone_inputs(
    ruleset: Value,
    inputs: &[(String, FirewallTarget)],
) -> Result<(), Error> {
    let items = ruleset["nftables"]
        .as_array()
        .ok_or_else(|| Error::new(eyre!("Unreadable fw4 ruleset"), ErrorKind::Network))?;
    for (zone, input) in inputs {
        let chain = format!("input_{zone}");
        let target = format!("{}_from_{zone}", input.to_string().to_ascii_lowercase());
        let applied = items
            .iter()
            .rev()
            .filter_map(|item| item.get("rule"))
            .find(|rule| rule["chain"].as_str() == Some(chain.as_str()))
            .and_then(|rule| match rule["expr"].as_array()?.as_slice() {
                [jump] => jump["jump"]["target"].as_str(),
                _ => None,
            });
        if applied != Some(target.as_str()) {
            return Err(Error::new(
                eyre!("fw4 has not applied the input policy for {zone}"),
                ErrorKind::Network,
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_admin_vlan_is_untagged_on_ingress_and_egress() {
        for (vlan, flags, expected) in [
            (101, vec!["PVID", "Egress Untagged"], false),
            (1, vec![], false),
            (1, vec!["Egress Untagged"], false),
            (1, vec!["PVID", "Egress Untagged"], true),
        ] {
            let port = serde_json::from_value::<BridgePort>(json!({
                "ifname": "eth0",
                "vlans": [{"vlan": vlan, "flags": flags}],
            }))
            .unwrap();
            assert_eq!(port.admits_untagged(1), expected);
        }
    }

    #[test]
    fn a_live_wifi_password_must_be_the_saved_admin_password() {
        let expected = AdminAccessPoint {
            radio: "radio0".into(),
            section: Some("default_radio0".into()),
            keys: ["test-admin-key".into()].into(),
        };
        let mut radio = json!({
            "up": true,
            "interfaces": [{
                "section": "default_radio0",
                "ifname": "phy0-ap0",
                "config": {"mode": "ap", "network": ["lan"], "dynamic_vlan": 2},
                "vlans": [{"config": {"network": ["lan"], "vid": "1"}}],
                "stations": [{"config": {"vid": "1", "key": "previous-key"}}],
            }],
        });
        let ready = |radio| {
            let radio: crate::wifi::RadioInterfaces = serde_json::from_value(radio).unwrap();
            let active = radio
                .active()
                .any(|ap| matches_access_point(ap, &expected, "1"));
            active
        };
        assert!(!ready(radio.clone()));
        radio["interfaces"][0]["stations"][0]["config"]["key"] = json!("test-admin-key");
        assert!(ready(radio.clone()));
        radio["pending"] = json!(true);
        assert!(!ready(radio.clone()));
        radio["pending"] = json!(false);
        radio["interfaces"][0]["vlans"][0]["config"]["network"] = json!(["guest"]);
        assert!(!ready(radio));
    }
}
