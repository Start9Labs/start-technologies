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
    use imbl_value::ord_json;
    use patch_db::json_ptr::ROOT;

    use super::*;
    use crate::db::model::Database;
    use crate::version::Current;

    #[tokio::test]
    async fn released_database_advances_once_and_reopens() {
        let current = Current::default();
        let account =
            crate::account::AccountInfo::new("password", std::time::SystemTime::now(), None)
                .unwrap();
        let mut fixture =
            to_ord_value(&Database::init(&account, false, None, None).unwrap()).unwrap();
        fixture["public"]["serverInfo"]["version"] = ord_json!("0.4.3");
        fixture["public"]["serverInfo"]["latestMigrationRevision"] = ord_json!(4);
        fixture["public"]["serverInfo"]["postInitMigrationTodos"] = ord_json!({});
        fixture["public"]["ui"] = ord_json!({ "snakeHighScore": 42 });
        let mut expected = fixture.clone();
        expected["public"]["serverInfo"]["version"] = ord_json!("0.4.3.1");
        expected["public"]["serverInfo"]["latestMigrationRevision"] = ord_json!(0);
        expected["public"]["serverInfo"]["postInitMigrationTodos"] = ord_json!({ "0.4.3.1": null });

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("database.cbor");
        let db = PatchDb::open(&path).await.unwrap();
        db.put(&ROOT, &fixture).await.unwrap();
        current.pre_init(&db).await.unwrap();
        let migrated = db.dump(&ROOT).await;
        assert_eq!(migrated.value, expected);
        current.pre_init(&db).await.unwrap();
        let repeated = db.dump(&ROOT).await;
        assert_eq!(repeated.value, expected);
        assert_eq!(repeated.id, migrated.id);
        db.close().await;

        let reopened = PatchDb::open(&path).await.unwrap();
        current.pre_init(&reopened).await.unwrap();
        let persisted = reopened.dump(&ROOT).await;
        assert_eq!(persisted.value, expected);
        assert_eq!(persisted.id, migrated.id);
        reopened.close().await;
    }
}
