use exver::VersionRange;
use imbl_value::json;

use super::v0_3_5::V0_3_0_COMPAT;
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
        default_to(
            &mut db["public"]["serverInfo"]["network"]["importedCertificates"],
            json!({}),
        );
        default_to(&mut db["private"]["keyStore"]["imported"], json!({}));
        move_public_domain_acme(&mut db["public"]["serverInfo"]["network"]["host"]);
        if let Some(packages) = db["public"]["packageData"].as_object_mut() {
            for (_, package) in packages.iter_mut() {
                if let Some(hosts) = package["hosts"].as_object_mut() {
                    for (_, host) in hosts.iter_mut() {
                        move_public_domain_acme(host);
                    }
                }
            }
        }
        Ok(Value::Null)
    }
    fn down(self, _db: &mut Value) -> Result<(), Error> {
        Ok(())
    }
}

fn default_to(value: &mut Value, default: Value) {
    if value.is_null() {
        *value = default;
    }
}

/// Moves each public domain's ACME provider into the host's certificate
/// providers, and gives the host its wildcard fields.
fn move_public_domain_acme(host: &mut Value) {
    default_to(&mut host["wildcard"], json!(false));
    default_to(&mut host["domainConflicts"], json!({}));
    let mut providers = host["certProviders"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    if let Some(domains) = host["publicDomains"].as_object_mut() {
        for (domain, config) in domains.iter_mut() {
            let Some(config) = config.as_object_mut() else {
                continue;
            };
            if let Some(acme) = config.remove("acme") {
                if acme.is_string() {
                    providers.insert(domain.clone(), acme);
                }
            }
        }
    }
    host["certProviders"] = Value::Object(providers);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_domain_acme_moves_to_cert_providers() {
        let mut db = json!({
            "public": {
                "serverInfo": { "network": { "host": {
                    "publicDomains": { "a.example": { "gateway": "eth0", "acme": null } },
                } } },
                "packageData": { "pkg": { "hosts": { "main": {
                    "publicDomains": {
                        "b.example": { "gateway": "eth0", "acme": "https://acme-v02.api.letsencrypt.org/directory" },
                    },
                } } } },
            },
        });
        Version.up(&mut db, ()).unwrap();
        assert_eq!(
            db["public"]["serverInfo"]["network"]["host"],
            json!({
                "publicDomains": { "a.example": { "gateway": "eth0" } },
                "certProviders": {},
                "wildcard": false,
                "domainConflicts": {},
            })
        );
        assert_eq!(
            db["public"]["packageData"]["pkg"]["hosts"]["main"]["certProviders"],
            json!({ "b.example": "https://acme-v02.api.letsencrypt.org/directory" })
        );
        assert!(
            db["public"]["packageData"]["pkg"]["hosts"]["main"]["publicDomains"]["b.example"]
                .as_object()
                .unwrap()
                .get("acme")
                .is_none()
        );
    }
}
