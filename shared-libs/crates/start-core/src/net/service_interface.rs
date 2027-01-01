use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6};

use imbl_value::InternedString;
use serde::{Deserialize, Serialize};

use crate::prelude::*;
use crate::{ActionId, BindingId, GatewayId, HostId, PackageId, PortOrId, ServiceInterfaceId};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct HostnameInfo {
    pub ssl: bool,
    pub public: bool,
    pub hostname: InternedString,
    pub port: Option<u16>,
    pub metadata: HostnameMetadata,
}

rpc_toolkit::reflect_ts!(HostnameInfo);
rpc_toolkit::ts_export!(HostnameInfo, namespaces = [""]);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, VisitVariants)]
#[serde(rename_all = "kebab-case")]
#[serde(rename_all_fields = "camelCase")]
#[serde(tag = "kind")]
pub enum HostnameMetadata {
    Ipv4 {
        gateway: GatewayId,
    },
    Ipv6 {
        gateway: GatewayId,
        scope_id: u32,
    },
    Mdns {
        gateways: BTreeSet<GatewayId>,
    },
    PrivateDomain {
        gateways: BTreeSet<GatewayId>,
    },
    PublicDomain {
        gateway: GatewayId,
    },
    Plugin {
        package_id: PackageId,
        remove_action: Option<ActionId>,
        overflow_actions: Vec<ActionId>,
        #[serde(default)]
        info: Value,
    },
}

rpc_toolkit::reflect_ts!(HostnameMetadata);
rpc_toolkit::ts_export!(HostnameMetadata, namespaces = [""]);

impl HostnameInfo {
    pub fn to_socket_addr(&self) -> Option<SocketAddr> {
        let ip = self.hostname.parse().ok()?;
        Some(SocketAddr::new(ip, self.port?))
    }

    pub fn to_san_hostname(&self) -> InternedString {
        self.hostname.clone()
    }

    /// True for loopback, the bridge's own addresses, and a name served only on the bridge.
    pub fn is_internal(&self) -> bool {
        match self.hostname.parse::<IpAddr>() {
            Ok(ip) => crate::net::utils::is_internal_ip(ip),
            Err(_) => {
                let mut gateways = self.metadata.gateways().peekable();
                gateways.peek().is_some()
                    && gateways.all(|g| g.as_str() == crate::net::forward::START9_BRIDGE_IFACE)
            }
        }
    }

    /// If this address is an IPv6 **global unicast** address (a GUA — not
    /// loopback / ULA / link-local), return it as a `SocketAddrV6`. GUAs are the
    /// only addresses that carry the Disabled / LAN / LAN+WAN tri-state.
    pub fn gua(&self) -> Option<SocketAddrV6> {
        if !matches!(self.metadata, HostnameMetadata::Ipv6 { .. }) {
            return None;
        }
        let ip = self.hostname.parse::<Ipv6Addr>().ok()?;
        if crate::net::utils::ipv6_is_local(ip) {
            return None;
        }
        Some(SocketAddrV6::new(ip, self.port?, 0, 0))
    }
}

impl HostnameMetadata {
    pub fn is_ip(&self) -> bool {
        matches!(self, Self::Ipv4 { .. } | Self::Ipv6 { .. })
    }

    pub fn gateways(&self) -> Box<dyn Iterator<Item = &GatewayId> + '_> {
        match self {
            Self::Ipv4 { gateway }
            | Self::Ipv6 { gateway, .. }
            | Self::PublicDomain { gateway } => Box::new(std::iter::once(gateway)),
            Self::PrivateDomain { gateways } | Self::Mdns { gateways } => Box::new(gateways.iter()),
            Self::Plugin { .. } => Box::new(std::iter::empty()),
        }
    }
}

// TEMPORARY beta.9 compat: `packageId` was `Option`, `null`/absent meant the OS UI — map to `start-os`. Remove after beta.10.
fn deserialize_os_ui_package_id<'de, D>(deserializer: D) -> Result<PackageId, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<PackageId>::deserialize(deserializer)?.unwrap_or_else(PackageId::start_os))
}

/// A binding reference that also accepts `internalPort`, its name in earlier SDKs.
/// `bindId` wins when a caller passes on a record carrying both.
#[derive(Deserialize, VisitVariants)]
#[serde(untagged, rename_all_fields = "camelCase")]
enum CompatibleBindId {
    Current {
        bind_id: BindingId,
    },
    Legacy {
        /// @deprecated Use `bindId`.
        internal_port: BindingId,
    },
}

rpc_toolkit::reflect_ts!(CompatibleBindId);

