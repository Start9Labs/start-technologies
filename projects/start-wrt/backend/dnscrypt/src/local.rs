//! Names answered or refused locally and never sent to a public resolver.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::packet::DomainName;

/// `localhost` and its subdomains resolve to loopback (RFC 6761 §6.3).
const LOOPBACK_ZONE: &[u8] = b"\x09localhost\x00";

/// Special-use zones that the public DNS cannot answer, in wire format.
const LOCAL_ZONES: &[&[u8]] = &[
    b"\x07invalid\x00",      // RFC 6761 §6.4
    b"\x05local\x00",        // mDNS, RFC 6762
    b"\x05onion\x00",        // Tor, RFC 7686
    b"\x04home\x04arpa\x00", // RFC 8375
    b"\x08internal\x00",     // reserved by ICANN for private use
];

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Local {
    Addresses(Vec<IpAddr>),
    Refused,
}

/// How `name` is handled locally: user `hosts` first, then special-use names.
pub(crate) fn classify(
    name: &DomainName,
    hosts: &HashMap<DomainName, Vec<IpAddr>>,
) -> Option<Local> {
    if let Some(ips) = hosts.get(name) {
        return Some(Local::Addresses(ips.clone()));
    }
    if name.is_in_zone(LOOPBACK_ZONE) {
        return Some(Local::Addresses(vec![
            Ipv4Addr::LOCALHOST.into(),
            Ipv6Addr::LOCALHOST.into(),
        ]));
    }
    LOCAL_ZONES
        .iter()
        .any(|zone| name.is_in_zone(zone))
        .then_some(Local::Refused)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::packet::tests::random_label;

    #[test]
    fn test_classify_hosts_loopback_and_special_zones() {
        let name = |s: &str| DomainName::new(s).unwrap();
        let label = random_label(rand::random_range(1..=20));
        let pinned = IpAddr::from(rand::random::<[u8; 16]>());
        let hosts = HashMap::from([
            (name("localhost"), vec![pinned]),
            (name(&label), vec![pinned]),
        ]);

        assert_eq!(
            classify(&name(&label), &hosts),
            Some(Local::Addresses(vec![pinned]))
        );
        assert_eq!(
            classify(&name("LocalHost."), &hosts),
            Some(Local::Addresses(vec![pinned]))
        );
        assert_eq!(
            classify(&name(&format!("{label}.localhost")), &HashMap::new()),
            Some(Local::Addresses(vec![
                Ipv4Addr::LOCALHOST.into(),
                Ipv6Addr::LOCALHOST.into()
            ]))
        );
        for zone in ["invalid", "local", "onion", "home.arpa", "internal"] {
            assert_eq!(
                classify(&name(&format!("{label}.{zone}")), &hosts),
                Some(Local::Refused)
            );
        }
        assert_eq!(classify(&name(&format!("{label}.arpa")), &hosts), None);
        assert_eq!(classify(&name(&format!("{label}.example")), &hosts), None);
    }
}
