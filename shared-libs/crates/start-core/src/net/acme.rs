use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv6Addr};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use clap::Parser;
use clap::builder::ValueParserFactory;
use futures::FutureExt;
use futures::future::{BoxFuture, Shared, WeakShared};
use imbl::OrdMap;
use imbl_value::InternedString;
use instant_acme::{Error as AcmeError, LetsEncrypt};
use itertools::Itertools;
use openssl::pkey::{PKey, Private};
use openssl::x509::X509;
use regex::Regex;
use rpc_toolkit::{Context, HandlerExt, ParentHandler, from_fn_async};
use serde::{Deserialize, Serialize};
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::CryptoProvider;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::sign::CertifiedKey;
use url::Url;

use crate::GatewayId;
use crate::context::{CliContext, RpcContext};
use crate::db::model::public::{AcmeSettings, NetworkInterfaceInfo};
use crate::db::model::{Database, DatabaseModel};
use crate::db::{DbAccess, DbAccessByKey, DbAccessMut};
use crate::error::ErrorData;
use crate::mcp::{EFFECT, Effect};
use crate::net::dns::{QueryDnsRes, query_public_dns};
use crate::net::gateway::{
    CheckPortParams, CheckPortRes, CheckPortV6Res, check_port, check_port_on_gua,
};
use crate::net::ssl::{cert_is_unexpired, should_use_cert};
use crate::net::tls::SingleCertResolver;
use crate::net::utils::ipv6_is_local;
use crate::net::vhost::ACME_CHALLENGE_PORT;
use crate::prelude::*;
use crate::util::serde::{Der64, HandlerExtSerde, Pem};
use crate::util::sync::{SyncMutex, Watch};
use crate::util::{FromStrParser, GeneralGuard};

mod order;

pub const ACME_TLS_ALPN_NAME: &[u8] = b"acme-tls/1";

/// Challenge certificates published by in-flight orders.
/// Each order retires its own entries when it settles or loses its last waiter.
pub type AcmeTlsAlpnCache = Arc<SyncMutex<BTreeMap<InternedString, (Arc<()>, Arc<CertifiedKey>)>>>;

type OrderFuture = Shared<BoxFuture<'static, Option<CertifiedKey>>>;

/// Per-SAN admission state shared by every listener. Waiters own running orders.
pub struct OrderEntry {
    provider: AcmeProvider,
    in_flight: Option<WeakShared<BoxFuture<'static, Option<CertifiedKey>>>>,
    /// On failure: server-supplied `Retry-After` (when present) or
    /// [`DEFAULT_FAILURE_BACKOFF`]. Inside this window `get_cert`
    /// returns `None` instead of starting a new order.
    backoff_until: Option<Instant>,
    /// Set once reported, so retries stay silent; dropped with the entry.
    reported: bool,
}

impl OrderEntry {
    fn new(provider: AcmeProvider) -> Self {
        Self {
            provider,
            in_flight: None,
            backoff_until: None,
            reported: false,
        }
    }

    fn pending(&self) -> Option<OrderFuture> {
        self.in_flight
            .as_ref()?
            .upgrade()
            .filter(|f| f.peek().is_none())
    }
}

/// Told the SANs of a failed order and why, to surface to the operator.
pub type ReportOrderFailure =
    Arc<dyn Fn(BTreeSet<InternedString>, String) -> BoxFuture<'static, ()> + Send + Sync>;

/// Cooldown for failures without a server-supplied `Retry-After`. Long
/// enough to break the per-connection retry loop.
const DEFAULT_FAILURE_BACKOFF: Duration = Duration::from_secs(60);

/// Cap on server-supplied `Retry-After` so a misbehaving directory
/// can't indefinitely silence cert issuance.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

fn retry_after_from_order_error(err: &AcmeError) -> Option<Duration> {
    match err {
        AcmeError::RateLimited { retry_after, .. } => retry_after.map(|deadline| {
            deadline
                .duration_since(SystemTime::now())
                .unwrap_or_default()
                .min(MAX_RETRY_AFTER)
        }),
        AcmeError::Timeout(Some(deadline)) => Some(
            deadline
                .saturating_duration_since(Instant::now())
                .min(MAX_RETRY_AFTER),
        ),
        _ => None,
    }
}

