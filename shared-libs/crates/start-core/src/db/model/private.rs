use std::collections::BTreeMap;

use patch_db::{HasModel, Value};
use serde::{Deserialize, Serialize};

use crate::PackageId;
use crate::auth::Sessions;
use crate::backup::target::cifs::CifsTargets;
use crate::net::forward::AvailablePorts;
use crate::net::keys::KeyStore;
use crate::notifications::Notifications;
use crate::prelude::*;
use crate::update::security::SecurityNotifications;
use crate::util::serde::{Der64, Pem};

#[derive(Debug, Deserialize, Serialize, HasModel)]
#[serde(rename_all = "camelCase")]
#[model = "Model<Self>"]
pub struct Private {
    pub key_store: KeyStore,
    pub password: String, // argon2 hash
    #[serde(default)]
    pub sessions: Sessions,
    /// Retains the persisted name for existing databases.
    #[serde(default = "generate_server_identity_key", rename = "developerKey")]
    pub server_identity_key: Der64<ed25519_dalek::SigningKey>,
    pub ssh_privkey: Pem<ssh_key::PrivateKey>,
    pub available_ports: AvailablePorts,
    pub notifications: Notifications,
    #[serde(default)]
    pub os_security_notifications: SecurityNotifications,
    #[serde(default)]
    pub registry_cursors: BTreeMap<url::Url, crate::registry::sync::RegistryCursor>,
    #[serde(default)]
    pub push: crate::notifications::push::PushState,
    pub cifs: CifsTargets,
    #[serde(default)]
    pub backup_history: BTreeMap<String, crate::backup::history::BackupRun>,
    #[serde(default)]
    pub backup_target_credentials: BTreeMap<
        crate::backup::target::BackupTargetId,
        crate::shared_volumes::SharedVolumeCredentials,
    >,
    #[serde(default)]
    pub shared_volume_credentials: BTreeMap<
        crate::shared_volumes::SharedVolumeId,
        crate::shared_volumes::SharedVolumeCredentials,
    >,
    #[serde(default)]
    pub smtp_credentials: BTreeMap<crate::smtp::SmtpServerId, crate::smtp::SmtpCredentials>,
    /// The server the server-wide SMTP setting became; read by packages built before per-service SMTP.
    #[serde(default)]
    pub legacy_smtp_server: Option<crate::smtp::SmtpServerId>,
    /// The from address of the server-wide SMTP setting.
    #[serde(default)]
    pub legacy_smtp_from: Option<String>,
    /// Packages that may import SMTP credentials into the table.
    #[serde(default)]
    pub smtp_import_pending: std::collections::BTreeSet<PackageId>,
    #[serde(default)]
    pub package_stores: BTreeMap<PackageId, Value>,
}

pub fn generate_server_identity_key() -> Der64<ed25519_dalek::SigningKey> {
    Der64(ed25519_dalek::SigningKey::generate(
        &mut crate::util::crypto::os_rng(),
    ))
}
