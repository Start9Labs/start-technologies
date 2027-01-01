use exver::VersionRange;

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
    fn up(self, _db: &mut Value, _: Self::PreUpRes) -> Result<Value, Error> {
        Ok(Value::Null)
    }
    fn down(self, _db: &mut Value) -> Result<(), Error> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use imbl_value::json;

    use super::*;
    use crate::version::{Upgrade, applied_migration_revision, rollback_to_unchecked};

    #[tokio::test]
    async fn upgrades_from_release_and_maintenance_preserve_data_and_roll_back() {
        for (from, revision, todos) in [
            ("0.4.3", 4, json!({"0.4.3.1": null, "0.4.4": null})),
            ("0.4.3.1", 0, json!({"0.4.4": null})),
        ] {
            let previous = crate::version::Version::from_exver_version(from.parse().unwrap())
                .as_version_t()
                .unwrap();
            let mut db = json!({
                "private": {"retained": true},
                "public": {
                    "serverInfo": {
                        "version": from,
                        "packageVersionCompat": ">=0.3.0 <0.5.0",
                        "latestMigrationRevision": revision,
                        "postInitMigrationTodos": {},
                    },
                    "packageData": {"service": {"setting": "retained"}},
                    "sshPubkeys": {"key": {"alg": "ssh-ed25519"}},
                },
            });
            let original = db.clone();
            Upgrade::load(&previous, &Version, revision)
                .await
                .unwrap()
                .apply(&previous, &Version, &mut db)
                .unwrap();
            assert_eq!(db["public"]["serverInfo"]["version"], json!("0.4.4"));
            assert_eq!(applied_migration_revision(&mut db).unwrap(), 0);
            assert_eq!(db["public"]["serverInfo"]["postInitMigrationTodos"], todos);
            assert_eq!(db["private"], original["private"]);
            assert_eq!(
                db["public"]["packageData"],
                original["public"]["packageData"]
            );
            assert_eq!(db["public"]["sshPubkeys"], original["public"]["sshPubkeys"]);
            let migrated = db.clone();
            Upgrade::load(&Version, &Version, 0)
                .await
                .unwrap()
                .apply(&Version, &Version, &mut db)
                .unwrap();
            assert_eq!(db, migrated);
            rollback_to_unchecked(&Version, &previous, &mut db).unwrap();
            assert_eq!(db["public"]["serverInfo"]["version"], json!(from));
            assert_eq!(applied_migration_revision(&mut db).unwrap(), revision);
            assert_eq!(db["private"], original["private"]);
            assert_eq!(
                db["public"]["packageData"],
                original["public"]["packageData"]
            );
            assert_eq!(db["public"]["sshPubkeys"], original["public"]["sshPubkeys"]);
        }
    }
}
