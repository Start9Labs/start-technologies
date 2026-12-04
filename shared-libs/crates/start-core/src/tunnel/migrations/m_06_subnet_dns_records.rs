use std::net::IpAddr;

use imbl_value::InternedString;
use ipnet::{Ipv4Net, Ipv6Net};

use super::TunnelMigration;
use crate::prelude::*;
use crate::tunnel::db::DnsRecords;

/// Moves the tunnel-wide DNS records into each subnet. Every subnet receives a
/// copy of each manual record and the records its own devices injected.
pub struct SubnetDnsRecords;

impl TunnelMigration for SubnetDnsRecords {
    fn action(&self, db: &mut Value) -> Result<(), Error> {
        let Some(root) = db.as_object_mut() else {
            return Ok(());
        };
        let records: DnsRecords = match root.remove("dnsRecords") {
            Some(value) => imbl_value::from_value(value)?,
            None => return Ok(()),
        };
        let Some(subnets) = db["wg"]["subnets"].as_object_mut() else {
            return Ok(());
        };
        let key = InternedString::intern("dnsRecords");
        for (net, subnet) in subnets.iter_mut() {
            let Ok(net) = net.parse::<Ipv4Net>() else {
                continue;
            };
            let prefix: Option<Ipv6Net> = imbl_value::from_value(subnet["ipv6"].clone())?;
            let belongs = |source: &Option<String>| match source.as_deref() {
                None => true,
                Some(s) => match s.parse::<IpAddr>() {
                    Ok(IpAddr::V4(v4)) => net.contains(&v4),
                    Ok(IpAddr::V6(v6)) => prefix.is_some_and(|p| p.contains(&v6)),
                    Err(_) => false,
                },
            };
            let own = DnsRecords(
                records
                    .0
                    .iter()
                    .filter(|r| belongs(&r.source))
                    .cloned()
                    .collect(),
            );
            if let Some(obj) = subnet.as_object_mut() {
                obj.insert(key.clone(), imbl_value::to_value(&own)?);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use imbl_value::json;

    use super::*;

    #[test]
    fn manual_records_reach_every_subnet_and_injected_ones_their_own() {
        let manual = json!({"name": "git.lan", "type": "A", "value": "10.59.1.2", "ttl": 300, "source": null});
        let from_a = json!({"name": "a.example.com", "type": "A", "value": "10.59.0.2", "ttl": 300, "source": "10.59.0.2"});
        let from_a_v6 = json!({"name": "a.example.com", "type": "AAAA", "value": "2001:db8::2", "ttl": 300, "source": "2001:db8::2"});
        let orphan = json!({"name": "gone.example.com", "type": "A", "value": "10.9.9.9", "ttl": 300, "source": "10.9.9.9"});
        let mut db = json!({
            "wg": {"subnets": {
                "10.59.0.1/24": {"name": "A", "clients": {}, "ipv6": "2001:db8::/64"},
                "10.59.1.1/24": {"name": "B", "clients": {}},
            }},
            "dnsRecords": [manual.clone(), from_a.clone(), from_a_v6.clone(), orphan],
        });
        SubnetDnsRecords.action(&mut db).unwrap();
        assert!(db.get("dnsRecords").is_none());
        assert_eq!(
            db["wg"]["subnets"]["10.59.0.1/24"]["dnsRecords"],
            json!([manual.clone(), from_a, from_a_v6])
        );
        assert_eq!(
            db["wg"]["subnets"]["10.59.1.1/24"]["dnsRecords"],
            json!([manual])
        );
    }
}
