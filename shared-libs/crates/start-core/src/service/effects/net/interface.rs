use std::collections::BTreeMap;

use imbl_value::InternedString;
use patch_db::TypedDbWatch;

use crate::db::model::Database;
use crate::net::host::{Host, Hosts};
use crate::net::service_interface::{
    AddressInfo, RangeServiceInterface, ServiceInterface, ServiceInterfaceType,
};
use crate::service::effects::callbacks::CallbackHandler;
use crate::service::effects::prelude::*;
use crate::service::rpc::CallbackId;
use crate::{HostId, PackageId, ServiceInterfaceId};

// Service interfaces are stored under the binding that exported them.
#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct ExportServiceInterfaceParams {
    id: ServiceInterfaceId,
    name: String,
    description: String,
    masked: bool,
    address_info: AddressInfo,
    r#type: ServiceInterfaceType,
    /// The interface address Open UI should prefer.
    preferred_launcher_address: Option<String>,
}

rpc_toolkit::reflect_ts!(ExportServiceInterfaceParams);
rpc_toolkit::ts_export!(ExportServiceInterfaceParams, namespaces = [""]);

pub async fn export_service_interface(
    context: EffectContext,
    ExportServiceInterfaceParams {
        id,
        name,
        description,
        masked,
        address_info,
        r#type,
        preferred_launcher_address,
    }: ExportServiceInterfaceParams,
) -> Result<(), Error> {
    let context = context.deref()?;
    let package_id = context.seed.id.clone();

    let host_id = address_info.host_id.clone();
    let internal_port = address_info.internal_port;
    let service_interface = ServiceInterface {
        id: id.clone(),
        name,
        description,
        masked,
        address_info,
        interface_type: r#type,
        preferred_launcher_address,
    };

    context
        .seed
        .ctx
        .db
        .mutate(|db| {
            let hosts = db
                .as_public_mut()
                .as_package_data_mut()
                .as_idx_mut(&package_id)
                .or_not_found(&package_id)?
                .as_hosts_mut();
            remove_interface_records(hosts, &id)?;
            let host = hosts.as_idx_mut(&host_id).or_not_found(&host_id)?;
            if let Some(subdomain) = &service_interface.address_info.subdomain {
                check_subdomain(subdomain, host.as_wildcard().de()?)?;
            }
            host.as_bindings_mut()
                .as_idx_mut(&internal_port)
                .or_not_found(internal_port)?
                .as_interfaces_mut()
                .insert(&id, &service_interface)?;
            Ok(())
        })
        .await
        .result?;

    Ok(())
}

