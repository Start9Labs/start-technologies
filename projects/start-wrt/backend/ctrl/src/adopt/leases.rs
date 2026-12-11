use std::io::{ErrorKind as IoErrorKind, Write};
use std::net::Ipv4Addr;
use std::path::Path;

use ipnet::Ipv4Net;
use uciedit::openwrt::{InterfaceProto, NetworkInterface};
use uciedit::Configs;

use crate::captive::{dhcp_pool, dnsmasq_serving_interface, DnsmasqInstance};
use crate::lan::{LAN_INTERFACE, LAN_NETMASK};
use crate::prelude::*;

/// IPv4 DHCP state of the LAN before adoption rewrites its configuration.
#[derive(Debug)]
pub(super) struct LanLeaseSource {
    instance: DnsmasqInstance,
    subnet: Ipv4Net,
}

impl LanLeaseSource {
    pub(super) fn from_config(
        cfgs: &Configs<'_>,
        interface: &str,
        lan: &NetworkInterface,
    ) -> Option<Self> {
        let dhcp = &cfgs["dhcp"];
        let pool = dhcp_pool(dhcp, interface)?;
        if lan.proto != InterfaceProto::STATIC
            || pool.option("ignore").and_then(|v| uciedit::uci_bool(&v)) == Some(true)
            || pool.option("dhcpv4").as_deref() == Some("disabled")
        {
            return None;
        }
        Some(Self {
            instance: dnsmasq_serving_interface(dhcp, &cfgs["network"], interface)?,
            subnet: Ipv4Net::with_netmask(lan.ipv4()?, lan.ipv4_netmask()?).ok()?,
        })
    }

    /// Seeds compatible IPv4 leases. The caller must run this before reloading dnsmasq.
    pub(super) async fn seed(
        &self,
        lan: Ipv4Addr,
        root: &Path,
        running: &[(String, String)],
    ) -> Result<(), Error> {
        if lan != self.subnet.addr() {
            return Ok(());
        }
        let target = Ipv4Net::with_netmask(lan, LAN_NETMASK).expect("valid LAN mask");
        let Some((_, from)) = running.iter().find(|(name, _)| self.instance.names(name)) else {
            return Ok(());
        };
        let under_root = |path: &str| root.join(path.trim_start_matches('/'));
        let Some(leases) = startos::util::io::maybe_read_file_to_string(under_root(from)).await?
        else {
            return Ok(());
        };
        let carried: String = leases
            .lines()
            .filter_map(|line| {
                let lease = crate::devices::parse_dhcp_lease(line)?;
                let ip = lease.ip.parse::<Ipv4Addr>().ok()?;
                (self.subnet.contains(&ip)
                    && ip > target.network()
                    && ip < target.broadcast()
                    && ip != lan)
                    .then(|| format!("{line}\n"))
            })
            .collect();
        if carried.is_empty() {
            return Ok(());
        }
        let to = under_root(&crate::profiles::dnsmasq_leasefile(LAN_INTERFACE));
        let mut temp = tempfile::NamedTempFile::new_in(to.parent().expect("lease directory"))?;
        temp.write_all(carried.as_bytes())?;
        match temp.persist_noclobber(to) {
            Ok(_) => Ok(()),
            Err(e) if e.error.kind() == IoErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(e.error.into()),
        }
    }
}
