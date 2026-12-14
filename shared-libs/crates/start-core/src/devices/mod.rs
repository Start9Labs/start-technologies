//! Host devices that a service receives only once the user grants them to it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use clap::Parser;
use rpc_toolkit::{Context, HandlerArgs, HandlerExt, ParentHandler, from_fn_async};
use serde::{Deserialize, Serialize};

use crate::PackageId;
use crate::context::{CliContext, RpcContext};
use crate::db::model::DatabaseModel;
use crate::db::model::package::ManifestPreference;
use crate::mcp::{EFFECT, Effect};
use crate::prelude::*;
use crate::util::serde::HandlerExtSerde;

pub(crate) mod optical;

const POLL_INTERVAL: Duration = Duration::from_secs(2);

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, VisitVariants,
)]
#[serde(rename_all = "camelCase")]
pub enum DeviceKind {
    /// An optical drive and its SCSI generic node.
    Optical,
}

rpc_toolkit::reflect_ts!(DeviceKind);
rpc_toolkit::ts_export!(DeviceKind, namespaces = [""]);

/// How a device is attached to the server.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, VisitVariants,
)]
#[serde(rename_all = "camelCase")]
pub enum DeviceConnection {
    Usb,
    Builtin,
}

rpc_toolkit::reflect_ts!(DeviceConnection);
rpc_toolkit::ts_export!(DeviceConnection, namespaces = [""]);

/// The newest kind of disc an optical drive reads.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, VisitVariants,
)]
#[serde(rename_all = "camelCase")]
pub enum DiscFormat {
    Cd,
    Dvd,
    Bluray,
}

rpc_toolkit::reflect_ts!(DiscFormat);
rpc_toolkit::ts_export!(DiscFormat, namespaces = [""]);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, HasModel, VisitFields)]
#[serde(rename_all = "camelCase")]
#[model = "Model<Self>"]
pub struct Device {
    pub kind: DeviceKind,
    pub name: String,
    pub connected: bool,
    pub grants: BTreeSet<PackageId>,
    #[serde(default)]
    pub connection: Option<DeviceConnection>,
    #[serde(default)]
    pub format: Option<DiscFormat>,
    #[serde(default)]
    pub identified_by_port: bool,
}

rpc_toolkit::reflect_ts!(Device);
rpc_toolkit::ts_export!(Device, namespaces = [""]);

pub type Devices = BTreeMap<String, Device>;

/// Connected devices, plus disconnected ones that still hold a grant.
fn reconcile(
    mut devices: Devices,
    drives: &[optical::OpticalDrive],
    installed: &BTreeSet<PackageId>,
) -> Devices {
    for device in devices.values_mut() {
        device.connected = false;
        device.grants.retain(|package| installed.contains(package));
    }
    for drive in drives {
        let device = devices.entry(drive.id.clone()).or_insert_with(|| Device {
            kind: DeviceKind::Optical,
            name: drive.name.clone(),
            connected: true,
            grants: BTreeSet::new(),
            connection: None,
            format: None,
            identified_by_port: false,
        });
        device.connection = Some(drive.connection);
        // udev may not have probed a drive that was only just plugged in.
        device.format = drive.format.or(device.format);
        device.identified_by_port = drive.identified_by_port;
        device.name = drive.name.clone();
        device.connected = true;
    }
    devices.retain(|_, device| device.connected || !device.grants.is_empty());
    devices
}

fn next_devices(db: &DatabaseModel, drives: &[optical::OpticalDrive]) -> Result<Devices, Error> {
    let installed = db
        .as_public()
        .as_package_data()
        .keys()?
        .into_iter()
        .collect();
    let current = db.as_public().as_devices().de().unwrap_or_default();
    Ok(reconcile(current, drives, &installed))
}

async fn refresh(ctx: &RpcContext) -> Result<(), Error> {
    let drives = optical::scan(Path::new("/sys"), Path::new("/run/udev/data")).await;
    let db = ctx.db.peek().await;
    if db.as_public().as_devices().de().ok() == Some(next_devices(&db, &drives)?) {
        return Ok(());
    }
    ctx.db
        .mutate(|db| {
            let devices = next_devices(db, &drives)?;
            db.as_public_mut().as_devices_mut().ser(&devices)
        })
        .await
        .result
}

