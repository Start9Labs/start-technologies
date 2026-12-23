//! Sets the clock when a wrong clock fails Secure (DoH) system DNS.

use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use hickory_server::resolver::config::{
    LookupIpStrategy, NameServerConfig, ResolveHosts, ResolverConfig, ResolverOpts,
};
use hickory_server::resolver::Resolver;
use openssl::asn1::Asn1Time;
use openssl::x509::X509;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};
use serde_json::Value;
use socket2::{Domain, Protocol, Socket, Type};
use uciedit::{read_all, Arena};

use crate::dns::time_doh_servers;
use crate::invoke::Invoke;
use crate::prelude::*;
use crate::profiles::WAN_SOCKET_MARK;
use crate::tunnel_dns::RoutedRuntime;

const NTPD: &str = "/usr/sbin/ntpd";
const SYSNTPD_INIT: &str = "/etc/init.d/sysntpd";
const NTP_PORT: u16 = 123;
const CA_BUNDLE: &str = "/etc/ssl/certs/ca-certificates.crt";
const CHECK_INTERVAL: Duration = Duration::from_secs(30);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);
/// `ntpd -q` gives up by itself within a minute.
const NTPD_TIMEOUT: Duration = Duration::from_secs(90);

/// Runs until ntpd reports a valid time or this sets the clock.
pub(crate) async fn run() {
    let net = SystemNet;
    while !net.clock_valid() {
        match bootstrap(Path::new("/etc/config"), &net).await {
            Ok(true) => return,
            Ok(false) => {}
            Err(e) => tracing::warn!("Clock bootstrap could not read DNS or sysntpd state: {e}"),
        }
        tokio::time::sleep(CHECK_INTERVAL).await;
    }
}

trait Net {
    fn clock_valid(&self) -> bool;
    async fn active_peers(&self) -> Result<Vec<String>, Error>;
    async fn resolves(&self, name: &str) -> bool;
    async fn resolve_undated(&self, servers: &[IpAddr], names: &[&str]) -> Vec<IpAddr>;
    async fn set_clock(&self, peers: &[IpAddr]) -> bool;
    /// A running ntpd schedules by the old clock, and may sleep for years.
    async fn restart_sysntpd(&self);
}

/// Whether the bootstrap completed a time sync.
async fn bootstrap(uci_root: &Path, net: &impl Net) -> Result<bool, Error> {
    let servers = doh_servers(uci_root).await?;
    if servers.is_empty() {
        return Ok(false);
    }
    let names = net.active_peers().await?;
    let unresolved = futures::future::join_all(
        names
            .iter()
            .map(|name| async move { (!net.resolves(name).await).then_some(name.as_str()) }),
    )
    .await
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    if unresolved.is_empty() || net.clock_valid() {
        return Ok(false);
    }
    let peers = net.resolve_undated(&servers, &unresolved).await;
    if peers.is_empty()
        || doh_servers(uci_root).await? != servers
        || net.active_peers().await? != names
        || net.clock_valid()
    {
        return Ok(false);
    }
    if !net.set_clock(&peers).await {
        return Ok(false);
    }
    if net
        .active_peers()
        .await
        .is_ok_and(|peers| !peers.is_empty())
    {
        net.restart_sysntpd().await;
    }
    Ok(true)
}

async fn doh_servers(uci_root: &Path) -> Result<Vec<IpAddr>, Error> {
    let raw = read_all(uci_root, &["startwrt"]).await?;
    Ok(time_doh_servers(&raw.parse(&Arena::new())?))
}

/// procd's running command owns the effective peer list, including DHCP peers.
fn running_sysntpd_peers(services: &Value) -> Vec<String> {
    let Some(instances) = services
        .pointer("/sysntpd/instances")
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };
    instances
        .values()
        .filter(|instance| instance["running"].as_bool() == Some(true))
        .filter_map(|instance| instance["command"].as_array())
        .filter(|args| args.first().and_then(Value::as_str) == Some(NTPD))
        .flat_map(|args| args.windows(2))
        .filter(|args| args[0].as_str() == Some("-p"))
        .filter_map(|args| args[1].as_str().map(str::to_owned))
        .collect()
}