pub struct AcmeTlsHandler<M: HasModel> {
    pub db: TypedPatchDb<M>,
    pub acme_cache: AcmeTlsAlpnCache,
    pub crypto_provider: Arc<CryptoProvider>,
    pub in_progress: Watch<BTreeMap<BTreeSet<InternedString>, OrderEntry>>,
    pub report_failure: Option<ReportOrderFailure>,
    pub interfaces: Watch<OrdMap<GatewayId, NetworkInterfaceInfo>>,
}
impl<M> AcmeTlsHandler<M>
where
    for<'a> M: DbAccessByKey<AcmeSettings, Key<'a> = &'a AcmeProvider>
        + DbAccessMut<AcmeCertStore>
        + HasModel<Model = Model<M>>
        + Send
        + Sync
        + 'static,
{
    pub async fn get_cert(
        &self,
        san_info: &BTreeSet<InternedString>,
        AcmeIssuance { provider, gateway }: &AcmeIssuance,
    ) -> Option<CertifiedKey> {
        let peek = self.db.peek().await;
        let cached = cached_cert(
            <M as DbAccess<AcmeCertStore>>::access(&peek),
            provider,
            san_info,
        );
        if let Some(cert) = &cached {
            if cert
                .fullchain
                .get(0)
                .and_then(|c| should_use_cert(&c.0).log_err())
                .unwrap_or(false)
            {
                self.in_progress.send_if_modified(|map| {
                    let settled = map
                        .get(san_info)
                        .is_some_and(|entry| entry.pending().is_none());
                    settled && map.remove(san_info).is_some()
                });
                return certified_key(cert, &self.crypto_provider).log_err();
            }
        }

        let renewing = || {
            certified_key(
                cached.as_ref().filter(|c| unexpired(c))?,
                &self.crypto_provider,
            )
            .log_err()
        };

        let Some(contact) = <M as DbAccessByKey<AcmeSettings>>::access_by_key(&peek, provider)
            .and_then(|settings| settings.as_contact().de().log_err())
        else {
            return renewing();
        };
        drop(peek);

        let order = self.in_progress.send_modify(|map| {
            match admit_order(map, san_info, provider, cached.is_some(), Instant::now()) {
                OrderAdmission::Join(future) => return Some(future),
                OrderAdmission::Wait => return None,
                OrderAdmission::Start => (),
            }
            let entry = map
                .entry(san_info.clone())
                .or_insert_with(|| OrderEntry::new(provider.clone()));
            if &entry.provider != provider {
                *entry = OrderEntry::new(provider.clone());
            }

            let provider_clone = provider.clone();
            let gateway = gateway.clone();
            let report_failure = self.report_failure.clone();
            let acme_cache = self.acme_cache.clone();
            let db = self.db.clone();
            let in_progress = self.in_progress.clone();
            let san_info_clone = san_info.clone();
            let contact_clone = contact.clone();
            let crypto_provider = self.crypto_provider.clone();
            let route = self.interfaces.peek(|interfaces| {
                let info = interfaces.get(&gateway)?;
                Some((info.ip_info.as_ref()?.scope_id, info.dns.servers.clone()))
            });

            let fut = async move {
                let owner = Arc::new(());
                let challenge_scope = GeneralGuard::new(|| {
                    acme_cache.mutate(|cache| {
                        cache.retain(|_, (claimant, _)| !Arc::ptr_eq(claimant, &owner));
                    });
                });

                let res = tokio::time::timeout(Duration::from_secs(120), async {
                    order::order(
                        |identifier, cert| {
                            let domain =
                                InternedString::from_display(&identifier.authorized(false));
                            if san_info_clone.contains(&domain) {
                                acme_cache.mutate(|cache| {
                                    cache.insert(domain, (owner.clone(), Arc::new(cert)));
                                });
                            }
                            Ok(())
                        },
                        provider_clone.0.as_str(),
                        &san_info_clone,
                        &AcmeCertCache(&db),
                        &contact_clone,
                        &crypto_provider,
                        Box::new({
                            let (index, dns_servers) = route.ok_or_else(|| {
                                AcmeError::Other(
                                    std::io::Error::new(
                                        std::io::ErrorKind::NotConnected,
                                        "ACME gateway is unavailable",
                                    )
                                    .into(),
                                )
                            })?;
                            order::AcmeHttpClient::via_gateway(&gateway, index, &dns_servers)?
                        }),
                    )
                    .await
                })
                .await;

                challenge_scope.drop();

                let (cert, failure) = match res {
                    Ok(Ok(cert)) => (Some(cert), None),
                    Ok(Err(e)) => {
                        let retry_after = retry_after_from_order_error(&e);
                        tracing::warn!("ACME order failed for {san_info_clone:?}: {e}");
                        tracing::debug!("{e:?}");
                        (
                            None,
                            Some((
                                retry_after.unwrap_or(DEFAULT_FAILURE_BACKOFF),
                                e.to_string(),
                            )),
                        )
                    }
                    Err(_) => {
                        tracing::warn!("ACME order timed out for {san_info_clone:?} after 120s");
                        (
                            None,
                            Some((
                                DEFAULT_FAILURE_BACKOFF,
                                t!("acme.order-timed-out").to_string(),
                            )),
                        )
                    }
                };

                if let Some((d, error)) = failure {
                    let report = in_progress.send_modify(|map| {
                        let Some(entry) = map.get_mut(&san_info_clone) else {
                            return false;
                        };
                        entry.in_flight = None;
                        entry.backoff_until = Some(Instant::now() + d);
                        tracing::info!("ACME order for {san_info_clone:?} backing off for {d:?}");
                        std::mem::replace(&mut entry.reported, true) == false
                    });
                    if report {
                        if let Some(report) = &report_failure {
                            report(san_info_clone.clone(), error).await;
                        }
                    }
                }

                cert
            }
            .boxed()
            .shared();

            entry.in_flight = fut.downgrade();
            Some(fut)
        });

        match order {
            Some(future) => future.await.or_else(renewing),
            None => renewing(),
        }
    }

    pub(super) async fn order_config(
        &self,
        name: &str,
        issuance: &AcmeIssuance,
    ) -> Option<ServerConfig> {
        let cert = self
            .get_cert(&BTreeSet::from([name.into()]), issuance)
            .await?;
        self.server_config(Arc::new(cert))
    }

    /// Serves an unexpired certificate regardless of which listener ordered it.
    pub(super) async fn cached_config(
        &self,
        name: &str,
        provider: &AcmeProvider,
    ) -> Option<ServerConfig> {
        let peek = self.db.peek().await;
        let store = <M as DbAccess<AcmeCertStore>>::access(&peek);
        let cert = cached_cert(store, provider, &BTreeSet::from([name.into()]))?;
        if !unexpired(&cert) {
            return None;
        }
        self.server_config(Arc::new(
            certified_key(&cert, &self.crypto_provider).log_err()?,
        ))
    }

    /// An ALPN challenge can answer only from an order in flight.
    pub(super) fn challenge_config(&self, name: &str) -> Option<ServerConfig> {
        let cert = self
            .acme_cache
            .peek(|c| c.get(name).map(|(_, cert)| cert.clone()))?;
        let mut cfg = self.server_config(cert)?;
        cfg.alpn_protocols = vec![ACME_TLS_ALPN_NAME.to_vec()];
        Some(cfg)
    }

    fn server_config(&self, cert: Arc<CertifiedKey>) -> Option<ServerConfig> {
        Some(
            ServerConfig::builder_with_provider(self.crypto_provider.clone())
                .with_safe_default_protocol_versions()
                .log_err()?
                .with_no_client_auth()
                .with_cert_resolver(Arc::new(SingleCertResolver(cert))),
        )
    }
}