fn check_subdomain(subdomain: &str, wildcard: bool) -> Result<(), Error> {
    if !crate::net::wildcard::is_valid_subdomain(subdomain) {
        return Err(Error::new(
            eyre!(
                "{}",
                t!("net.interface.subdomain-invalid", subdomain = subdomain)
            ),
            ErrorKind::InvalidRequest,
        ));
    }
    if !wildcard {
        return Err(Error::new(
            eyre!("{}", t!("net.interface.subdomain-requires-wildcard")),
            ErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct ExportRangeServiceInterfaceParams {
    host_id: HostId,
    internal_start_port: u16,
    id: ServiceInterfaceId,
    name: String,
    description: String,
    scheme: Option<InternedString>,
}

rpc_toolkit::reflect_ts!(ExportRangeServiceInterfaceParams);
rpc_toolkit::ts_export!(ExportRangeServiceInterfaceParams, namespaces = [""]);
pub async fn export_range_service_interface(
    context: EffectContext,
    ExportRangeServiceInterfaceParams {
        host_id,
        internal_start_port,
        id,
        name,
        description,
        scheme,
    }: ExportRangeServiceInterfaceParams,
) -> Result<(), Error> {
    let context = context.deref()?;
    let package_id = context.seed.id.clone();

    let interface = RangeServiceInterface {
        id,
        name,
        description,
        scheme,
    };

    context
        .seed
        .ctx
        .db
        .mutate(|db| {
            let hosts = db
                .as_public_mut()
                .as_package_data_mut()
                .as_idx_mut(&package_id)
                .or_not_found(&package_id)?
                .as_hosts_mut();
            remove_interface_records(hosts, &interface.id)?;
            hosts
                .as_idx_mut(&host_id)
                .or_not_found(&host_id)?
                .as_binding_ranges_mut()
                .as_idx_mut(&internal_start_port)
                .or_not_found(internal_start_port)?
                .as_interface_mut()
                .ser(&Some(interface))
        })
        .await
        .result?;

    Ok(())
}

/// An exported interface id lives under exactly one binding or range. When a
/// package update moves an interface (new internal port, host, or origin kind),
/// re-exporting it must remove the record under its old location —
/// `clear_service_interfaces` won't, since the id is still exported.
fn remove_interface_records(
    hosts: &mut Model<Hosts>,
    id: &ServiceInterfaceId,
) -> Result<(), Error> {
    for (_, host) in hosts.as_entries_mut()? {
        for (_, bind) in host.as_bindings_mut().as_entries_mut()? {
            bind.as_interfaces_mut().remove(id)?;
        }
        for (_, range) in host.as_binding_ranges_mut().as_entries_mut()? {
            range.as_interface_mut().mutate(|iface| {
                if iface.as_ref().map_or(false, |i| &i.id == id) {
                    *iface = None;
                }
                Ok(())
            })?;
        }
    }
    Ok(())
}

/// Single-port service interface lookup, with the `(host, internal port)` the
/// interface lives under. Range interfaces are excluded; they have no
/// addressable `AddressInfo` and are read off the host model.
fn find_service_interface_location(
    hosts: &Hosts,
    id: &ServiceInterfaceId,
) -> Option<(HostId, u16, ServiceInterface)> {
    hosts.0.iter().find_map(|(host_id, host)| {
        host.bindings.iter().find_map(|(port, bind)| {
            bind.interfaces
                .get(id)
                .map(|iface| (host_id.clone(), *port, iface.clone()))
        })
    })
}

fn list_all_service_interfaces(hosts: &Hosts) -> BTreeMap<ServiceInterfaceId, ServiceInterface> {
    hosts
        .0
        .values()
        .flat_map(|host| host.bindings.values())
        .flat_map(|bind| bind.interfaces.iter())
        .map(|(id, iface)| (id.clone(), iface.clone()))
        .collect()
}

/// The server (`start-os`) keeps its single `admin` host in serverInfo rather
/// than packageData; both shapes read as a `Hosts` map.
enum HostsWatch {
    Server(TypedDbWatch<Host>),
    Package(TypedDbWatch<Hosts>),
}
impl HostsWatch {
    async fn new(db: &TypedPatchDb<Database>, package_id: &PackageId) -> Self {
        if package_id.is_start_os() {
            Self::Server(
                db.watch(
                    "/public/serverInfo/network/host"
                        .parse()
                        .expect("valid json pointer"),
                )
                .await
                .typed::<Host>(),
            )
        } else {
            Self::Package(
                db.watch(
                    format!("/public/packageData/{package_id}/hosts")
                        .parse()
                        .expect("valid json pointer"),
                )
                .await
                .typed::<Hosts>(),
            )
        }
    }
    fn peek_hosts(&mut self) -> Result<Option<Hosts>, Error> {
        Ok(match self {
            Self::Server(watch) => watch
                .peek_and_mark_seen()?
                .de()
                .ok()
                .map(|host| Hosts([(HostId::admin(), host)].into_iter().collect())),
            Self::Package(watch) => watch.peek_and_mark_seen()?.de().ok(),
        })
    }
}

fn interface_ptr(
    package_id: &PackageId,
    host_id: &HostId,
    port: u16,
    id: &ServiceInterfaceId,
) -> String {
    if package_id.is_start_os() {
        format!("/public/serverInfo/network/host/bindings/{port}/interfaces/{id}")
    } else {
        format!("/public/packageData/{package_id}/hosts/{host_id}/bindings/{port}/interfaces/{id}")
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, visit_rs::VisitFields, Parser)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct GetServiceInterfaceParams {
    #[arg(long, help = "help.arg.package-id")]
    package_id: Option<PackageId>,
    #[arg(help = "help.arg.service-interface-id")]
    service_interface_id: ServiceInterfaceId,

    #[arg(skip)]
    callback: Option<CallbackId>,
}

rpc_toolkit::reflect_ts!(GetServiceInterfaceParams);
rpc_toolkit::ts_export!(GetServiceInterfaceParams, namespaces = [""]);
pub async fn get_service_interface(
    context: EffectContext,
    GetServiceInterfaceParams {
        package_id,
        service_interface_id,
        callback,
    }: GetServiceInterfaceParams,
) -> Result<Option<ServiceInterface>, Error> {
    let context = context.deref()?;
    let package_id = package_id.unwrap_or_else(|| context.seed.id.clone());

    let mut hosts_watch = HostsWatch::new(&context.seed.ctx.db, &package_id).await;

    let located = hosts_watch
        .peek_hosts()?
        .and_then(|hosts| find_service_interface_location(&hosts, &service_interface_id));
    let res = located.as_ref().map(|(_, _, iface)| iface.clone());

    if let Some(callback) = callback {
        let callback = callback.register(&context.seed.persistent_container);
        let handler = CallbackHandler::new(&context, callback);
        // Watch only the interface's own node, not the whole hosts map (which
        // churns on every gateway/mDNS/domain change). Fall back to the broad
        // watch until it's exported, so we fire when it first appears.
        if let Some((host_id, port, _)) = &located {
            let ptr = interface_ptr(&package_id, host_id, *port, &service_interface_id)
                .parse()
                .expect("valid json pointer");
            let mut watch = context
                .seed
                .ctx
                .db
                .watch(ptr)
                .await
                .typed::<ServiceInterface>();
            watch.peek_and_mark_seen()?;
            context.seed.ctx.callbacks.add_get_service_interface(
                package_id.clone(),
                service_interface_id.clone(),
                watch,
                handler,
            );
        } else {
            match hosts_watch {
                HostsWatch::Server(watch) => context.seed.ctx.callbacks.add_get_service_interface(
                    package_id.clone(),
                    service_interface_id.clone(),
                    watch,
                    handler,
                ),
                HostsWatch::Package(watch) => context.seed.ctx.callbacks.add_get_service_interface(
                    package_id.clone(),
                    service_interface_id.clone(),
                    watch,
                    handler,
                ),
            }
        }
    }

    Ok(res)
}

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields, Parser)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct ListServiceInterfacesParams {
    #[arg(long, help = "help.arg.package-id")]
    package_id: Option<PackageId>,

    #[arg(skip)]
    callback: Option<CallbackId>,
}

rpc_toolkit::reflect_ts!(ListServiceInterfacesParams);
rpc_toolkit::ts_export!(ListServiceInterfacesParams, namespaces = [""]);
pub async fn list_service_interfaces(
    context: EffectContext,
    ListServiceInterfacesParams {
        package_id,
        callback,
    }: ListServiceInterfacesParams,
) -> Result<BTreeMap<ServiceInterfaceId, ServiceInterface>, Error> {
    let context = context.deref()?;
    let package_id = package_id.unwrap_or_else(|| context.seed.id.clone());

    let mut watch = HostsWatch::new(&context.seed.ctx.db, &package_id).await;

    let res = watch
        .peek_hosts()?
        .map(|hosts| list_all_service_interfaces(&hosts))
        .unwrap_or_default();

    if let Some(callback) = callback {
        let callback = callback.register(&context.seed.persistent_container);
        let handler = CallbackHandler::new(&context, callback);
        match watch {
            HostsWatch::Server(watch) => context.seed.ctx.callbacks.add_list_service_interfaces(
                package_id.clone(),
                watch,
                handler,
            ),
            HostsWatch::Package(watch) => context.seed.ctx.callbacks.add_list_service_interfaces(
                package_id.clone(),
                watch,
                handler,
            ),
        }
    }

    Ok(res)
}

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields, Parser)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct ClearServiceInterfacesParams {
    pub except: Vec<ServiceInterfaceId>,
}

rpc_toolkit::reflect_ts!(ClearServiceInterfacesParams);
rpc_toolkit::ts_export!(ClearServiceInterfacesParams, namespaces = [""]);

pub async fn clear_service_interfaces(
    context: EffectContext,
    ClearServiceInterfacesParams { except }: ClearServiceInterfacesParams,
) -> Result<(), Error> {
    let context = context.deref()?;
    let package_id = context.seed.id.clone();

    context
        .seed
        .ctx
        .db
        .mutate(|db| {
            for (_, host) in db
                .as_public_mut()
                .as_package_data_mut()
                .as_idx_mut(&package_id)
                .or_not_found(&package_id)?
                .as_hosts_mut()
                .as_entries_mut()?
            {
                for (_, bind) in host.as_bindings_mut().as_entries_mut()? {
                    bind.as_interfaces_mut()
                        .mutate(|ifaces| Ok(ifaces.retain(|id, _| except.contains(id))))?;
                }
                for (_, range) in host.as_binding_ranges_mut().as_entries_mut()? {
                    range.as_interface_mut().mutate(|iface| {
                        if iface.as_ref().map_or(false, |i| !except.contains(&i.id)) {
                            *iface = None;
                        }
                        Ok(())
                    })?;
                }
            }
            Ok(())
        })
        .await
        .result?;

    Ok(())
}
