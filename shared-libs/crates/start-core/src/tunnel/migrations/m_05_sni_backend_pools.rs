use imbl_value::{InOMap, InternedString};

use super::TunnelMigration;
use crate::net::port_map::pcp::hostname::canonical_hostname;
use crate::prelude::*;

/// Converts each SNI route and fallback from one `{target, …}` object into a
/// pool keyed by device IP. Must run before any migration that decodes
/// `PortForward`.
pub struct SniBackendPools;

impl TunnelMigration for SniBackendPools {
    fn action(&self, db: &mut Value) -> Result<(), Error> {
        let Some(forwards) = db["portForwards"].as_object_mut() else {
            return Ok(());
        };
        for (_, forward) in forwards.iter_mut() {
            let Some(forward) = forward.as_object_mut() else {
                continue;
            };
            if forward.get("kind").and_then(|kind| kind.as_str()) != Some("sni") {
                continue;
            }
            if let Some(routes) = forward
                .get_mut("routes")
                .and_then(|routes| routes.as_object_mut())
            {
                *routes = migrate_routes(routes)?;
            }
            let fallback = forward.get("fallback").cloned().unwrap_or(Value::Null);
            forward.insert(InternedString::intern("fallback"), pool(&fallback)?);
        }
        Ok(())
    }
}

fn migrate_routes(
    routes: &InOMap<InternedString, Value>,
) -> Result<InOMap<InternedString, Value>, Error> {
    let mut ordered: Vec<_> = routes.iter().collect();
    ordered.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    let mut canonical = InOMap::new();
    for (name, legacy) in ordered {
        let key = InternedString::intern(canonical_hostname(name));
        let candidate = pool(legacy)?;
        if let Some(held) = canonical.get(&key) {
            tracing::warn!(hostname = %key, "collapsing equivalent SNI route names");
            if !replaces_alias(held, &candidate) {
                continue;
            }
        }
        canonical.insert(key, candidate);
    }
    Ok(canonical)
}

/// Case aliases retain the route the singleton demux would restore.
fn replaces_alias(held: &Value, candidate: &Value) -> bool {
    let Some((device, candidate)) = candidate.as_object().and_then(|pool| pool.iter().next())
    else {
        return false;
    };
    if !candidate["enabled"].as_bool().unwrap_or(true) {
        return false;
    }
    held.as_object()
        .and_then(|pool| pool.iter().next())
        .is_none_or(|(owner, held)| owner == device || !held["enabled"].as_bool().unwrap_or(true))
}

fn pool(legacy: &Value) -> Result<Value, Error> {
    let Some(route) = legacy.as_object() else {
        return Ok(Value::Object(Default::default()));
    };
    let Some(target) = route.get("target") else {
        return Ok(legacy.clone());
    };
    let target: std::net::SocketAddrV4 = imbl_value::from_value(target.clone())?;
    let mut backend = route.clone();
    backend.remove("target");
    backend.insert(InternedString::intern("port"), target.port().into());
    let mut pool = InOMap::new();
    pool.insert(
        InternedString::from_display(target.ip()),
        Value::Object(backend),
    );
    Ok(Value::Object(pool))
}

#[cfg(test)]
mod tests {
    use imbl_value::json;

    use super::*;
    use crate::tunnel::db::PortForwards;

    #[test]
    fn single_backend_routes_and_fallbacks_become_pools_once() {
        let mut db = json!({
            "portForwards": {
                "192.0.2.1:443": {
                    "kind": "sni",
                    "routes": {
                        "A.Example.com": {"target": "10.59.0.2:8443", "label": "web", "enabled": false, "auto": true},
                        "B.Example.com": {"target": "10.60.0.2:443", "label": "active", "enabled": true, "auto": false},
                        "b.example.com": {"target": "10.59.0.2:443", "label": "disabled", "enabled": false, "auto": true}
                    },
                    "fallback": {"target": "10.59.0.3:443", "label": null, "enabled": true, "auto": false}
                },
                "192.0.2.1:8443": {"kind": "sni", "routes": {}, "fallback": null},
                "192.0.2.1:9443": {"kind": "sni", "routes": {}},
                "192.0.2.1:80": {"kind": "dnat", "target": "10.59.0.2:80", "label": null, "enabled": true, "count": 1, "auto": false}
            }
        });
        let dnat = db["portForwards"]["192.0.2.1:80"].clone();
        SniBackendPools.action(&mut db).unwrap();
        assert_eq!(
            db["portForwards"]["192.0.2.1:443"],
            json!({
                "kind": "sni",
                "routes": {
                    "a.example.com": {"10.59.0.2": {"port": 8443, "label": "web", "enabled": false, "auto": true}},
                    "b.example.com": {"10.60.0.2": {"port": 443, "label": "active", "enabled": true, "auto": false}}
                },
                "fallback": {"10.59.0.3": {"port": 443, "label": null, "enabled": true, "auto": false}}
            })
        );
        assert_eq!(db["portForwards"]["192.0.2.1:8443"]["fallback"], json!({}));
        assert_eq!(db["portForwards"]["192.0.2.1:9443"]["fallback"], json!({}));
        assert_eq!(db["portForwards"]["192.0.2.1:80"], dnat);
        let _: PortForwards = imbl_value::from_value(db["portForwards"].clone()).unwrap();
        let once = db.clone();
        SniBackendPools.action(&mut db).unwrap();
        assert_eq!(db, once);
    }
}
