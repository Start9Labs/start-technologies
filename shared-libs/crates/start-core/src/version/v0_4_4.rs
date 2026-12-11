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
    fn up(self, db: &mut Value, _: Self::PreUpRes) -> Result<Value, Error> {
        let info = server_info(db)?;
        let seeding = info.remove("registrySeeding").map(from_value).transpose()?;
        let preferences: crate::registry::bittorrent::TorrentPreferences =
            match info.get("bittorrent") {
                Some(preferences) => from_value(preferences.clone())?,
                None => crate::registry::bittorrent::TorrentPreferences::default()
                    .update(seeding, seeding),
            };
        info.insert("bittorrent".into(), to_value(&preferences)?);
        Ok(Value::Null)
    }
    fn down(self, db: &mut Value) -> Result<(), Error> {
        let info = server_info(db)?;
        info.remove("bittorrent");
        info.remove("registrySeeding");
        Ok(())
    }
}

fn server_info(
    db: &mut Value,
) -> Result<&mut imbl_value::InOMap<imbl_value::InternedString, Value>, Error> {
    db.get_mut("public")
        .and_then(|public| public.get_mut("serverInfo"))
        .and_then(Value::as_object_mut)
        .or_not_found("serverInfo")
}

#[cfg(test)]
mod tests {
    use imbl_value::json;
    use patch_db::json_ptr::ROOT;

    use super::*;
    use crate::version::DynVersionT;

    #[test]
    fn migration_preserves_previous_sharing_intent() {
        for enabled in [false, true] {
            let mut db = json!({"public": {"serverInfo": {"registrySeeding": enabled}}});
            Version.up(&mut db, ()).unwrap();
            assert_eq!(
                db["public"]["serverInfo"]["bittorrent"],
                json!({"downloads": enabled, "seeding": enabled})
            );
            assert!(db["public"]["serverInfo"].get("registrySeeding").is_none());
        }
    }

    #[test]
    fn rerunning_migration_preserves_current_preferences() {
        for preferences in [
            json!({"downloads": false, "seeding": false}),
            json!({"downloads": true, "seeding": false}),
            json!({"downloads": true, "seeding": true}),
        ] {
            let mut db = json!({"public": {"serverInfo": {"bittorrent": preferences}}});
            let original = db.clone();
            Version.up(&mut db, ()).unwrap();
            assert_eq!(db, original);
        }
    }

    #[test]
    fn obsolete_incoming_switch_is_not_retained_as_an_ingress_opt_in() {
        let mut db = json!({"public": {"serverInfo": {
            "bittorrent": {"downloads": true, "seeding": true, "incoming": true}
        }}});
        Version.up(&mut db, ()).unwrap();
        assert_eq!(
            db["public"]["serverInfo"]["bittorrent"],
            json!({"downloads": true, "seeding": true})
        );
    }

    #[test]
    fn downloads_start_disabled_and_downgrade_removes_the_preferences() {
        let mut db = json!({"public": {"serverInfo": {"hostname": "server"}}});
        let original = db.clone();
        Version.up(&mut db, ()).unwrap();
        assert_eq!(
            db["public"]["serverInfo"]["bittorrent"],
            json!({"downloads": false, "seeding": false})
        );
        Version.down(&mut db).unwrap();
        assert_eq!(db, original);
    }

    #[tokio::test]
    async fn released_servers_initialize_sharing_without_changing_native_state() {
        use crate::db::model::Database;

        let account =
            crate::account::AccountInfo::new("password", std::time::SystemTime::now(), None)
                .unwrap();
        for from in ["0.4.3", "0.4.3.1"] {
            for (preferences, legacy) in [
                (None, None),
                (None, Some(true)),
                (Some(json!({"downloads": true, "seeding": false})), None),
            ] {
                let mut fixture =
                    to_value(&Database::init(&account, false, None, None).unwrap()).unwrap();
                fixture["public"]["serverInfo"]["version"] = json!(from);
                let previous = super::super::Version::from_exver_version(from.parse().unwrap())
                    .as_version_t()
                    .unwrap();
                fixture["public"]["serverInfo"]["latestMigrationRevision"] =
                    json!(previous.migration_revision());
                let info = fixture["public"]["serverInfo"].as_object_mut().unwrap();
                info.remove("bittorrent");
                if let Some(preferences) = &preferences {
                    info.insert("bittorrent".into(), preferences.clone());
                }
                if let Some(legacy) = legacy {
                    info.insert("registrySeeding".into(), json!(legacy));
                }
                let db = PatchDb::in_memory();
                db.put(&ROOT, &fixture).await.unwrap();
                Version.pre_init(&db).await.unwrap();
                let migrated = db.dump(&ROOT).await.value;
                assert_eq!(migrated["public"]["serverInfo"]["version"], json!("0.4.4"));
                assert_eq!(
                    migrated["public"]["serverInfo"]["bittorrent"],
                    preferences.unwrap_or_else(|| {
                        let enabled = legacy.unwrap_or(false);
                        json!({"downloads": enabled, "seeding": enabled})
                    })
                );
                assert_eq!(migrated["private"], fixture["private"]);
                for field in ["packageData", "sharedVolumes", "sshPubkeys"] {
                    assert_eq!(migrated["public"][field], fixture["public"][field]);
                }
                Version.pre_init(&db).await.unwrap();
                assert_eq!(db.dump(&ROOT).await.value, migrated);
            }
        }
    }
}