fn cached_cert(
    store: &Model<AcmeCertStore>,
    provider: &AcmeProvider,
    sans: &BTreeSet<InternedString>,
) -> Option<AcmeCert> {
    store
        .as_certs()
        .as_idx(&provider.0)?
        .as_idx(JsonKey::new_ref(sans))?
        .de()
        .log_err()
}

const MAX_NEW_ORDERS: usize = 8;
const MAX_ORDER_ENTRIES: usize = 1024;

enum OrderAdmission {
    Join(OrderFuture),
    Start,
    Wait,
}

/// Uncertified names need admission for every new order, including retries.
fn admit_order(
    map: &mut BTreeMap<BTreeSet<InternedString>, OrderEntry>,
    names: &BTreeSet<InternedString>,
    provider: &AcmeProvider,
    renewal: bool,
    now: Instant,
) -> OrderAdmission {
    if let Some(entry) = map.get(names) {
        if let Some(future) = entry.pending() {
            return if &entry.provider == provider {
                OrderAdmission::Join(future)
            } else {
                OrderAdmission::Wait
            };
        }
        if &entry.provider == provider && entry.backoff_until.is_some_and(|until| until > now) {
            return OrderAdmission::Wait;
        }
    }
    if !renewal && map.values().filter(|e| e.pending().is_some()).count() >= MAX_NEW_ORDERS {
        return OrderAdmission::Wait;
    }
    if map.len() >= MAX_ORDER_ENTRIES {
        map.retain(|_, e| {
            e.pending().is_some() || e.backoff_until.is_some_and(|until| until > now)
        });
    }
    if renewal || map.contains_key(names) || map.len() < MAX_ORDER_ENTRIES {
        OrderAdmission::Start
    } else {
        OrderAdmission::Wait
    }
}

