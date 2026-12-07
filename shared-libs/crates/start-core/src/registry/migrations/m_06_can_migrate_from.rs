use std::path::Path;

use super::RegistryMigration;
use crate::prelude::*;

/// Renames each package version's `sourceVersion` to `canMigrateFrom`.
pub struct CanMigrateFrom;
impl RegistryMigration for CanMigrateFrom {
    fn action(&self, db: &mut Value, _: &Path) -> Result<(), Error> {
        let Some(packages) = db["index"]["package"]["packages"].as_object_mut() else {
            return Ok(());
        };
        for (_, package) in packages.iter_mut() {
            let Some(versions) = package["versions"].as_object_mut() else {
                continue;
            };
            for (_, info) in versions.iter_mut() {
                let Some(info) = info.as_object_mut() else {
                    continue;
                };
                if let Some(range) = info.remove("sourceVersion") {
                    info.insert("canMigrateFrom".into(), range);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use imbl_value::json;

    use super::*;

    #[test]
    fn renames_source_version_and_keeps_its_range() {
        let mut db = json!({ "index": { "package": { "packages": { "foo": { "versions": {
            "1.0.0:0": { "title": "Foo", "sourceVersion": ">=0.9.0:0" },
            "2.0.0:0": { "title": "Foo", "sourceVersion": null },
        } } } } } });

        CanMigrateFrom.action(&mut db, Path::new("")).unwrap();

        let expected = json!({
            "1.0.0:0": { "title": "Foo", "canMigrateFrom": ">=0.9.0:0" },
            "2.0.0:0": { "title": "Foo", "canMigrateFrom": null },
        });
        assert_eq!(
            db["index"]["package"]["packages"]["foo"]["versions"],
            expected
        );

        CanMigrateFrom.action(&mut db, Path::new("")).unwrap();
        assert_eq!(
            db["index"]["package"]["packages"]["foo"]["versions"],
            expected
        );
    }
}
