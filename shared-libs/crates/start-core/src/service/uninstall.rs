use std::collections::BTreeSet;
use std::path::Path;

use crate::context::RpcContext;
use crate::db::model::DatabaseModel;
use crate::db::model::package::{ManifestPreference, PackageState};
use crate::net::host::all_hosts;
use crate::net::service_interface::{HostnameInfo, HostnameMetadata};
use crate::prelude::*;
use crate::volume::PKG_VOLUME_DIR;
use crate::{DATA_DIR, PackageId};

/// Uninstall cleanup uses the saved data choice, including after restart.
/// Uninstall closes SMTP import and retains the assignment only with service data.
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
        crate::smtp::close_import_window(db, id)?;
        Ok(None)
    } else {
        crate::shared_volumes::revoke_package_grants(db, id)?;
        crate::smtp::clear_assignment(db, id)?;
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
    use crate::db::model::Database;
    use crate::db::model::package::{PackageDataEntry, RemovingState};
    use crate::s9pk::manifest::Manifest;
    use crate::shared_volumes::{
        SharedVolume, SharedVolumeGrant, SharedVolumeId, SharedVolumeSource,
    };
    use crate::smtp::{SmtpAssignment, SmtpSender, SmtpServer, SmtpServerId};
    use crate::util::serde::Der64;

    #[test]
    fn cleanup_after_restart_uses_the_persisted_removal_choice() {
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
            "smtp": true,
        }))
        .unwrap();
        let package_id = manifest.id.clone();
        let volume_id = SharedVolumeId::new();
        let mut volume = SharedVolume::new("Photos".into(), SharedVolumeSource::Local);
        let grant = SharedVolumeGrant { readonly: true };
        volume.grants.insert(package_id.clone(), grant.clone());
        let mut database = Database::init(&account, false, None, None).unwrap();
        database
            .public
            .shared_volumes
            .insert(volume_id.clone(), volume);
        let smtp_id = SmtpServerId::new();
        let assignment = SmtpAssignment {
            from: SmtpSender {
                name: None,
                account: "service".into(),
                domain: "example.com".into(),
            },
        };
        database.public.smtp_servers.insert(
            smtp_id.clone(),
            SmtpServer {
                name: "Mail".into(),
                host: "smtp.example.com".into(),
                port: 587,
                security: Default::default(),
                username: "service".into(),
                assignments: Default::default(),
            },
        );

        for (keep_data, assigned) in [(true, true), (true, false), (false, true), (false, false)] {
            let server = database.public.smtp_servers.get_mut(&smtp_id).unwrap();
            server.assignments = assigned
                .then(|| (package_id.clone(), assignment.clone()))
                .into_iter()
                .collect();
            database.private.smtp_import_pending = (!assigned)
                .then(|| package_id.clone())
                .into_iter()
                .collect();
            database.public.package_data.0.insert(
                package_id.clone(),
                PackageDataEntry {
                    state_info: PackageState::Removing(RemovingState {
                        manifest: manifest.clone(),
                        keep_data,
                    }),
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
                },
            );
            let mut db = DatabaseModel::from(to_value(&database).unwrap());
            let data_to_delete = remove_package_from_db(&mut db, &package_id, false).unwrap();
            assert_eq!(data_to_delete, (!keep_data).then(|| package_id.clone()));
            let public = db.as_public();
            assert!(public.as_package_data().as_idx(&package_id).is_none());
            let volumes = public.as_shared_volumes().de().unwrap();
            assert_eq!(
                volumes[&volume_id].grants.get(&package_id),
                keep_data.then_some(&grant)
            );
            let servers = public.as_smtp_servers().de().unwrap();
            assert_eq!(
                servers[&smtp_id].assignments.get(&package_id),
                (keep_data && assigned).then_some(&assignment)
            );
            let pending = db.as_private().as_smtp_import_pending().de().unwrap();
            assert!(!pending.contains(&package_id));
        }
    }
}