struct SystemNet;

impl Net for SystemNet {
    fn clock_valid(&self) -> bool {
        Path::new(crate::auth::TIME_VALID_PATH).exists()
    }

    async fn active_peers(&self) -> Result<Vec<String>, Error> {
        let listing = tokio::process::Command::new("ubus")
            .args([
                "-t",
                "2",
                "call",
                "service",
                "list",
                r#"{"name":"sysntpd"}"#,
            ])
            .invoke(ErrorKind::Network.into())
            .await?;
        Ok(running_sysntpd_peers(&serde_json::from_slice(&listing)?))
    }

    async fn resolves(&self, name: &str) -> bool {
        tokio::time::timeout(LOOKUP_TIMEOUT, tokio::net::lookup_host((name, NTP_PORT)))
            .await
            .is_ok_and(|found| found.is_ok_and(|mut found| found.next().is_some()))
    }

    async fn resolve_undated(&self, servers: &[IpAddr], names: &[&str]) -> Vec<IpAddr> {
        let resolver = match undated_doh_resolver(servers) {
            Ok(resolver) => resolver,
            Err(e) => {
                tracing::warn!("Clock bootstrap could not set up its DoH lookup: {e}");
                return Vec::new();
            }
        };
        let lookups = names.iter().map(|name| {
            let name = format!("{}.", name.trim_end_matches('.'));
            tokio::time::timeout(LOOKUP_TIMEOUT, resolver.lookup_ip(name))
        });
        let mut peers = Vec::new();
        for found in futures::future::join_all(lookups).await {
            let found = match found {
                Ok(Ok(found)) => found,
                Ok(Err(e)) => {
                    tracing::debug!("Clock bootstrap DoH lookup failed: {e}");
                    continue;
                }
                Err(_) => continue,
            };
            if let Some(peer) = first_routable_peer(found.iter(), NTP_PORT) {
                if !peers.contains(&peer) {
                    peers.push(peer);
                }
            }
        }
        peers
    }

    async fn set_clock(&self, peers: &[IpAddr]) -> bool {
        let mut ntpd = tokio::process::Command::new(NTPD);
        ntpd.args(["-n", "-q"]).kill_on_drop(true);
        for peer in peers {
            ntpd.arg("-p").arg(peer.to_string());
        }
        match tokio::time::timeout(NTPD_TIMEOUT, crate::run_quiet_async(&mut ntpd)).await {
            Ok(Ok(status)) if status.success() => {
                tracing::warn!("Set the clock from bootstrap NTP peers {peers:?}");
                true
            }
            Ok(Ok(status)) => {
                tracing::debug!("ntpd could not set the clock from {peers:?} ({status})");
                false
            }
            Ok(Err(e)) => {
                tracing::warn!("Could not run ntpd: {e}");
                false
            }
            Err(_) => false,
        }
    }

    async fn restart_sysntpd(&self) {
        let mut restart = tokio::process::Command::new(SYSNTPD_INIT);
        match crate::run_quiet_async(restart.arg("restart")).await {
            Ok(status) if status.success() => {}
            Ok(status) => tracing::warn!("Could not restart sysntpd ({status})"),
            Err(e) => tracing::warn!("Could not restart sysntpd: {e}"),
        }
    }
}

fn undated_doh_resolver(servers: &[IpAddr]) -> Result<Resolver<RoutedRuntime>, Error> {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(
        CertificateDer::pem_file_iter(CA_BUNDLE)
            .with_kind(ErrorKind::OpenSsl)?
            .filter_map(Result::ok),
    );
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .with_kind(ErrorKind::OpenSsl)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(UndatedVerifier::new(roots)?))
        .with_no_client_auth();
    let config = ResolverConfig::from_parts(
        None,
        Vec::new(),
        servers
            .iter()
            .map(|ip| NameServerConfig::https(*ip, ip.to_string().into(), None))
            .collect(),
    );
    let mut opts = ResolverOpts::default();
    opts.attempts = 1;
    opts.ip_strategy = LookupIpStrategy::Ipv4AndIpv6;
    opts.use_hosts_file = ResolveHosts::Never;
    Resolver::builder_with_config(config, RoutedRuntime::new(None, WAN_SOCKET_MARK))
        .with_options(opts)
        .with_tls_config(tls)
        .build()
        .map_err(|e| Error::new(eyre!("{e}"), ErrorKind::Network))
}

