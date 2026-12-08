use crate::PackageId;
use crate::db::model::DatabaseModel;
use crate::devices::{DeviceKind, Devices};
use crate::prelude::*;
use crate::service::effects::callbacks::CallbackHandler;
use crate::service::effects::prelude::*;
use crate::service::rpc::CallbackId;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct GrantedDevice {
    pub id: String,
    pub kind: DeviceKind,
    pub name: String,
    pub connected: bool,
}

rpc_toolkit::reflect_ts!(GrantedDevice);
rpc_toolkit::ts_export!(GrantedDevice, namespaces = [""]);

#[derive(Serialize, Deserialize, VisitFields, Parser)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct GetDevicesParams {
    #[arg(skip)]
    pub callback: Option<CallbackId>,
}

rpc_toolkit::reflect_ts!(GetDevicesParams);

fn granted_devices(package: &PackageId, db: &DatabaseModel) -> Vec<GrantedDevice> {
    let devices: Devices = db.as_public().as_devices().de().unwrap_or_default();
    devices
        .into_iter()
        .filter(|(_, device)| device.grants.contains(package))
        .map(|(id, device)| GrantedDevice {
            id,
            kind: device.kind,
            name: device.name,
            connected: device.connected,
        })
        .collect()
}

pub async fn get_devices(
    context: EffectContext,
    GetDevicesParams { callback }: GetDevicesParams,
) -> Result<Vec<GrantedDevice>, Error> {
    let service = context.deref()?;
    if service
        .seed
        .persistent_container
        .s9pk
        .as_manifest()
        .metadata
        .devices
        .is_empty()
    {
        return Err(crate::devices::access_denied());
    }
    let mut watch = service
        .seed
        .ctx
        .db
        .watch(patch_db::json_ptr::ROOT.to_owned())
        .await
        .typed::<DatabaseModel>();
    let db = DatabaseModel::from(watch.as_mut().peek_and_mark_seen()?);
    let result = granted_devices(&service.seed.id, &db);
    if let Some(callback) = callback {
        let callback = callback.register(&service.seed.persistent_container);
        let package = service.seed.id.clone();
        let previous = result.clone();
        service.seed.ctx.callbacks.add_get_devices(
            service.seed.id.clone(),
            watch,
            move |value| granted_devices(&package, &DatabaseModel::from(value.clone())) != previous,
            CallbackHandler::new(&service, callback),
        );
    }
    Ok(result)
}
