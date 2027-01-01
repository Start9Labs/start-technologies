use exver::VersionRange;
use imbl_value::{InOMap, json};

use super::v0_3_5::V0_3_0_COMPAT;
use super::v0_4_0_2::for_each_host;
use super::{VersionT, v0_4_3_1};
use crate::prelude::*;

lazy_static::lazy_static! {
    static ref V0_4_4: exver::Version = exver::Version::new([0, 4, 4], []);
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Version;

impl VersionT for Version {
    type Previous = v0_4_3_1::Version;
    type PreUpRes = ();

    async fn pre_up(self) -> Result<Self::PreUpRes, Error> {
        Ok(())
    }
    fn semver(self) -> exver::Version {
        V0_4_4.clone()
    }
    fn compat(self) -> &'static VersionRange {
        &V0_3_0_COMPAT
    }
    fn up(self, db: &mut Value, _: Self::PreUpRes) -> Result<Value, Error> {
        for_each_host(db, name_bindings_by_port);
        Ok(Value::Null)
    }
    fn down(self, db: &mut Value) -> Result<(), Error> {
        let mut released = Vec::new();
        for_each_host(db, |host| released.extend(key_bindings_by_port(host)));
        if let Some(available_ports) = db
            .get_mut("private")
            .and_then(|private| private.get_mut("availablePorts"))
            .and_then(Value::as_object_mut)
        {
            for port in released {
                available_ports.remove(&*port.to_string());
            }
        }
        Ok(())
    }
}

fn for_each_address_info(
    binding: &mut Value,
    mut visit: impl FnMut(&mut InOMap<InternedString, Value>),
) {
    let Some(interfaces) = binding.get_mut("interfaces").and_then(Value::as_object_mut) else {
        return;
    };
    for (_, interface) in interfaces.iter_mut() {
        if let Some(address_info) = interface
            .get_mut("addressInfo")
            .and_then(Value::as_object_mut)
        {
            visit(address_info);
        }
    }
}

fn name_bindings_by_port(host: &mut Value) {
    let Some(bindings) = host.get_mut("bindings").and_then(Value::as_object_mut) else {
        return;
    };
    for (id, binding) in bindings.iter_mut() {
        for_each_address_info(binding, |address_info| {
            address_info.remove("internalPort");
            address_info.insert("bindId".into(), json!(&**id));
        });
        if let (Some(binding), Ok(port)) = (binding.as_object_mut(), id.parse::<u16>()) {
            if !binding.contains_key("internalPort") {
                binding.insert("internalPort".into(), json!(port));
            }
        }
    }
}

/// Earlier versions forward to the port a binding is keyed by, which leaves one binding per port.
/// Returns the external ports of the bindings dropped for it.
fn key_bindings_by_port(host: &mut Value) -> Vec<u64> {
    let mut released = Vec::new();
    let Some(bindings) = host.get_mut("bindings").and_then(Value::as_object_mut) else {
        return released;
    };
    let mut entries: Vec<_> = std::mem::take(bindings).into_iter().collect();
    entries.sort_by_key(|(_, binding)| !binding["enabled"].as_bool().unwrap_or(false));
    for (id, mut binding) in entries {
        let port = binding
            .as_object_mut()
            .and_then(|binding| binding.remove("internalPort"))
            .and_then(|port| port.as_u64());
        let key = port.map_or(id, |port| InternedString::from_display(&port));
        if bindings.contains_key(&key) {
            released.extend(
                ["assignedPort", "assignedSslPort"]
                    .into_iter()
                    .filter_map(|kind| binding["net"][kind].as_u64()),
            );
            continue;
        }
        if let Some(port) = port {
            for_each_address_info(&mut binding, |address_info| {
                address_info.remove("bindId");
                address_info.insert("internalPort".into(), json!(port));
            });
        }
        bindings.insert(key, binding);
    }
    released
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database(bindings: Value, available_ports: Value) -> Value {
        json!({
            "public": {
                "serverInfo": { "network": { "host": { "bindings": bindings.clone() } } },
                "packageData": { "bitcoind": { "hosts": { "peer": { "bindings": bindings } } } },
            },
            "private": { "availablePorts": available_ports },
        })
    }

    fn hosts(db: &Value) -> [&Value; 2] {
        [
            &db["public"]["serverInfo"]["network"]["host"]["bindings"],
            &db["public"]["packageData"]["bitcoind"]["hosts"]["peer"]["bindings"],
        ]
    }

    #[test]
    fn existing_bindings_are_named_by_their_port_and_round_trip() {
        let original = database(
            json!({ "8333": {
                "enabled": true,
                "net": { "assignedPort": 49152, "assignedSslPort": null },
                "interfaces": { "peer": { "addressInfo": { "hostId": "peer", "internalPort": 8333 } } },
            } }),
            json!({ "49152": false }),
        );
        let mut db = original.clone();
        Version.up(&mut db, ()).unwrap();
        for bindings in hosts(&db) {
            let binding = &bindings["8333"];
            assert_eq!(binding["internalPort"], json!(8333));
            assert_eq!(binding["net"]["assignedPort"], json!(49152));
            assert_eq!(
                binding["interfaces"]["peer"]["addressInfo"],
                json!({ "hostId": "peer", "bindId": "8333" })
            );
        }
        let migrated = db.clone();
        Version.up(&mut db, ()).unwrap();
        assert_eq!(db, migrated);
        Version.down(&mut db).unwrap();
        assert_eq!(db, original);
    }

    #[test]
    fn downgrading_keys_named_bindings_by_port_and_keeps_the_enabled_one() {
        let binding = |enabled: bool, external: u16| {
            json!({
                "enabled": enabled,
                "internalPort": 49152,
                "net": { "assignedPort": external, "assignedSslPort": null },
                "interfaces": { "peer": { "addressInfo": { "bindId": "peer" } } },
            })
        };
        let mut db = database(
            json!({ "49152": binding(false, 50000), "peer": binding(true, 49152) }),
            json!({ "49152": false, "50000": false }),
        );
        Version.down(&mut db).unwrap();
        for bindings in hosts(&db) {
            assert_eq!(bindings.as_object().unwrap().len(), 1);
            assert_eq!(bindings["49152"]["enabled"], json!(true));
            assert_eq!(bindings["49152"]["net"]["assignedPort"], json!(49152));
            assert_eq!(
                bindings["49152"]["interfaces"]["peer"]["addressInfo"],
                json!({ "internalPort": 49152 })
            );
        }
        assert_eq!(db["private"]["availablePorts"], json!({ "49152": false }));
    }
}
