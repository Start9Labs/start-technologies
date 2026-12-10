use exver::VersionRange;

use super::v0_3_5::V0_3_0_COMPAT;
use super::{VersionT, v0_4_3};
use crate::prelude::*;

lazy_static::lazy_static! {
    static ref V0_4_3_1: exver::Version = exver::Version::new([0, 4, 3, 1], []);
}

/// Seeds task positions without requeuing completed 0.4.3 work.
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
    fn migration_revision(self) -> usize {
        1
    }
    fn up(self, db: &mut Value, _: Self::PreUpRes) -> Result<Value, Error> {
        index_existing_tasks(db)?;
        Ok(Value::Null)
    }
    fn down(self, _db: &mut Value) -> Result<(), Error> {
        Ok(())
    }
}

/// Seeds missing positions before services can append tasks.
fn index_existing_tasks(db: &mut Value) -> Result<(), Error> {
    let Some(packages) = db
        .get_mut("public")
        .and_then(|public| public.get_mut("packageData"))
        .and_then(Value::as_object_mut)
    else {
        return Ok(());
    };
    for (_, package) in packages.iter_mut() {
        if let Some(tasks) = package.get_mut("tasks").and_then(Value::as_object_mut) {
            populate_indices(tasks.iter_mut().map(|(_, task)| task))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use imbl_value::{json, ord_json};
    use patch_db::json_ptr::ROOT;

    use super::*;
    use crate::db::model::Database;
    use crate::version::Current;

    #[tokio::test]
    async fn revision_zero_seeds_existing_tasks_once_before_new_tasks() {
        assert_tasks_seeded("0.4.3.1", 0).await;
    }

    #[tokio::test]
    async fn released_database_seeds_tasks_without_requeueing_previous_migration() {
        assert_tasks_seeded("0.4.3", 4).await;
    }

    async fn assert_tasks_seeded(source: &str, revision: usize) {
        let from = from_value::<super::super::Version>(json!(source))
            .unwrap()
            .as_version_t()
            .unwrap();
        let version = super::super::Version::from_exver_version(Version.semver())
            .as_version_t()
            .unwrap();
        let mut db = Value::from(OrdValue::from(json!({ "public": {
            "serverInfo": {
                "version": source,
                "packageVersionCompat": ">=0.3.0 <0.5.0",
                "postInitMigrationTodos": {},
                "latestMigrationRevision": revision,
            },
            "packageData": { "service": { "tasks": {
                "z": { "active": true, "task": { "reason": "Later ID" } },
                "a": { "active": false, "task": { "reason": "Earlier ID" } },
                "kept": { "index": 7, "active": true, "task": { "reason": "Assigned" } },
            } } },
        } })));
        let upgrade = super::super::Upgrade::load(&from, &version, revision)
            .await
            .unwrap();
        upgrade.apply(&from, &version, &mut db).unwrap();
        let tasks = &mut db["public"]["packageData"]["service"]["tasks"];
        assert_eq!(tasks["a"]["index"], json!(8));
        assert_eq!(tasks["z"]["index"], json!(9));
        assert_eq!(tasks["kept"]["index"], json!(7));
        assert_eq!(tasks["a"]["active"], json!(false));
        assert_eq!(tasks["z"]["task"], json!({ "reason": "Later ID" }));
        let next = next_index(
            tasks
                .as_object()
                .unwrap()
                .values()
                .map(|task| from_value::<Option<u32>>(task["index"].clone()).unwrap()),
        );
        assert_eq!(next, 10);
        tasks
            .as_object_mut()
            .unwrap()
            .insert("new".into(), json!({ "index": next }));
        assert_eq!(
            super::super::applied_migration_revision(&mut db).unwrap(),
            1
        );
        assert_eq!(
            db["public"]["serverInfo"]["postInitMigrationTodos"],
            json!({ "0.4.3.1": null })
        );
        db["public"]["serverInfo"]["postInitMigrationTodos"] = json!({});
        let completed = db.clone();
        let upgrade = super::super::Upgrade::load(&version, &version, 1)
            .await
            .unwrap();
        upgrade.apply(&version, &version, &mut db).unwrap();
        assert_eq!(db, completed);
        Version.up(&mut db, ()).unwrap();
        assert_eq!(db, completed);
    }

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
        expected["public"]["serverInfo"]["latestMigrationRevision"] = ord_json!(1);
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
