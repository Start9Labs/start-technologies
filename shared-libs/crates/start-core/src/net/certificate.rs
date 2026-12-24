//! Certificate providers. A domain's certificate comes from the server's root
//! CA, an ACME authority, or certificates the operator imports under a
//! provider name.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use clap::Parser;
use clap::builder::ValueParserFactory;
use futures::FutureExt;
use futures::future::BoxFuture;
use imbl_value::InternedString;
use itertools::Itertools;
use openssl::pkey::{PKey, Private};
use openssl::x509::{X509, X509Ref};
use rpc_toolkit::{Context, HandlerArgs, HandlerExt, ParentHandler, from_fn_async};
use serde::{Deserialize, Serialize};
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::CryptoProvider;

use crate::RpcError;
use crate::context::{CliContext, RpcContext};
use crate::db::DbAccess;
use crate::db::model::{Database, DatabaseModel};
use crate::mcp::{EFFECT, Effect};
use crate::net::acme::{AcmeCert, AcmeProvider, certified_key};
use crate::net::ssl::{asn1_time_to_system_time, cert_is_unexpired, x509_sha256_fingerprint};
use crate::net::tls::{SingleCertResolver, TlsHandlerAction};
use crate::net::wildcard::covering_wildcard;
use crate::prelude::*;
use crate::util::future::NonDetachingJoinHandle;
use crate::util::serde::{HandlerExtSerde, Pem, display_serializable};

const LOCAL: &str = "local";

/// Where a domain's certificate comes from: `local` for the server's root CA,
/// an ACME directory URL (or `letsencrypt` / `letsencrypt-staging`), or the
/// name certificates were imported under.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, VisitFields)]
#[visit(ts(type = "z.string()"))]
pub struct CertProvider(InternedString);

rpc_toolkit::reflect_ts!(CertProvider);
rpc_toolkit::ts_export!(CertProvider, namespaces = [""]);

/// The kinds of [`CertProvider`].
pub enum CertProviderKind<'a> {
    Local,
    Acme(AcmeProvider),
    Imported(&'a str),
}

impl CertProvider {
    pub fn local() -> Self {
        Self(InternedString::intern(LOCAL))
    }
    pub fn acme(provider: &AcmeProvider) -> Self {
        Self(InternedString::intern(AsRef::<str>::as_ref(provider)))
    }
    pub fn kind(&self) -> CertProviderKind<'_> {
        if &*self.0 == LOCAL {
            CertProviderKind::Local
        } else if let Some(acme) = parse_acme(&self.0) {
            CertProviderKind::Acme(acme)
        } else {
            CertProviderKind::Imported(&self.0)
        }
    }
    pub fn as_acme(&self) -> Option<AcmeProvider> {
        match self.kind() {
            CertProviderKind::Acme(acme) => Some(acme),
            _ => None,
        }
    }
    pub fn as_imported(&self) -> Option<&str> {
        match self.kind() {
            CertProviderKind::Imported(name) => Some(name),
            _ => None,
        }
    }
}
impl Default for CertProvider {
    fn default() -> Self {
        Self::local()
    }
}
impl AsRef<str> for CertProvider {
    fn as_ref(&self) -> &str {
        &self.0
    }
}
impl std::fmt::Display for CertProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// An ACME provider written as a URL with a scheme, or as one of its aliases.
fn parse_acme(s: &str) -> Option<AcmeProvider> {
    if s.contains("://") || s.starts_with("letsencrypt") {
        s.parse().ok()
    } else {
        None
    }
}