fn unexpired(cert: &AcmeCert) -> bool {
    cert.fullchain
        .get(0)
        .and_then(|c| cert_is_unexpired(&c.0).log_err())
        .unwrap_or(false)
}

pub(crate) fn certified_key(
    cert: &AcmeCert,
    crypto_provider: &CryptoProvider,
) -> Result<CertifiedKey, ErrorData> {
    Ok(CertifiedKey::from_der(
        cert.fullchain
            .iter()
            .map(|c| Ok(CertificateDer::from(c.0.to_der()?)))
            .collect::<Result<_, Error>>()?,
        PrivateKeyDer::from(PrivatePkcs8KeyDer::from(
            cert.key
                .0
                .private_key_to_pkcs8()
                .with_kind(ErrorKind::OpenSsl)?,
        )),
        crypto_provider,
    )
    .with_kind(ErrorKind::TLSInit)?)
}

/// The authority that issues a name's certificate, and the gateway the name is
/// published on, which carries the order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcmeIssuance {
    pub provider: AcmeProvider,
    pub gateway: GatewayId,
}

#[derive(Debug, Default, Deserialize, Serialize, HasModel)]
#[model = "Model<Self>"]
pub struct AcmeCertStore {
    pub accounts: BTreeMap<JsonKey<Vec<String>>, Der64<pkcs8::Document>>,
    pub certs: BTreeMap<Url, BTreeMap<JsonKey<BTreeSet<InternedString>>, AcmeCert>>,
}
impl AcmeCertStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl DbAccess<AcmeCertStore> for Database {
    fn access<'a>(db: &'a Model<Self>) -> &'a Model<AcmeCertStore> {
        db.as_private().as_key_store().as_acme()
    }
}
impl DbAccessMut<AcmeCertStore> for Database {
    fn access_mut<'a>(db: &'a mut Model<Self>) -> &'a mut Model<AcmeCertStore> {
        db.as_private_mut().as_key_store_mut().as_acme_mut()
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct AcmeCert {
    pub key: Der64<PKey<Private>>,
    pub fullchain: Vec<Pem<X509>>,
}

pub struct AcmeCertCache<'a, M: HasModel>(pub &'a TypedPatchDb<M>);
impl<'a, M> AcmeCertCache<'a, M>
where
    M: HasModel<Model = Model<M>> + DbAccessMut<AcmeCertStore> + Send + Sync,
{
    async fn read_account(&self, contacts: &[&str]) -> Result<Option<Vec<u8>>, ErrorData> {
        let contacts = JsonKey::new(contacts.into_iter().map(|s| (*s).to_owned()).collect_vec());
        let peek = self.0.peek().await;
        let Some(account) = M::access(&peek).as_accounts().as_idx(&contacts) else {
            return Ok(None);
        };
        Ok(Some(account.de()?.0.into_vec()))
    }

    async fn write_account(&self, contacts: &[&str], contents: &[u8]) -> Result<(), ErrorData> {
        let contacts = JsonKey::new(contacts.into_iter().map(|s| (*s).to_owned()).collect_vec());
        let key = pkcs8::Document::try_from(contents).with_kind(ErrorKind::Deserialization)?;
        self.0
            .mutate(|db| {
                M::access_mut(db)
                    .as_accounts_mut()
                    .insert(&contacts, &Der64::new(key))
            })
            .await
            .result?;
        Ok(())
    }

    async fn write_certificate(
        &self,
        sans: &BTreeSet<InternedString>,
        directory_url: &str,
        cert: &AcmeCert,
    ) -> Result<(), ErrorData> {
        tracing::info!("Saving new certificate for {sans:?}");
        let identifiers = JsonKey::new_ref(sans);
        let directory_url = directory_url
            .parse::<Url>()
            .with_kind(ErrorKind::ParseUrl)?;
        self.0
            .mutate(|db| {
                M::access_mut(db)
                    .as_certs_mut()
                    .upsert(&directory_url, || Ok(BTreeMap::new()))?
                    .insert(identifiers, cert)
            })
            .await
            .result?;

        Ok(())
    }
}

