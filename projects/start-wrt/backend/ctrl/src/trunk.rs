//! Trunk ports. A trunk carries every profile's VLAN tagged and no profile
//! untagged, for a managed switch behind it to hand each of its own ports to one
//! profile. Which profile a device lands in is then the switch's decision, so
//! anything that can send tagged frames on the trunk can select any profile,
//! Admin included.
//!
//! Delegation is independent of a port's inherited tagged VLANs.

use std::collections::BTreeSet;

use uciedit::openwrt::{NetworkBridgeVlan, NetworkVlanPort, NetworkVlanPortTagging};
use uciedit::{Config, Configs, TypedSection};

use crate::prelude::*;

const DELEGATION_SECTION: &str = "ethernet_trunks";

#[derive(TypedSection)]
#[uci(ty = "ethernet_trunks")]
struct TrunkDelegation {
    bridge: String,
    ports: Vec<String>,
}

fn recorded(startwrt: &Config<'_>, bridge: &str) -> Result<Option<BTreeSet<String>>, Error> {
    let Some(section) = startwrt.sections.iter().find(|section| {
        section.name().as_deref() == Some(DELEGATION_SECTION) && section.ty() == TrunkDelegation::TY
    }) else {
        return Ok(None);
    };
    let delegation: TrunkDelegation = section.get()?;
    Ok((delegation.bridge == bridge).then(|| delegation.ports.into_iter().collect()))
}

pub(crate) fn store(
    startwrt: &mut Config<'_>,
    bridge: &str,
    ports: BTreeSet<String>,
) -> Result<(), Error> {
    crate::profiles::upsert_named(
        startwrt,
        DELEGATION_SECTION,
        &TrunkDelegation {
            bridge: bridge.into(),
            ports: ports.into_iter().collect(),
        },
    )
}

pub(crate) fn initialize_without_delegation(
    startwrt: &mut Config<'_>,
    bridge: &str,
) -> Result<(), Error> {
    if recorded(startwrt, bridge)?.is_none() {
        store(startwrt, bridge, BTreeSet::new())?;
    }
    Ok(())
}

/// Delegated ports. Profiles predating the delegation record infer it from memberships.
pub fn trunk_ports(
    cfgs: &Configs,
    bridge: &str,
    profile_vlans: &BTreeSet<u16>,
) -> Result<BTreeSet<String>, Error> {
    if let Some(ports) = recorded(&cfgs["startwrt"], bridge)? {
        return Ok(ports);
    }
    let mut tagged = BTreeSet::new();
    let mut untagged = BTreeSet::new();
    for section in &cfgs["network"].sections {
        let Some(vlan) = section.get_typed::<NetworkBridgeVlan>()? else {
            continue;
        };
        if vlan.device != bridge || !profile_vlans.contains(&vlan.vlan) {
            continue;
        }
        for port in vlan.ports {
            match port.tagging {
                Some(NetworkVlanPortTagging::TAGGED) => tagged.insert(port.port),
                _ => untagged.insert(port.port),
            };
        }
    }
    Ok(tagged.difference(&untagged).cloned().collect())
}

/// Selected ports relinquish any native membership in this VLAN.
pub(crate) fn tag_ports(
    network: &mut Config<'_>,
    bridge: &str,
    tag: u16,
    ports: &BTreeSet<String>,
) -> Result<bool, Error> {
    if ports.is_empty() {
        return Ok(false);
    }
    for section in &mut network.sections {
        let Some(mut vlan) = section.get_typed::<NetworkBridgeVlan>()? else {
            continue;
        };
        if vlan.device != bridge || vlan.vlan != tag {
            continue;
        }
        let mut changed = false;
        for port in ports {
            match vlan.ports.iter_mut().find(|member| member.port == *port) {
                Some(member) => {
                    changed |= member.tagging != Some(NetworkVlanPortTagging::TAGGED);
                    member.tagging = Some(NetworkVlanPortTagging::TAGGED);
                }
                None => {
                    vlan.ports.push(member(port, true));
                    changed = true;
                }
            }
        }
        if changed {
            section.set(&vlan)?;
        }
        return Ok(changed);
    }
    network.append(
        &NetworkBridgeVlan {
            device: bridge.into(),
            vlan: tag,
            ports: ports.iter().map(|port| member(port, true)).collect(),
        },
        None,
    )?;
    Ok(true)
}

/// A port's membership in one profile's VLAN.
pub fn member(port: &str, tagged: bool) -> NetworkVlanPort {
    NetworkVlanPort {
        port: port.to_string(),
        tagging: Some(if tagged {
            NetworkVlanPortTagging::TAGGED
        } else {
            NetworkVlanPortTagging::PRIMARY
        }),
    }
}

#[cfg(test)]
mod tests {
    use uciedit::{parse_all, Arena};

    use super::*;

    #[tokio::test]
    async fn only_all_tagged_ports_are_trunks() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("network"),
            "\
config device
\toption name 'br-lan'
\toption type 'bridge'
\tlist ports 'eth0'
\tlist ports 'eth1'
\tlist ports 'eth2'
\tlist ports 'eth3'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '1'
\tlist ports 'eth0:t'
\tlist ports 'eth1:u*'
\tlist ports 'eth3'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '3'
\tlist ports 'eth0:t'
\tlist ports 'eth1:t'
\tlist ports 'eth2:u*'

config bridge-vlan
\toption device 'br-lan'
\toption vlan '4000'
\tlist ports 'eth0:u*'
\tlist ports 'eth3:t'

config bridge-vlan
\toption device 'br-other'
\toption vlan '7'
\tlist ports 'eth2:t'
",
        )
        .unwrap();
        let arena = Arena::new();
        let mut cfgs = parse_all(dir.path(), &arena, &["network", "startwrt"])
            .await
            .unwrap();
        let profiles = BTreeSet::from([1, 3]);

        // VLAN 4000 belongs to no profile: eth0's untagged membership there
        // leaves it a trunk, and eth3's tagged one does not make it one.
        let trunks = trunk_ports(&cfgs, "br-lan", &profiles).unwrap();
        assert_eq!(trunks, BTreeSet::from(["eth0".to_string()]));
        assert!(trunk_ports(&cfgs, "br-other", &BTreeSet::from([7]))
            .unwrap()
            .contains("eth2"));
        assert!(trunk_ports(&cfgs, "br-other", &profiles)
            .unwrap()
            .is_empty());

        initialize_without_delegation(&mut cfgs["startwrt"], "br-lan").unwrap();
        assert!(trunk_ports(&cfgs, "br-lan", &profiles).unwrap().is_empty());
    }

    #[test]
    fn member_tagging() {
        assert_eq!(member("eth0", true).to_string(), "eth0:t");
        assert_eq!(member("eth0", false).to_string(), "eth0:u*");
    }
}