/// Checks a server's CA chain and name as of the day its certificate was issued.
/// Accepts expired certificates.
#[derive(Debug)]
struct UndatedVerifier(Arc<WebPkiServerVerifier>);

impl UndatedVerifier {
    fn new(roots: RootCertStore) -> Result<Self, Error> {
        WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots),
            Arc::new(rustls::crypto::ring::default_provider()),
        )
        .build()
        .map(Self)
        .with_kind(ErrorKind::OpenSsl)
    }
}

fn issued_at(cert: &CertificateDer<'_>) -> Option<UnixTime> {
    let cert = X509::from_der(cert).ok()?;
    let age = Asn1Time::from_unix(0).ok()?.diff(cert.not_before()).ok()?;
    let secs = i64::from(age.days) * 24 * 60 * 60 + i64::from(age.secs);
    Some(UnixTime::since_unix_epoch(Duration::from_secs(
        secs.try_into().ok()?,
    )))
}

impl ServerCertVerifier for UndatedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let issued = issued_at(end_entity).ok_or(CertificateError::BadEncoding)?;
        self.0.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            issued,
        )
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

fn first_routable_peer(mut candidates: impl Iterator<Item = IpAddr>, port: u16) -> Option<IpAddr> {
    candidates.find(|&ip| {
        let address = SocketAddr::new(ip, port);
        // UDP connect checks the route without sending a packet.
        Socket::new(
            Domain::for_address(address),
            Type::DGRAM,
            Some(Protocol::UDP),
        )
        .and_then(|socket| socket.connect(&address.into()))
        .is_ok()
    })
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::net::{Ipv4Addr, Ipv6Addr};

    use openssl::ec::{EcGroup, EcKey};
    use openssl::nid::Nid;
    use openssl::pkey::{PKey, Private};
    use openssl::x509::extension::{BasicConstraints, SubjectAlternativeName};
    use openssl::x509::X509NameBuilder;

    use super::*;

    const DOH: &str =
        "config system_dns system_dns\n\tlist servers '{\"address\":\"1.1.1.1\",\"ssl\":true}'\n";
    const PLAIN: &str =
        "config system_dns system_dns\n\tlist servers '{\"address\":\"9.9.9.9\",\"ssl\":false}'\n";
    const LOCAL: &str = "local-ntp.lan";
    const PUBLIC: &str = "0.openwrt.pool.ntp.org";
    const ADDRESS: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 123));

    #[derive(Default)]
    struct FakeNet {
        active: RefCell<Vec<String>>,
        resolved: Vec<&'static str>,
        doh_answers: Vec<IpAddr>,
        clock_valid: Cell<bool>,
        sync_during_ordinary_lookup: bool,
        stop_during_fallback: bool,
        stop_during_sync: bool,
        sync_fails: bool,
        calls: RefCell<Vec<String>>,
    }

    impl FakeNet {
        fn with_peers() -> Self {
            Self {
                active: RefCell::new(vec![LOCAL.into(), PUBLIC.into()]),
                doh_answers: vec![ADDRESS],
                ..Default::default()
            }
        }
    }

    impl Net for FakeNet {
        fn clock_valid(&self) -> bool {
            self.clock_valid.get()
        }

        async fn active_peers(&self) -> Result<Vec<String>, Error> {
            Ok(self.active.borrow().clone())
        }

        async fn resolves(&self, name: &str) -> bool {
            self.calls.borrow_mut().push(format!("resolves {name}"));
            if self.sync_during_ordinary_lookup {
                self.clock_valid.set(true);
            }
            self.resolved.iter().any(|&resolved| resolved == name)
        }

        async fn resolve_undated(&self, servers: &[IpAddr], names: &[&str]) -> Vec<IpAddr> {
            self.calls
                .borrow_mut()
                .push(format!("doh {servers:?} {names:?}"));
            if self.stop_during_fallback {
                self.active.borrow_mut().clear();
            }
            self.doh_answers.clone()
        }

        async fn set_clock(&self, peers: &[IpAddr]) -> bool {
            self.calls.borrow_mut().push(format!("set_clock {peers:?}"));
            if self.stop_during_sync {
                self.active.borrow_mut().clear();
            }
            !self.sync_fails
        }

        async fn restart_sysntpd(&self) {
            self.calls.borrow_mut().push("restart_sysntpd".into());
        }
    }

    async fn bootstrap_with(startwrt: &str, net: &FakeNet) -> bool {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("startwrt"), startwrt).unwrap();
        bootstrap(dir.path(), net).await.unwrap()
    }

    #[test]
    fn peers_come_from_the_running_service_including_dhcp() {
        let mut services = serde_json::json!({"sysntpd": {"instances": {"instance1": {
            "running": true,
            "command": [
                NTPD, "-n", "-N", "-S", "/usr/sbin/ntpd-hotplug",
                "-p", PUBLIC, "-p", "192.0.2.1"
            ]
        }}}});
        assert_eq!(running_sysntpd_peers(&services), [PUBLIC, "192.0.2.1"]);
        services["sysntpd"]["instances"]["instance1"]["running"] = Value::Bool(false);
        assert!(running_sysntpd_peers(&services).is_empty());
        assert!(running_sysntpd_peers(&serde_json::json!({})).is_empty());
    }

    #[tokio::test]
    async fn doh_resolves_only_the_peers_ordinary_dns_could_not() {
        for (resolved, asked) in [(vec![], vec![LOCAL, PUBLIC]), (vec![LOCAL], vec![PUBLIC])] {
            let net = FakeNet {
                resolved,
                ..FakeNet::with_peers()
            };
            assert!(bootstrap_with(DOH, &net).await);
            assert_eq!(
                *net.calls.borrow(),
                [
                    format!("resolves {LOCAL}"),
                    format!("resolves {PUBLIC}"),
                    format!("doh [1.1.1.1] {asked:?}"),
                    format!("set_clock [{ADDRESS}]"),
                    "restart_sysntpd".to_string(),
                ]
            );
        }
    }

    #[tokio::test]
    async fn doh_is_unused_when_all_peers_resolve_or_the_clock_syncs() {
        for net in [
            FakeNet {
                resolved: vec![LOCAL, PUBLIC],
                ..FakeNet::with_peers()
            },
            FakeNet {
                sync_during_ordinary_lookup: true,
                ..FakeNet::with_peers()
            },
        ] {
            assert!(!bootstrap_with(DOH, &net).await);
            assert_eq!(net.calls.borrow().len(), 2);
        }
    }

    #[tokio::test]
    async fn nothing_is_looked_up_without_doh_or_running_ntp() {
        for (startwrt, net) in [
            (PLAIN, FakeNet::with_peers()),
            ("", FakeNet::with_peers()),
            (DOH, FakeNet::default()),
        ] {
            assert!(!bootstrap_with(startwrt, &net).await);
            assert!(net.calls.borrow().is_empty());
        }
    }

    #[tokio::test]
    async fn no_attempt_if_sysntpd_stopped_during_resolution_or_no_peer_answers() {
        for net in [
            FakeNet {
                stop_during_fallback: true,
                ..FakeNet::with_peers()
            },
            FakeNet {
                doh_answers: Vec::new(),
                ..FakeNet::with_peers()
            },
        ] {
            assert!(!bootstrap_with(DOH, &net).await);
            assert!(!net
                .calls
                .borrow()
                .iter()
                .any(|call| call.starts_with("set_clock")));
        }
    }

    #[tokio::test]
    async fn sysntpd_restarts_only_after_a_sync_and_only_if_still_running() {
        for (net, set) in [
            (
                FakeNet {
                    stop_during_sync: true,
                    ..FakeNet::with_peers()
                },
                true,
            ),
            (
                FakeNet {
                    sync_fails: true,
                    ..FakeNet::with_peers()
                },
                false,
            ),
        ] {
            assert_eq!(bootstrap_with(DOH, &net).await, set);
            assert!(!net.calls.borrow().contains(&"restart_sysntpd".to_string()));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_unusable_first_address_does_not_mask_a_later_peer() {
        let unavailable = IpAddr::V4(Ipv4Addr::BROADCAST);
        let available = if std::net::UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).is_ok() {
            IpAddr::V6(Ipv6Addr::LOCALHOST)
        } else {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        };
        assert_eq!(
            first_routable_peer([unavailable, available].into_iter(), NTP_PORT),
            Some(available)
        );
        assert_eq!(
            first_routable_peer([unavailable].into_iter(), NTP_PORT),
            None
        );
    }

    struct TestCert {
        cert: X509,
        key: PKey<Private>,
    }

    fn certificate(
        name: &str,
        days: (i64, i64),
        issuer: Option<&TestCert>,
        ip: Option<&str>,
    ) -> TestCert {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let at = |days: i64| Asn1Time::from_unix(now + days * 24 * 60 * 60).unwrap();
        let group = EcGroup::from_curve_name(Nid::X9_62_PRIME256V1).unwrap();
        let key = PKey::from_ec_key(EcKey::generate(&group).unwrap()).unwrap();
        let mut subject = X509NameBuilder::new().unwrap();
        subject.append_entry_by_text("CN", name).unwrap();
        let subject = subject.build();
        let mut cert = X509::builder().unwrap();
        cert.set_version(2).unwrap();
        cert.set_subject_name(&subject).unwrap();
        cert.set_issuer_name(issuer.map_or(&*subject, |ca| ca.cert.subject_name()))
            .unwrap();
        cert.set_pubkey(&key).unwrap();
        cert.set_not_before(&at(days.0)).unwrap();
        cert.set_not_after(&at(days.1)).unwrap();
        let mut constraints = BasicConstraints::new();
        if issuer.is_none() {
            constraints.critical().ca();
        }
        cert.append_extension(constraints.build().unwrap()).unwrap();
        if let Some(ip) = ip {
            let san = SubjectAlternativeName::new()
                .ip(ip)
                .build(&cert.x509v3_context(None, None))
                .unwrap();
            cert.append_extension(san).unwrap();
        }
        cert.sign(
            issuer.map_or(&key, |ca| &ca.key),
            openssl::hash::MessageDigest::sha256(),
        )
        .unwrap();
        TestCert {
            cert: cert.build(),
            key,
        }
    }

    #[test]
    fn a_doh_certificate_may_be_out_of_date_but_not_forged() {
        let der = |cert: &TestCert| CertificateDer::from(cert.cert.to_der().unwrap());
        let ca = certificate("trusted", (-3650, 3650), None, None);
        let other_ca = certificate("trusted", (-3650, 3650), None, None);
        let mut roots = RootCertStore::empty();
        roots.add(der(&ca)).unwrap();
        let verifier = UndatedVerifier::new(roots).unwrap();
        let verify = |cert: &TestCert| {
            verifier.verify_server_cert(
                &der(cert),
                &[],
                &ServerName::try_from("192.0.2.53").unwrap(),
                &[],
                UnixTime::now(),
            )
        };

        for days in [(-30, 30), (-90, -30), (30, 90)] {
            verify(&certificate("doh", days, Some(&ca), Some("192.0.2.53"))).unwrap();
        }
        for forged in [
            certificate("doh", (-30, 30), Some(&ca), Some("192.0.2.54")),
            certificate("doh", (-30, 30), Some(&ca), None),
            certificate("doh", (-30, 30), Some(&other_ca), Some("192.0.2.53")),
            certificate("doh", (-30, 30), None, Some("192.0.2.53")),
        ] {
            assert!(verify(&forged).is_err());
        }
    }
}
