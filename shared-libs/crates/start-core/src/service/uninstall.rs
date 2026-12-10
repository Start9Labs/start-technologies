use std::collections::BTreeSet;
use std::path::Path;

use crate::context::RpcContext;
use crate::db::model::package::{InstalledState, ManifestPreference, PackageState};
use crate::db::model::{Database, DatabaseModel};
use crate::net::host::all_hosts;
use crate::net::service_interface::{HostnameInfo, HostnameMetadata};
use crate::prelude::*;
use crate::volume::PKG_VOLUME_DIR;
use crate::{DATA_DIR, PackageId};

/// Reinstates installed intent without touching the archive, data or grants.
pub(super) async fn undo_removal(db: &TypedPatchDb<Database>, id: &PackageId) -> Result<(), Error> {
    db.mutate(|db| {
        let package = db
            .as_public_mut()
            .as_package_data_mut()
            .as_idx_mut(id)
            .or_not_found(id)?;
        package.as_state_info_mut().map_mutate(|state| {
            Ok(PackageState::Installed(InstalledState {
                manifest: state.expect_removing()?.manifest.clone(),
            }))
        })?;
        Ok(())
    })
    .await
    .result
}

pub async fn cleanup(
    ctx: &RpcContext,
    id: &PackageId,
    keep_install_data: bool,
) -> Result<(), Error> {
    if let Some(id) = ctx
        .db
        .mutate(|db| remove_package_from_db(db, id, keep_install_data))
        .await
        .result?
    {
        let path = Path::new(DATA_DIR).join(PKG_VOLUME_DIR).join(&id);
        crate::util::btrfs::delete_tree(&path).await?;
        #[cfg(not(feature = "dev"))]
        {
            let logs_dir = Path::new(crate::PACKAGE_DATA).join("logs").join(&id);
            crate::util::io::delete_dir(&logs_dir).await?;
        }
    }
    Ok(())
}

/// Returns the package ID whose on-disk data must be deleted.
fn remove_package_from_db(
    db: &mut DatabaseModel,
    id: &PackageId,
    keep_install_data: bool,
) -> Result<Option<PackageId>, Error> {
    let Some(pde) = db
        .as_public_mut()
        .as_package_data_mut()
        .remove(id)?
        .map(|entry| entry.de())
        .transpose()?
    else {
        return Ok(None);
    };
    let keep_data = match &pde.state_info {
        PackageState::Removing(state) => state.keep_data,
        PackageState::Installing(_) => keep_install_data,
        PackageState::Restoring(_) => false,
        state => {
            return Err(Error::new(
                eyre!(
                    "{}",
                    t!(
                        "service.uninstall.invalid-package-state-for-cleanup",
                        state = format!("{state:?}")
                    )
                ),
                ErrorKind::InvalidRequest,
            ));
        }
    };
    db.as_private_mut().as_available_ports_mut().mutate(|p| {
        for host in pde.hosts.0.values() {
            host.release(p);
        }
        Ok(())
    })?;
    db.as_private_mut().as_package_stores_mut().remove(id)?;
    for host in all_hosts(db) {
        let host = host?;
        for (_, bind) in host.as_bindings_mut().as_entries_mut()? {
            bind.as_addresses_mut().mutate_available(
                |available: &mut BTreeSet<HostnameInfo>| {
                    available.retain(|h| {
                        !matches!(
                            &h.metadata,
                            HostnameMetadata::Plugin { package_id, .. }
                            if package_id == id
                        )
                    });
                    Ok(())
                },
            )?;
        }
    }
    if keep_data {
        Ok(None)
    } else {
        crate::shared_volumes::revoke_package_grants(db, id)?;
        Ok(Some(
            pde.state_info.into_manifest(ManifestPreference::Old).id,
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;
    use crate::account::AccountInfo;
    use crate::db::model::package::{PackageDataEntry, RemovingState};
    use crate::s9pk::manifest::Manifest;
    use crate::shared_volumes::{
        SharedVolume, SharedVolumeGrant, SharedVolumeId, SharedVolumeSource,
    };
    use crate::util::serde::Der64;

    fn pending_removal(keep_data: bool) -> (Database, PackageId, SharedVolumeId) {
        let account = AccountInfo::new("test-password", SystemTime::now(), None).unwrap();
        let manifest: Manifest = serde_json::from_value(serde_json::json!({
            "id": "service",
            "version": "1.0.0:0",
            "canMigrateTo": "*",
            "canMigrateFrom": "*",
            "title": "Service",
            "description": { "short": "Service", "long": "Test service" },
            "releaseNotes": "Test",
            "license": "MIT",
            "packageRepo": "https://example.com/package",
            "upstreamRepo": "https://example.com/upstream",
            "osVersion": "0.4.0",
            "images": {},
            "volumes": [],
            "sharedVolumes": true,
        }))
        .unwrap();
        let package_id = manifest.id.clone();
        let volume_id = SharedVolumeId::new();
        let mut volume = SharedVolume::new("Photos".into(), SharedVolumeSource::Local);
        volume
            .grants
            .insert(package_id.clone(), SharedVolumeGrant { readonly: true });
        let mut database = Database::init(&account, false, None, None).unwrap();
        database
            .public
            .shared_volumes
            .insert(volume_id.clone(), volume);
        database.public.package_data.0.insert(
            package_id.clone(),
            PackageDataEntry {
                state_info: PackageState::Removing(RemovingState {
                    manifest,
                    keep_data,
                }),
                s9pk: Path::new("/archive/service.s9pk").into(),
                status_info: Default::default(),
                registry: None,
                developer_key: Der64::new(account.server_identity_key.verifying_key()),
                last_backup: None,
                current_dependencies: Default::default(),
                actions: Default::default(),
                tasks: Default::default(),
                hosts: Default::default(),
                store_exposed_dependents: Default::default(),
                outbound_gateway: None,
                outbound_dns: None,
                plugin: Default::default(),
            },
        );
        (database, package_id, volume_id)
    }

    #[test]
    fn cleanup_after_restart_uses_the_persisted_removal_choice() {
        for keep_data in [true, false] {
            let (database, package_id, volume_id) = pending_removal(keep_data);
            let mut db = DatabaseModel::from(to_value(&database).unwrap());
            let data_to_delete = remove_package_from_db(&mut db, &package_id, false).unwrap();
            assert_eq!(data_to_delete, (!keep_data).then(|| package_id.clone()));
            let public = db.as_public();
            assert!(public.as_package_data().as_idx(&package_id).is_none());
            let volumes = public.as_shared_volumes().de().unwrap();
            assert_eq!(
                volumes[&volume_id].grants.get(&package_id),
                keep_data.then_some(&SharedVolumeGrant { readonly: true })
            );
        }
    }

    #[tokio::test]
    async fn undo_removal_preserves_the_archive_reference_and_grants() {
        let (database, package_id, volume_id) = pending_removal(false);
        let archive = database.public.package_data.0[&package_id].s9pk.clone();
        let db = TypedPatchDb::<Database>::load_unchecked(PatchDb::in_memory());
        db.put(&patch_db::json_ptr::ROOT, &to_value(&database).unwrap())
            .await
            .unwrap();

        undo_removal(&db, &package_id).await.unwrap();

        let snapshot = db.peek().await;
        let public = snapshot.as_public();
        let package = public.as_package_data().as_idx(&package_id).unwrap();
        assert!(package.as_state_info().expect_installed().is_ok());
        assert_eq!(package.as_s9pk().de().unwrap(), archive);
        let volumes = public.as_shared_volumes().de().unwrap();
        assert!(volumes[&volume_id].grants.contains_key(&package_id));
    }
}
