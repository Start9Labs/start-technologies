use std::path::Path;

use patch_db::ModelExt;

use crate::prelude::*;
use crate::registry::RegistryDatabase;

mod m_00_package_signer_scope;
mod m_01_registry_asset_array;
mod m_02_ed25519ph_signature_label;
mod m_03_commitment_type_tags;
mod m_04_icon_store;
mod m_05_s9pk_access;
mod m_06_can_migrate_from;
mod m_06_category_order;

pub trait RegistryMigration {
    fn name(&self) -> &'static str {
        let val = std::any::type_name_of_val(self);
        val.rsplit_once("::").map_or(val, |v| v.1)
    }
    fn action(&self, db: &mut Value, datadir: &Path) -> Result<(), Error>;
}

pub const MIGRATIONS: &[&dyn RegistryMigration] = &[
    &m_00_package_signer_scope::PackageSignerScopeMigration,
    &m_01_registry_asset_array::RegistryAssetArray,
    &m_02_ed25519ph_signature_label::Ed25519phSignatureLabel,
    &m_03_commitment_type_tags::CommitmentTypeTags,
    &m_04_icon_store::IconStore,
    &m_05_s9pk_access::S9pkAccess,
    &m_06_can_migrate_from::CanMigrateFrom,
    &m_06_category_order::CategoryOrder,
];

#[instrument(skip_all)]
pub fn run_migrations(db: &mut Model<RegistryDatabase>, datadir: &Path) -> Result<(), Error> {
    let mut migrations = db.as_migrations().de().unwrap_or_default();
    for migration in MIGRATIONS {
        let name = migration.name();
        if !migrations.contains(name) {
            let mut value = Value::from(std::mem::take(ModelExt::as_value_mut(db)));
            migration.action(&mut value, datadir)?;
            *ModelExt::as_value_mut(db) = OrdValue::from(value);
            migrations.insert(name.into());
        }
    }
    let mut db_deser = db.de()?;
    db_deser.migrations = migrations;
    db.ser(&db_deser)?;
    Ok(())
}
