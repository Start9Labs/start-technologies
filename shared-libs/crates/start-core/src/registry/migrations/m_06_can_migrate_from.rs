use std::path::Path;

use patch_db::ModelExt;

use super::RegistryMigration;
use crate::prelude::*;
use crate::registry::package::index::PackageIndex;

/// Renames each package version's `sourceVersion` to `canMigrateFrom`.
pub struct CanMigrateFrom;
impl RegistryMigration for CanMigrateFrom {
    fn action(&self, db: &mut Value, _: &Path) -> Result<(), Error> {
        let index = &mut db["index"]["package"];
        if !index["packages"].is_object() {
            return Ok(());
        }
        let mut model = Model::<PackageIndex>::from(OrdValue::from(std::mem::take(index)));
        let result = model.adopt_legacy_migration_sources(None);
        *index = Value::from(model.into_value());
        result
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
