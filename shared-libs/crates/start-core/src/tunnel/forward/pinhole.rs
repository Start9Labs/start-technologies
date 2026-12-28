//! IPv6 GUA firewall pinholes for StartTunnel: the dataplane behind PCP v6 MAPs
//! and the manual pinhole API. A pinhole accepts inbound to a client's own
//! global address with no NAT; a port remap (external != internal, e.g. the
//! 80→443 redirect) additionally DNATs on that same GUA. Rules live in
//! `table ip6 startos`, mirroring the v4 forward path — the destination is
//! always the client's own GUA, so a client can only ever expose itself.

use std::collections::btree_map::Entry;
use std::net::{Ipv6Addr, SocketAddrV6};

use crate::net::forward::{NftChainRule, nft_rules_v6};
use crate::net::transport::Transport;
use crate::prelude::*;
use crate::tunnel::context::TunnelContext;
use crate::tunnel::db::{Pinhole, Pinholes6};
use crate::tunnel::forward::address::PinholeAddress;
use crate::tunnel::wg::{WgConfig, WgSubnetMap};
use crate::tunnel::wg6::host_v6;

/// nft dport token for `count` ports counting up from `base`: `8443` or `8000-8009`.
fn port_span(base: u16, count: u16) -> String {
    if count <= 1 {
        base.to_string()
    } else {
        format!("{base}-{}", base.saturating_add(count - 1))
    }
}

/// Comment tag shared by every nft rule of one pinhole, keyed by its exposed
/// `[GUA]:external_port` — so the whole entry tears down by that tag.
fn tag(gua: Ipv6Addr, external_port: u16, transport: Transport) -> String {
    format!(
        "pinhole:{}",
        PinholeAddress::new(SocketAddrV6::new(gua, external_port, 0, 0), transport)
    )
}

/// The pinhole's prerouting DNAT, absent when the ports are equal, and its
/// forward accept. Each rule is in nft's printed form for `nft_rule_v6` no-op
/// detection. A remap accepts only DNATed connections, never direct ones to the
/// internal port.
fn pinhole_rules(
    gua: Ipv6Addr,
    external_port: u16,
    internal_port: u16,
    count: u16,
    transport: &Transport,
) -> (Option<String>, String) {
    let protocols: Vec<_> = transport.protocols().iter().map(|p| p.as_str()).collect();
    let (protocol_match, dport) = match protocols.as_slice() {
        [protocol] => (String::new(), format!("{protocol} dport")),
        _ => (
            format!("meta l4proto {{ {} }} ", protocols.join(", ")),
            "th dport".to_string(),
        ),
    };
    let ext = port_span(external_port, count);
    let int = port_span(internal_port, count);
    let matches = |ports: &str| format!("ip6 daddr {gua} {protocol_match}{dport} {ports}");
    if internal_port == external_port {
        return (None, format!("{} ct state new accept", matches(&ext)));
    }
    let target = if count <= 1 {
        format!("dnat to [{gua}]:{int}")
    } else {
        let map = (0..count)
            .map(|i| format!("{} : {gua} . {}", external_port + i, internal_port + i))
            .collect::<Vec<_>>()
            .join(", ");
        format!("dnat ip6 to {dport} map {{ {map} }}")
    };
    (
        Some(format!("{} {target}", matches(&ext))),
        format!("{} ct status dnat ct state new accept", matches(&int)),
    )
}

/// Installs the nft rules for a pinhole at `[gua]:external_port` delivering to
/// `[gua]:internal_port` for `count` ports.
pub async fn apply_pinhole(
    gua: Ipv6Addr,
    external_port: u16,
    internal_port: u16,
    count: u16,
    transport: Transport,
) -> Result<(), Error> {
    let (dnat, accept) = pinhole_rules(gua, external_port, internal_port, count, &transport);
    reconcile_pinhole_rules(
        gua,
        external_port,
        transport,
        dnat.as_deref(),
        Some(&accept),
    )
    .await
}