impl FromStr for CertProvider {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        if s == LOCAL {
            return Ok(Self::local());
        }
        if s.contains("://") || s.starts_with("letsencrypt") {
            let acme = parse_acme(s).ok_or_else(|| {
                Error::new(
                    eyre!("{}", t!("net.certificate.invalid-provider", provider = s)),
                    ErrorKind::ParseUrl,
                )
            })?;
            return Ok(Self::acme(&acme));
        }
        if s.is_empty() || s.len() > 64 || s.chars().any(|c| c.is_control()) {
            return Err(Error::new(
                eyre!("{}", t!("net.certificate.invalid-provider", provider = s)),
                ErrorKind::InvalidRequest,
            ));
        }
        Ok(Self(InternedString::intern(s)))
    }
}
impl<'de> Deserialize<'de> for CertProvider {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        crate::util::serde::deserialize_from_str(deserializer)
    }
}
impl ValueParserFactory for CertProvider {
    type Parser = crate::util::FromStrParser<Self>;
    fn value_parser() -> Self::Parser {
        Self::Parser::new()
    }
}

/// Fails for an ACME provider that is not set up, or an imported provider
/// holding no certificates.
pub fn check_provider_exists(db: &DatabaseModel, provider: &CertProvider) -> Result<(), Error> {
    let network = db.as_public().as_server_info().as_network();
    let exists = match provider.kind() {
        CertProviderKind::Local => true,
        CertProviderKind::Acme(acme) => network.as_acme().contains_key(&acme)?,
        CertProviderKind::Imported(name) => network
            .as_imported_certificates()
            .contains_key(&InternedString::intern(name))?,
    };
    if exists {
        Ok(())
    } else {
        Err(Error::new(
            eyre!(
                "{}",
                t!("net.certificate.unknown-provider", provider = provider)
            ),
            ErrorKind::InvalidRequest,
        ))
    }
}

/// What the operator sees of an imported certificate.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct ImportedCertificate {
    /// The DNS names it covers, wildcards included.
    pub names: BTreeSet<InternedString>,
    pub not_after: DateTime<Utc>,
}

rpc_toolkit::reflect_ts!(ImportedCertificate);
rpc_toolkit::ts_export!(ImportedCertificate, namespaces = [""]);

/// Imported certificates by provider, then by leaf SHA-256 fingerprint.
pub type ImportedCertificates =
    BTreeMap<InternedString, BTreeMap<InternedString, ImportedCertificate>>;

/// The certificates and keys behind [`ImportedCertificates`], keyed alike.
pub type ImportedCertStore = BTreeMap<InternedString, BTreeMap<InternedString, StoredImportedCert>>;

#[derive(Debug, Deserialize, Serialize)]
pub struct StoredImportedCert {
    pub info: ImportedCertificate,
    pub cert: AcmeCert,
}

impl DbAccess<ImportedCertStore> for Database {
    fn access<'a>(db: &'a Model<Self>) -> &'a Model<ImportedCertStore> {
        db.as_private().as_key_store().as_imported()
    }
}

impl ImportedCertificate {
    /// Whether this certificate is valid for a name.
    pub fn covers(&self, name: &str) -> bool {
        self.names.contains(name)
            || covering_wildcard(name).is_some_and(|wildcard| self.names.contains(&wildcard))
    }
}

/// The imported certificate of a provider that serves a name for longest.
pub fn best_imported(
    store: &Model<ImportedCertStore>,
    provider: &str,
    name: &str,
) -> Result<Option<AcmeCert>, Error> {
    let now = Utc::now();
    let Some(certs) = store.as_idx(&InternedString::intern(provider)) else {
        return Ok(None);
    };
    let best = certs
        .as_entries()?
        .into_iter()
        .map(|(_, c)| c.de())
        .filter_ok(|c| {
            c.info.not_after > now
                && c.info.covers(name)
                && c.cert
                    .fullchain
                    .first()
                    .and_then(|leaf| cert_is_unexpired(&leaf.0).log_err())
                    .unwrap_or(false)
        })
        .fold_ok(None::<StoredImportedCert>, |best, c| match best {
            Some(best) if best.info.not_after >= c.info.not_after => Some(best),
            _ => Some(c),
        })?;
    Ok(best.map(|c| c.cert))
}

/// Certificate pruning requires a synchronized clock.
async fn expiry_clock() -> Option<DateTime<Utc>> {
    crate::init::check_time_is_synchronized()
        .await
        .log_err()
        .unwrap_or(false)
        .then(Utc::now)
}

