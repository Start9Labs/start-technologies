use crate::net::host::binding::{BindId, BindOptions, NetInfo};
use crate::net::host::host_for_existing;
use crate::service::effects::prelude::*;
use crate::{BindingId, HostId, PackageId};

/// Hard cap on how many ports a single `bindPortRange` call can claim.
/// Matched on the SDK side as `MAX_BIND_PORT_RANGE_SIZE`.
pub const MAX_BIND_PORT_RANGE_SIZE: u16 = 500;

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct BindParams {
    id: HostId,
    /// Defaults to the internal port.
    bind_id: Option<BindingId>,
    /// The port the service listens on. Rebinding an ID with another port keeps
    /// its external ports and the operator's address choices.
    internal_port: u16,
    #[serde(flatten)]
    options: BindOptions,
}

rpc_toolkit::reflect_ts!(BindParams);
rpc_toolkit::ts_export!(BindParams, namespaces = [""]);
pub async fn bind(
    context: EffectContext,
    BindParams {
        id,
        bind_id,
        internal_port,
        options,
    }: BindParams,
) -> Result<(), Error> {
    let context = context.deref()?;
    context
        .seed
        .persistent_container
        .net_service()?
        .bind(id, bind_id, internal_port, options)
        .await
}

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct BindRangeParams {
    pub id: HostId,
    pub internal_start_port: u16,
    pub external_start_port: u16,
    pub number_of_ports: u16,
    #[serde(default)]
    pub transport: crate::net::transport::Transport,
}

rpc_toolkit::reflect_ts!(BindRangeParams);
rpc_toolkit::ts_export!(BindRangeParams, namespaces = [""]);

pub async fn bind_range(
    context: EffectContext,
    BindRangeParams {
        id,
        internal_start_port,
        external_start_port,
        number_of_ports,
        transport,
    }: BindRangeParams,
) -> Result<(), Error> {
    if number_of_ports < 2 {
        return Err(Error::new(
            eyre!("numberOfPorts must be at least 2; use bind for a single port"),
            ErrorKind::InvalidRequest,
        ));
    }
    if number_of_ports > MAX_BIND_PORT_RANGE_SIZE {
        return Err(Error::new(
            eyre!("numberOfPorts ({number_of_ports}) exceeds maximum ({MAX_BIND_PORT_RANGE_SIZE})"),
            ErrorKind::InvalidRequest,
        ));
    }
    let context = context.deref()?;
    context
        .seed
        .persistent_container
        .net_service()?
        .bind_range(
            id,
            internal_start_port,
            external_start_port,
            number_of_ports,
            transport,
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::transport::Transport;

    #[test]
    fn range_transport_is_optional_and_round_trips() {
        let mut input = serde_json::json!({
            "id": "relay", "internalStartPort": 42000,
            "externalStartPort": 43000, "numberOfPorts": 10,
        });
        let params: BindRangeParams = serde_json::from_value(input.clone()).unwrap();
        assert_eq!(params.transport, Transport::default());
        for (wire, transport, expected) in [
            (
                serde_json::json!("tcp"),
                Transport::tcp(),
                serde_json::json!(["tcp"]),
            ),
            (
                serde_json::json!("udp"),
                Transport::udp(),
                serde_json::json!(["udp"]),
            ),
            (
                serde_json::json!(["tcp", "udp"]),
                Transport::default(),
                serde_json::json!(["tcp", "udp"]),
            ),
        ] {
            input["transport"] = wire;
            let params: BindRangeParams = serde_json::from_value(input.clone()).unwrap();
            assert_eq!(params.transport, transport);
            assert_eq!(serde_json::to_value(params).unwrap()["transport"], expected);
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields, Parser)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct ClearBindingsParams {
    #[serde(default)]
    pub except: Vec<BindId>,
}

rpc_toolkit::reflect_ts!(ClearBindingsParams);
rpc_toolkit::ts_export!(ClearBindingsParams, namespaces = [""]);

pub async fn clear_bindings(
    context: EffectContext,
    ClearBindingsParams { except }: ClearBindingsParams,
) -> Result<(), Error> {
    let context = context.deref()?;
    context
        .seed
        .persistent_container
        .net_service()?
        .clear_bindings(except.into_iter().collect())
        .await?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields, Parser)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct RetireHostParams {
    #[arg(help = "help.arg.host-id")]
    pub id: HostId,
}

rpc_toolkit::reflect_ts!(RetireHostParams);
rpc_toolkit::ts_export!(RetireHostParams, namespaces = [""]);

/// No `packageId`: a service may only retire its own hosts.
pub async fn retire_host(
    context: EffectContext,
    RetireHostParams { id }: RetireHostParams,
) -> Result<bool, Error> {
    let context = context.deref()?;
    context
        .seed
        .persistent_container
        .net_service()?
        .retire_host(id)
        .await
}

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields, Parser)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct RetireBindingParams {
    #[arg(help = "help.arg.host-id")]
    pub id: HostId,
    #[arg(help = "help.arg.bind-id")]
    #[serde(alias = "internalPort")]
    pub bind_id: BindingId,
}

rpc_toolkit::reflect_ts!(RetireBindingParams);
rpc_toolkit::ts_export!(RetireBindingParams, namespaces = [""]);

pub async fn retire_binding(
    context: EffectContext,
    RetireBindingParams { id, bind_id }: RetireBindingParams,
) -> Result<bool, Error> {
    let context = context.deref()?;
    context
        .seed
        .persistent_container
        .net_service()?
        .retire_binding(id, bind_id)
        .await
}

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields, Parser)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct GetServicePortForwardParams {
    #[arg(long, help = "help.arg.package-id")]
    package_id: Option<PackageId>,
    #[arg(help = "help.arg.host-id")]
    host_id: HostId,
    #[arg(help = "help.arg.bind-id")]
    #[serde(alias = "internalPort")]
    bind_id: BindingId,
}

rpc_toolkit::reflect_ts!(GetServicePortForwardParams);
rpc_toolkit::ts_export!(GetServicePortForwardParams, namespaces = [""]);
pub async fn get_service_port_forward(
    context: EffectContext,
    GetServicePortForwardParams {
        package_id,
        host_id,
        bind_id,
    }: GetServicePortForwardParams,
) -> Result<Option<NetInfo>, Error> {
    let context = context.deref()?;

    let package_id = package_id.unwrap_or_else(|| context.seed.id.clone());

    let mut db = context.seed.ctx.db.peek().await;
    Ok(host_for_existing(&mut db, &package_id, &host_id)?
        .map(|host| host.as_bindings().de())
        .transpose()?
        .and_then(|bindings| bindings.get(&bind_id).map(|info| info.net.clone())))
}