pub async fn remove_pinhole_rules(
    gua: Ipv6Addr,
    external_port: u16,
    transport: Transport,
) -> Result<(), Error> {
    reconcile_pinhole_rules(gua, external_port, transport, None, None).await
}

async fn reconcile_pinhole_rules(
    gua: Ipv6Addr,
    external_port: u16,
    transport: Transport,
    dnat: Option<&str>,
    accept: Option<&str>,
) -> Result<(), Error> {
    nft_rules_v6(
        &tag(gua, external_port, transport),
        &[
            NftChainRule {
                chain: "prerouting",
                body: dnat,
                prepend: false,
            },
            NftChainRule {
                chain: "forward",
                body: accept,
                prepend: false,
            },
        ],
    )
    .await
}

/// The client holding `gua`. The server's own address belongs to no client.
fn gua_client(subnets: &WgSubnetMap, gua: Ipv6Addr) -> Option<&WgConfig> {
    subnets.0.values().find_map(|cfg| {
        let prefix = cfg.ipv6.filter(|prefix| prefix.contains(&gua))?;
        cfg.clients
            .0
            .iter()
            .find(|(v4, _)| host_v6(prefix, **v4) == gua)
            .map(|(_, client)| client)
    })
}

async fn subnets(ctx: &TunnelContext) -> Option<WgSubnetMap> {
    ctx.db.peek().await.as_wg().as_subnets().de().ok()
}

/// Whether `gua` is a client's address.
pub async fn is_known_gua(ctx: &TunnelContext, gua: Ipv6Addr) -> bool {
    subnets(ctx)
        .await
        .is_some_and(|subnets| gua_client(&subnets, gua).is_some())
}

/// Whether the client at `gua` may open its own pinholes. Every pinhole a
/// device requests requires this; an administrator's does not.
pub async fn may_auto_forward_gua(ctx: &TunnelContext, gua: Ipv6Addr) -> bool {
    subnets(ctx).await.is_some_and(|subnets| {
        gua_client(&subnets, gua).is_some_and(|client| client.allow_auto_port_forward)
    })
}

enum PinholeWrite {
    Created,
    Renewed { enabled: bool },
}

/// Administrators can create pinholes; only PCP can renew them.
/// A renewal preserves ownership, label, and enabled state.
fn upsert_pinhole(
    pinholes: &mut Pinholes6,
    key: PinholeAddress,
    internal_port: u16,
    count: u16,
    label: Option<String>,
    auto: bool,
) -> Result<PinholeWrite, Error> {
    if let Some(conflict) = pinholes.overlapping(key.clone(), count) {
        return Err(Error::new(
            eyre!("{key} overlaps an existing pinhole at {conflict}"),
            ErrorKind::InvalidRequest,
        ));
    }
    let external_port = key.port();
    let remap = (internal_port != external_port).then_some(internal_port);
    match pinholes.0.entry(key) {
        Entry::Vacant(entry) => {
            entry.insert(Pinhole {
                label: label.or_else(|| auto.then(|| "PCP".to_owned())),
                enabled: true,
                count,
                internal_port: remap,
                auto,
            });
            Ok(PinholeWrite::Created)
        }
        Entry::Occupied(entry) if !auto => Err(Error::new(
            eyre!(t!(
                "tunnel.forward.pinhole.already-exists",
                key = entry.key()
            )),
            ErrorKind::InvalidRequest,
        )),
        Entry::Occupied(mut entry) => {
            let pinhole = entry.get();
            if !pinhole.auto
                && (pinhole.internal_port(external_port) != internal_port || pinhole.count != count)
            {
                return Err(Error::new(
                    eyre!("{} is held by a different mapping", entry.key()),
                    ErrorKind::InvalidRequest,
                ));
            }
            let pinhole = entry.get_mut();
            pinhole.internal_port = remap;
            pinhole.count = count;
            Ok(PinholeWrite::Renewed {
                enabled: pinhole.enabled,
            })
        }
    }
}