pub(crate) async fn watch(context: impl Fn() -> Option<RpcContext> + Send + 'static) {
    while let Some(ctx) = context() {
        if let Err(e) = refresh(&ctx).await {
            tracing::warn!("device catalog: {e}");
            tracing::debug!("{e:?}");
        }
        drop(ctx);
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// The nodes a package's container should currently hold.
pub(crate) async fn granted_nodes(
    db: &DatabaseModel,
    package: &PackageId,
) -> BTreeSet<optical::OpticalNode> {
    let devices: Devices = db.as_public().as_devices().de().unwrap_or_default();
    optical::scan(Path::new("/sys"), Path::new("/run/udev/data"))
        .await
        .into_iter()
        .filter(|drive| {
            devices
                .get(&drive.id)
                .is_some_and(|device| device.grants.contains(package))
        })
        .flat_map(|drive| drive.nodes)
        .collect()
}

pub(crate) fn access_denied() -> Error {
    Error::new(eyre!(t!("devices.access-denied")), ErrorKind::Authorization)
}

pub fn handler<C: Context>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "list",
            from_fn_async(list)
                .with_metadata(EFFECT, Effect::Read.into())
                .with_display_serializable()
                .with_about("about.list-devices")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "set-grant",
            from_fn_async(set_grant)
                .with_metadata(EFFECT, Effect::Destructive.into())
                .no_cli(),
        )
        .subcommand(
            "set-grant",
            from_fn_async(cli_set_grant)
                .no_ts()
                .no_display()
                .with_about("about.set-device-grant"),
        )
}

pub async fn list(ctx: RpcContext) -> Result<Devices, Error> {
    Ok(ctx
        .db
        .peek()
        .await
        .as_public()
        .as_devices()
        .de()
        .unwrap_or_default())
}

#[derive(Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct SetDeviceGrantParams {
    pub id: String,
    pub package_id: PackageId,
    pub granted: bool,
}

rpc_toolkit::reflect_ts!(SetDeviceGrantParams);

#[derive(Deserialize, Serialize, Parser)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct CliSetDeviceGrantParams {
    #[arg(help = "help.arg.device-id")]
    pub id: String,
    #[arg(help = "help.arg.package-id")]
    pub package_id: PackageId,
    #[arg(long, help = "help.arg.device-grant-revoke")]
    pub revoke: bool,
}

async fn cli_set_grant(
    HandlerArgs {
        context,
        parent_method,
        method,
        params:
            CliSetDeviceGrantParams {
                id,
                package_id,
                revoke,
            },
        ..
    }: HandlerArgs<CliContext, CliSetDeviceGrantParams>,
) -> Result<(), Error> {
    let params = SetDeviceGrantParams {
        id,
        package_id,
        granted: !revoke,
    };
    context.call_fronted(parent_method, method, &params).await
}

pub async fn set_grant(
    ctx: RpcContext,
    SetDeviceGrantParams {
        id,
        package_id,
        granted,
    }: SetDeviceGrantParams,
) -> Result<(), Error> {
    ctx.db
        .mutate(|db| {
            let mut devices: Devices = db.as_public().as_devices().de()?;
            let device = devices.get_mut(&id).or_not_found(&id)?;
            if granted {
                let declared = db
                    .as_public()
                    .as_package_data()
                    .as_idx(&package_id)
                    .or_not_found(&package_id)?
                    .as_state_info()
                    .as_manifest(ManifestPreference::Old)
                    .as_metadata()
                    .as_devices()
                    .de()
                    .unwrap_or_default();
                if !declared.contains(&device.kind) {
                    return Err(access_denied());
                }
                device.grants.insert(package_id.clone());
            } else {
                device.grants.remove(&package_id);
            }
            db.as_public_mut().as_devices_mut().ser(&devices)
        })
        .await
        .result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnected_devices_stay_only_while_granted_to_an_installed_service() {
        let package: PackageId = "ripper".parse().unwrap();
        let device = |grants: BTreeSet<PackageId>| Device {
            kind: DeviceKind::Optical,
            name: "drive".into(),
            connected: true,
            grants,
            connection: None,
            format: None,
            identified_by_port: false,
        };
        let devices = Devices::from([
            ("granted".into(), device(BTreeSet::from([package.clone()]))),
            ("plain".into(), device(BTreeSet::new())),
        ]);

        let kept = reconcile(devices.clone(), &[], &BTreeSet::from([package]));
        assert_eq!(kept.keys().collect::<Vec<_>>(), ["granted"]);
        assert!(!kept["granted"].connected);
        assert!(reconcile(devices, &[], &BTreeSet::new()).is_empty());
    }
}