/// Prunes expired certificates after time synchronization and every six hours.
pub fn spawn_expiry_pruning(db: TypedPatchDb<Database>) -> NonDetachingJoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let Some(now) = expiry_clock().await else {
                tokio::time::sleep(Duration::from_secs(30)).await;
                continue;
            };
            db.mutate(|db| {
                prune_acme_expired(db, now)?;
                update_imports(db, |store| prune_imported_expired(store, now))
            })
            .await
            .result
            .log_err();
            tokio::time::sleep(Duration::from_secs(6 * 60 * 60)).await;
        }
    })
    .into()
}

fn prune_acme_expired(db: &mut DatabaseModel, now: DateTime<Utc>) -> Result<(), Error> {
    db.as_private_mut()
        .as_key_store_mut()
        .as_acme_mut()
        .as_certs_mut()
        .mutate(|providers| {
            providers.retain(|_, certs| {
                certs.retain(|_, cert| {
                    cert.fullchain
                        .first()
                        .and_then(|leaf| not_after(&leaf.0).log_err())
                        .is_none_or(|expiry| expiry > now)
                });
                !certs.is_empty()
            });
            Ok(())
        })
}

fn prune_imported_expired(store: &mut ImportedCertStore, now: DateTime<Utc>) {
    store.retain(|_, certs| {
        certs.retain(|_, c| c.info.not_after > now);
        !certs.is_empty()
    });
}

/// The public catalog is a projection of the private store in the same revision.
fn update_imports(
    db: &mut DatabaseModel,
    update: impl FnOnce(&mut ImportedCertStore),
) -> Result<(), Error> {
    let catalog: ImportedCertificates = db
        .as_private_mut()
        .as_key_store_mut()
        .as_imported_mut()
        .mutate(|store| {
            update(store);
            Ok(store
                .iter()
                .map(|(provider, certs)| {
                    let metadata = certs
                        .iter()
                        .map(|(fp, stored)| (fp.clone(), stored.info.clone()))
                        .collect();
                    (provider.clone(), metadata)
                })
                .collect())
        })?;
    db.as_public_mut()
        .as_server_info_mut()
        .as_network_mut()
        .as_imported_certificates_mut()
        .ser(&catalog)
}

fn leaf_names(leaf: &X509Ref) -> BTreeSet<InternedString> {
    leaf.subject_alt_names()
        .into_iter()
        .flatten()
        .filter_map(|name| {
            name.dnsname()
                .map(|n| InternedString::intern(n.to_ascii_lowercase()))
        })
        .collect()
}

fn not_after(leaf: &X509Ref) -> Result<DateTime<Utc>, Error> {
    Ok(asn1_time_to_system_time(leaf.not_after())?.into())
}

/// Imports require a DNS leaf and a matching key usable by the TLS listener.
fn parse_import(
    fullchain: &str,
    key: &str,
    crypto_provider: &CryptoProvider,
) -> Result<(AcmeCert, ImportedCertificate), Error> {
    let invalid = || {
        Error::new(
            eyre!("{}", t!("net.certificate.invalid")),
            ErrorKind::InvalidRequest,
        )
    };
    let chain = X509::stack_from_pem(fullchain.as_bytes()).map_err(|_| invalid())?;
    let key = PKey::<Private>::private_key_from_pem(key.as_bytes()).map_err(|_| invalid())?;
    let leaf = chain.first().ok_or_else(invalid)?;
    if !leaf.public_key()?.public_eq(&key) {
        return Err(Error::new(
            eyre!("{}", t!("net.certificate.key-mismatch")),
            ErrorKind::InvalidRequest,
        ));
    }
    if !cert_is_unexpired(leaf)? {
        return Err(Error::new(
            eyre!("{}", t!("net.certificate.expired")),
            ErrorKind::InvalidRequest,
        ));
    }
    let names = leaf_names(leaf);
    if names.is_empty() {
        return Err(Error::new(
            eyre!("{}", t!("net.certificate.no-names")),
            ErrorKind::InvalidRequest,
        ));
    }
    let info = ImportedCertificate {
        names,
        not_after: not_after(leaf)?,
    };
    let cert = AcmeCert {
        key: crate::util::serde::Der64(key),
        fullchain: chain.into_iter().map(Pem).collect(),
    };
    certified_key(&cert, crypto_provider).map_err(|_| invalid())?;
    Ok((cert, info))
}