/// A manual reservation retained despite a storage error still reconciles the firewall.
/// A failed installation attempts to release its new reservation.
pub async fn add_pinhole(
    ctx: &TunnelContext,
    gua: Ipv6Addr,
    external_port: u16,
    internal_port: u16,
    count: u16,
    label: Option<String>,
    auto: bool,
    transport: Transport,
) -> Result<(), Error> {
    let _guard = ctx.forward_write_lock.lock().await;
    let key = PinholeAddress::new(
        SocketAddrV6::new(gua, external_port, 0, 0),
        transport.clone(),
    );
    let saved = ctx
        .db
        .mutate(|db| {
            db.as_pinholes6_mut()
                .mutate(|ph| upsert_pinhole(ph, key.clone(), internal_port, count, label, auto))
        })
        .await;
    let write = match &saved.result {
        Ok(write) => write,
        Err(_) if !auto && saved.is_applied() => &PinholeWrite::Created,
        Err(_) => return saved.result.map(drop),
    };
    if matches!(write, PinholeWrite::Renewed { enabled: false }) {
        return Ok(());
    }
    if let Err(error) = apply_pinhole(gua, external_port, internal_port, count, transport).await {
        if matches!(write, PinholeWrite::Created) {
            ctx.db
                .mutate(|db| db.as_pinholes6_mut().remove(&key).map(drop))
                .await
                .result
                .log_err();
        }
        saved.result.log_err();
        return Err(error);
    }
    saved.result.map(drop)
}

/// Enable or disable a pinhole, installing or tearing down its nft rules to match.
pub async fn set_pinhole_enabled(
    ctx: &TunnelContext,
    gua: Ipv6Addr,
    external_port: u16,
    enabled: bool,
    transport: Transport,
) -> Result<(), Error> {
    let _guard = ctx.forward_write_lock.lock().await;
    let entries = ctx
        .db
        .mutate(|db| {
            db.as_pinholes6_mut().mutate(|ph| {
                let mut changed = Vec::new();
                for (key, entry) in &mut ph.0 {
                    if matches_key(key, gua, external_port, &transport) {
                        entry.enabled = enabled;
                        changed.push((key.clone(), entry.clone()));
                    }
                }
                if changed.is_empty() {
                    return Err(Error::new(
                        eyre!("no pinhole at {gua}:{external_port}"),
                        ErrorKind::NotFound,
                    ));
                }
                Ok(changed)
            })
        })
        .await
        .result?;
    for (key, entry) in entries {
        if enabled {
            apply_pinhole(
                gua,
                external_port,
                entry.internal_port(external_port),
                entry.count,
                key.transport,
            )
            .await?;
        } else {
            remove_pinhole_rules(gua, external_port, key.transport.clone()).await?;
        }
    }
    Ok(())
}

pub async fn set_pinhole_label(
    ctx: &TunnelContext,
    gua: Ipv6Addr,
    external_port: u16,
    label: Option<String>,
    transport: Transport,
) -> Result<(), Error> {
    let _guard = ctx.forward_write_lock.lock().await;
    ctx.db
        .mutate(|db| {
            db.as_pinholes6_mut().mutate(|ph| {
                let mut found = false;
                for (key, entry) in &mut ph.0 {
                    if matches_key(key, gua, external_port, &transport) {
                        entry.label = label.clone();
                        found = true;
                    }
                }
                if !found {
                    return Err(Error::new(
                        eyre!("no pinhole at {gua}:{external_port}"),
                        ErrorKind::NotFound,
                    ));
                }
                Ok(())
            })
        })
        .await
        .result
}

fn matches_key(key: &PinholeAddress, gua: Ipv6Addr, port: u16, transport: &Transport) -> bool {
    *key.ip() == gua
        && key.port() == port
        && (transport == &Transport::default() || &key.transport == transport)
}