pub fn acme_api<C: Context>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "init",
            from_fn_async(init)
                .with_metadata(EFFECT, Effect::Destructive.into())
                .with_metadata("sync_db", Value::Bool(true))
                .no_display()
                .with_about("about.setup-acme-certificate-acquisition")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "remove",
            from_fn_async(remove)
                .with_metadata(EFFECT, Effect::Destructive.into())
                .with_metadata("sync_db", Value::Bool(true))
                .no_display()
                .with_about("about.remove-acme-certificate-acquisition-configuration")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "check-private-domain",
            from_fn_async(check_private_domain)
                .with_metadata(EFFECT, Effect::Read.into())
                .with_display_serializable()
                .with_about("about.check-acme-private-domain")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "check-challenge",
            from_fn_async(check_challenge)
                .with_metadata(EFFECT, Effect::Read.into())
                .with_display_serializable()
                .with_about("about.check-acme-challenge-reachability")
                .with_call_remote::<CliContext>(),
        )
}

#[derive(Debug, Clone, Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct CheckChallengeParams {
    #[arg(help = "help.arg.fqdn")]
    pub fqdn: InternedString,
    #[arg(help = "help.arg.gateway-id")]
    pub gateway: GatewayId,
    #[arg(long, help = "help.arg.acme-provider")]
    pub acme: AcmeProvider,
}

rpc_toolkit::reflect_ts!(CheckChallengeParams);
rpc_toolkit::ts_export!(CheckChallengeParams, namespaces = [""]);

/// Reachability of the port a certificate authority validates on. A null leg
/// went unprobed.
#[derive(Debug, Clone, Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct CheckChallengeRes {
    pub port: Option<CheckPortRes>,
    pub port_v6: Option<CheckPortV6Res>,
}

rpc_toolkit::reflect_ts!(CheckChallengeRes);
rpc_toolkit::ts_export!(CheckChallengeRes, namespaces = [""]);

/// Probes the challenge port. `None` when the authority's certificate has life left.
pub async fn check_challenge(
    ctx: RpcContext,
    CheckChallengeParams {
        fqdn,
        gateway,
        acme,
    }: CheckChallengeParams,
) -> Result<Option<CheckChallengeRes>, Error> {
    if !challenge_pending(&ctx.db.peek().await, &fqdn, &acme)? {
        return Ok(None);
    }

    Ok(Some(probe_challenge(ctx, gateway, None).await))
}

async fn probe_challenge(
    ctx: RpcContext,
    gateway: GatewayId,
    ipv6: Option<Ipv6Addr>,
) -> CheckChallengeRes {
    let params = CheckPortParams {
        port: ACME_CHALLENGE_PORT,
        gateway,
    };
    let (port, port_v6) = tokio::join!(
        check_port(ctx.clone(), params.clone()),
        check_port_on_gua(ctx, params, ipv6),
    );
    CheckChallengeRes {
        port: port.log_err(),
        port_v6: port_v6.log_err().flatten(),
    }
}

/// True from the start of the renewal window, not from expiry.
fn challenge_pending(
    db: &DatabaseModel,
    fqdn: &InternedString,
    acme: &AcmeProvider,
) -> Result<bool, Error> {
    let sans: BTreeSet<InternedString> = [fqdn.clone()].into_iter().collect();
    let Some(cert) = db
        .as_private()
        .as_key_store()
        .as_acme()
        .as_certs()
        .as_idx(&acme.0)
        .and_then(|p| p.as_idx(JsonKey::new_ref(&sans)))
    else {
        return Ok(true);
    };
    Ok(!cert
        .de()?
        .fullchain
        .first()
        .and_then(|c| should_use_cert(&c.0).log_err())
        .unwrap_or(false))
}

/// An ACME authority validates a private domain over the internet: public DNS
/// must name a gateway's WAN IP, and that gateway must forward the challenge
/// port to this server.
#[derive(Debug, Clone, Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct PrivateAcmeChecks {
    pub dns: QueryDnsRes,
    /// Reachability through the gateways assigned to validate this name.
    /// Null while the certificate is outside its renewal window.
    pub challenge: Option<BTreeMap<GatewayId, CheckChallengeRes>>,
}

rpc_toolkit::reflect_ts!(PrivateAcmeChecks);
rpc_toolkit::ts_export!(PrivateAcmeChecks, namespaces = [""]);

#[derive(Debug, Clone, Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct CheckPrivateDomainParams {
    #[arg(help = "help.arg.fqdn")]
    pub fqdn: InternedString,
    #[arg(long, help = "help.arg.acme-provider")]
    pub acme: AcmeProvider,
}