pub fn certificate_api<C: Context>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "import",
            from_fn_async(import)
                .with_metadata(EFFECT, Effect::Write.into())
                .with_metadata("sync_db", Value::Bool(true))
                .with_about("about.import-certificate")
                .no_cli(),
        )
        .subcommand(
            "import",
            from_fn_async(cli_import)
                .no_ts()
                .no_display()
                .with_about("about.import-certificate"),
        )
        .subcommand(
            "list",
            from_fn_async(list)
                .with_metadata(EFFECT, Effect::Read.into())
                .with_display_serializable()
                .with_custom_display_fn(|HandlerArgs { params, .. }, res| {
                    use prettytable::*;
                    if let Some(format) = params.format {
                        return display_serializable(format, res);
                    }
                    let mut table = Table::new();
                    table.add_row(row![bc =>
                        t!("net.certificate.table-provider"),
                        t!("net.certificate.table-fingerprint"),
                        t!("net.certificate.table-names"),
                        t!("net.certificate.table-expires"),
                    ]);
                    for (provider, certs) in &res {
                        for (fingerprint, cert) in certs {
                            table.add_row(row![
                                provider,
                                fingerprint,
                                cert.names.iter().join(", "),
                                cert.not_after.to_rfc3339(),
                            ]);
                        }
                    }
                    print_table(&table)?;
                    Ok(())
                })
                .with_about("about.list-certificates")
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "remove",
            from_fn_async(remove)
                .with_metadata(EFFECT, Effect::Destructive.into())
                .with_metadata("sync_db", Value::Bool(true))
                .no_display()
                .with_about("about.remove-certificate")
                .with_call_remote::<CliContext>(),
        )
}

#[derive(Debug, Clone, Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct ImportCertificateParams {
    pub provider: CertProvider,
    /// PEM certificate chain, leaf first.
    pub fullchain: String,
    /// PEM private key of the leaf.
    pub key: String,
}

rpc_toolkit::reflect_ts!(ImportCertificateParams);
rpc_toolkit::ts_export!(ImportCertificateParams, namespaces = [""]);

pub async fn import(
    ctx: RpcContext,
    ImportCertificateParams {
        provider,
        fullchain,
        key,
    }: ImportCertificateParams,
) -> Result<InternedString, Error> {
    let Some(name) = provider.as_imported() else {
        return Err(Error::new(
            eyre!(
                "{}",
                t!("net.certificate.invalid-provider", provider = provider)
            ),
            ErrorKind::InvalidRequest,
        ));
    };
    let name = InternedString::intern(name);
    let (cert, info) = parse_import(&fullchain, &key, &ctx.net_controller.crypto_provider)?;
    let fingerprint = InternedString::intern(x509_sha256_fingerprint(&cert.fullchain[0].0)?);
    let now = expiry_clock().await;
    ctx.db
        .mutate(|db| {
            if let Some(now) = now {
                prune_acme_expired(db, now)?;
            }
            update_imports(db, |store| {
                store
                    .entry(name)
                    .or_default()
                    .insert(fingerprint.clone(), StoredImportedCert { info, cert });
                if let Some(now) = now {
                    prune_imported_expired(store, now);
                }
            })
        })
        .await
        .result?;
    Ok(fingerprint)
}

#[derive(Debug, Clone, Deserialize, Serialize, Parser)]
#[group(skip)]
#[command(rename_all = "kebab-case")]
pub struct CliImportCertificateParams {
    #[arg(help = "help.arg.cert-provider-name")]
    pub provider: CertProvider,
    #[arg(help = "help.arg.cert-fullchain-path")]
    pub fullchain: PathBuf,
    #[arg(help = "help.arg.cert-key-path")]
    pub key: PathBuf,
}

