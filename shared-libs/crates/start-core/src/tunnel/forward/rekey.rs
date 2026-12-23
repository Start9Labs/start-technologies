use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::net::{Ipv4Addr, SocketAddrV4};

use ipnet::Ipv4Net;

use super::address::ForwardAddress;
use super::lease::LeaseKey;
use crate::net::transport::Transport;
use crate::tunnel::db::{PortForward, PortForwards, SniPool};

pub(in crate::tunnel) struct ForwardRekey {
    pub forwards: PortForwards,
    pub leases: BTreeMap<LeaseKey, LeaseKey>,
}

pub(in crate::tunnel) fn plan_forward_rekey(
    old: &PortForwards,
    subnets: &[Ipv4Net],
    wan_for: impl Fn(Ipv4Addr) -> Option<Ipv4Addr>,
) -> ForwardRekey {
    let mut forwards = PortForwards::default();
    let mut dnat_leases = BTreeMap::new();
    let mut pools = Vec::new();
    for (source, entry) in &old.0 {
        let destination = |device| {
            SocketAddrV4::new(wan_for(device).unwrap_or(*source.ip()), source.port())
        };
        if let PortForward::Dnat { target, auto, .. } = entry {
            let key = ForwardAddress::new(destination(*target.ip()), source.transport.clone());
            dnat_leases.insert(key.clone(), auto.then(|| source.clone()));
            forwards.0.insert(key, entry.clone());
        } else {
            for (hostname, pool) in entry.sni_pools() {
                let mut by_wan: BTreeMap<_, SniPool> = BTreeMap::new();
                for (&device, backend) in &pool.0 {
                    by_wan
                        .entry(destination(device))
                        .or_default()
                        .0
                        .insert(device, backend.clone());
                }
                pools.extend(
                    by_wan
                        .into_iter()
                        .map(|(dest, pool)| (source.address, dest, hostname, pool)),
                );
            }
        }
    }
    let leases = dnat_leases
        .into_iter()
        .filter_map(|(to, from)| Some((LeaseKey::Dnat(from?), LeaseKey::Dnat(to))))
        .collect();
    let mut rekey = ForwardRekey { forwards, leases };
    // Incumbents keep their pool when a move would cross subnets.
    pools.sort_by_key(|(source, dest, _, _)| source != dest);
    for (source, dest, hostname, pool) in pools {
        rekey.insert_pool(source, dest, hostname, pool, subnets);
    }
    rekey
}

