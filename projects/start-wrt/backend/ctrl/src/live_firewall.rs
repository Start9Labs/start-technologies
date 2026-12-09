//! fw4's loaded ruleset and netifd's interfaces, against which the router's
//! firewall configuration is checked.

use crate::invoke::Invoke;
use crate::prelude::*;

pub(crate) trait LiveFirewall {
    /// netifd's interface dump.
    async fn interfaces(&self) -> Result<serde_json::Value, Error>;
    /// fw4's table as `nft -j` lists it.
    async fn ruleset(&self) -> Result<serde_json::Value, Error>;
    async fn reload(&self) -> Result<(), Error>;
}

pub(crate) struct System;

impl LiveFirewall for System {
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

    async fn reload(&self) -> Result<(), Error> {
        crate::run_quiet_async(tokio::process::Command::new("/etc/init.d/firewall").arg("reload"))
            .await
            .map_err(|e| Error::new(eyre!("reloading firewall: {e}"), ErrorKind::Network))?;
        Ok(())
    }
}

/// The device fw4 matches an interface by.
pub(crate) fn interface_device(interface: &serde_json::Value) -> Option<&str> {
    interface["l3_device"]
        .as_str()
        .or_else(|| interface["device"].as_str())
}

/// The rules of a listed table.
pub(crate) fn rules(ruleset: &serde_json::Value) -> impl Iterator<Item = &serde_json::Value> {
    ruleset["nftables"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item.get("rule"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_interface_is_matched_by_its_layer_3_device() {
        assert_eq!(
            interface_device(&serde_json::json!({ "l3_device": "br-lan.101", "device": "br-lan" })),
            Some("br-lan.101"),
        );
        assert_eq!(
            interface_device(&serde_json::json!({ "device": "eth1" })),
            Some("eth1"),
        );
        assert_eq!(interface_device(&serde_json::json!({ "up": false })), None);
    }
}