async fn cli_import(
    HandlerArgs {
        context: ctx,
        parent_method,
        method,
        params:
            CliImportCertificateParams {
                provider,
                fullchain,
                key,
            },
        ..
    }: HandlerArgs<CliContext, CliImportCertificateParams>,
) -> Result<(), RpcError> {
    let fullchain = tokio::fs::read_to_string(&fullchain)
        .await
        .with_ctx(|_| (ErrorKind::Filesystem, fullchain.display().to_string()))?;
    let key = tokio::fs::read_to_string(&key)
        .await
        .with_ctx(|_| (ErrorKind::Filesystem, key.display().to_string()))?;
    let fingerprint = ctx
        .call_remote::<RpcContext>(
            &parent_method.into_iter().chain(method).join("."),
            to_value(&ImportCertificateParams {
                provider,
                fullchain,
                key,
            })?,
        )
        .await?;
    println!("{}", from_value::<InternedString>(fingerprint)?);
    Ok(())
}

pub async fn list(ctx: RpcContext) -> Result<ImportedCertificates, Error> {
    ctx.db
        .peek()
        .await
        .as_public()
        .as_server_info()
        .as_network()
        .as_imported_certificates()
        .de()
}

#[derive(Debug, Clone, Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct RemoveCertificateParams {
    #[arg(help = "help.arg.cert-provider-name")]
    pub provider: CertProvider,
    /// The certificate to remove. Unset removes every certificate of the provider.
    #[arg(long, help = "help.arg.cert-fingerprint")]
    pub fingerprint: Option<InternedString>,
}

rpc_toolkit::reflect_ts!(RemoveCertificateParams);
rpc_toolkit::ts_export!(RemoveCertificateParams, namespaces = [""]);

pub async fn remove(
    ctx: RpcContext,
    RemoveCertificateParams {
        provider,
        fingerprint,
    }: RemoveCertificateParams,
) -> Result<(), Error> {
    let provider = InternedString::intern(provider.as_ref());
    ctx.db
        .mutate(|db| {
            update_imports(db, |store| {
                remove_from(store, &provider, fingerprint.as_ref())
            })
        })
        .await
        .result
}

fn remove_from(
    providers: &mut ImportedCertStore,
    provider: &InternedString,
    fingerprint: Option<&InternedString>,
) {
    match fingerprint {
        Some(fingerprint) => {
            if let Some(certs) = providers.get_mut(provider) {
                certs.remove(fingerprint);
                if certs.is_empty() {
                    providers.remove(provider);
                }
            }
        }
        None => {
            providers.remove(provider);
        }
    }
}

/// Serves the imported certificate a provider holds for a name.
pub trait ServeImported: Send + Sync {
    fn config_for<'a>(
        &'a self,
        provider: &'a str,
        name: &'a str,
    ) -> BoxFuture<'a, Option<TlsHandlerAction>>;
}

pub struct ImportedTlsHandler<M: HasModel> {
    pub db: TypedPatchDb<M>,
    pub crypto_provider: Arc<CryptoProvider>,
}

