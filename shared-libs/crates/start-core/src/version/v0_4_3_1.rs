use exver::VersionRange;

use super::v0_3_5::V0_3_0_COMPAT;
use super::{VersionT, v0_4_3};
use crate::prelude::*;

lazy_static::lazy_static! {
    static ref V0_4_3_1: exver::Version = exver::Version::new([0, 4, 3, 1], []);
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Version;

impl VersionT for Version {
    type Previous = v0_4_3::Version;
    type PreUpRes = ();

    async fn pre_up(self) -> Result<Self::PreUpRes, Error> {
        Ok(())
    }
    fn semver(self) -> exver::Version {
        V0_4_3_1.clone()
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

    #[tokio::test]
    async fn a_0_4_3_server_records_the_revision_update_once() {
        let from = super::super::Version::from_exver_version(v0_4_3::Version.semver())
            .as_version_t()
            .unwrap();
        let to = super::super::Version::from_exver_version(Version.semver())
            .as_version_t()
            .unwrap();
        let mut db = json!({"public": {
            "serverInfo": {
                "version": "0.4.3",
                "packageVersionCompat": ">=0.3.0 <0.5.0",
                "postInitMigrationTodos": {},
                "latestMigrationRevision": 4,
            },
            "packageData": {"service": {"retained": true}},
        }});
        let packages = db["public"]["packageData"].clone();
        super::super::Upgrade::load(&from, &to, 4)
            .await
            .unwrap()
            .apply(&from, &to, &mut db)
            .unwrap();
        assert_eq!(db["public"]["serverInfo"]["version"], json!("0.4.3.1"));
        assert_eq!(
            db["public"]["serverInfo"]["postInitMigrationTodos"],
            json!({"0.4.3.1": null})
        );
        assert_eq!(
            db["public"]["serverInfo"]["latestMigrationRevision"],
            json!(0)
        );
        assert_eq!(db["public"]["packageData"], packages);
        let migrated = db.clone();
        super::super::Upgrade::load(&to, &to, 0)
            .await
            .unwrap()
            .apply(&to, &to, &mut db)
            .unwrap();
        assert_eq!(db, migrated);
        super::super::rollback_to_unchecked(&to, &from, &mut db).unwrap();
        assert_eq!(db["public"]["serverInfo"]["version"], json!("0.4.3"));
        assert_eq!(db["public"]["packageData"], packages);
    }
}