rpc_toolkit::reflect_ts!(CheckPrivateDomainParams);
rpc_toolkit::ts_export!(CheckPrivateDomainParams, namespaces = [""]);

pub(super) fn can_validate_acme(info: &NetworkInterfaceInfo) -> bool {
    info.ip_info.as_ref().is_some_and(|i| {
        i.wan_ip.is_some()
            || i.subnets
                .iter()
                .any(|net| matches!(net.addr(), IpAddr::V6(ip) if !ipv6_is_local(ip)))
    })
}

pub async fn check_private_domain(
    ctx: RpcContext,
    CheckPrivateDomainParams { fqdn, acme }: CheckPrivateDomainParams,
) -> Result<PrivateAcmeChecks, Error> {
    if !challenge_pending(&ctx.db.peek().await, &fqdn, &acme)? {
        return Ok(PrivateAcmeChecks {
            dns: QueryDnsRes::default(),
            challenge: None,
        });
    }
    let dns = query_public_dns(&fqdn).await.log_err().unwrap_or_default();
    let wan_gateways = ctx.net_controller.vhost.validation_gateways(&fqdn, &acme);
    let ipv6 = dns.ipv6;
    let challenge = futures::future::join_all(wan_gateways.into_iter().map(|gateway| {
        let ctx = ctx.clone();
        async move {
            let result = probe_challenge(ctx, gateway.clone(), ipv6).await;
            (gateway, result)
        }
    }))
    .await;
    Ok(PrivateAcmeChecks {
        dns,
        challenge: Some(challenge.into_iter().collect()),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, VisitFields)]
#[visit(ts(type = "z.string()"))]
pub struct AcmeProvider(pub Url);

rpc_toolkit::reflect_ts!(AcmeProvider);
impl FromStr for AcmeProvider {
    type Err = <Url as FromStr>::Err;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "letsencrypt" => LetsEncrypt::Production.url().parse(),
            "letsencrypt-staging" => LetsEncrypt::Staging.url().parse(),
            s => s.parse(),
        }
        .map(|mut u: Url| {
            let path = u
                .path_segments()
                .into_iter()
                .flatten()
                .filter(|p| !p.is_empty())
                .map(|p| p.to_owned())
                .collect::<Vec<_>>();
            if let Ok(mut path_mut) = u.path_segments_mut() {
                path_mut.clear();
                path_mut.extend(path);
            }
            u
        })
        .map(Self)
    }
}
impl<'de> Deserialize<'de> for AcmeProvider {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        crate::util::serde::deserialize_from_str(deserializer)
    }
}
impl AsRef<str> for AcmeProvider {
    fn as_ref(&self) -> &str {
        self.0.as_str()
    }
}
impl AsRef<AcmeProvider> for AcmeProvider {
    fn as_ref(&self) -> &AcmeProvider {
        self
    }
}
impl ValueParserFactory for AcmeProvider {
    type Parser = FromStrParser<Self>;
    fn value_parser() -> Self::Parser {
        Self::Parser::new()
    }
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
pub struct InitAcmeParams {
    #[arg(long, help = "help.arg.acme-provider")]
    pub provider: AcmeProvider,
    #[arg(long, help = "help.arg.acme-contact")]
    pub contact: Vec<String>,
}

rpc_toolkit::reflect_ts!(InitAcmeParams);
rpc_toolkit::ts_export!(InitAcmeParams, namespaces = [""]);

lazy_static::lazy_static! {
    static ref EMAIL_REGEX: Regex =
        Regex::new(r"^[^@\s]+@[^@\s]+\.[^@\s]+$").unwrap();
}

fn invalid_contact_err(contact: &str) -> Error {
    Error::new(
        eyre!("{}", t!("acme.invalid-contact", contact = contact)),
        ErrorKind::InvalidRequest,
    )
}

// RFC 8555 §7.3 requires contact URLs; Let's Encrypt accepts `mailto:`.
fn validate_contact(contact: &str) -> Result<(), Error> {
    let url = contact
        .parse::<Url>()
        .map_err(|_| invalid_contact_err(contact))?;
    if url.scheme() != "mailto" {
        return Err(invalid_contact_err(contact));
    }
    if !EMAIL_REGEX.is_match(url.path()) {
        return Err(invalid_contact_err(contact));
    }
    Ok(())
}

fn normalize_contact(contact: String) -> Result<String, Error> {
    if validate_contact(&contact).is_ok() {
        return Ok(contact);
    }
    let prefixed = format!("mailto:{contact}");
    if validate_contact(&prefixed).is_ok() {
        return Ok(prefixed);
    }
    Err(invalid_contact_err(&contact))
}

pub async fn init(
    ctx: RpcContext,
    InitAcmeParams { provider, contact }: InitAcmeParams,
) -> Result<(), Error> {
    let contact = contact
        .into_iter()
        .map(normalize_contact)
        .collect::<Result<Vec<_>, _>>()?;
    ctx.db
        .mutate(|db| {
            db.as_public_mut()
                .as_server_info_mut()
                .as_network_mut()
                .as_acme_mut()
                .insert(&provider, &AcmeSettings { contact })
        })
        .await
        .result?;
    Ok(())
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
pub struct RemoveAcmeParams {
    #[arg(long, help = "help.arg.acme-provider")]
    pub provider: AcmeProvider,
}

rpc_toolkit::reflect_ts!(RemoveAcmeParams);
rpc_toolkit::ts_export!(RemoveAcmeParams, namespaces = [""]);

pub async fn remove(
    ctx: RpcContext,
    RemoveAcmeParams { provider }: RemoveAcmeParams,
) -> Result<(), Error> {
    ctx.db
        .mutate(|db| {
            db.as_public_mut()
                .as_server_info_mut()
                .as_network_mut()
                .as_acme_mut()
                .remove(&provider)
        })
        .await
        .result?;
    Ok(())
}

#[cfg(test)]
mod admission_tests {
    use super::*;

    fn name(i: usize) -> BTreeSet<InternedString> {
        BTreeSet::from([InternedString::from_display(&format_args!(
            "n{i}.example.com"
        ))])
    }

    #[test]
    fn saturated_orders_hold_uncertified_retries_but_admit_renewals() {
        let now = Instant::now();
        let provider: AcmeProvider = "letsencrypt".parse().unwrap();
        let retry = name(MAX_NEW_ORDERS);
        let new = name(MAX_NEW_ORDERS + 1);
        let pending: Vec<OrderFuture> = (0..MAX_NEW_ORDERS)
            .map(|_| futures::future::pending().boxed().shared())
            .collect();
        let mut map: BTreeMap<_, _> = pending
            .iter()
            .enumerate()
            .map(|(i, future)| {
                (
                    name(i),
                    OrderEntry {
                        in_flight: future.downgrade(),
                        ..OrderEntry::new(provider.clone())
                    },
                )
            })
            .collect();
        map.insert(
            retry.clone(),
            OrderEntry {
                backoff_until: Some(now),
                ..OrderEntry::new(provider.clone())
            },
        );
        for names in [&retry, &new] {
            assert!(matches!(
                admit_order(&mut map, names, &provider, false, now),
                OrderAdmission::Wait
            ));
        }
        assert!(matches!(
            admit_order(&mut map, &retry, &provider, true, now),
            OrderAdmission::Start
        ));
        assert!(matches!(
            admit_order(&mut map, &name(0), &provider, false, now),
            OrderAdmission::Join(_)
        ));
        drop(pending);
        assert!(matches!(
            admit_order(&mut map, &retry, &provider, false, now),
            OrderAdmission::Start
        ));
    }

    #[test]
    fn a_full_table_retires_settled_state() {
        let now = Instant::now();
        let provider: AcmeProvider = "letsencrypt".parse().unwrap();
        let mut map: BTreeMap<_, _> = (0..MAX_ORDER_ENTRIES)
            .map(|i| {
                let entry = OrderEntry {
                    backoff_until: (i % 2 == 0).then(|| now + Duration::from_secs(60)),
                    ..OrderEntry::new(provider.clone())
                };
                (name(i), entry)
            })
            .collect();
        assert!(matches!(
            admit_order(&mut map, &name(MAX_ORDER_ENTRIES), &provider, false, now),
            OrderAdmission::Start
        ));
        assert_eq!(map.len(), MAX_ORDER_ENTRIES / 2);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use instant_acme::{Error as AcmeError, Problem};

    use super::{
        MAX_RETRY_AFTER, normalize_contact, retry_after_from_order_error, validate_contact,
    };

    fn rate_limit(retry_after: Option<SystemTime>) -> AcmeError {
        AcmeError::RateLimited {
            retry_after,
            problem: serde_json::from_value(serde_json::json!({
                "type": "urn:ietf:params:acme:error:rateLimited",
                "detail": "Please visit: https://portal.letsencrypt.org/sfe/v1/unpause?jwt=test-token",
                "status": 429,
            })).unwrap(),
        }
    }

    #[test]
    fn rate_limited_with_retry_after_passes_through() {
        let err = rate_limit(Some(SystemTime::now() + Duration::from_secs(120)));
        let duration = retry_after_from_order_error(&err).unwrap();
        assert!(duration <= Duration::from_secs(120));
        assert!(duration > Duration::from_secs(115));
    }

    #[test]
    fn rate_limited_retry_after_capped_at_max() {
        let err = rate_limit(Some(
            SystemTime::now() + Duration::from_secs(365 * 24 * 60 * 60),
        ));
        assert_eq!(retry_after_from_order_error(&err), Some(MAX_RETRY_AFTER));
    }

    #[test]
    fn rate_limited_past_deadline_returns_zero() {
        assert_eq!(
            retry_after_from_order_error(&rate_limit(Some(SystemTime::UNIX_EPOCH))),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn rate_limited_without_retry_after_returns_none() {
        assert_eq!(retry_after_from_order_error(&rate_limit(None)), None);
    }

    #[test]
    fn non_429_problem_returns_none() {
        let problem: Problem = serde_json::from_value(serde_json::json!({"status":503})).unwrap();
        assert_eq!(retry_after_from_order_error(&AcmeError::Api(problem)), None);
    }

    #[test]
    fn polling_retry_deadline_is_capped_and_past_deadlines_allow_retry() {
        let err = AcmeError::Timeout(Some(std::time::Instant::now() + MAX_RETRY_AFTER * 2));
        assert_eq!(retry_after_from_order_error(&err), Some(MAX_RETRY_AFTER));
        let err = AcmeError::Timeout(Some(std::time::Instant::now() - Duration::from_secs(1)));
        assert_eq!(retry_after_from_order_error(&err), Some(Duration::ZERO));
        assert_eq!(
            retry_after_from_order_error(&AcmeError::Timeout(None)),
            None
        );
    }

    #[test]
    fn non_http_errors_return_none() {
        assert_eq!(retry_after_from_order_error(&AcmeError::Crypto), None);
    }

    #[test]
    fn notification_preserves_unpause_link_in_every_locale() {
        let error = rate_limit(None).to_string();
        for locale in ["en_US", "de_DE", "es_ES", "fr_FR", "pl_PL"] {
            let message =
                crate::prelude::t!("acme.order-failed-message", locale = locale, error = error);
            assert!(
                message.contains("https://portal.letsencrypt.org/sfe/v1/unpause?jwt=test-token"),
                "{locale}: {message}"
            );
        }
    }

    #[test]
    fn validate_contact_accepts_mailto_uri() {
        assert!(validate_contact("mailto:admin@example.com").is_ok());
        assert!(validate_contact("mailto:user.name+tag@sub.example.co.uk").is_ok());
    }

    #[test]
    fn validate_contact_rejects_bare_email() {
        assert!(validate_contact("admin@example.com").is_err());
    }

    #[test]
    fn validate_contact_rejects_non_mailto_scheme() {
        assert!(validate_contact("https://example.com/contact").is_err());
        assert!(validate_contact("tel:+15551234567").is_err());
    }

    #[test]
    fn validate_contact_rejects_mailto_without_valid_email() {
        assert!(validate_contact("mailto:").is_err());
        assert!(validate_contact("mailto:not-an-email").is_err());
        assert!(validate_contact("mailto:no-tld@localhost").is_err());
        assert!(validate_contact("mailto:has space@example.com").is_err());
        assert!(validate_contact("mailto:two@@example.com").is_err());
    }

    #[test]
    fn validate_contact_rejects_empty() {
        assert!(validate_contact("").is_err());
    }

    #[test]
    fn normalize_contact_passes_through_valid_mailto() {
        assert_eq!(
            normalize_contact("mailto:admin@example.com".into()).unwrap(),
            "mailto:admin@example.com",
        );
    }

    #[test]
    fn normalize_contact_prepends_mailto_for_bare_email() {
        assert_eq!(
            normalize_contact("admin@example.com".into()).unwrap(),
            "mailto:admin@example.com",
        );
    }

    #[test]
    fn normalize_contact_rejects_garbage_even_with_prefix() {
        assert!(normalize_contact("not an email".into()).is_err());
        assert!(normalize_contact("https://example.com".into()).is_err());
        assert!(normalize_contact("".into()).is_err());
    }
}
