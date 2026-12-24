use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4};
use std::str::FromStr;

use clap::{Parser, ValueEnum};
use hickory_server::proto::rr::{Name, RecordType};
use imbl_value::InternedString;
use ipnet::{IpNet, Ipv4Net, Ipv6Net};
use rpc_toolkit::{Context, Empty, HandlerArgs, HandlerExt, ParentHandler, from_fn_async};
use serde::{Deserialize, Serialize};

use crate::context::CliContext;
use crate::db::model::public::NetworkInterfaceType;
use crate::net::dns_update::rfc2136::InjectedRecord;
use crate::net::forward::nft_rule;
use crate::net::port_map::pcp::hostname::canonical_hostname;
use crate::net::port_map::server::GatewayBackend;
use crate::net::transport::Transport;
use crate::prelude::*;
use crate::tunnel::context::TunnelContext;
use crate::tunnel::db::{DnsRecordEntry, PortForward, SniBackend, SniPool, TunnelDatabase};
use crate::tunnel::forward::address::ForwardAddress;
use crate::tunnel::forward::pcp::{sni_demux_error, sni_prepare_error};
use crate::tunnel::forward::pinhole;
use crate::tunnel::wg::{
    DnsConfig, WIREGUARD_INTERFACE_NAME, WgClientKind, WgConfig, WgSubnetClients, WgSubnetConfig,
};
use crate::tunnel::wg6;
use crate::util::serde::{HandlerExtSerde, display_serializable};

pub fn tunnel_api<C: Context>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "web",
            super::web::web_api::<C>().with_about("about.commands-tunnel-web"),
        )
        .subcommand(
            "db",
            super::db::db_api::<C>().with_about("about.commands-interact-with-db-dump-apply"),
        )
        .subcommand(
            "auth",
            super::auth::auth_api::<C>().with_about("about.add-or-remove-authorized-clients"),
        )
        .subcommand(
            "subnet",
            subnet_api::<C>().with_about("about.add-remove-or-modify-subnets"),
        )
        .subcommand(
            "device",
            device_api::<C>().with_about("about.add-remove-or-list-devices-in-subnets"),
        )
        .subcommand(
            "dns",
            dns_api::<C>().with_about("about.view-or-edit-injected-dns-records"),
        )
        .subcommand(
            "port-forward",
            ParentHandler::<C>::new()
                .subcommand(
                    "add",
                    from_fn_async(add_forward)
                        .with_metadata("sync_db", Value::Bool(true))
                        .no_display()
                        .with_about("about.add-new-port-forward")
                        .with_call_remote::<CliContext>(),
                )
                .subcommand(
                    "remove",
                    from_fn_async(remove_forward)
                        .with_metadata("sync_db", Value::Bool(true))
                        .no_display()
                        .with_about("about.remove-port-forward")
                        .with_call_remote::<CliContext>(),
                )
                .subcommand(
                    "update-label",
                    from_fn_async(update_forward_label)
                        .with_metadata("sync_db", Value::Bool(true))
                        .no_display()
                        .with_about("about.update-port-forward-label")
                        .with_call_remote::<CliContext>(),
                )
                .subcommand(
                    "set-enabled",
                    from_fn_async(set_forward_enabled)
                        .with_metadata("sync_db", Value::Bool(true))
                        .no_display()
                        .with_about("about.enable-or-disable-port-forward")
                        .with_call_remote::<CliContext>(),
                )
                .with_about("about.commands-port-forward"),
        )
        .subcommand(
            "pinhole",
            ParentHandler::<C>::new()
                .subcommand(
                    "add",
                    from_fn_async(add_pinhole)
                        .with_metadata("sync_db", Value::Bool(true))
                        .no_display()
                        .with_about("about.add-new-pinhole")
                        .with_call_remote::<CliContext>(),
                )
                .subcommand(
                    "remove",
                    from_fn_async(remove_pinhole)
                        .with_metadata("sync_db", Value::Bool(true))
                        .no_display()
                        .with_about("about.remove-pinhole")
                        .with_call_remote::<CliContext>(),
                )
                .subcommand(
                    "update-label",
                    from_fn_async(update_pinhole_label)
                        .with_metadata("sync_db", Value::Bool(true))
                        .no_display()
                        .with_about("about.update-pinhole-label")
                        .with_call_remote::<CliContext>(),
                )
                .subcommand(
                    "set-enabled",
                    from_fn_async(set_pinhole_enabled)
                        .with_metadata("sync_db", Value::Bool(true))
                        .no_display()
                        .with_about("about.enable-or-disable-pinhole")
                        .with_call_remote::<CliContext>(),
                )
                .with_about("about.commands-pinhole"),
        )
        .subcommand(
            "http-redirect",
            ParentHandler::<C>::new()
                .subcommand(
                    "list",
                    from_fn_async(list_http_redirects)
                        .with_display_serializable()
                        .with_about("about.list-http-redirects")
                        .with_call_remote::<CliContext>(),
                )
                .subcommand(
                    "set-enabled",
                    from_fn_async(set_http_redirect_enabled)
                        .with_metadata("sync_db", Value::Bool(true))
                        .no_display()
                        .with_about("about.enable-or-disable-http-redirect")
                        .with_call_remote::<CliContext>(),
                )
                .with_about("about.commands-http-redirect"),
        )
        .subcommand(
            "restart",
            from_fn_async(restart)
                .no_display()
                .with_about("about.restart-tunnel")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "update",
            ParentHandler::<C>::new()
                .subcommand(
                    "check",
                    from_fn_async(super::update::check_update)
                        .with_display_serializable()
                        .with_about("about.check-for-updates")
                        .with_call_remote::<CliContext>(),
                )
                .subcommand(
                    "apply",
                    from_fn_async(super::update::apply_update)
                        .with_display_serializable()
                        .with_about("about.apply-available-update")
                        .with_call_remote::<CliContext>(),
                )
                .with_about("about.commands-tunnel-update"),
        )
}

pub async fn restart(ctx: TunnelContext) -> Result<(), Error> {
    ctx.shutdown.send(Some(true)).ok();
    Ok(())
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct SubnetParams {
    subnet: Ipv4Net,
}

rpc_toolkit::reflect_ts!(SubnetParams);
rpc_toolkit::ts_export!(SubnetParams, namespaces = ["tunnel"]);

pub fn subnet_api<C: Context>() -> ParentHandler<C, SubnetParams> {
    ParentHandler::new()
        .subcommand(
            "add",
            from_fn_async(add_subnet)
                .with_metadata("sync_db", Value::Bool(true))
                .with_inherited(|a, _| a)
                .no_display()
                .with_about("about.add-new-subnet")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "remove",
            from_fn_async(remove_subnet)
                .with_metadata("sync_db", Value::Bool(true))
                .with_inherited(|a, _| a)
                .no_display()
                .with_about("about.remove-subnet")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "set-dns",
            from_fn_async(set_subnet_dns)
                .with_metadata("sync_db", Value::Bool(true))
                .with_inherited(|a, _| a)
                .no_display()
                .with_about("about.set-subnet-dns")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "set-wan",
            from_fn_async(set_subnet_wan)
                .with_metadata("sync_db", Value::Bool(true))
                .with_inherited(|a, _| a)
                .no_display()
                .with_about("about.set-subnet-wan")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "set-ipv6",
            from_fn_async(set_subnet_ipv6)
                .with_metadata("sync_db", Value::Bool(true))
                .with_inherited(|a, _| a)
                .no_display()
                .with_about("about.set-subnet-ipv6")
                .with_call_remote::<CliContext>(),
        )
}

pub fn device_api<C: Context>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "add",
            from_fn_async(add_device)
                .with_metadata("sync_db", Value::Bool(true))
                .no_display()
                .with_about("about.add-device-to-subnet")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "remove",
            from_fn_async(remove_device)
                .with_metadata("sync_db", Value::Bool(true))
                .no_display()
                .with_about("about.remove-device-from-subnet")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "list",
            from_fn_async(list_devices)
                .with_display_serializable()
                .with_custom_display_fn(|HandlerArgs { params, .. }, res| {
                    use prettytable::*;

                    if let Some(format) = params.format {
                        return display_serializable(format, res);
                    }

                    let mut table = Table::new();
                    table.add_row(row![bc => "NAME", "IP", "PUBLIC KEY"]);
                    for (ip, config) in res.clients.0 {
                        table.add_row(row![config.name, ip, config.key.verifying_key()]);
                    }

                    print_table(&table)?;

                    Ok(())
                })
                .with_about("about.list-devices-in-subnet")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "show-config",
            from_fn_async(show_config)
                .with_about("about.show-wireguard-configuration-for-device")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "rotate-keys",
            from_fn_async(rotate_keys)
                .with_metadata("sync_db", Value::Bool(true))
                .with_about("about.rotate-device-wireguard-keys")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "set-dns-injection",
            from_fn_async(set_dns_injection)
                .with_metadata("sync_db", Value::Bool(true))
                .no_display()
                .with_about("about.allow-or-deny-device-dns-injection")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "set-auto-port-forward",
            from_fn_async(set_auto_port_forward)
                .with_metadata("sync_db", Value::Bool(true))
                .no_display()
                .with_about("about.allow-or-deny-device-auto-port-forward")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "set-wan",
            from_fn_async(set_device_wan)
                .with_metadata("sync_db", Value::Bool(true))
                .no_display()
                .with_about("about.set-device-wan")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "set-kind",
            from_fn_async(set_device_kind)
                .with_metadata("sync_db", Value::Bool(true))
                .no_display()
                .with_about("about.promote-or-demote-device-kind")
                .with_call_remote::<CliContext>(),
        )
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct SetDnsInjectionParams {
    subnet: Ipv4Net,
    ip: Ipv4Addr,
    #[arg(long)]
    enabled: bool,
}

rpc_toolkit::reflect_ts!(SetDnsInjectionParams);
rpc_toolkit::ts_export!(SetDnsInjectionParams, namespaces = ["tunnel"]);