impl From<CompatibleBindId> for BindingId {
    fn from(value: CompatibleBindId) -> Self {
        match value {
            CompatibleBindId::Current { bind_id } => bind_id,
            CompatibleBindId::Legacy { internal_port } => internal_port,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase", from = "CompatiblePluginHostnameInfo")]
#[visit(type_attributes(serde::from))]
pub struct PluginHostnameInfo {
    /// [`PackageId::start_os`] identifies the server's own host (the StartOS UI).
    pub package_id: PackageId,
    pub host_id: HostId,
    pub bind_id: BindingId,
    pub ssl: bool,
    pub public: bool,
    pub hostname: InternedString,
    pub port: Option<u16>,
    pub info: Value,
}

#[derive(Deserialize, VisitFields)]
#[serde(rename_all = "camelCase")]
struct CompatiblePluginHostnameInfo {
    /// [`PackageId::start_os`] identifies the server's own host (the StartOS UI).
    #[serde(
        default = "PackageId::start_os",
        deserialize_with = "deserialize_os_ui_package_id"
    )]
    #[visit(input_wire = "Option<PackageId>")]
    #[visit(type_attributes(visit::input_wire))]
    package_id: PackageId,
    host_id: HostId,
    #[serde(flatten)]
    bind_id: CompatibleBindId,
    ssl: bool,
    public: bool,
    hostname: InternedString,
    port: Option<u16>,
    #[serde(default)]
    info: Value,
}

rpc_toolkit::reflect_ts!(CompatiblePluginHostnameInfo);

impl From<CompatiblePluginHostnameInfo> for PluginHostnameInfo {
    fn from(value: CompatiblePluginHostnameInfo) -> Self {
        Self {
            package_id: value.package_id,
            host_id: value.host_id,
            bind_id: value.bind_id.into(),
            ssl: value.ssl,
            public: value.public,
            hostname: value.hostname,
            port: value.port,
            info: value.info,
        }
    }
}

rpc_toolkit::reflect_ts!(PluginHostnameInfo);
rpc_toolkit::ts_export!(PluginHostnameInfo, namespaces = [""]);

impl PluginHostnameInfo {
    /// Convert to a `HostnameInfo` with `Plugin` metadata, using the given plugin package ID.
    pub fn to_hostname_info(
        &self,
        plugin_package: &PackageId,
        remove_action: Option<ActionId>,
        overflow_actions: Vec<ActionId>,
    ) -> HostnameInfo {
        HostnameInfo {
            ssl: self.ssl,
            public: self.public,
            hostname: self.hostname.clone(),
            port: self.port,
            metadata: HostnameMetadata::Plugin {
                package_id: plugin_package.clone(),
                info: self.info.clone(),
                remove_action,
                overflow_actions,
            },
        }
    }