impl ForwardRekey {
    fn insert_pool(
        &mut self,
        source: SocketAddrV4,
        dest: SocketAddrV4,
        hostname: Option<&str>,
        incoming: SniPool,
        subnets: &[Ipv4Net],
    ) {
        let key = ForwardAddress::from(dest);
        let tcp_key = ForwardAddress::new(dest, Transport::tcp());
        if self.forwards.0.contains_key(&tcp_key)
            || self
                .forwards
                .overlapping(tcp_key, 1)
                .is_some_and(|overlap| overlap != key)
        {
            tracing::warn!(%source, %dest, ?hostname, "SNI pool move conflicts with a TCP forward");
            return;
        }
        let entry = self
            .forwards
            .0
            .entry(key)
            .or_insert_with(|| PortForward::Sni {
                routes: BTreeMap::new(),
                fallback: SniPool::default(),
            });
        let PortForward::Sni { routes, fallback } = entry else {
            tracing::warn!(%source, %dest, ?hostname, "SNI pool move conflicts with a plain forward");
            return;
        };
        let held = match hostname {
            Some(hostname) => routes.entry(hostname.to_owned()).or_default(),
            None => fallback,
        };
        if !held.admits_rekey(&incoming, subnets) {
            tracing::warn!(%source, %dest, ?hostname, "SNI pool dropped on WAN move: subnet conflict");
            return;
        }
        for (device, backend) in incoming.0 {
            if let Entry::Vacant(slot) = held.0.entry(device) {
                if backend.auto {
                    self.leases.insert(
                        LeaseKey::sni(source, hostname, device),
                        LeaseKey::sni(dest, hostname, device),
                    );
                }
                slot.insert(backend);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::tunnel::forward::lease;

    #[test]
    fn wan_rekey_preserves_admitted_members_and_their_lease_deadlines() {
        let original: SocketAddrV4 = "192.0.2.1:443".parse().unwrap();
        let dest: SocketAddrV4 = "192.0.2.2:443".parse().unwrap();
        let incumbent: SocketAddrV4 = "10.59.0.2:443".parse().unwrap();
        let replica: SocketAddrV4 = "10.59.0.3:8443".parse().unwrap();
        let other_subnet: SocketAddrV4 = "10.60.0.2:443".parse().unwrap();
        let peer_pool = |target| SniPool::single(target, None, true, true);
        let entry = |target, solo: &str| PortForward::Sni {
            routes: BTreeMap::from([
                ("shared.example.com".into(), peer_pool(target)),
                (solo.into(), peer_pool(target)),
            ]),
            fallback: peer_pool(target),
        };
        let mut competing = entry(other_subnet, "other.example.com");
        if let PortForward::Sni { routes, .. } = &mut competing {
            routes.insert("replica.example.com".into(), peer_pool(replica));
        }
        let old = PortForwards(BTreeMap::from([
            (original.into(), competing),
            (dest.into(), entry(incumbent, "replica.example.com")),
        ]));
        let subnets = [
            "10.59.0.1/24".parse().unwrap(),
            "10.60.0.1/24".parse().unwrap(),
        ];
        let plan = plan_forward_rekey(&old, &subnets, |_| Some(*dest.ip()));
        let PortForward::Sni { routes, fallback } = &plan.forwards.0[&ForwardAddress::from(dest)]
        else {
            panic!("missing SNI pools");
        };
        assert_eq!(
            routes["shared.example.com"].targets().collect::<Vec<_>>(),
            [incumbent],
        );
        assert_eq!(fallback.targets().collect::<Vec<_>>(), [incumbent]);
        assert_eq!(
            routes["replica.example.com"].targets().collect::<Vec<_>>(),
            [incumbent, replica],
        );
        assert_eq!(
            routes["other.example.com"].targets().collect::<Vec<_>>(),
            [other_subnet],
        );
        let expiry = Instant::now() + Duration::from_secs(120);
        let dropped = LeaseKey::sni(original, None, *other_subnet.ip());
        let carries = |source| LeaseKey::sni(source, Some("other.example.com"), *other_subnet.ip());
        let mut leases = BTreeMap::from([(carries(original), expiry), (dropped, expiry)]);
        lease::rekey_v4(&mut leases, plan.leases);
        assert_eq!(leases, BTreeMap::from([(carries(dest), expiry)]));
    }

    #[test]
    fn moving_an_entire_pool_preserves_the_operators_cross_subnet_membership() {
        let original: SocketAddrV4 = "192.0.2.1:443".parse().unwrap();
        let dest: SocketAddrV4 = "192.0.2.2:443".parse().unwrap();
        let mut pool = SniPool::single("10.59.0.2:443".parse().unwrap(), None, true, true);
        pool.0
            .extend(SniPool::single("10.60.0.2:443".parse().unwrap(), None, true, false).0);
        let old = PortForwards(BTreeMap::from([(
            original.into(),
            PortForward::Sni {
                routes: BTreeMap::new(),
                fallback: pool.clone(),
            },
        )]));
        let subnets = [
            "10.59.0.1/24".parse().unwrap(),
            "10.60.0.1/24".parse().unwrap(),
        ];
        let plan = plan_forward_rekey(&old, &subnets, |_| Some(*dest.ip()));
        assert!(matches!(
            &plan.forwards.0[&ForwardAddress::from(dest)],
            PortForward::Sni { fallback, .. } if *fallback == pool
        ));
    }
}