/// Allow/deny a device to inject DNS records via RFC 2136. Off by default: an
/// allowed device can add records its whole subnet resolves, so trust only.
/// Denying drops the records the device injected.
pub async fn set_dns_injection(
    ctx: TunnelContext,
    SetDnsInjectionParams {
        subnet,
        ip,
        enabled,
    }: SetDnsInjectionParams,
) -> Result<(), Error> {
    ctx.update_dns_injectors(|db| {
        db.as_wg_mut()
            .as_subnets_mut()
            .as_idx_mut(&subnet)
            .or_not_found(&subnet)?
            .as_clients_mut()
            .as_idx_mut(&ip)
            .or_not_found(&ip)?
            .as_allow_dns_injection_mut()
            .ser(&enabled)
    })
    .await
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct SetAutoPortForwardParams {
    subnet: Ipv4Net,
    ip: Ipv4Addr,
    #[arg(long)]
    enabled: bool,
}

rpc_toolkit::reflect_ts!(SetAutoPortForwardParams);
rpc_toolkit::ts_export!(SetAutoPortForwardParams, namespaces = ["tunnel"]);

/// Allow/deny a device to auto-create port forwards via PCP/IGD. Off by
/// default; paired with DNS injection under the gateway-autoconfig toggle.
/// `is_known_client` reads this live, so no cache to update here.
pub async fn set_auto_port_forward(
    ctx: TunnelContext,
    SetAutoPortForwardParams {
        subnet,
        ip,
        enabled,
    }: SetAutoPortForwardParams,
) -> Result<(), Error> {
    ctx.db
        .mutate(|db| {
            db.as_wg_mut()
                .as_subnets_mut()
                .as_idx_mut(&subnet)
                .or_not_found(&subnet)?
                .as_clients_mut()
                .as_idx_mut(&ip)
                .or_not_found(&ip)?
                .as_allow_auto_port_forward_mut()
                .ser(&enabled)
        })
        .await
        .result?;
    // Turning auto-forwarding off retires the device's existing automatic
    // forwards immediately, rather than waiting for their leases to lapse.
    if !enabled {
        crate::tunnel::forward::clear_for_peer(&ctx, ip, true).await?;
    }
    Ok(())
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct SetDeviceKindParams {
    subnet: Ipv4Net,
    ip: Ipv4Addr,
    #[arg(long, value_enum)]
    kind: WgClientKind,
}

rpc_toolkit::reflect_ts!(SetDeviceKindParams);
rpc_toolkit::ts_export!(SetDeviceKindParams, namespaces = ["tunnel"]);

/// Promote a device to Server or demote to Client. The role is sticky, but the
/// transition resets both capability flags to the kind's default (Server: both
/// on; Client: both off), since a Client has no autoconfig.
pub async fn set_device_kind(
    ctx: TunnelContext,
    SetDeviceKindParams { subnet, ip, kind }: SetDeviceKindParams,
) -> Result<(), Error> {
    let autoconfig = kind.defaults_to_autoconfig();
    ctx.update_dns_injectors(|db| {
        let client = db
            .as_wg_mut()
            .as_subnets_mut()
            .as_idx_mut(&subnet)
            .or_not_found(&subnet)?
            .as_clients_mut()
            .as_idx_mut(&ip)
            .or_not_found(&ip)?;
        client.as_kind_mut().ser(&kind)?;
        client.as_allow_dns_injection_mut().ser(&autoconfig)?;
        client.as_allow_auto_port_forward_mut().ser(&autoconfig)
    })
    .await?;
    // A device demoted to client no longer hosts anything, so drop every forward
    // it held (manual included), not just the automatic ones.
    if !autoconfig {
        crate::tunnel::forward::clear_for_peer(&ctx, ip, false).await?;
    }
    Ok(())
}

pub fn dns_api<C: Context>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "list",
            from_fn_async(list_dns_records)
                .with_display_serializable()
                .with_about("about.list-injected-dns-records")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "add",
            from_fn_async(add_dns_record)
                .with_metadata("sync_db", Value::Bool(true))
                .no_display()
                .with_about("about.add-or-replace-a-dns-record")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "remove",
            from_fn_async(remove_dns_record)
                .with_metadata("sync_db", Value::Bool(true))
                .no_display()
                .with_about("about.remove-a-dns-record")
                .with_call_remote::<CliContext>(),
        )
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct ListDnsRecordsParams {
    subnet: Ipv4Net,
}

rpc_toolkit::reflect_ts!(ListDnsRecordsParams);
rpc_toolkit::ts_export!(ListDnsRecordsParams, namespaces = ["tunnel"]);

pub async fn list_dns_records(
    ctx: TunnelContext,
    ListDnsRecordsParams { subnet }: ListDnsRecordsParams,
) -> Result<Vec<DnsRecordEntry>, Error> {
    Ok(ctx
        .dns_proxy
        .catalog(subnet)?
        .list()
        .iter()
        .map(DnsRecordEntry::from)
        .collect())
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct AddDnsRecordParams {
    subnet: Ipv4Net,
    name: String,
    #[serde(rename = "type")]
    #[arg(long = "type")]
    rtype: String,
    value: String,
    #[arg(long)]
    ttl: Option<u32>,
}

rpc_toolkit::reflect_ts!(AddDnsRecordParams);
rpc_toolkit::ts_export!(AddDnsRecordParams, namespaces = ["tunnel"]);

pub async fn add_dns_record(
    ctx: TunnelContext,
    AddDnsRecordParams {
        subnet,
        name,
        rtype,
        value,
        ttl,
    }: AddDnsRecordParams,
) -> Result<(), Error> {
    let record = InjectedRecord::from_parts(
        &name,
        &rtype,
        &value,
        ttl.unwrap_or(300),
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
    )?;
    ctx.dns_proxy.catalog(subnet)?.upsert(record);
    Ok(())
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct RemoveDnsRecordParams {
    subnet: Ipv4Net,
    name: String,
    #[serde(rename = "type")]
    #[arg(long = "type")]
    rtype: Option<String>,
}

rpc_toolkit::reflect_ts!(RemoveDnsRecordParams);
rpc_toolkit::ts_export!(RemoveDnsRecordParams, namespaces = ["tunnel"]);

pub async fn remove_dns_record(
    ctx: TunnelContext,
    RemoveDnsRecordParams {
        subnet,
        name,
        rtype,
    }: RemoveDnsRecordParams,
) -> Result<(), Error> {
    let mut fqdn = Name::from_utf8(&name).with_kind(ErrorKind::ParseUrl)?;
    fqdn.set_fqdn(true);
    let rtype = rtype
        .as_deref()
        .map(|s| RecordType::from_str(&s.to_ascii_uppercase()))
        .transpose()
        .with_kind(ErrorKind::InvalidRequest)?;
    ctx.dns_proxy.catalog(subnet)?.delete(&fqdn, rtype);
    Ok(())
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct AddSubnetParams {
    name: InternedString,
}

rpc_toolkit::reflect_ts!(AddSubnetParams);
rpc_toolkit::ts_export!(AddSubnetParams, namespaces = ["tunnel"]);

const MAX_NAME_LEN: usize = 64;

/// A device name becomes a comment line in its WireGuard config.
fn validate_name(name: &str) -> Result<(), Error> {
    if name.trim().is_empty()
        || name.chars().any(char::is_control)
        || name.chars().count() > MAX_NAME_LEN
    {
        return Err(Error::new(
            eyre!(t!("tunnel.api.invalid-name", max = MAX_NAME_LEN)),
            ErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

pub async fn add_subnet(
    ctx: TunnelContext,
    AddSubnetParams { name }: AddSubnetParams,
    SubnetParams { mut subnet }: SubnetParams,
) -> Result<(), Error> {
    validate_name(&name)?;
    if subnet.prefix_len() > 24 {
        return Err(Error::new(
            eyre!("invalid subnet"),
            ErrorKind::InvalidRequest,
        ));
    }
    let addr = subnet
        .hosts()
        .next()
        .ok_or_else(|| Error::new(eyre!("invalid subnet"), ErrorKind::InvalidRequest))?;
    subnet = Ipv4Net::new_assert(addr, subnet.prefix_len());
    ctx.update_wireguard(move |db| {
        let map = db.as_wg_mut().as_subnets_mut();
        if let Some(s) = map
            .keys()?
            .into_iter()
            .find(|s| s != &subnet && (s.contains(&subnet) || subnet.contains(s)))
        {
            return Err(Error::new(
                eyre!("{subnet} overlaps with existing subnet {s}"),
                ErrorKind::InvalidRequest,
            ));
        }
        map.upsert(&subnet, || {
            Ok(WgSubnetConfig::new(InternedString::default()))
        })?
        .as_name_mut()
        .ser(&name)
    })
    .await
}

pub async fn remove_subnet(
    ctx: TunnelContext,
    _: Empty,
    SubnetParams { subnet }: SubnetParams,
) -> Result<(), Error> {
    ctx.remove_clients_and_forwards(move |db| {
        db.as_wg_mut().as_subnets_mut().remove(&subnet)?;
        Ok(())
    })
    .await?;

    for iface in ctx.net_iface.peek(|i| {
        i.iter()
            .filter(|(_, info)| {
                info.ip_info.as_ref().map_or(false, |i| {
                    i.device_type != Some(NetworkInterfaceType::Loopback)
                })
            })
            .map(|(name, _)| name)
            .filter(|id| id.as_str() != WIREGUARD_INTERFACE_NAME)
            .cloned()
            .collect::<Vec<_>>()
    }) {
        let net = subnet.trunc();
        nft_rule(
            "postrouting",
            &format!("tunnel-masq-{net}-{iface}"),
            true,
            false,
            &format!("ip saddr {net} oifname \"{iface}\" masquerade"),
        )
        .await?;
    }

    Ok(())
}

/// Which upstream a subnet's DNS proxy forwards to. `Device`/`Custom` draw
/// their data from companion fields on [`SetSubnetDnsParams`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, VisitVariants, ValueEnum)]
#[serde(rename_all = "camelCase")]
pub enum DnsMode {
    Default,
    Device,
    Custom,
}

rpc_toolkit::reflect_ts!(DnsMode);

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct SetSubnetDnsParams {
    #[arg(long, help = "help.arg.dns-mode")]
    mode: DnsMode,
    /// The selected device's WireGuard IP; required when `mode` is `device`.
    #[arg(long, help = "help.arg.dns-device-ip")]
    device_ip: Option<Ipv4Addr>,
    /// Up to 3 upstream servers (bare IP or `ip:port`); used when `mode` is `custom`.
    #[arg(long = "server", action = clap::ArgAction::Append, help = "help.arg.dns-server")]
    servers: Vec<String>,
}

rpc_toolkit::reflect_ts!(SetSubnetDnsParams);
rpc_toolkit::ts_export!(SetSubnetDnsParams, namespaces = ["tunnel"]);

/// Parse a DNS upstream; a bare IP defaults to port 53.
fn parse_dns_server(s: &str) -> Result<SocketAddr, Error> {
    if let Ok(ip) = s.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, 53));
    }
    s.parse::<SocketAddr>().map_err(|_| {
        Error::new(
            eyre!("invalid DNS server `{s}` (expected an IP or IP:port)"),
            ErrorKind::InvalidRequest,
        )
    })
}

pub async fn set_subnet_dns(
    ctx: TunnelContext,
    SetSubnetDnsParams {
        mode,
        device_ip,
        servers,
    }: SetSubnetDnsParams,
    SubnetParams { subnet }: SubnetParams,
) -> Result<(), Error> {
    let dns = match mode {
        DnsMode::Default => DnsConfig::Default,
        DnsMode::Device => DnsConfig::Device {
            ip: device_ip.ok_or_else(|| {
                Error::new(
                    eyre!("device DNS requires --device-ip"),
                    ErrorKind::InvalidRequest,
                )
            })?,
        },
        DnsMode::Custom => {
            if servers.is_empty() || servers.len() > 3 {
                return Err(Error::new(
                    eyre!("custom DNS requires between 1 and 3 servers"),
                    ErrorKind::InvalidRequest,
                ));
            }
            DnsConfig::Custom {
                servers: servers
                    .iter()
                    .map(|s| parse_dns_server(s))
                    .collect::<Result<_, _>>()?,
            }
        }
    };

    ctx.update_dns_proxies(|db| {
        let subnet_model = db
            .as_wg_mut()
            .as_subnets_mut()
            .as_idx_mut(&subnet)
            .or_not_found(&subnet)?;
        if let DnsConfig::Device { ip } = &dns {
            if subnet_model.as_clients().as_idx(ip).is_none() {
                return Err(Error::new(
                    eyre!("no device with ip {ip} on subnet {subnet}"),
                    ErrorKind::InvalidRequest,
                ));
            }
        }
        subnet_model.as_dns_mut().ser(&dns)
    })
    .await
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct SetSubnetWanParams {
    #[arg(long)]
    wan_ip: Option<Ipv4Addr>,
}

rpc_toolkit::reflect_ts!(SetSubnetWanParams);
rpc_toolkit::ts_export!(SetSubnetWanParams, namespaces = ["tunnel"]);

/// Pin the WAN IP a subnet's egress SNATs to; `null` falls back to masquerade.
/// Per-device overrides still take precedence.
pub async fn set_subnet_wan(
    ctx: TunnelContext,
    SetSubnetWanParams { wan_ip }: SetSubnetWanParams,
    SubnetParams { subnet }: SubnetParams,
) -> Result<(), Error> {
    ctx.db
        .mutate(|db| {
            db.as_wg_mut()
                .as_subnets_mut()
                .as_idx_mut(&subnet)
                .or_not_found(&subnet)?
                .as_wan_ip_mut()
                .ser(&wan_ip)
        })
        .await
        .result?;
    ctx.resync_egress().await?;
    ctx.resync_forward_keys().await
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct SetSubnetIpv6Params {
    /// The routed IPv6 prefix delegated to this subnet (e.g. a /64 from Hetzner,
    /// a /56 from Linode). `null` disables IPv6 on the subnet.
    #[arg(long)]
    prefix: Option<Ipv6Net>,
}

rpc_toolkit::reflect_ts!(SetSubnetIpv6Params);
rpc_toolkit::ts_export!(SetSubnetIpv6Params, namespaces = ["tunnel"]);

/// Set (or, with `null`, clear) the routed IPv6 prefix delegated to a subnet.
/// Every host on the subnet (the server and each client) is assigned one global
/// `/128` out of it, and the WireGuard configs are re-rendered to carry them.
/// Validates that the server can actually route the prefix before persisting.
pub async fn set_subnet_ipv6(
    ctx: TunnelContext,
    SetSubnetIpv6Params { prefix }: SetSubnetIpv6Params,
    SubnetParams { subnet }: SubnetParams,
) -> Result<(), Error> {
    let prefix = prefix
        .map(|p| {
            let net = p.trunc();
            let addr = net.network();
            if addr.is_loopback()
                || addr.is_unspecified()
                || addr.is_multicast()
                || addr.is_unicast_link_local()
            {
                return Err(Error::new(
                    eyre!("{net} is not a usable routed prefix"),
                    ErrorKind::InvalidRequest,
                ));
            }
            Ok(net)
        })
        .transpose()?;

    if let Some(net) = prefix {
        // A delegated prefix is useless without working IPv6 egress: clients
        // would get a full-tunnel `::/0` that blackholes. Reject at set-time
        // (before mutating the DB) rather than silently handing out dead IPv6.
        if !crate::net::utils::has_ipv6_default_route().await? {
            return Err(Error::new(
                eyre!(
                    "this tunnel server has no IPv6 connectivity (no IPv6 default route); configure IPv6 on the server before delegating an IPv6 prefix"
                ),
                ErrorKind::Network,
            ));
        }

        // On-link prefixes are delivered via proxy-NDP (see `resync_v6`). A
        // prefix that is not on-link may still be a valid provider-routed
        // delegation (a /56 or /64 the VPS routes to this host), which we can't
        // verify locally — warn instead of rejecting, so we don't false-reject
        // valid routed delegations.
        let on_link = ctx.net_iface.peek(|ifaces| {
            for (id, info) in ifaces.iter() {
                if id.as_str() == WIREGUARD_INTERFACE_NAME {
                    continue;
                }
                let Some(ip) = info.ip_info.as_ref() else {
                    continue;
                };
                if ip.device_type == Some(NetworkInterfaceType::Loopback) {
                    continue;
                }
                for subnet in ip.subnets.iter() {
                    if let IpNet::V6(n) = subnet {
                        // Only a global address on the WAN link makes the prefix
                        // reachable on-link; exclude link-local / ULA / loopback.
                        if crate::net::utils::ipv6_is_local(n.addr()) {
                            continue;
                        }
                        let n = n.trunc();
                        if n.contains(&net) || net.contains(&n) {
                            return true;
                        }
                    }
                }
            }
            false
        });
        if !on_link {
            tracing::warn!(
                "prefix {net} is not on-link on any WAN interface; ensure your provider routes it to this host, otherwise clients will have no IPv6"
            );
        }
    }

    ctx.update_wireguard(move |db| {
        let subnet_model = db
            .as_wg_mut()
            .as_subnets_mut()
            .as_idx_mut(&subnet)
            .or_not_found(&subnet)?;
        if let Some(net) = prefix {
            let clients = subnet_model.as_clients().de()?;
            let hosts = std::iter::once(subnet.addr()).chain(clients.0.into_keys());
            if let Some((a, b, addr)) = wg6::first_v6_collision(net, hosts) {
                return Err(Error::new(
                    eyre!(
                        "prefix {net} is too small: {a} and {b} would both get IPv6 {addr}; give them IPs whose low bits differ, or use a larger prefix"
                    ),
                    ErrorKind::InvalidRequest,
                ));
            }
        }
        subnet_model.as_ipv6_mut().ser(&prefix)
    })
    .await
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct SetDeviceWanParams {
    subnet: Ipv4Net,
    ip: Ipv4Addr,
    #[arg(long)]
    wan_ip: Option<Ipv4Addr>,
}

rpc_toolkit::reflect_ts!(SetDeviceWanParams);
rpc_toolkit::ts_export!(SetDeviceWanParams, namespaces = ["tunnel"]);

/// Pin the WAN IP a device's egress SNATs to, overriding its subnet's `wan_ip`.
/// `null` falls back to the subnet rule / masquerade.
pub async fn set_device_wan(
    ctx: TunnelContext,
    SetDeviceWanParams { subnet, ip, wan_ip }: SetDeviceWanParams,
) -> Result<(), Error> {
    ctx.db
        .mutate(|db| {
            db.as_wg_mut()
                .as_subnets_mut()
                .as_idx_mut(&subnet)
                .or_not_found(&subnet)?
                .as_clients_mut()
                .as_idx_mut(&ip)
                .or_not_found(&ip)?
                .as_wan_ip_mut()
                .ser(&wan_ip)
        })
        .await
        .result?;
    ctx.resync_egress().await?;
    ctx.resync_forward_keys().await
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct AddDeviceParams {
    subnet: Ipv4Net,
    name: InternedString,
    ip: Option<Ipv4Addr>,
    /// Client (no autoconfig) or Server (gateway-autoconfig on by default).
    #[serde(default)]
    #[arg(long, value_enum, default_value = "client")]
    kind: WgClientKind,
}

rpc_toolkit::reflect_ts!(AddDeviceParams);
rpc_toolkit::ts_export!(AddDeviceParams, namespaces = ["tunnel"]);

pub async fn add_device(
    ctx: TunnelContext,
    AddDeviceParams {
        subnet,
        name,
        ip,
        kind,
    }: AddDeviceParams,
) -> Result<(), Error> {
    validate_name(&name)?;
    ctx.update_wireguard(move |db| {
        let subnet_model = db
            .as_wg_mut()
            .as_subnets_mut()
            .as_idx_mut(&subnet)
            .or_not_found(&subnet)?;
        let prefix = subnet_model.as_ipv6().de()?;
        subnet_model
            .as_clients_mut()
            .mutate(|WgSubnetClients(clients)| {
                let server_v4 = subnet.addr();
                let ip = if let Some(ip) = ip {
                    ip
                } else {
                    // The IPv6 pool can be exhausted before IPv4.
                    subnet
                        .hosts()
                        .find(|ip| {
                            !clients.contains_key(ip)
                                && *ip != server_v4
                                && prefix.map_or(true, |p| {
                                    wg6::v6_conflict(
                                        p,
                                        *ip,
                                        std::iter::once(server_v4).chain(clients.keys().copied()),
                                    )
                                    .is_none()
                                })
                        })
                        .ok_or_else(|| {
                            Error::new(
                                eyre!("no available ips in subnet"),
                                ErrorKind::InvalidRequest,
                            )
                        })?
                };

                if ip.octets()[3] == 0 || ip.octets()[3] == 255 {
                    return Err(Error::new(eyre!("invalid ip"), ErrorKind::InvalidRequest));
                }
                if ip == server_v4 {
                    return Err(Error::new(eyre!("invalid ip"), ErrorKind::InvalidRequest));
                }
                if !subnet.contains(&ip) {
                    return Err(Error::new(eyre!("ip not in subnet"), ErrorKind::InvalidRequest));
                }
                if let Some(p) = prefix {
                    let existing = std::iter::once(server_v4)
                        .chain(clients.keys().copied().filter(|c| *c != ip));
                    if let Some(conflict) = wg6::v6_conflict(p, ip, existing) {
                        let addr = wg6::host_v6(p, ip);
                        let with = if conflict == server_v4 {
                            "the tunnel itself".to_string()
                        } else {
                            format!("device {conflict}")
                        };
                        return Err(Error::new(
                            eyre!(
                                "device {ip} would take IPv6 {addr}, which collides with {with}; choose an IP whose low bits differ, or use a larger IPv6 prefix"
                            ),
                            ErrorKind::InvalidRequest,
                        ));
                    }
                }
                let client = clients
                    .entry(ip)
                    .or_insert_with(|| WgConfig::generate(name.clone(), kind));
                client.name = name;

                Ok(())
            })
    })
    .await
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct RemoveDeviceParams {
    subnet: Ipv4Net,
    ip: Ipv4Addr,
}

rpc_toolkit::reflect_ts!(RemoveDeviceParams);
rpc_toolkit::ts_export!(RemoveDeviceParams, namespaces = ["tunnel"]);

pub async fn remove_device(
    ctx: TunnelContext,
    RemoveDeviceParams { subnet, ip }: RemoveDeviceParams,
) -> Result<(), Error> {
    // Tear down the device's exposure (v4 forwards, SNI routes, v6 pinholes, and
    // their leases) before it's gone. `gc_forwards` below reclaims v4/SNI for any
    // departed client, but not v6 pinholes, so clear them here.
    crate::tunnel::forward::clear_for_peer(&ctx, ip, false).await?;
    ctx.remove_clients_and_forwards(move |db| {
        db.as_wg_mut()
            .as_subnets_mut()
            .as_idx_mut(&subnet)
            .or_not_found(&subnet)?
            .as_clients_mut()
            .remove(&ip)?
            .or_not_found(&ip)?;
        Ok(())
    })
    .await
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct ListDevicesParams {
    subnet: Ipv4Net,
}

rpc_toolkit::reflect_ts!(ListDevicesParams);
rpc_toolkit::ts_export!(ListDevicesParams, namespaces = ["tunnel"]);

pub async fn list_devices(
    ctx: TunnelContext,
    ListDevicesParams { subnet }: ListDevicesParams,
) -> Result<WgSubnetConfig, Error> {
    ctx.db
        .peek()
        .await
        .as_wg()
        .as_subnets()
        .as_idx(&subnet)
        .or_not_found(&subnet)?
        .de()
}

fn parse_endpoint_host(value: &str) -> Result<String, url::ParseError> {
    if let Ok(ip) = value.parse::<Ipv6Addr>() {
        Ok(format!("[{ip}]"))
    } else {
        url::Host::parse(value).map(|host| host.to_string())
    }
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct ShowConfigParams {
    subnet: Ipv4Net,
    ip: Ipv4Addr,
    /// Overrides the generated WireGuard endpoint without changing the WAN assignment.
    #[serde(default)]
    #[arg(long, value_name = "HOST", help = "help.arg.endpoint", value_parser = parse_endpoint_host)]
    endpoint: Option<String>,
    #[serde(rename = "__ConnectInfo_local_addr")]
    #[arg(skip)]
    #[visit(ts(skip))]
    local_addr: Option<SocketAddr>,
}

rpc_toolkit::reflect_ts!(ShowConfigParams);
rpc_toolkit::ts_export!(ShowConfigParams, namespaces = ["tunnel"]);

fn interface_wan(ctx: &TunnelContext) -> Option<IpAddr> {
    ctx.net_iface.peek(|i| {
        i.iter().find_map(|(_, info)| {
            info.ip_info
                .as_ref()
                .and_then(|ip_info| ip_info.wan_ip)
                .map(IpAddr::from)
        })
    })
}

pub async fn show_config(ctx: TunnelContext, params: ShowConfigParams) -> Result<String, Error> {
    let peek = ctx.db.peek().await;
    render_device_config(&peek, params, || interface_wan(&ctx))
}

/// Replaces a device's credentials without changing its addresses or forwarding rules.
/// A render error leaves the saved credentials unchanged. Success confirms live activation.
pub async fn rotate_keys(ctx: TunnelContext, params: ShowConfigParams) -> Result<String, Error> {
    let wan = interface_wan(&ctx);
    ctx.update_wireguard(move |db| rotate_device_config(db, params, wan))
        .await
}

fn rotate_device_config(
    db: &mut Model<TunnelDatabase>,
    params: ShowConfigParams,
    wan: Option<IpAddr>,
) -> Result<String, Error> {
    db.as_wg_mut()
        .as_subnets_mut()
        .as_idx_mut(&params.subnet)
        .or_not_found(&params.subnet)?
        .as_clients_mut()
        .as_idx_mut(&params.ip)
        .or_not_found(&params.ip)?
        .mutate(|client| {
            client.rotate_credentials();
            Ok(())
        })?;
    render_device_config(db, params, || wan)
}

fn render_device_config(
    peek: &Model<TunnelDatabase>,
    ShowConfigParams {
        subnet,
        ip,
        endpoint,
        local_addr,
    }: ShowConfigParams,
    interface_wan: impl FnOnce() -> Option<IpAddr>,
) -> Result<String, Error> {
    let wg = peek.as_wg();
    let subnet_model = wg.as_subnets().as_idx(&subnet).or_not_found(&subnet)?;
    let subnet_v6 = subnet_model.as_ipv6().de()?;
    let client = subnet_model
        .as_clients()
        .as_idx(&ip)
        .or_not_found(&ip)?
        .de()?;
    let port = wg.as_port().de()?;
    let server_addr = if let Some(endpoint) = endpoint {
        let host = parse_endpoint_host(&endpoint).map_err(|_| {
            Error::new(
                eyre!(t!("tunnel.api.invalid-endpoint")),
                ErrorKind::InvalidRequest,
            )
        })?;
        format!("{host}:{port}")
    } else {
        let wan_ip = if let Some(wan_ip) = match client.wan_ip {
            Some(ip) => Some(ip),
            None => subnet_model.as_wan_ip().de()?,
        } {
            if !crate::net::port_map::upnp::is_wan_candidate(wan_ip) {
                return Err(Error::new(
                    eyre!(t!("tunnel.api.endpoint-required", wan_ip = wan_ip)),
                    ErrorKind::InvalidRequest,
                ));
            }
            IpAddr::V4(wan_ip)
        } else if let Some(ip) = local_addr.map(|a| a.ip()).filter(|ip| {
            !ip.is_loopback()
                && !match ip {
                    IpAddr::V4(ipv4) => ipv4.is_private() || ipv4.is_link_local(),
                    IpAddr::V6(ipv6) => ipv6.is_unique_local() || ipv6.is_unicast_link_local(),
                }
        }) {
            ip
        } else if let Some(webserver) = peek.as_webserver().as_listen().de()? {
            webserver.ip()
        } else {
            interface_wan().or_not_found("a public IP address")?
        };
        SocketAddr::new(wan_ip, port).to_string()
    };
    Ok(client
        .client_config(
            ip,
            subnet,
            wg.as_key().de()?.verifying_key(),
            server_addr,
            subnet_v6
                .map(|p| Ipv6Net::new_assert(crate::tunnel::wg6::host_v6(p, ip), p.prefix_len())),
        )
        .to_string())
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct AddPortForwardParams {
    /// External (WAN) port to forward. The external IP is fixed to the target's
    /// WAN so return traffic stays symmetric.
    external_port: u16,
    target: SocketAddrV4,
    #[arg(long)]
    label: Option<String>,
    /// Hostnames to SNI-demux on the shared external port. Empty = normal DNAT.
    #[arg(long = "sni")]
    #[serde(default)]
    sni: Vec<String>,
    /// Number of contiguous ports to forward (a PCP PORT_SET range), counting up
    /// from both `external_port` and the target port. Defaults to 1. Not valid
    /// together with SNI demux.
    #[arg(long)]
    #[serde(default)]
    count: Option<u16>,
}

rpc_toolkit::reflect_ts!(AddPortForwardParams);
rpc_toolkit::ts_export!(AddPortForwardParams, namespaces = ["tunnel"]);

pub async fn add_forward(
    ctx: TunnelContext,
    AddPortForwardParams {
        external_port,
        target,
        label,
        sni,
        count,
    }: AddPortForwardParams,
) -> Result<(), Error> {
    let count = count.unwrap_or(1);
    if count == 0 {
        return Err(Error::new(
            eyre!("count must be at least 1"),
            ErrorKind::InvalidRequest,
        ));
    }

    let external_ip = ctx.external_ipv4(*target.ip()).await.ok_or_else(|| {
        Error::new(
            eyre!("no WAN IP available for device {}", target.ip()),
            ErrorKind::Network,
        )
    })?;
    let source = ForwardAddress::from(SocketAddrV4::new(external_ip, external_port));

    let covers_80 =
        external_port <= 80 && 80 <= external_port.saturating_add(count.saturating_sub(1));
    if covers_80 {
        let peek = ctx.db.peek().await;
        let disabled = peek.as_http_redirects().de()?.disabled;
        let public = crate::tunnel::redirect::public_ipv4s(&peek.as_gateways().de()?);
        if public.contains(&external_ip) && !disabled.contains(&external_ip) {
            return Err(Error::new(
                eyre!(
                    "port 80 on {external_ip} is used by the HTTP→HTTPS redirect; disable it first (Settings → HTTP Redirect, or `http-redirect set-enabled {external_ip}`)"
                ),
                ErrorKind::InvalidRequest,
            ));
        }
    }

    if !sni.is_empty() {
        if count > 1 {
            return Err(Error::new(
                eyre!("SNI demux does not support port ranges"),
                ErrorKind::InvalidRequest,
            ));
        }
        ctx.persist_sni_forward(source.address, target, &sni, None, false, label)
            .await?;
        return Ok(());
    }

    if external_port.checked_add(count - 1).is_none()
        || target.port().checked_add(count - 1).is_none()
    {
        return Err(Error::new(
            eyre!(
                "port range of {count} starting at {external_port} (-> {}) exceeds 65535",
                target.port(),
            ),
            ErrorKind::InvalidRequest,
        ));
    }

    let _guard = ctx.forward_write_lock.lock().await;
    ctx.db
        .mutate(|db| {
            db.as_webserver().de()?.check_plain_forward(source.address, count)?;
            db.as_port_forwards_mut().mutate(|pf| {
                if let Some(conflict) = pf.overlapping(source.clone(), count) {
                    return Err(Error::new(
                        eyre!(
                            "external ports {external_port}-{} overlap an existing forward at {conflict}",
                            external_port + count - 1,
                        ),
                        ErrorKind::InvalidRequest,
                    ));
                }
                if pf
                    .0
                    .insert(
                        source.clone(),
                        PortForward::Dnat {
                            target,
                            label: label.clone(),
                            enabled: true,
                            count,
                            auto: false,
                        },
                    )
                    .is_some()
                {
                    return Err(Error::new(
                        eyre!("Port forward from {source} already exists"),
                        ErrorKind::InvalidRequest,
                    ));
                }
                Ok(())
            })
        })
        .await
        .result?;

    // Install the dataplane forward; roll back the reservation on failure.
    let prefix = crate::tunnel::forward::igd::prefix_for(&ctx, target.ip()).await;
    let rc = match ctx
        .forward
        .add_forward_range(
            source.address,
            target,
            count,
            prefix,
            None,
            source.transport.clone(),
        )
        .await
    {
        Ok(rc) => rc,
        Err(e) => {
            ctx.db
                .mutate(|db| {
                    db.as_port_forwards_mut().mutate(|pf| {
                        pf.0.remove(&source);
                        Ok(())
                    })
                })
                .await
                .result
                .ok();
            return Err(e);
        }
    };
    ctx.active_forwards.mutate(|m| {
        m.insert(source, rc);
    });

    Ok(())
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct RemovePortForwardParams {
    source: ForwardAddress,
    /// Remove a single SNI route on `source`; omit to remove the whole forward.
    #[arg(long)]
    #[serde(default)]
    hostname: Option<String>,
    /// Remove only this device's SNI backend; without `hostname`, its fallback backend.
    #[arg(long)]
    #[serde(default)]
    backend: Option<Ipv4Addr>,
}

rpc_toolkit::reflect_ts!(RemovePortForwardParams);
rpc_toolkit::ts_export!(RemovePortForwardParams, namespaces = ["tunnel"]);

pub async fn remove_forward(
    ctx: TunnelContext,
    RemovePortForwardParams {
        source,
        hostname,
        backend,
    }: RemovePortForwardParams,
) -> Result<(), Error> {
    let selection = SniSelection::from_options(hostname, backend);
    let _guard = ctx.forward_write_lock.lock().await;
    let sources = ctx
        .db
        .peek()
        .await
        .as_port_forwards()
        .de()?
        .operation_keys(source);
    for source in sources {
        remove_forward_at(&ctx, source, selection.as_ref()).await?;
    }
    Ok(())
}

async fn remove_forward_at(
    ctx: &TunnelContext,
    source: ForwardAddress,
    selection: Option<&SniSelection>,
) -> Result<(), Error> {
    let entry = ctx
        .db
        .peek()
        .await
        .as_port_forwards()
        .de()?
        .0
        .remove(&source);
    match entry {
        Some(entry @ PortForward::Sni { .. }) => {
            for (host, pool) in entry.sni_pools() {
                if selection.is_some_and(|selected| selected.hostname() != host) {
                    continue;
                }
                let host = host.map(str::to_owned);
                for target in pool.targets().filter(|target| {
                    selection.is_none_or(|selected| selected.matches_device(target.ip()))
                }) {
                    match &host {
                        Some(host) => {
                            ctx.remove_sni_routes_locked(
                                source.address,
                                target,
                                std::slice::from_ref(host),
                                false,
                            )
                            .await;
                        }
                        None => ctx.remove_sni_fallback_locked(source.address, target).await,
                    }
                }
            }
            Ok(())
        }
        Some(PortForward::Dnat { .. }) => {
            SniSelection::check_plain(selection, &source)?;
            ctx.db
                .mutate(|db| db.as_port_forwards_mut().remove(&source))
                .await
                .result?;
            if let Some(rc) = ctx.active_forwards.mutate(|m| m.remove(&source)) {
                drop(rc);
                ctx.forward.gc().await?;
            }
            Ok(())
        }
        None => Ok(()),
    }
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct UpdatePortForwardLabelParams {
    source: ForwardAddress,
    label: Option<String>,
    /// Label a single SNI route on `source`; omit to label the DNAT forward.
    #[arg(long)]
    #[serde(default)]
    hostname: Option<String>,
    /// Label only this device's SNI backend; without `hostname`, its fallback backend.
    #[arg(long)]
    #[serde(default)]
    backend: Option<Ipv4Addr>,
}

rpc_toolkit::reflect_ts!(UpdatePortForwardLabelParams);
rpc_toolkit::ts_export!(UpdatePortForwardLabelParams, namespaces = ["tunnel"]);

pub async fn update_forward_label(
    ctx: TunnelContext,
    UpdatePortForwardLabelParams {
        source,
        label,
        hostname,
        backend,
    }: UpdatePortForwardLabelParams,
) -> Result<(), Error> {
    let selection = SniSelection::from_options(hostname, backend);
    let _guard = ctx.forward_write_lock.lock().await;
    let sources = ctx
        .db
        .peek()
        .await
        .as_port_forwards()
        .de()?
        .operation_keys(source);
    for source in sources {
        update_forward_label_at(&ctx, source, label.clone(), selection.as_ref()).await?;
    }
    Ok(())
}

async fn update_forward_label_at(
    ctx: &TunnelContext,
    source: ForwardAddress,
    label: Option<String>,
    selection: Option<&SniSelection>,
) -> Result<(), Error> {
    ctx.db
        .mutate(|db| {
            db.as_port_forwards_mut().mutate(|pf| {
                let entry = pf.0.get_mut(&source).ok_or_else(|| {
                    Error::new(
                        eyre!("Port forward from {source} not found"),
                        ErrorKind::NotFound,
                    )
                })?;
                match entry {
                    PortForward::Dnat { label: l, .. } => {
                        SniSelection::check_plain(selection, &source)?;
                        *l = label;
                        Ok(())
                    }
                    PortForward::Sni { routes, fallback } => SniSelection::require(selection)?
                        .update_backends(routes, fallback, &source, |backend| {
                            backend.label = label.clone();
                        })
                        .map(|_| ()),
                }
            })
        })
        .await
        .result
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct SetPortForwardEnabledParams {
    source: ForwardAddress,
    #[arg(long)]
    enabled: bool,
    /// Toggle a single SNI route on `source`; omit for a DNAT forward.
    #[arg(long)]
    #[serde(default)]
    hostname: Option<String>,
    /// Toggle only this device's SNI backend; without `hostname`, its fallback backend.
    #[arg(long)]
    #[serde(default)]
    backend: Option<Ipv4Addr>,
}

rpc_toolkit::reflect_ts!(SetPortForwardEnabledParams);
rpc_toolkit::ts_export!(SetPortForwardEnabledParams, namespaces = ["tunnel"]);

enum ForwardToggle {
    Dnat {
        target: SocketAddrV4,
        count: u16,
    },
    Sni {
        selection: SniSelection,
        targets: Vec<SocketAddrV4>,
    },
}

#[derive(Clone)]
enum SniSelection {
    Hostname {
        name: String,
        device: Option<Ipv4Addr>,
    },
    Fallback(Ipv4Addr),
}

impl SniSelection {
    fn from_options(hostname: Option<String>, backend: Option<Ipv4Addr>) -> Option<Self> {
        match hostname {
            Some(name) => Some(Self::Hostname {
                name: canonical_hostname(&name),
                device: backend,
            }),
            None => backend.map(Self::Fallback),
        }
    }

    fn require(selection: Option<&Self>) -> Result<&Self, Error> {
        selection.ok_or_else(|| {
            Error::new(
                eyre!(t!("tunnel.api.sni-backend-selector-required")),
                ErrorKind::InvalidRequest,
            )
        })
    }

    fn check_plain(selection: Option<&Self>, source: &ForwardAddress) -> Result<(), Error> {
        if selection.is_some() {
            return Err(Error::new(
                eyre!(t!("tunnel.forward.pcp.not-sni-port", source = source)),
                ErrorKind::InvalidRequest,
            ));
        }
        Ok(())
    }

    fn hostname(&self) -> Option<&str> {
        match self {
            Self::Hostname { name, .. } => Some(name),
            Self::Fallback(_) => None,
        }
    }

    fn matches_device(&self, ip: &Ipv4Addr) -> bool {
        match self {
            Self::Hostname { device, .. } => device.is_none_or(|device| device == *ip),
            Self::Fallback(device) => device == ip,
        }
    }

    fn require_targets(
        source: &ForwardAddress,
        targets: Vec<SocketAddrV4>,
    ) -> Result<Vec<SocketAddrV4>, Error> {
        if targets.is_empty() {
            return Err(Error::new(
                eyre!(t!("tunnel.api.sni-backend-not-found", source = source)),
                ErrorKind::NotFound,
            ));
        }
        Ok(targets)
    }

    fn targets(
        &self,
        routes: &BTreeMap<String, SniPool>,
        fallback: &SniPool,
        source: &ForwardAddress,
    ) -> Result<Vec<SocketAddrV4>, Error> {
        let pool = match self.hostname() {
            Some(hostname) => routes.get(hostname),
            None => Some(fallback),
        };
        Self::require_targets(
            source,
            pool.into_iter()
                .flat_map(SniPool::targets)
                .filter(|target| self.matches_device(target.ip()))
                .collect(),
        )
    }

    fn update_backends(
        &self,
        routes: &mut BTreeMap<String, SniPool>,
        fallback: &mut SniPool,
        source: &ForwardAddress,
        change: impl Fn(&mut SniBackend),
    ) -> Result<Vec<SocketAddrV4>, Error> {
        let pool = match self.hostname() {
            Some(hostname) => routes.get_mut(hostname),
            None => Some(fallback),
        };
        let targets = pool
            .into_iter()
            .flat_map(|pool| pool.0.iter_mut())
            .filter(|(device, _)| self.matches_device(device))
            .map(|(&device, backend)| {
                change(backend);
                SocketAddrV4::new(device, backend.port)
            })
            .collect();
        Self::require_targets(source, targets)
    }
}

fn update_forward_enabled(
    db: &mut Model<TunnelDatabase>,
    source: ForwardAddress,
    enabled: bool,
    selection: Option<&SniSelection>,
) -> Result<ForwardToggle, Error> {
    let web = db.as_webserver().de()?;
    db.as_port_forwards_mut().mutate(|pf| {
        let entry = pf.0.get_mut(&source).ok_or_else(|| {
            Error::new(
                eyre!("Port forward from {source} not found"),
                ErrorKind::NotFound,
            )
        })?;
        match entry {
            PortForward::Dnat {
                enabled: e,
                target,
                count,
                ..
            } => {
                SniSelection::check_plain(selection, &source)?;
                if enabled && source.transport != Transport::udp() {
                    web.check_plain_forward(source.address, *count)?;
                }
                *e = enabled;
                Ok(ForwardToggle::Dnat {
                    target: *target,
                    count: *count,
                })
            }
            PortForward::Sni { routes, fallback } => {
                let selection = SniSelection::require(selection)?.clone();
                if enabled && selection.hostname().is_none() {
                    web.check_plain_forward(source.address, 1)?;
                }
                let targets = selection.update_backends(routes, fallback, &source, |selected| {
                    selected.enabled = enabled
                })?;
                Ok(ForwardToggle::Sni { selection, targets })
            }
        }
    })
}

pub async fn set_forward_enabled(
    ctx: TunnelContext,
    SetPortForwardEnabledParams {
        source,
        enabled,
        hostname,
        backend,
    }: SetPortForwardEnabledParams,
) -> Result<(), Error> {
    let selection = SniSelection::from_options(hostname, backend);
    tokio::spawn(async move {
        let _guard = ctx.forward_write_lock.lock().await;
        let sources = ctx
            .db
            .peek()
            .await
            .as_port_forwards()
            .de()?
            .operation_keys(source);
        for source in sources {
            set_forward_enabled_at(&ctx, source, enabled, selection.as_ref()).await?;
        }
        Ok(())
    })
    .await
    .with_kind(ErrorKind::Unknown)?
}

async fn set_forward_enabled_at(
    ctx: &TunnelContext,
    source: ForwardAddress,
    enabled: bool,
    selection: Option<&SniSelection>,
) -> Result<(), Error> {
    if enabled {
        let db = ctx.db.peek().await;
        if let Some(PortForward::Sni { routes, fallback }) =
            db.as_port_forwards().de()?.0.get(&source)
        {
            let selection = SniSelection::require(selection)?;
            if selection.hostname().is_none() {
                db.as_webserver()
                    .de()?
                    .check_plain_forward(source.address, 1)?;
            }
            let targets = selection.targets(routes, fallback, &source)?;
            return enable_sni_pool(ctx, &source, selection, targets).await;
        }
    }

    let toggle = ctx
        .db
        .mutate(|db| update_forward_enabled(db, source.clone(), enabled, selection))
        .await
        .result?;

    match toggle {
        ForwardToggle::Dnat { target, count } => {
            if enabled {
                let prefix = crate::tunnel::forward::igd::prefix_for(&ctx, target.ip()).await;
                let rc = ctx
                    .forward
                    .add_forward_range(
                        source.address,
                        target,
                        count,
                        prefix,
                        None,
                        source.transport.clone(),
                    )
                    .await?;
                ctx.active_forwards.mutate(|m| {
                    m.insert(source, rc);
                });
            } else if let Some(rc) = ctx.active_forwards.mutate(|m| m.remove(&source)) {
                drop(rc);
                ctx.forward.gc().await?;
            }
        }
        ForwardToggle::Sni { selection, targets } => {
            let host = selection.hostname().map(str::to_owned);
            for target in targets {
                match &host {
                    Some(host) => ctx.sni.unregister(
                        *source.ip(),
                        source.port(),
                        std::slice::from_ref(host),
                        target,
                    ),
                    None => ctx
                        .sni
                        .unregister_fallback(*source.ip(), source.port(), target),
                }
            }
        }
    }

    Ok(())
}

/// Publishes enabled SNI backends only after the demux admits them.
async fn enable_sni_pool(
    ctx: &TunnelContext,
    source: &ForwardAddress,
    selection: &SniSelection,
    targets: Vec<SocketAddrV4>,
) -> Result<(), Error> {
    ctx.sni.prepare().await.map_err(sni_prepare_error)?;
    let host = selection.hostname().map(str::to_owned);
    let mut registrations = Vec::new();
    let applied = async {
        for target in targets {
            let registration = match &host {
                Some(host) => ctx.sni.join_transaction(
                    *source.ip(),
                    source.port(),
                    std::slice::from_ref(host),
                    target,
                    None,
                ),
                None => ctx
                    .sni
                    .join_fallback_transaction(*source.ip(), source.port(), target),
            };
            registrations.push(
                registration
                    .map_err(|code| sni_demux_error(source.address, host.as_deref(), code))?,
            );
        }
        ctx.db
            .mutate(|db| update_forward_enabled(db, source.clone(), true, Some(selection)))
            .await
            .result
            .map(|_| ())
    }
    .await;
    if applied.is_err() {
        for registration in registrations {
            ctx.sni.rollback(registration);
        }
    }
    applied
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct AddPinholeParams {
    /// The client's global IPv6 (GUA) to expose. Must be an address this tunnel
    /// delegates to a client — its subnet needs an IPv6 prefix.
    gua: Ipv6Addr,
    /// External port opened on the GUA.
    external_port: u16,
    /// Destination port on the GUA. Omit for a pure pinhole (no NAT, internal ==
    /// external); set a different value for a port remap (e.g. 80 -> 443).
    #[arg(long)]
    #[serde(default)]
    internal_port: Option<u16>,
    #[arg(long)]
    label: Option<String>,
    /// Number of contiguous ports, counting up from external/internal. Default 1.
    #[arg(long)]
    #[serde(default)]
    count: Option<u16>,
}

rpc_toolkit::reflect_ts!(AddPinholeParams);
rpc_toolkit::ts_export!(AddPinholeParams, namespaces = ["tunnel"]);

pub async fn add_pinhole(
    ctx: TunnelContext,
    AddPinholeParams {
        gua,
        external_port,
        internal_port,
        label,
        count,
    }: AddPinholeParams,
) -> Result<(), Error> {
    let count = count.unwrap_or(1);
    if count == 0 {
        return Err(Error::new(
            eyre!("count must be at least 1"),
            ErrorKind::InvalidRequest,
        ));
    }
    let internal = internal_port.unwrap_or(external_port);
    if external_port == 0 || internal == 0 {
        return Err(Error::new(
            eyre!("ports must be non-zero"),
            ErrorKind::InvalidRequest,
        ));
    }
    if external_port.checked_add(count - 1).is_none() || internal.checked_add(count - 1).is_none() {
        return Err(Error::new(
            eyre!("port range of {count} exceeds 65535"),
            ErrorKind::InvalidRequest,
        ));
    }
    if !pinhole::is_known_gua(&ctx, gua).await {
        return Err(Error::new(
            eyre!("{gua} is not a client address on any IPv6-enabled subnet"),
            ErrorKind::InvalidRequest,
        ));
    }
    pinhole::add_pinhole(
        &ctx,
        gua,
        external_port,
        internal,
        count,
        label,
        false,
        Transport::default(),
    )
    .await
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct RemovePinholeParams {
    gua: Ipv6Addr,
    external_port: u16,
    #[arg(skip)]
    #[serde(default)]
    transport: Transport,
}

rpc_toolkit::reflect_ts!(RemovePinholeParams);
rpc_toolkit::ts_export!(RemovePinholeParams, namespaces = ["tunnel"]);

pub async fn remove_pinhole(
    ctx: TunnelContext,
    RemovePinholeParams {
        gua,
        external_port,
        transport,
    }: RemovePinholeParams,
) -> Result<(), Error> {
    pinhole::remove_pinhole(&ctx, gua, external_port, false, transport).await;
    Ok(())
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct UpdatePinholeLabelParams {
    gua: Ipv6Addr,
    external_port: u16,
    label: Option<String>,
    #[arg(skip)]
    #[serde(default)]
    transport: Transport,
}

rpc_toolkit::reflect_ts!(UpdatePinholeLabelParams);
rpc_toolkit::ts_export!(UpdatePinholeLabelParams, namespaces = ["tunnel"]);

pub async fn update_pinhole_label(
    ctx: TunnelContext,
    UpdatePinholeLabelParams {
        gua,
        external_port,
        label,
        transport,
    }: UpdatePinholeLabelParams,
) -> Result<(), Error> {
    pinhole::set_pinhole_label(&ctx, gua, external_port, label, transport).await
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct SetPinholeEnabledParams {
    gua: Ipv6Addr,
    external_port: u16,
    #[arg(long)]
    enabled: bool,
    #[arg(skip)]
    #[serde(default)]
    transport: Transport,
}

rpc_toolkit::reflect_ts!(SetPinholeEnabledParams);
rpc_toolkit::ts_export!(SetPinholeEnabledParams, namespaces = ["tunnel"]);

pub async fn set_pinhole_enabled(
    ctx: TunnelContext,
    SetPinholeEnabledParams {
        gua,
        external_port,
        enabled,
        transport,
    }: SetPinholeEnabledParams,
) -> Result<(), Error> {
    pinhole::set_pinhole_enabled(&ctx, gua, external_port, enabled, transport).await
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct SetHttpRedirectEnabledParams {
    /// The public IPv4 whose default-on port-80 HTTP→HTTPS redirect to toggle.
    ip: Ipv4Addr,
    #[arg(long)]
    enabled: bool,
}

rpc_toolkit::reflect_ts!(SetHttpRedirectEnabledParams);
rpc_toolkit::ts_export!(SetHttpRedirectEnabledParams, namespaces = ["tunnel"]);

/// Turn the port-80 HTTP→HTTPS redirect on or off for one public IPv4. The
/// listener set is reconciled reactively from the db, so the dataplane follows
/// this write without a restart.
pub async fn set_http_redirect_enabled(
    ctx: TunnelContext,
    SetHttpRedirectEnabledParams { ip, enabled }: SetHttpRedirectEnabledParams,
) -> Result<(), Error> {
    // The redirect and a port-80 forward are mutually exclusive: refuse to
    // enable the redirect while port 80 is forwarded, so the two are never both
    // active. The user deletes the forward first.
    if enabled {
        let forwards = ctx.db.peek().await.as_port_forwards().de()?;
        if forwards.occupied(SocketAddrV4::new(ip, crate::tunnel::redirect::HTTP_PORT)) {
            return Err(Error::new(
                eyre!(
                    "port 80 on {ip} is forwarded; delete that port forward before enabling the HTTP→HTTPS redirect"
                ),
                ErrorKind::InvalidRequest,
            ));
        }
    }
    ctx.db
        .mutate(|db| {
            db.as_http_redirects_mut().mutate(|redirects| {
                if enabled {
                    redirects.disabled.remove(&ip);
                } else {
                    redirects.disabled.insert(ip);
                }
                Ok(())
            })
        })
        .await
        .result
}

#[derive(Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct HttpRedirectStatus {
    ip: Ipv4Addr,
    /// Whether the redirect is on for this IP (default true).
    enabled: bool,
    /// Whether a port-forward already occupies port 80 on this IP, in which case
    /// the redirect yields and does not bind.
    forwarded: bool,
}

rpc_toolkit::reflect_ts!(HttpRedirectStatus);
rpc_toolkit::ts_export!(HttpRedirectStatus, namespaces = ["tunnel"]);

/// The port-80 HTTP→HTTPS redirect status of every public IPv4 this host holds.
pub async fn list_http_redirects(ctx: TunnelContext) -> Result<Vec<HttpRedirectStatus>, Error> {
    let peek = ctx.db.peek().await;
    let disabled = peek.as_http_redirects().de()?.disabled;
    let forwards = peek.as_port_forwards().de()?;
    let gateways = peek.as_gateways().de()?;
    Ok(crate::tunnel::redirect::public_ipv4s(&gateways)
        .into_iter()
        .map(|ip| HttpRedirectStatus {
            enabled: !disabled.contains(&ip),
            forwarded: forwards.occupied(SocketAddrV4::new(ip, crate::tunnel::redirect::HTTP_PORT)),
            ip,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_reject_control_characters_blanks_and_overlong_input() {
        for name in [
            "Phone",
            "My Phone",
            "Téléphone",
            "x".repeat(MAX_NAME_LEN).as_str(),
        ] {
            assert!(validate_name(name).is_ok(), "{name:?}");
        }
        for name in [
            "",
            "   ",
            "Phone\nPostUp = id",
            "Phone\rPostUp = id",
            "Phone\u{0}",
            "Phone\u{85}",
            "x".repeat(MAX_NAME_LEN + 1).as_str(),
        ] {
            assert!(validate_name(name).is_err(), "{name:?}");
        }
    }

    fn config_fixture(
        device_wan: Option<&str>,
        subnet_wan: Option<&str>,
    ) -> super::super::db::TunnelDatabase {
        let mut db = super::super::db::TunnelDatabase::default();
        let mut subnet = WgSubnetConfig::default();
        subnet.wan_ip = subnet_wan.map(|ip| ip.parse().unwrap());
        subnet.ipv6 = Some("2001:db8:abcd::/64".parse().unwrap());
        let mut client = WgConfig::generate("Device".into(), WgClientKind::Client);
        client.wan_ip = device_wan.map(|ip| ip.parse().unwrap());
        subnet
            .clients
            .0
            .insert("10.59.0.2".parse().unwrap(), client);
        db.wg
            .subnets
            .0
            .insert("10.59.0.1/24".parse().unwrap(), subnet);
        db.webserver.listen = Some("8.8.4.4:443".parse().unwrap());
        db
    }

    fn config_params(endpoint: Option<&str>, local: Option<&str>) -> ShowConfigParams {
        ShowConfigParams {
            subnet: "10.59.0.1/24".parse().unwrap(),
            ip: "10.59.0.2".parse().unwrap(),
            endpoint: endpoint.map(str::to_owned),
            local_addr: local.map(|addr| addr.parse().unwrap()),
        }
    }

    #[tokio::test]
    async fn rotation_replaces_only_the_selected_devices_credentials() {
        let mut initial = config_fixture(Some("9.9.9.9"), None);
        let endpoint = Some("vpn.example.com");
        let params = config_params(endpoint, None);
        let (subnet, ip) = (params.subnet, params.ip);
        let clients = &mut initial.wg.subnets.0.get_mut(&subnet).unwrap().clients.0;
        let client = clients.get_mut(&ip).unwrap();
        client.kind = WgClientKind::Server;
        client.allow_dns_injection = true;
        clients.insert(
            "10.59.0.3".parse().unwrap(),
            WgConfig::generate("Other device".into(), WgClientKind::Client),
        );
        initial.port_forwards.0.insert(
            "9.9.9.9:443".parse().unwrap(),
            PortForward::Dnat {
                target: SocketAddrV4::new(ip, 8443),
                label: None,
                enabled: true,
                count: 1,
                auto: false,
            },
        );
        initial.pinholes6.0.insert(
            "[2001:db8:abcd::a3b:2]:443".parse().unwrap(),
            super::super::db::Pinhole {
                label: None,
                enabled: true,
                count: 1,
                internal_port: None,
                auto: false,
            },
        );
        let (_temp, ctx) = TunnelContext::for_test(initial).await;
        let mut expected = ctx.db.peek().await.de().unwrap();
        let config = ctx
            .db
            .mutate(|db| rotate_device_config(db, params, None))
            .await
            .result
            .unwrap();
        let saved = ctx.db.peek().await.de().unwrap();
        let rotated = &saved.wg.subnets.0[&subnet].clients.0[&ip];
        let old = expected
            .wg
            .subnets
            .0
            .get_mut(&subnet)
            .unwrap()
            .clients
            .0
            .get_mut(&ip)
            .unwrap();
        assert!(old.key.verifying_key().as_bytes() != rotated.key.verifying_key().as_bytes());
        assert!(old.psk.0 != rotated.psk.0);
        old.key = rotated.key.clone();
        old.psk = rotated.psk;
        assert!(serde_json::to_value(expected).unwrap() == serde_json::to_value(saved).unwrap());
        let retrieved = show_config(ctx, config_params(endpoint, None))
            .await
            .unwrap();
        assert!(config == retrieved);
    }

    #[tokio::test]
    async fn rotation_with_an_unusable_endpoint_leaves_the_database_unchanged() {
        let (_temp, ctx) = TunnelContext::for_test(config_fixture(Some("192.168.1.2"), None)).await;
        let before = ctx.db.dump(&patch_db::json_ptr::ROOT).await;
        for endpoint in [None, Some("http://vpn.example.com")] {
            let error = ctx
                .db
                .mutate(|db| rotate_device_config(db, config_params(endpoint, None), None))
                .await
                .result
                .unwrap_err();
            assert_eq!(error.kind, ErrorKind::InvalidRequest);
        }
        let after = ctx.db.dump(&patch_db::json_ptr::ROOT).await;
        assert_eq!(before.id, after.id);
        assert!(before.value == after.value);
    }

    #[test]
    fn show_config_explicit_endpoint_is_render_only() {
        for (device, subnet) in [
            (Some("10.0.0.2"), Some("9.9.9.9")),
            (None, Some("192.168.1.2")),
            (Some("9.9.9.9"), None),
            (None, None),
        ] {
            let snapshot = Model::new(&config_fixture(device, subnet)).unwrap();
            let before = snapshot.de().unwrap();
            let baseline =
                render_device_config(&snapshot, config_params(Some("1.1.1.1"), None), || {
                    panic!("unexpected discovery")
                })
                .unwrap();
            for (endpoint, socket) in [
                ("8.8.8.8", "8.8.8.8:51820"),
                ("2606:4700:4700::1111", "[2606:4700:4700::1111]:51820"),
                ("[2606:4700:4700::1111]", "[2606:4700:4700::1111]:51820"),
                ("10.0.0.3", "10.0.0.3:51820"),
                ("fd00::1", "[fd00::1]:51820"),
                ("vpn.example.com", "vpn.example.com:51820"),
            ] {
                let output = render_device_config(
                    &snapshot,
                    config_params(Some(endpoint), Some("9.9.9.9:80")),
                    || panic!("unexpected discovery"),
                )
                .unwrap();
                assert_eq!(
                    output,
                    baseline.replace("Endpoint = 1.1.1.1:51820", &format!("Endpoint = {socket}"))
                );
                assert!(output.contains(&format!("Endpoint = {socket}")));
                assert!(output.contains("Address = 10.59.0.2/24, 2001:db8:abcd::a3b:2/64"));
                assert!(output.contains("DNS = 10.59.0.1"));
            }
            assert_eq!(
                serde_json::to_value(before).unwrap(),
                serde_json::to_value(snapshot.de().unwrap()).unwrap()
            );
        }
    }

    #[test]
    fn show_config_endpoint_keeps_server_port_and_rejects_invalid_hosts() {
        let mut db = config_fixture(Some("10.0.0.2"), None);
        db.wg.port = 41999;
        let snapshot = Model::new(&db).unwrap();
        let output = render_device_config(
            &snapshot,
            config_params(Some("vpn.example.com"), None),
            || panic!("unexpected discovery"),
        )
        .unwrap();
        assert!(output.contains("Endpoint = vpn.example.com:41999"));
        for endpoint in [
            "",
            "https://vpn.example.com",
            "vpn.example.com:443",
            "host/path",
            "host name",
            "host\n[Peer]",
            "[bad-ip]",
        ] {
            let error =
                render_device_config(&snapshot, config_params(Some(endpoint), None), || {
                    panic!("unexpected discovery")
                })
                .unwrap_err();
            assert_eq!(error.kind, ErrorKind::InvalidRequest);
        }
    }

    #[test]
    fn show_config_nonpublic_wan_requires_endpoint_before_fallback() {
        for wan in [
            "10.0.0.2",
            "192.168.1.2",
            "127.0.0.1",
            "169.254.1.2",
            "0.0.0.0",
            "192.0.2.1",
            "255.255.255.255",
        ] {
            for (device, subnet) in [(Some(wan), Some("9.9.9.9")), (None, Some(wan))] {
                let snapshot = Model::new(&config_fixture(device, subnet)).unwrap();
                let error = render_device_config(
                    &snapshot,
                    config_params(None, Some("1.1.1.1:80")),
                    || panic!("unexpected discovery"),
                )
                .unwrap_err();
                assert_eq!(error.kind, ErrorKind::InvalidRequest);
                assert!(error.to_string().contains("--endpoint"));
            }
        }
    }

    #[test]
    fn show_config_keeps_wan_and_fallback_precedence() {
        for (device, subnet, local, web, expected) in [
            (
                Some("9.9.9.9"),
                Some("8.8.8.8"),
                Some("1.1.1.1:80"),
                Some("8.8.4.4:443"),
                "9.9.9.9:51820",
            ),
            (
                Some("9.9.9.9"),
                Some("10.0.0.2"),
                None,
                None,
                "9.9.9.9:51820",
            ),
            (
                None,
                Some("8.8.8.8"),
                Some("1.1.1.1:80"),
                None,
                "8.8.8.8:51820",
            ),
            (
                None,
                None,
                Some("1.1.1.1:80"),
                Some("8.8.4.4:443"),
                "1.1.1.1:51820",
            ),
            (
                None,
                None,
                Some("[2606:4700:4700::1111]:80"),
                None,
                "[2606:4700:4700::1111]:51820",
            ),
            (
                None,
                None,
                Some("127.0.0.1:80"),
                Some("8.8.4.4:443"),
                "8.8.4.4:51820",
            ),
            (
                None,
                None,
                Some("10.0.0.2:80"),
                Some("192.168.1.2:443"),
                "192.168.1.2:51820",
            ),
            (None, None, None, None, "8.8.8.8:51820"),
        ] {
            let mut db = config_fixture(device, subnet);
            db.webserver.listen = web.map(|addr| addr.parse().unwrap());
            let output = render_device_config(
                &Model::new(&db).unwrap(),
                config_params(None, local),
                || {
                    assert!(device.is_none() && subnet.is_none() && web.is_none());
                    Some("8.8.8.8".parse().unwrap())
                },
            )
            .unwrap();
            assert!(output.contains(&format!("Endpoint = {expected}")));
        }
        let mut db = config_fixture(None, None);
        db.webserver.listen = None;
        let error =
            render_device_config(&Model::new(&db).unwrap(), config_params(None, None), || {
                None
            })
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::NotFound);
    }

    #[test]
    fn show_config_old_json_omits_endpoint() {
        let params: ShowConfigParams = serde_json::from_value(serde_json::json!({
            "subnet": "10.59.0.1/24", "ip": "10.59.0.2"
        }))
        .unwrap();
        assert!(params.endpoint.is_none());
        assert!(params.local_addr.is_none());
        let snapshot = Model::new(&config_fixture(Some("9.9.9.9"), None)).unwrap();
        assert!(
            render_device_config(&snapshot, params, || panic!("unexpected discovery"))
                .unwrap()
                .contains("Endpoint = 9.9.9.9:51820")
        );
    }

    #[test]
    fn enabling_plain_forward_checks_active_ui_and_preserves_range() {
        use std::collections::BTreeMap;

        use crate::tunnel::db::PortForwards;
        use crate::tunnel::web::WebserverInfo;

        let source: ForwardAddress = "203.0.113.4:442".parse().unwrap();
        let target = "10.0.0.2:8442".parse().unwrap();
        let mut db = Model::new(&TunnelDatabase::default()).unwrap();
        db.as_webserver_mut()
            .ser(&WebserverInfo {
                enabled: true,
                listen: Some("0.0.0.0:443".parse().unwrap()),
                certificate: None,
            })
            .unwrap();
        db.as_port_forwards_mut()
            .ser(&PortForwards(BTreeMap::from([(
                source.clone(),
                PortForward::Dnat {
                    target,
                    label: None,
                    enabled: false,
                    count: 3,
                    auto: false,
                },
            )])))
            .unwrap();
        let error = update_forward_enabled(&mut db, source.clone(), true, None)
            .err()
            .unwrap();
        assert_eq!(error.kind, ErrorKind::InvalidRequest);
        assert!(matches!(
            db.as_port_forwards().de().unwrap().0[&source],
            PortForward::Dnat { enabled: false, .. }
        ));
        update_forward_enabled(&mut db, source.clone(), false, None).unwrap();
        db.as_webserver_mut().as_enabled_mut().ser(&false).unwrap();
        let toggle = update_forward_enabled(&mut db, source.clone(), true, None).unwrap();
        assert!(matches!(toggle, ForwardToggle::Dnat { target: t, count: 3 } if t == target));
        assert!(matches!(
            db.as_port_forwards().de().unwrap().0[&source],
            PortForward::Dnat {
                enabled: true,
                count: 3,
                ..
            }
        ));
    }

    #[test]
    fn enabling_hostname_route_can_share_active_ui_port() {
        use std::collections::BTreeMap;

        use crate::tunnel::db::{PortForwards, SniPool};
        use crate::tunnel::web::WebserverInfo;

        let source: ForwardAddress = "203.0.113.4:443".parse().unwrap();
        let target = "10.0.0.2:443".parse().unwrap();
        let mut db = Model::new(&TunnelDatabase::default()).unwrap();
        db.as_webserver_mut()
            .ser(&WebserverInfo {
                enabled: true,
                listen: Some("0.0.0.0:443".parse().unwrap()),
                certificate: None,
            })
            .unwrap();
        db.as_port_forwards_mut()
            .ser(&PortForwards(BTreeMap::from([(
                source.clone(),
                PortForward::Sni {
                    routes: BTreeMap::from([(
                        "service.example.com".to_owned(),
                        SniPool::single(target, None, false, false),
                    )]),
                    fallback: SniPool::default(),
                },
            )])))
            .unwrap();
        assert!(matches!(
            update_forward_enabled(
                &mut db,
                source.clone(),
                true,
                Some(&SniSelection::Hostname {
                    name: "service.example.com".to_owned(),
                    device: None,
                }),
            )
            .unwrap(),
            ForwardToggle::Sni { targets, .. } if targets == [target]
        ));
    }

    #[test]
    fn parse_dns_server_defaults_to_port_53() {
        assert_eq!(
            parse_dns_server("1.1.1.1").unwrap(),
            "1.1.1.1:53".parse().unwrap()
        );
        assert_eq!(
            parse_dns_server("2606:4700:4700::1111").unwrap(),
            "[2606:4700:4700::1111]:53".parse().unwrap()
        );
    }

    #[test]
    fn parse_dns_server_accepts_explicit_port() {
        assert_eq!(
            parse_dns_server("9.9.9.9:5353").unwrap(),
            "9.9.9.9:5353".parse().unwrap()
        );
        assert_eq!(
            parse_dns_server("[2606:4700:4700::1111]:53").unwrap(),
            "[2606:4700:4700::1111]:53".parse().unwrap()
        );
    }

    #[test]
    fn parse_dns_server_rejects_invalid() {
        assert!(parse_dns_server("not-an-ip").is_err());
        assert!(parse_dns_server("1.1.1.1:99999").is_err());
        assert!(parse_dns_server("").is_err());
    }

    #[tokio::test]
    async fn add_forward_sni_surfaces_actual_conflict_errors() {
        let mut db = TunnelDatabase::default();
        let mut subnet = WgSubnetConfig::default();
        subnet.wan_ip = Some(Ipv4Addr::LOCALHOST);
        subnet.clients.0.insert(
            "10.59.0.2".parse().unwrap(),
            WgConfig::generate("Server A".into(), WgClientKind::Server),
        );
        subnet.clients.0.insert(
            "10.59.0.3".parse().unwrap(),
            WgConfig::generate("Server B".into(), WgClientKind::Server),
        );
        db.wg
            .subnets
            .0
            .insert("10.59.0.1/24".parse().unwrap(), subnet);
        let auto_src: SocketAddrV4 = "127.0.0.1:443".parse().unwrap();
        db.port_forwards.0.insert(
            ForwardAddress::new(auto_src, Transport::tcp()),
            PortForward::Dnat {
                target: "10.59.0.2:443".parse().unwrap(),
                label: Some("PCP".to_string()),
                enabled: true,
                count: 1,
                auto: true,
            },
        );
        db.port_forwards.0.insert(
            "127.0.0.1:5000".parse::<SocketAddrV4>().unwrap().into(),
            PortForward::Dnat {
                target: "10.59.0.2:5000".parse().unwrap(),
                label: None,
                enabled: true,
                count: 3,
                auto: false,
            },
        );
        let (_dir, ctx) = TunnelContext::for_test(db).await;

        let err = add_forward(
            ctx.clone(),
            AddPortForwardParams {
                external_port: 443,
                target: "10.59.0.3:443".parse().unwrap(),
                label: None,
                sni: vec!["b.example.com".to_string()],
                count: None,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidRequest);
        assert_eq!(
            err.source.to_string(),
            "127.0.0.1:443 is already an automatic DNAT forward for another client"
        );

        let err = add_forward(
            ctx.clone(),
            AddPortForwardParams {
                external_port: 5001,
                target: "10.59.0.3:443".parse().unwrap(),
                label: None,
                sni: vec!["overlap.example.com".to_string()],
                count: None,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidRequest);
        assert_eq!(
            err.source.to_string(),
            "127.0.0.1:5001 overlaps an existing forward at 127.0.0.1:5000"
        );

        let err = add_forward(
            ctx.clone(),
            AddPortForwardParams {
                external_port: 5000,
                target: "10.59.0.2:443".parse().unwrap(),
                label: None,
                sni: vec!["range.example.com".to_string()],
                count: None,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidRequest);
        assert_eq!(
            err.source.to_string(),
            "127.0.0.1:5000 is already a DNAT range forward"
        );

        let probe = crate::tunnel::forward::sni::non_ephemeral_listener(Ipv4Addr::LOCALHOST);
        let free_port = probe.local_addr().unwrap().port();
        drop(probe);
        add_forward(
            ctx.clone(),
            AddPortForwardParams {
                external_port: free_port,
                target: "10.59.0.2:443".parse().unwrap(),
                label: Some("App A".to_string()),
                sni: vec!["App.Example.com".to_string()],
                count: None,
            },
        )
        .await
        .unwrap();

        let second: SocketAddrV4 = "10.59.0.3:443".parse().unwrap();
        add_forward(
            ctx.clone(),
            AddPortForwardParams {
                external_port: free_port,
                target: second,
                label: None,
                sni: vec!["app.example.com".to_string()],
                count: None,
            },
        )
        .await
        .unwrap();
        let mut backends: Vec<_> = ctx.sni.snapshot().into_iter().map(|r| r.target).collect();
        backends.sort();
        assert_eq!(
            backends,
            vec!["10.59.0.2:443".parse().unwrap(), second],
            "a manual route pools a second device"
        );

        let source: ForwardAddress = SocketAddrV4::new(Ipv4Addr::LOCALHOST, free_port).into();
        set_forward_enabled(
            ctx.clone(),
            SetPortForwardEnabledParams {
                source: source.clone(),
                enabled: false,
                hostname: Some("App.Example.com".to_string()),
                backend: Some(*second.ip()),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            ctx.sni
                .snapshot()
                .into_iter()
                .map(|r| r.target)
                .collect::<Vec<_>>(),
            vec!["10.59.0.2:443".parse().unwrap()]
        );
        remove_forward(
            ctx.clone(),
            RemovePortForwardParams {
                source: source.clone(),
                hostname: Some("app.example.com".to_string()),
                backend: Some("10.59.0.2".parse().unwrap()),
            },
        )
        .await
        .unwrap();
        assert!(ctx.sni.snapshot().is_empty());
        let pf = ctx.db.peek().await.as_port_forwards().de().unwrap();
        assert!(matches!(
            pf.0.get(&source),
            Some(PortForward::Sni { routes, .. })
                if routes["app.example.com"].targets().collect::<Vec<_>>() == [second]
        ));
        let err = set_forward_enabled(
            ctx.clone(),
            SetPortForwardEnabledParams {
                source,
                enabled: true,
                hostname: Some("app.example.com".to_string()),
                backend: Some("10.59.0.2".parse().unwrap()),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn a_backend_without_a_hostname_names_the_fallback_backend() {
        let probe = crate::tunnel::forward::sni::non_ephemeral_listener(Ipv4Addr::LOCALHOST);
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let source: ForwardAddress = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into();
        let a: SocketAddrV4 = "10.59.0.2:443".parse().unwrap();
        let b: SocketAddrV4 = "10.59.0.3:443".parse().unwrap();
        let mut fallback = SniPool::single(a, None, true, false);
        fallback.0.extend(SniPool::single(b, None, true, false).0);
        let mut db = TunnelDatabase::default();
        db.port_forwards.0.insert(
            source.clone(),
            PortForward::Sni {
                routes: BTreeMap::from([(
                    "app.example.com".to_owned(),
                    SniPool::single(a, None, true, false),
                )]),
                fallback,
            },
        );
        let (_dir, ctx) = TunnelContext::for_test(db).await;
        async fn fallback_of(ctx: &TunnelContext, source: &ForwardAddress) -> SniPool {
            match &ctx.db.peek().await.as_port_forwards().de().unwrap().0[source] {
                PortForward::Sni { fallback, .. } => fallback.clone(),
                _ => unreachable!(),
            }
        }

        set_forward_enabled(
            ctx.clone(),
            SetPortForwardEnabledParams {
                source: source.clone(),
                enabled: false,
                hostname: None,
                backend: Some(*a.ip()),
            },
        )
        .await
        .unwrap();
        let pool = fallback_of(&ctx, &source).await;
        assert!(!pool.0[a.ip()].enabled && pool.0[b.ip()].enabled);

        set_forward_enabled(
            ctx.clone(),
            SetPortForwardEnabledParams {
                source: source.clone(),
                enabled: true,
                hostname: None,
                backend: Some(*a.ip()),
            },
        )
        .await
        .unwrap();
        assert!(fallback_of(&ctx, &source).await.0[a.ip()].enabled);

        remove_forward(
            ctx.clone(),
            RemovePortForwardParams {
                source: source.clone(),
                hostname: None,
                backend: Some(*a.ip()),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            fallback_of(&ctx, &source)
                .await
                .targets()
                .collect::<Vec<_>>(),
            vec![b]
        );
        assert!(matches!(
            &ctx.db.peek().await.as_port_forwards().de().unwrap().0[&source],
            PortForward::Sni { routes, .. } if routes["app.example.com"].targets().collect::<Vec<_>>() == [a]
        ));

        let err = set_forward_enabled(
            ctx.clone(),
            SetPortForwardEnabledParams {
                source,
                enabled: false,
                hostname: None,
                backend: None,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidRequest);
    }

    #[tokio::test]
    async fn an_sni_backend_selector_never_edits_a_plain_forward() {
        let source: ForwardAddress = "127.0.0.1:443".parse().unwrap();
        let target: SocketAddrV4 = "10.59.0.2:443".parse().unwrap();
        let backend = Some(*target.ip());
        let plain = PortForward::Dnat {
            target,
            label: Some("Plain".to_owned()),
            enabled: true,
            count: 1,
            auto: false,
        };
        let mut db = TunnelDatabase::default();
        db.port_forwards.0.insert(source.clone(), plain.clone());
        let (_dir, ctx) = TunnelContext::for_test(db).await;

        let errors = [
            update_forward_label(
                ctx.clone(),
                UpdatePortForwardLabelParams {
                    source: source.clone(),
                    label: None,
                    hostname: None,
                    backend,
                },
            )
            .await,
            set_forward_enabled(
                ctx.clone(),
                SetPortForwardEnabledParams {
                    source: source.clone(),
                    enabled: false,
                    hostname: None,
                    backend,
                },
            )
            .await,
            remove_forward(
                ctx.clone(),
                RemovePortForwardParams {
                    source: source.clone(),
                    hostname: None,
                    backend,
                },
            )
            .await,
        ];
        assert!(
            errors
                .into_iter()
                .all(|result| result.unwrap_err().kind == ErrorKind::InvalidRequest)
        );
        let forwards = ctx.db.peek().await.as_port_forwards().de().unwrap();
        assert_eq!(forwards.0.get(&source), Some(&plain));
    }

    #[tokio::test]
    async fn update_forward_label_serializes_with_staged_sni_changes() {
        let source: ForwardAddress = "127.0.0.1:443".parse::<SocketAddrV4>().unwrap().into();
        let hostname = "app.example.com";
        let mut db = TunnelDatabase::default();
        db.port_forwards.0.insert(
            source.clone(),
            PortForward::Sni {
                routes: std::collections::BTreeMap::from([(
                    hostname.to_owned(),
                    crate::tunnel::db::SniPool::single(
                        "10.59.0.2:443".parse().unwrap(),
                        Some("original".to_owned()),
                        true,
                        false,
                    ),
                )]),
                fallback: SniPool::default(),
            },
        );
        let (_dir, ctx) = TunnelContext::for_test(db).await;
        let guard = ctx.forward_write_lock.lock().await;
        let ctx_bg = ctx.clone();
        let label_source = source.clone();
        let mut update = tokio::spawn(async move {
            update_forward_label(
                ctx_bg,
                UpdatePortForwardLabelParams {
                    source: label_source,
                    label: Some("edited".to_owned()),
                    hostname: Some(hostname.to_owned()),
                    backend: None,
                },
            )
            .await
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), &mut update)
                .await
                .is_err()
        );
        let pf = ctx.db.peek().await.as_port_forwards().de().unwrap();
        assert!(matches!(
            pf.0.get(&source),
            Some(PortForward::Sni { routes, .. })
                if routes[hostname].0.values().all(|b| b.label.as_deref() == Some("original"))
        ));
        drop(guard);
        update.await.unwrap().unwrap();
        let pf = ctx.db.peek().await.as_port_forwards().de().unwrap();
        assert!(matches!(
            pf.0.get(&source),
            Some(PortForward::Sni { routes, .. })
                if routes[hostname].0.values().all(|b| b.label.as_deref() == Some("edited"))
        ));
    }

    #[tokio::test]
    async fn set_forward_enabled_sni_bind_failure_leaves_db_disabled_and_demux_empty() {
        let blocked = crate::tunnel::forward::sni::non_ephemeral_listener(Ipv4Addr::LOCALHOST);
        let blocked_src = match blocked.local_addr().unwrap() {
            std::net::SocketAddr::V4(addr) => addr,
            std::net::SocketAddr::V6(_) => unreachable!(),
        };
        let mut db = TunnelDatabase::default();
        db.port_forwards.0.insert(
            blocked_src.into(),
            PortForward::Sni {
                routes: std::collections::BTreeMap::from([(
                    "app.example.com".to_string(),
                    crate::tunnel::db::SniPool::single(
                        "10.59.0.2:443".parse().unwrap(),
                        Some("App".to_string()),
                        false,
                        false,
                    ),
                )]),
                fallback: SniPool::default(),
            },
        );
        let (_dir, ctx) = TunnelContext::for_test(db).await;

        let err = set_forward_enabled(
            ctx.clone(),
            SetPortForwardEnabledParams {
                source: blocked_src.into(),
                enabled: true,
                hostname: Some("app.example.com".to_string()),
                backend: None,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Network);
        assert_eq!(
            err.source.to_string(),
            format!("SNI listener on {blocked_src} could not bind")
        );
        let pf = ctx.db.peek().await.as_port_forwards().de().unwrap();
        assert!(matches!(
            pf.0.get(&blocked_src.into()),
            Some(PortForward::Sni { routes, .. })
                if routes["app.example.com"].0.values().all(|b| !b.enabled)
        ));
        assert!(ctx.sni.snapshot().is_empty());
    }
}
