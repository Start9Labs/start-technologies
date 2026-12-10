use std::collections::BTreeSet;
use std::path::Path;

use crate::context::RpcContext;
use crate::db::model::DatabaseModel;
use crate::db::model::package::{InstalledState, PackageState, RemovingState};
use crate::error::ErrorData;
use crate::net::host::all_hosts;
use crate::net::service_interface::{HostnameInfo, HostnameMetadata};
use crate::prelude::*;
use crate::service::LoadDisposition;
use crate::volume::PKG_VOLUME_DIR;
use crate::{DATA_DIR, PackageId};

pub async fn cleanup(
    ctx: &RpcContext,
    id: &PackageId,
    keep_install_data: bool,
) -> Result<(), Error> {
    let delete = ctx
        .db
        .mutate(|db| remove_package_from_db(db, id, keep_install_data))
        .await
        .result?;
    delete_package_data(delete).await
}

pub(super) async fn recover_failed_removal(
    ctx: &RpcContext,
    id: &PackageId,
    disposition: LoadDisposition,
    error: Option<ErrorData>,
) -> Result<(), Error> {
    let delete = ctx
        .db
        .mutate(|db| resolve_failed_removal(db, id, disposition, error))
        .await
        .result?;
    delete_package_data(delete).await
}

/// Completes retried removals with their recorded retention choice.
fn resolve_failed_removal(
    db: &mut DatabaseModel,
    id: &PackageId,
    disposition: LoadDisposition,
    error: Option<ErrorData>,
) -> Result<Option<PackageId>, Error> {
    let Some(entry) = db.as_public_mut().as_package_data_mut().as_idx_mut(id) else {
        return Ok(None);
    };
    match (entry.as_state_info().de()?, disposition, error) {
        (PackageState::Removing(_), LoadDisposition::Retry, _)
        | (PackageState::Restoring(_), _, _) => remove_package_from_db(db, id, false),
        (
            PackageState::Removing(RemovingState { manifest, .. }),
            LoadDisposition::Undo,
            Some(e),
        ) => {
            entry
                .as_state_info_mut()
                .ser(&PackageState::Installed(InstalledState { manifest }))?;
            entry.as_status_info_mut().as_error_mut().ser(&Some(e))?;
            Ok(None)
        }
        _ => Ok(None),
    }
}

async fn delete_package_data(delete: Option<PackageId>) -> Result<(), Error> {
    if let Some(id) = delete {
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

/// Releases the slot and revokes grants together on full uninstall.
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
        let (_, host) = host?;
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
        Ok(Some(id.clone()))
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;
    use crate::account::AccountInfo;
    use crate::db::model::Database;
    use crate::db::model::package::{InstallingInfo, InstallingState, PackageDataEntry};
    use crate::lxc::slot::ContainerSlot;
    use crate::progress::FullProgress;
    use crate::s9pk::manifest::Manifest;
    use crate::shared_volumes::{
        SharedVolume, SharedVolumeGrant, SharedVolumeId, SharedVolumeSource,
    };
    use crate::util::serde::Der64;

    fn removal_fixture(
        state: impl FnOnce(Manifest) -> PackageState,
    ) -> (DatabaseModel, PackageId, SharedVolumeId) {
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
                state_info: state(manifest),
                s9pk: Default::default(),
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
                container_slot: ContainerSlot::new(0).unwrap(),
            },
        );
        (
            DatabaseModel::from(to_value(&database).unwrap()),
            package_id,
            volume_id,
        )
    }

    fn runtime_error() -> ErrorData {
        Error::new(eyre!("failed to load package runtime"), ErrorKind::Unknown).into()
    }

    fn next_slot(db: &DatabaseModel) -> u16 {
        ContainerSlot::allocate(db.as_public().as_package_data())
            .unwrap()
            .index()
    }

    #[test]
    fn failed_removal_after_restart_uses_the_persisted_choice() {
        for keep_data in [true, false] {
            let (mut db, id, volume_id) = removal_fixture(|manifest| {
                PackageState::Removing(RemovingState {
                    manifest,
                    keep_data,
                })
            });
            assert_eq!(next_slot(&db), 1);
            let delete =
                resolve_failed_removal(&mut db, &id, LoadDisposition::Retry, Some(runtime_error()))
                    .unwrap();
            assert_eq!(delete, (!keep_data).then(|| id.clone()));
            assert!(db.as_public().as_package_data().as_idx(&id).is_none());
            assert_eq!(next_slot(&db), 0);
            let volumes = db.as_public().as_shared_volumes().de().unwrap();
            assert_eq!(
                volumes[&volume_id]
                    .grants
                    .get(&id)
                    .map(|grant| grant.readonly),
                keep_data.then_some(true)
            );
        }
    }

    #[test]
    fn failed_restore_is_removed_during_rollback() {
        let (mut db, id, volume_id) = removal_fixture(|manifest| {
            PackageState::Restoring(InstallingState {
                installing_info: InstallingInfo {
                    new_manifest: manifest,
                    progress: FullProgress::new(),
                },
            })
        });
        let delete =
            resolve_failed_removal(&mut db, &id, LoadDisposition::Undo, Some(runtime_error()))
                .unwrap();
        assert_eq!(delete, Some(id.clone()));
        assert!(db.as_public().as_package_data().as_idx(&id).is_none());
        assert_eq!(next_slot(&db), 0);
        let volumes = db.as_public().as_shared_volumes().de().unwrap();
        assert!(!volumes[&volume_id].grants.contains_key(&id));
    }

    #[test]
    fn undoing_a_failed_uninstall_keeps_the_package_slot_and_grants() {
        let (mut db, id, volume_id) = removal_fixture(|manifest| {
            PackageState::Removing(RemovingState {
                manifest,
                keep_data: false,
            })
        });
        let delete =
            resolve_failed_removal(&mut db, &id, LoadDisposition::Undo, Some(runtime_error()))
                .unwrap();
        assert_eq!(delete, None);
        let public = db.as_public();
        let entry = public.as_package_data().as_idx(&id).unwrap();
        assert!(entry.as_state_info().expect_installed().is_ok());
        assert!(entry.as_status_info().as_error().de().unwrap().is_some());
        assert_eq!(next_slot(&db), 1);
        let volumes = public.as_shared_volumes().de().unwrap();
        assert!(volumes[&volume_id].grants[&id].readonly);
    }
}