/// Returns whether a pinhole was removed.
pub async fn remove_pinhole(
    ctx: &TunnelContext,
    gua: Ipv6Addr,
    external_port: u16,
    auto_only: bool,
    transport: Transport,
) -> bool {
    let _guard = ctx.forward_write_lock.lock().await;
    let removed = ctx
        .db
        .mutate(|db| {
            db.as_pinholes6_mut().mutate(|ph| {
                let keys: Vec<_> =
                    ph.0.iter()
                        .filter(|(key, entry)| {
                            matches_key(key, gua, external_port, &transport)
                                && (!auto_only || entry.auto)
                        })
                        .map(|(key, _)| key.clone())
                        .collect();
                for key in &keys {
                    ph.0.remove(key);
                }
                Ok(keys)
            })
        })
        .await
        .result
        .log_err()
        .unwrap_or_default();
    for key in &removed {
        remove_pinhole_rules(gua, external_port, key.transport.clone())
            .await
            .log_err();
        crate::tunnel::forward::lease::forget(
            ctx,
            &crate::tunnel::forward::lease::LeaseKey::Pinhole(key.clone()),
        );
    }
    !removed.is_empty()
}

/// Reinstall every enabled pinhole's nft rules from the db (startup / resync).
pub async fn seed_pinholes(ctx: &TunnelContext) -> Result<(), Error> {
    for (key, ph) in ctx.db.peek().await.as_pinholes6().de()?.0 {
        // Upgrades retain socket-only pinhole tags in the kernel.
        if key.transport != Transport::default() {
            remove_pinhole_rules(*key.ip(), key.port(), Transport::default()).await?;
        }
        if !ph.enabled {
            continue;
        }
        apply_pinhole(
            *key.ip(),
            key.port(),
            ph.internal_port(key.port()),
            ph.count,
            key.transport,
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUA: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 2);

    #[test]
    fn a_pure_pinhole_is_an_accept_in_the_printed_form() {
        assert_eq!(
            pinhole_rules(GUA, 443, 443, 1, &Transport::tcp()),
            (
                None,
                "ip6 daddr 2001:db8::2 tcp dport 443 ct state new accept".to_string()
            )
        );
        assert_eq!(
            pinhole_rules(GUA, 8000, 8000, 10, &Transport::default()).1,
            "ip6 daddr 2001:db8::2 meta l4proto { tcp, udp } th dport 8000-8009 ct state new accept"
        );
    }

    #[test]
    fn a_remap_accepts_only_dnated_connections() {
        assert_eq!(
            pinhole_rules(GUA, 80, 443, 1, &Transport::udp()),
            (
                Some("ip6 daddr 2001:db8::2 udp dport 80 dnat to [2001:db8::2]:443".to_string()),
                "ip6 daddr 2001:db8::2 udp dport 443 ct status dnat ct state new accept"
                    .to_string()
            )
        );
    }

    #[test]
    fn a_remapped_range_keeps_each_port_offset() {
        assert_eq!(
            pinhole_rules(GUA, 8000, 9000, 2, &Transport::default()),
            (
                Some(
                    "ip6 daddr 2001:db8::2 meta l4proto { tcp, udp } th dport 8000-8001 dnat ip6 to th dport map { 8000 : 2001:db8::2 . 9000, 8001 : 2001:db8::2 . 9001 }"
                        .to_string()
                ),
                "ip6 daddr 2001:db8::2 meta l4proto { tcp, udp } th dport 9000-9001 ct status dnat ct state new accept"
                    .to_string()
            )
        );
        assert_eq!(
            pinhole_rules(GUA, 8000, 9000, 2, &Transport::tcp())
                .0
                .unwrap(),
            "ip6 daddr 2001:db8::2 tcp dport 8000-8001 dnat ip6 to tcp dport map { 8000 : 2001:db8::2 . 9000, 8001 : 2001:db8::2 . 9001 }"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_large_remapped_range_reaches_nft_over_stdin() {
        use std::os::unix::fs::PermissionsExt;

        const INPUT: &str = "STARTOS_TEST_PINHOLE_NFT_INPUT";
        const TEST: &str =
            "tunnel::forward::pinhole::tests::a_large_remapped_range_reaches_nft_over_stdin";
        if let Some(output) = std::env::var_os(INPUT) {
            apply_pinhole(GUA, 10000, 20000, 8192, Transport::default())
                .await
                .unwrap();
            let script = std::fs::read_to_string(output).unwrap();
            let rules = script.rsplit("\n--- transaction ---\n").next().unwrap();
            assert!(rules.len() > 128 * 1024);
            assert!(rules.contains("10000 : 2001:db8::2 . 20000"));
            assert!(rules.contains("18191 : 2001:db8::2 . 28191"));
            assert!(rules.contains("ct status dnat ct state new accept"));
            return;
        }

        let directory = tempfile::tempdir().unwrap();
        let nft = directory.path().join("nft");
        std::fs::write(
            &nft,
            "#!/bin/sh\n\
             if [ \"$1\" = \"-a\" ]; then exit 0; fi\n\
             [ \"$#\" -eq 2 ] && [ \"$1\" = \"-f\" ] && [ \"$2\" = \"-\" ] || exit 1\n\
             { printf '\\n--- transaction ---\\n'; /bin/cat; } >> \"$STARTOS_TEST_PINHOLE_NFT_INPUT\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&nft, std::fs::Permissions::from_mode(0o755)).unwrap();
        let output = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([TEST, "--exact", "--nocapture"])
            .env("PATH", directory.path())
            .env(INPUT, directory.path().join("input.nft"))
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    #[test]
    fn protocol_pinhole_updates_preserve_the_other_transport() {
        let address = "[2001:db8::2]:5000".parse().unwrap();
        let tcp = PinholeAddress::new(address, Transport::tcp());
        let udp = PinholeAddress::new(address, Transport::udp());
        let mut pinholes = Pinholes6::default();
        upsert_pinhole(&mut pinholes, tcp.clone(), 6000, 2, None, true).unwrap();
        upsert_pinhole(&mut pinholes, udp.clone(), 7000, 2, None, true).unwrap();
        pinholes.0.get_mut(&udp).unwrap().enabled = false;
        upsert_pinhole(&mut pinholes, tcp.clone(), 8000, 2, None, true).unwrap();
        assert!(!pinholes.0[&udp].enabled);
        assert_eq!(pinholes.0[&udp].internal_port(5000), 7000);
        assert_eq!(pinholes.0[&tcp].internal_port(5000), 8000);
        assert!(matches_key(&tcp, *address.ip(), 5000, &Transport::tcp()));
        assert!(!matches_key(&udp, *address.ip(), 5000, &Transport::tcp()));
        assert!(matches_key(
            &udp,
            *address.ip(),
            5000,
            &Transport::default()
        ));
    }

    #[tokio::test]
    async fn a_device_opens_pinholes_only_with_auto_port_forward() {
        use std::net::Ipv4Addr;

        use crate::net::port_map::server::GatewayBackend;
        use crate::tunnel::db::TunnelDatabase;
        use crate::tunnel::wg::{WgClientKind, WgSubnetConfig};

        let allowed: Ipv4Addr = "10.59.0.2".parse().unwrap();
        let denied: Ipv4Addr = "10.59.0.3".parse().unwrap();
        let prefix = "2001:db8::/64".parse().unwrap();
        let mut subnet = WgSubnetConfig::default();
        subnet.ipv6 = Some(prefix);
        subnet.clients.0.insert(
            allowed,
            WgConfig::generate("Server".into(), WgClientKind::Server),
        );
        subnet.clients.0.insert(
            denied,
            WgConfig::generate("Client".into(), WgClientKind::Client),
        );
        let mut db = TunnelDatabase::default();
        db.wg
            .subnets
            .0
            .insert("10.59.0.1/24".parse().unwrap(), subnet);
        let (_dir, ctx) = TunnelContext::for_test(db).await;

        let allowed = host_v6(prefix, allowed);
        let denied = host_v6(prefix, denied);
        let server = host_v6(prefix, "10.59.0.1".parse().unwrap());
        assert!(ctx.is_known_gua(allowed).await);
        assert!(!ctx.is_known_gua(denied).await);
        assert!(!ctx.is_known_gua(server).await);
        assert!(is_known_gua(&ctx, denied).await);
        assert!(!is_known_gua(&ctx, server).await);
    }

    const KEY: &str = "[2001:db8::2]:443";

    fn pinholes(enabled: bool, auto: bool) -> Pinholes6 {
        let mut pinholes = Pinholes6::default();
        pinholes.0.insert(
            KEY.parse().unwrap(),
            Pinhole {
                label: None,
                enabled,
                count: 1,
                internal_port: Some(8443),
                auto,
            },
        );
        pinholes
    }

    fn upsert(
        pinholes: &mut Pinholes6,
        internal_port: u16,
        auto: bool,
    ) -> Result<PinholeWrite, Error> {
        upsert_pinhole(pinholes, KEY.parse().unwrap(), internal_port, 1, None, auto)
    }

    #[test]
    fn a_renewal_leaves_a_disabled_pinhole_disabled() {
        let mut pinholes = pinholes(false, true);
        assert!(matches!(
            upsert(&mut pinholes, 8443, true).unwrap(),
            PinholeWrite::Renewed { enabled: false }
        ));
        assert!(!pinholes.0[&KEY.parse().unwrap()].enabled);
    }

    #[test]
    fn a_device_changes_its_own_internal_port() {
        let mut pinholes = pinholes(true, true);
        upsert(&mut pinholes, 9443, true).unwrap();
        assert_eq!(pinholes.0[&KEY.parse().unwrap()].internal_port, Some(9443));
    }

    #[test]
    fn a_device_renews_a_manual_pinhole_without_owning_it() {
        let mut pinholes = pinholes(true, false);
        upsert(&mut pinholes, 8443, true).unwrap();
        assert!(!pinholes.0[&KEY.parse().unwrap()].auto);
    }

    #[test]
    fn an_administrator_cannot_re_add_an_existing_pinhole() {
        for auto in [false, true] {
            let mut pinholes = pinholes(true, auto);
            assert!(upsert(&mut pinholes, 443, false).is_err());
            let pinhole = &pinholes.0[&KEY.parse().unwrap()];
            assert_eq!(pinhole.internal_port, Some(8443));
            assert_eq!(pinhole.auto, auto);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_nft_install_does_not_reserve_a_pinhole() {
        const CHILD: &str = "STARTOS_TEST_PINHOLE_WITHOUT_NFT";
        if std::env::var_os(CHILD).is_some() {
            let (_dir, ctx) = TunnelContext::for_test(Default::default()).await;
            let error = add_pinhole(&ctx, GUA, 443, 8443, 1, None, false, Transport::default())
                .await
                .unwrap_err();
            assert_eq!(error.kind, ErrorKind::Network);
            assert!(
                ctx.db
                    .peek()
                    .await
                    .as_pinholes6()
                    .de()
                    .unwrap()
                    .0
                    .is_empty()
            );
            return;
        }

        let empty = tempfile::tempdir().unwrap();
        let output = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "tunnel::forward::pinhole::tests::a_failed_nft_install_does_not_reserve_a_pinhole",
                "--exact",
                "--nocapture",
            ])
            .env("PATH", empty.path())
            .env(CHILD, "1")
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    #[test]
    fn a_device_cannot_change_a_manual_pinhole() {
        let mut pinholes = pinholes(true, false);
        assert!(upsert(&mut pinholes, 9443, true).is_err());
        assert_eq!(pinholes.0[&KEY.parse().unwrap()].internal_port, Some(8443));
    }
}