impl<M> ServeImported for ImportedTlsHandler<M>
where
    M: HasModel<Model = Model<M>> + DbAccess<ImportedCertStore> + Send + Sync + 'static,
{
    fn config_for<'a>(
        &'a self,
        provider: &'a str,
        name: &'a str,
    ) -> BoxFuture<'a, Option<TlsHandlerAction>> {
        async move {
            let peek = self.db.peek().await;
            let cert = best_imported(M::access(&peek), provider, name).log_err()??;
            let key = certified_key(&cert, &self.crypto_provider).log_err()?;
            Some(TlsHandlerAction::Tls(
                ServerConfig::builder_with_provider(self.crypto_provider.clone())
                    .with_safe_default_protocol_versions()
                    .log_err()?
                    .with_no_client_auth()
                    .with_cert_resolver(Arc::new(SingleCertResolver(Arc::new(key)))),
            ))
        }
        .boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::tls::test::provider;

    #[test]
    fn providers_parse_by_kind() {
        assert!(matches!(
            "local".parse::<CertProvider>().unwrap().kind(),
            CertProviderKind::Local
        ));
        assert!(matches!(
            "letsencrypt".parse::<CertProvider>().unwrap().kind(),
            CertProviderKind::Acme(_)
        ));
        assert!(matches!(
            "https://acme.example/dir"
                .parse::<CertProvider>()
                .unwrap()
                .kind(),
            CertProviderKind::Acme(_)
        ));
        assert!(matches!(
            "My Wildcard".parse::<CertProvider>().unwrap().kind(),
            CertProviderKind::Imported("My Wildcard")
        ));
        assert!("".parse::<CertProvider>().is_err());
        assert_eq!(
            "letsencrypt".parse::<CertProvider>().unwrap(),
            CertProvider::acme(&"letsencrypt".parse().unwrap())
        );
    }

    fn pem_pair(names: &[&str]) -> (String, String, PKey<Private>) {
        use crate::net::ssl::{CertBranding, SANInfo, gen_nistp256, make_self_signed};
        let key = gen_nistp256().unwrap();
        let sans = SANInfo::new(&names.iter().map(|n| InternedString::intern(*n)).collect());
        let cert = make_self_signed((&key, &sans), &CertBranding::start_os("test")).unwrap();
        (
            String::from_utf8(cert.to_pem().unwrap()).unwrap(),
            String::from_utf8(key.private_key_to_pem_pkcs8().unwrap()).unwrap(),
            key,
        )
    }

    #[test]
    fn an_import_names_what_its_leaf_covers() {
        let (chain, key, _) = pem_pair(&["*.example.com", "example.com"]);
        let (_, info) = parse_import(&chain, &key, &provider()).unwrap();
        assert_eq!(
            info.names,
            BTreeSet::from([
                InternedString::intern("*.example.com"),
                InternedString::intern("example.com"),
            ])
        );
        assert!(info.not_after > Utc::now());
    }

    #[test]
    fn an_import_whose_key_is_not_the_leafs_is_refused() {
        let (chain, _, _) = pem_pair(&["example.com"]);
        let (_, other, _) = pem_pair(&["example.com"]);
        assert!(parse_import(&chain, &other, &provider()).is_err());
        assert!(parse_import("not pem", &other, &provider()).is_err());
    }

    #[test]
    fn pruning_the_only_import_drops_the_provider_from_the_catalog() {
        let mut db = DatabaseModel::from(imbl_value::json!({
            "public": {"serverInfo": {"network": {"importedCertificates": {}}}},
            "private": {"keyStore": {"imported": {}}}
        }));
        let (chain, key, _) = pem_pair(&["example.com"]);
        let (cert, info) = parse_import(&chain, &key, &provider()).unwrap();
        let expiry = info.not_after;
        let name = InternedString::intern("provider");
        let fingerprint =
            InternedString::intern(x509_sha256_fingerprint(&cert.fullchain[0].0).unwrap());
        update_imports(&mut db, |store| {
            store.entry(name.clone()).or_default().insert(
                fingerprint.clone(),
                StoredImportedCert {
                    info: info.clone(),
                    cert,
                },
            );
        })
        .unwrap();
        let catalog = |db: &DatabaseModel| {
            db.as_public()
                .as_server_info()
                .as_network()
                .as_imported_certificates()
                .de()
                .unwrap()
        };
        assert_eq!(catalog(&db)[&name][&fingerprint], info);

        update_imports(&mut db, |store| prune_imported_expired(store, expiry)).unwrap();
        assert!(catalog(&db).is_empty());
        assert!(
            best_imported(
                db.as_private().as_key_store().as_imported(),
                &name,
                "example.com"
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn an_imported_wildcard_covers_one_label_below() {
        let cert = ImportedCertificate {
            names: BTreeSet::from([InternedString::intern("*.example.com")]),
            not_after: Utc::now(),
        };
        assert!(cert.covers("app.example.com"));
        assert!(!cert.covers("example.com"));
        assert!(!cert.covers("a.app.example.com"));
    }
}