    /// Check if a `HostnameInfo` with Plugin metadata matches this `PluginHostnameInfo`
    /// (comparing address fields only, not row_actions).
    pub fn matches_hostname_info(&self, h: &HostnameInfo, plugin_package: &PackageId) -> bool {
        match &h.metadata {
            HostnameMetadata::Plugin {
                package_id, info, ..
            } => {
                package_id == plugin_package
                    && h.ssl == self.ssl
                    && h.public == self.public
                    && h.hostname == self.hostname
                    && h.port == self.port
                    && *info == self.info
            }
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct GatewayInfo {
    pub id: GatewayId,
    pub name: InternedString,
    pub public: bool,
}

rpc_toolkit::reflect_ts!(GatewayInfo);
rpc_toolkit::ts_export!(GatewayInfo, namespaces = [""]);

#[derive(Clone, Debug, Deserialize, Serialize, HasModel, VisitFields)]
#[serde(rename_all = "camelCase")]
#[model = "Model<Self>"]
pub struct ServiceInterface {
    pub id: ServiceInterfaceId,
    pub name: String,
    pub description: String,
    pub masked: bool,
    pub address_info: AddressInfo,
    #[serde(rename = "type")]
    pub interface_type: ServiceInterfaceType,
    /// The interface address Open UI should prefer.
    pub preferred_launcher_address: Option<String>,
}

rpc_toolkit::reflect_ts!(ServiceInterface);
rpc_toolkit::ts_export!(ServiceInterface, namespaces = [""]);

impl ServiceInterface {
    pub fn into_service_view(mut self) -> Self {
        self.project_legacy_bind_id();
        self
    }

    pub(super) fn project_legacy_bind_id(&mut self) {
        self.address_info.internal_port = Some((&self.address_info.bind_id).into());
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, VisitVariants)]
#[serde(rename_all = "camelCase")]
pub enum ServiceInterfaceType {
    Ui,
    P2p,
    Api,
}

rpc_toolkit::reflect_ts!(ServiceInterfaceType);
rpc_toolkit::ts_export!(ServiceInterfaceType, namespaces = [""]);

#[derive(Clone, Debug, Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase", from = "CompatibleAddressInfo")]
#[visit(type_attributes(serde::from))]
pub struct AddressInfo {
    pub username: Option<String>,
    pub host_id: HostId,
    pub bind_id: BindingId,
    /// Deprecated name of `bindId`, present only in what services read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub internal_port: Option<PortOrId>,
    pub scheme: Option<InternedString>,
    pub ssl_scheme: Option<InternedString>,
    pub suffix: String,
}

#[derive(Deserialize, VisitFields)]
#[serde(rename_all = "camelCase")]
struct CompatibleAddressInfo {
    username: Option<String>,
    host_id: HostId,
    #[serde(flatten)]
    bind_id: CompatibleBindId,
    scheme: Option<InternedString>,
    ssl_scheme: Option<InternedString>,
    suffix: String,
}

rpc_toolkit::reflect_ts!(CompatibleAddressInfo);

impl From<CompatibleAddressInfo> for AddressInfo {
    fn from(value: CompatibleAddressInfo) -> Self {
        Self {
            username: value.username,
            host_id: value.host_id,
            bind_id: value.bind_id.into(),
            internal_port: None,
            scheme: value.scheme,
            ssl_scheme: value.ssl_scheme,
            suffix: value.suffix,
        }
    }
}

rpc_toolkit::reflect_ts!(AddressInfo);
rpc_toolkit::ts_export!(AddressInfo, namespaces = [""]);

/// The single restricted service interface a port-range binding may export.
///
/// Unlike [`ServiceInterface`], a range interface is always `api`-typed and
/// carries no `masked` / `username` / `path` / `query` and no per-address
/// [`AddressInfo`] — its address is the host plus the range's external port
/// span, taken from the [`RangeBindInfo`](crate::net::host::binding::RangeBindInfo)
/// it lives under. `scheme` is an optional transport prefix (e.g. `tcp` for
/// bitcoin ZMQ endpoints); most ranges (coturn RTP, FTP data) omit it.
#[derive(Clone, Debug, Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct RangeServiceInterface {
    pub id: ServiceInterfaceId,
    pub name: String,
    pub description: String,
    pub scheme: Option<InternedString>,
}

rpc_toolkit::reflect_ts!(RangeServiceInterface);
rpc_toolkit::ts_export!(RangeServiceInterface, namespaces = [""]);

#[cfg(test)]
mod tests {
    use imbl_value::json;

    use super::*;

    fn address_info(binding: Value) -> Value {
        let mut value = json!({
            "username": null,
            "hostId": "peer",
            "scheme": null,
            "sslScheme": null,
            "suffix": "",
        });
        for (key, id) in binding.as_object().unwrap().iter() {
            value[&**key] = id.clone();
        }
        value
    }

    #[test]
    fn bindings_are_referenced_by_either_name_and_stored_under_one() {
        for (wire, id) in [
            (json!({ "bindId": "peer" }), "peer"),
            (json!({ "internalPort": 8333 }), "8333"),
            (json!({ "bindId": "peer", "internalPort": 8333 }), "peer"),
        ] {
            let stored: AddressInfo = from_value(address_info(wire.clone())).unwrap();
            assert_eq!(
                to_value(&stored).unwrap(),
                address_info(json!({ "bindId": id }))
            );
            let mut plugin = json!({
                "packageId": "bitcoind",
                "hostId": "peer",
                "ssl": false,
                "public": false,
                "hostname": "example.onion",
                "port": 8333,
            });
            for (key, id) in wire.as_object().unwrap().iter() {
                plugin[&**key] = id.clone();
            }
            let plugin: PluginHostnameInfo = from_value(plugin).unwrap();
            assert_eq!(plugin.bind_id, id.parse().unwrap());
        }
        assert!(from_value::<AddressInfo>(address_info(json!({}))).is_err());
    }

    #[test]
    fn services_read_both_names_of_a_binding() {
        for (id, legacy) in [("8333", json!(8333)), ("peer", json!("peer"))] {
            let interface = ServiceInterface {
                id: "peer".parse().unwrap(),
                name: "Peer".into(),
                description: String::new(),
                masked: false,
                address_info: from_value(address_info(json!({ "bindId": id }))).unwrap(),
                interface_type: ServiceInterfaceType::P2p,
                preferred_launcher_address: None,
            };
            let view = to_value(&interface.into_service_view()).unwrap();
            assert_eq!(view["addressInfo"]["bindId"], json!(id));
            assert_eq!(view["addressInfo"]["internalPort"], legacy);
        }
    }
}
