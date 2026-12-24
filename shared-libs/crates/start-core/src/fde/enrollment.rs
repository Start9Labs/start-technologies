//! Enable-owned signing identities and shared MOK-request authentication.
//! Firmware approval codes authorize enrollment, never data unlock or recovery.
//! Stopping setup pauses enrollment while retaining signing and recovery authorities.
//! Withdrawal covers setup-owned pending requests, never enrolled MOKs.

use std::fmt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use openssl::pkey::{PKey, Private};
use openssl::x509::X509;
use patch_db::ModelExt;
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use visit_rs::{VisitFields, VisitVariants};
use zeroize::Zeroizing;

use crate::context::RpcContext;
use crate::prelude::*;
use crate::util::crypto::gen_nistp256;
use crate::util::future::complete_owned_operation;
use crate::util::io::{
    TmpDir, open_file, read_file_to_string, read_secret_file, write_file_private_atomic,
};
use crate::util::mok::{
    DKMS_MOK_PUB, MokEnrollment, MokRequest, enrollment_status, request_marker,
};
use crate::util::serde::Pem;
use crate::util::{GeneralBoxedGuard, Invoke, new_guid};

#[derive(Clone, Deserialize, Serialize)]
pub struct Enrollment {
    pub(crate) image_key: Pem<PKey<Private>>,
    pub(crate) image_certificate: Pem<X509>,
    pub(crate) manifest_key: Pem<PKey<Private>>,
    pub(crate) policy_key: Pem<PKey<Private>>,
    approval_code: Option<String>,
    #[serde(default)]
    state: SetupState,
    #[serde(default)]
    pub(crate) administrator: Option<super::enable::AdministratorSetup>,
}

impl fmt::Debug for Enrollment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Enrollment").finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Deserialize, Serialize, VisitVariants)]
#[serde(rename_all = "camelCase")]
pub enum CertificatePurpose {
    Image,
    Modules,
}
rpc_toolkit::reflect_ts!(CertificatePurpose);

#[derive(Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct CertificateProgress {
    pub purpose: CertificatePurpose,
    /// SHA-256 of the DER certificate.
    pub sha256: String,
    /// SHA-1 display fingerprint for comparison with MokManager, not trust authorization.
    pub firmware_fingerprint: String,
    pub enrollment: MokEnrollment,
}
rpc_toolkit::reflect_ts!(CertificateProgress);

/// Firmware enrollment observation, not proof of active disk protection.
#[derive(Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct FdeEnrollmentProgress {
    pub firmware_enrolled: bool,
    pub approval_code: Option<String>,
    pub certificates: Vec<CertificateProgress>,
}
rpc_toolkit::reflect_ts!(FdeEnrollmentProgress);

fn requires_authentication_request(enrollment: MokEnrollment, approval_code: Option<&str>) -> bool {
    enrollment == MokEnrollment::NotEnrolled
        || (enrollment == MokEnrollment::Pending && approval_code.is_some())
}

impl Enrollment {
    pub(crate) async fn generate(runtime: &Path) -> Result<Self, Error> {
        super::memory::require_tmpfs(runtime)?;
        let memory = super::memory::ProcessSecretMemory::protect()?;
        let directory = runtime.join(format!("startos-fde-enrollment-{}", new_guid()));
        std::fs::DirBuilder::new().mode(0o700).create(&directory)?;
        let _cleanup = GeneralBoxedGuard::new({
            let directory = directory.clone();
            move || {
                let _ = std::fs::remove_dir_all(directory);
            }
        });
        let key = directory.join("image.key");
        let certificate = directory.join("image.pem");
        Command::new("/usr/lib/systemd/ukify")
            .args(["genkey", "--config=/dev/null"])
            .arg(format!("--secureboot-private-key={}", key.display()))
            .arg(format!(
                "--secureboot-certificate={}",
                certificate.display()
            ))
            .invoke(ErrorKind::OpenSsl)
            .await?;
        let encoded_key = read_secret_file(open_file(&key).await?).await?;
        let image_key = PKey::private_key_from_pem(&encoded_key)?;
        let image_certificate =
            X509::from_pem(read_file_to_string(&certificate).await?.as_bytes())?;
        image_key.rsa()?;
        if !image_key.public_eq(image_certificate.public_key()?.as_ref()) {
            return Err(Error::new(
                eyre!(t!("error.invalid-request")),
                ErrorKind::OpenSsl,
            ));
        }
        memory.check()?;
        Ok(Self {
            image_key: Pem(image_key),
            image_certificate: Pem(image_certificate),
            manifest_key: Pem(gen_nistp256()?),
            policy_key: Pem(gen_nistp256()?),
            approval_code: Some(new_guid().chars().take(16).collect()),
            state: SetupState::Enabling,
            administrator: None,
        })
    }
}

pub(super) fn require_acknowledgment(acknowledged: bool) -> Result<(), Error> {
    if !acknowledged {
        return Err(Error::new(
            eyre!(t!("fde.enrollment.offline-acknowledgment")),
            ErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

fn hardware_required() -> Error {
    Error::new(
        eyre!(t!("fde.enrollment.hardware-required")),
        ErrorKind::Bios,
    )
}

fn require_hardware(secure_boot: bool, tpm_version: Option<&str>) -> Result<(), Error> {
    if secure_boot && tpm_version.map(str::trim) == Some("2") {
        Ok(())
    } else {
        Err(hardware_required())
    }
}

/// Begins enrollment and prepares administrator authority after firmware approval.
/// Requires an acknowledged generic-UEFI enable request; activation remains separate.
pub async fn begin(
    ctx: RpcContext,
    password: Zeroizing<String>,
    acknowledged_offline: bool,
) -> Result<FdeEnrollmentProgress, Error> {
    complete_owned_operation(async move {
        let _exclusive = ctx.password_changes.lock().await;
        require_acknowledgment(acknowledged_offline)?;
        if !super::api::supported_platform(&crate::PLATFORM) {
            return Err(hardware_required());
        }
        let snapshot = ctx.db.peek().await;
        crate::auth::check_password_async(&snapshot.as_private().as_password().de()?, &password)
            .await?;
        crate::disk::fde::validate_new_password(&password)?;
        let pool = crate::disk::fde::LuksPool::system(&ctx.disk_guid)?;
        require_hardware(
            crate::util::mok::is_secure_boot_enabled().await,
            crate::util::io::maybe_read_file_to_string("/sys/class/tpm/tpm0/tpm_version_major")
                .await?
                .as_deref(),
        )?;
        #[cfg(target_os = "linux")]
        super::capture::check_eligibility().await?;
        let current_hash = crate::auth::shadow_hash(&password).await?;
        let request = MokRequest::acquire_for_enrollment().await?;
        recover_before_enrollment(&ctx.db, &request, Path::new("/"), &current_hash).await?;
        let zram_was_active = crate::system::zram_active().await?;
        let result = async {
            crate::system::disable_zram().await?;
            let progress = enroll(&ctx, &request).await?;
            drop(request);
            if progress.firmware_enrolled {
                super::enable::prepare_administrator(&ctx.db, &ctx.account, &pool, &password)
                    .await?;
                #[cfg(target_os = "linux")]
                super::capture::prepare(&ctx).await?;
            }
            Ok(progress)
        }
        .await;
        if result.is_err() {
            restore_uncommitted_zram(&ctx.db, zram_was_active)
                .await
                .log_err();
        }
        result
    })
    .await
}

/// The caller holds `password_changes` before the MOK lease and hashes the freshly verified password.
/// Console recovery and withdrawal complete before setup reserves shared authentication.
async fn recover_before_enrollment(
    db: &TypedPatchDb<crate::db::model::Database>,
    request: &MokRequest,
    root: &Path,
    current_hash: &str,
) -> Result<(), Error> {
    crate::account::password::recover_shadow_in(db, root).await?;
    recover_pause(db, request, current_hash).await?;
    request.resume_setup_withdrawal(current_hash).await
}

/// The caller owns `password_changes` through the authority check and swap change.
pub(crate) async fn restore_uncommitted_zram(
    db: &TypedPatchDb<crate::db::model::Database>,
    was_active: bool,
) -> Result<(), Error> {
    if was_active && !super::memory::requires_protection(&db.peek().await) {
        crate::system::enable_zram().await?;
    }
    Ok(())
}

/// The caller owns `password_changes` and disables managed swap.
async fn enroll(ctx: &RpcContext, request: &MokRequest) -> Result<FdeEnrollmentProgress, Error> {
    super::memory::require_tmpfs(Path::new("/run"))?;
    let memory = super::memory::ProcessSecretMemory::protect()?;
    let snapshot = ctx.db.peek().await;
    let mut enrollment = match snapshot.as_private().as_fde_enrollment().de()? {
        Some(enrollment) => enrollment,
        None => {
            let enrollment = Enrollment::generate(Path::new("/run")).await?;
            ctx.db
                .mutate(|db| {
                    db.as_private_mut()
                        .as_fde_enrollment_mut()
                        .ser(&Some(enrollment.clone()))
                })
                .await
                .result?;
            enrollment
        }
    };
    if enrollment.resume()? {
        ctx.db
            .mutate(|db| {
                db.as_private_mut()
                    .as_fde_enrollment_mut()
                    .ser(&Some(enrollment.clone()))
            })
            .await
            .result?;
    }
    let workspace = TmpDir::new().await?;
    let required = required_certificates(&enrollment.image_certificate, &workspace).await?;
    let certificate = enrollment.image_certificate.to_der()?;
    let modules = match required.get(1) {
        Some((_, path)) => Some(tokio::fs::read(path).await?),
        None => None,
    };
    let reservation = request.setup();
    let mut pending = Vec::new();
    let mut needs_request = false;
    for (_, certificate) in &required {
        let status = enrollment_status(certificate).await?;
        needs_request |=
            requires_authentication_request(status, enrollment.approval_code.as_deref());
        if status != MokEnrollment::Enrolled {
            pending.push(certificate.clone());
        }
    }
    if needs_request {
        let code = reservation
            .reserve(
                request,
                &certificate,
                modules.as_deref(),
                enrollment.approval_code.as_deref(),
            )
            .await?;
        let hash = crate::util::crypto::shadow_password_hash(code)?;
        request.submit_setup(&pending, &hash, code).await?;
    }
    let progress =
        observe_certificates(request, enrollment.approval_code.clone(), required).await?;
    if progress
        .certificates
        .iter()
        .any(|certificate| certificate.enrollment == MokEnrollment::NotEnrolled)
    {
        return Err(Error::new(
            eyre!(t!("fde.enrollment.request-not-recorded")),
            ErrorKind::Bios,
        ));
    }
    let firmware_enrolled = progress.firmware_enrolled;
    if firmware_enrolled && !reservation.is_live(request).await? {
        enrollment.approval_code = None;
        ctx.db
            .mutate(|db| {
                db.as_private_mut()
                    .as_fde_enrollment_mut()
                    .ser(&Some(enrollment.clone()))
            })
            .await
            .result?;
        reservation.clear().await?;
    }
    workspace.delete().await?;
    memory.check()?;
    Ok(progress)
}

async fn required_certificates(
    image_certificate: &X509,
    workspace: &Path,
) -> Result<Vec<(CertificatePurpose, PathBuf)>, Error> {
    let image = workspace.join("image.der");
    write_file_private_atomic(&image, &image_certificate.to_der()?).await?;
    let mut required = vec![(CertificatePurpose::Image, image)];
    if request_marker(Path::new(DKMS_MOK_PUB)).await? {
        let modules = workspace.join("modules.der");
        write_file_private_atomic(&modules, &tokio::fs::read(DKMS_MOK_PUB).await?).await?;
        required.push((CertificatePurpose::Modules, modules));
    }
    Ok(required)
}

async fn observe_certificates(
    request: &MokRequest,
    approval_code: Option<String>,
    required: Vec<(CertificatePurpose, PathBuf)>,
) -> Result<FdeEnrollmentProgress, Error> {
    let mut certificates = Vec::new();
    let mut pending = false;
    let mut requested = true;
    for (purpose, path) in &required {
        let enrollment = enrollment_status(path).await?;
        if enrollment != MokEnrollment::Enrolled {
            let held = request.import_pending(path).await?;
            pending |= held;
            requested &= held;
        }
        let der = tokio::fs::read(path).await?;
        certificates.push(CertificateProgress {
            purpose: *purpose,
            sha256: hex::encode(openssl::sha::sha256(&der)),
            firmware_fingerprint: hex::encode(openssl::sha::sha1(&der)),
            enrollment,
        });
    }
    let mut progress = FdeEnrollmentProgress {
        firmware_enrolled: certificates
            .iter()
            .all(|certificate| certificate.enrollment == MokEnrollment::Enrolled),
        approval_code: None,
        certificates,
    };
    if pending && requested {
        if let Some(code) = approval_code {
            let paths = required
                .into_iter()
                .map(|(_, path)| path)
                .collect::<Vec<_>>();
            if request.setup().authenticates(&code, &paths).await? {
                progress.approval_code = Some(code);
            }
        }
    }
    Ok(progress)
}

/// Public enrollment projection; deserialization never decodes signing or recovery keys.
#[derive(Deserialize)]
pub(crate) struct EnrollmentObservation {
    image_certificate: Pem<X509>,
    approval_code: Option<String>,
    #[serde(default)]
    pub(super) state: SetupState,
}

impl EnrollmentObservation {
    pub(super) fn read(db: &crate::db::model::DatabaseModel) -> Result<Option<Self>, Error> {
        Ok(from_value(
            db.as_private().as_fde_enrollment().as_value().clone(),
        )?)
    }

    /// Observes firmware without submitting requests or advancing persisted setup intent.
    /// The caller reads this record under the same request lease.
    pub(super) async fn progress(
        &self,
        request: &MokRequest,
    ) -> Result<FdeEnrollmentProgress, Error> {
        let workspace = TmpDir::new().await?;
        let result = observe_certificates(
            request,
            (self.state == SetupState::Enabling)
                .then(|| self.approval_code.clone())
                .flatten(),
            required_certificates(&self.image_certificate, &workspace).await?,
        )
        .await;
        workspace.delete().await?;
        result
    }
}

mod pause;
use pause::recover_pause;
pub use pause::{SetupState, pause};
pub(crate) use pause::{pause_pending, recover_on_access, recover_with_password};

#[cfg(test)]
mod recovery_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enrollment_progress_reports_only_firmware_observations() {
        let progress = FdeEnrollmentProgress {
            firmware_enrolled: true,
            approval_code: None,
            certificates: Vec::new(),
        };
        assert_eq!(
            serde_json::to_value(progress).unwrap(),
            serde_json::json!({
                "firmwareEnrolled": true,
                "approvalCode": null,
                "certificates": [],
            })
        );
    }

    #[test]
    fn status_projection_defaults_legacy_intent_without_decoding_private_authorities() {
        let account = crate::account::AccountInfo::new(
            "fixture-password",
            std::time::SystemTime::now(),
            None,
        )
        .unwrap();
        let mut record = serde_json::json!({
            "image_certificate": Pem(account.root_ca_cert),
            "approval_code": "approval",
            "image_key": "unreadable-private-key",
            "manifest_key": "unreadable-private-key",
            "policy_key": "unreadable-private-key",
            "administrator": "unreadable-recovery-authority"
        });
        let legacy: EnrollmentObservation = serde_json::from_value(record.clone()).unwrap();
        assert_eq!(legacy.state, SetupState::Enabling);
        record["state"] = serde_json::json!("paused");
        let paused: EnrollmentObservation = serde_json::from_value(record.clone()).unwrap();
        assert_eq!(paused.state, SetupState::Paused);
        record["state"] = serde_json::json!("unknown");
        assert!(serde_json::from_value::<EnrollmentObservation>(record).is_err());
    }

    #[test]
    fn pending_membership_requires_repair_with_the_retained_approval_code() {
        for code in [None, Some("approval")] {
            assert!(requires_authentication_request(
                MokEnrollment::NotEnrolled,
                code
            ));
            assert!(!requires_authentication_request(
                MokEnrollment::Enrolled,
                code
            ));
        }
        assert!(requires_authentication_request(
            MokEnrollment::Pending,
            Some("approval")
        ));
        assert!(!requires_authentication_request(
            MokEnrollment::Pending,
            None
        ));
    }

    #[test]
    fn offline_acknowledgment_precedes_enrollment() {
        assert!(require_acknowledgment(false).is_err());
        require_acknowledgment(true).unwrap();
    }

    #[test]
    fn hardware_admission_rejects_absent_or_older_tpm_and_disabled_secure_boot() {
        for version in [None, Some("1"), Some(""), Some("3")] {
            let error = require_hardware(true, version).unwrap_err();
            assert_eq!(
                error.to_string(),
                require_hardware(false, Some("2")).unwrap_err().to_string()
            );
        }
        require_hardware(true, Some("2\n")).unwrap();
    }

    #[tokio::test]
    async fn request_ownership_is_intent_not_enrollment_and_rejects_symlinks() {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("request.der");
        assert!(!request_marker(&marker).await.unwrap());
        std::fs::write(&marker, b"public certificate").unwrap();
        assert!(request_marker(&marker).await.unwrap());
        std::fs::remove_file(&marker).unwrap();
        std::os::unix::fs::symlink("/dev/null", &marker).unwrap();
        assert!(request_marker(&marker).await.is_err());
    }

    #[tokio::test]
    #[ignore = "requires the native mokutil component fixture"]
    async fn native_reserved_subjects_survive_root_changes_and_release_abandoned_requests() {
        let root = PathBuf::from(std::env::var_os("FDE_MOK_NATIVE_ROOT").unwrap());
        let directory = root.join("reservation");
        std::fs::create_dir(&directory).unwrap();
        let lease = MokRequest::in_fixture(&root).await.unwrap();
        let reservation = lease.setup();
        let markers = [
            directory.join("enrollment.der"),
            directory.join("enrollment-modules.der"),
        ];
        let image = std::fs::read(root.join("certificate.der")).unwrap();
        let module_path = root.join("other.der");
        let modules = std::fs::read(&module_path).unwrap();
        let replacement_path = root.join("replacement.der");
        let replacement = std::fs::read(&replacement_path).unwrap();
        let variables = root.join("efivars");
        let pending = variables.join("MokNew-605dab50-e046-4300-abb6-3dd810dd8b23");
        let enrolled = variables.join("MokListRT-605dab50-e046-4300-abb6-3dd810dd8b23");
        assert!(!reservation.is_live(&lease).await.unwrap());
        assert_eq!(
            reservation
                .reserve(&lease, &image, Some(&modules), Some("approval"))
                .await
                .unwrap(),
            "approval"
        );
        assert_eq!(std::fs::read(&markers[0]).unwrap(), image);
        assert_eq!(std::fs::read(&markers[1]).unwrap(), modules);
        assert!(reservation.is_live(&lease).await.unwrap());
        let submitted = std::fs::read(&pending).unwrap();
        std::fs::remove_file(&pending).unwrap();
        assert!(!reservation.is_live(&lease).await.unwrap());
        assert!(markers.iter().all(|path| path.exists()));
        std::fs::write(&pending, submitted).unwrap();
        std::fs::remove_file(&module_path).unwrap();
        assert!(reservation.is_live(&lease).await.unwrap());
        std::fs::write(&enrolled, std::fs::read(&pending).unwrap()).unwrap();
        assert_eq!(
            enrollment_status(&markers[1]).await.unwrap(),
            MokEnrollment::Enrolled
        );
        assert!(reservation.is_live(&lease).await.unwrap());
        assert!(
            reservation
                .reserve(&lease, &replacement, Some(&replacement), Some("approval"))
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(&markers[0]).unwrap(), image);
        assert_eq!(std::fs::read(&markers[1]).unwrap(), modules);
        assert!(
            reservation
                .reserve(&lease, &image, Some(&modules), None)
                .await
                .is_err()
        );
        assert!(reservation.is_live(&lease).await.unwrap());
        reservation
            .reserve(&lease, &image, Some(&modules), Some("approval"))
            .await
            .unwrap();
        std::fs::remove_file(&markers[0]).unwrap();
        assert!(reservation.is_live(&lease).await.unwrap());
        let original = std::fs::read(&pending).unwrap();
        std::fs::write(&pending, [original.as_slice(), b"malformed tail"].concat()).unwrap();
        assert!(reservation.is_live(&lease).await.is_err());
        assert_eq!(std::fs::read(&markers[1]).unwrap(), modules);
        std::fs::remove_file(&pending).unwrap();
        assert!(!reservation.is_live(&lease).await.unwrap());
        let hash = std::fs::read_to_string(root.join("new.hash")).unwrap();
        lease
            .submit(&[replacement_path.clone()], hash.trim())
            .await
            .unwrap();
        assert!(lease.import_pending(&replacement_path).await.unwrap());
        assert!(!reservation.is_live(&lease).await.unwrap());
        reservation.clear().await.unwrap();
        assert!(markers.iter().all(|path| !path.exists()));
    }

    #[tokio::test]
    #[ignore = "requires the native mokutil component fixture"]
    async fn native_public_observation_keeps_pending_requests_and_authentication_unchanged() {
        let root = PathBuf::from(std::env::var_os("FDE_MOK_NATIVE_ROOT").unwrap());
        let request = MokRequest::in_fixture(&root).await.unwrap();
        let pending = root.join("efivars/MokNew-605dab50-e046-4300-abb6-3dd810dd8b23");
        let auth = root.join("efivars/MokAuth-605dab50-e046-4300-abb6-3dd810dd8b23");
        let before = (
            std::fs::read(&pending).unwrap(),
            std::fs::read(&auth).unwrap(),
        );
        let image = root.join("certificate.der");
        let observation = observe_certificates(
            &request,
            Some("approval".into()),
            vec![(CertificatePurpose::Image, image)],
        )
        .await
        .unwrap();
        assert!(!observation.firmware_enrolled);
        assert_eq!(observation.approval_code, None);
        assert_eq!(
            observation.certificates[0].enrollment,
            MokEnrollment::Pending
        );
        assert_eq!(
            (
                std::fs::read(&pending).unwrap(),
                std::fs::read(&auth).unwrap()
            ),
            before
        );
        let unenrolled = observe_certificates(
            &request,
            None,
            vec![(CertificatePurpose::Image, root.join("replacement.der"))],
        )
        .await
        .unwrap();
        assert_eq!(
            unenrolled.certificates[0].enrollment,
            MokEnrollment::NotEnrolled
        );
        assert_eq!(
            (
                std::fs::read(&pending).unwrap(),
                std::fs::read(&auth).unwrap()
            ),
            before
        );
    }

    #[tokio::test]
    #[ignore = "requires the native mokutil component fixture"]
    async fn native_approval_instructions_require_current_successful_setup_authentication() {
        fn required(root: &Path) -> Vec<(CertificatePurpose, PathBuf)> {
            vec![
                (CertificatePurpose::Image, root.join("certificate.der")),
                (CertificatePurpose::Modules, root.join("other.der")),
            ]
        }
        async fn code(request: &MokRequest, root: &Path) -> Option<String> {
            observe_certificates(request, Some("approval".into()), required(root))
                .await
                .unwrap()
                .approval_code
        }
        let root = PathBuf::from(std::env::var_os("FDE_MOK_NATIVE_ROOT").unwrap());
        let request = MokRequest::in_fixture(&root).await.unwrap();
        let setup = request.setup();
        let pending = recovery_tests::variable(&root, "MokNew");
        let auth = recovery_tests::variable(&root, "MokAuth");
        let enrolled = recovery_tests::variable(&root, "MokListRT");
        let original = std::fs::read(&pending).unwrap();
        let image = std::fs::read(root.join("certificate.der")).unwrap();
        let modules = std::fs::read(root.join("other.der")).unwrap();
        let hash = crate::auth::shadow_hash("approval").await.unwrap();
        let ordinary_hash = std::fs::read_to_string(root.join("new.hash")).unwrap();
        assert_eq!(code(&request, &root).await, None);
        setup
            .reserve(&request, &image, Some(&modules), Some("approval"))
            .await
            .unwrap();
        assert_eq!(code(&request, &root).await, None);
        request
            .submit_setup(&[root.join("other.der")], hash.trim(), "approval")
            .await
            .unwrap();
        assert_eq!(code(&request, &root).await.as_deref(), Some("approval"));
        let before = (
            std::fs::read(&pending).unwrap(),
            std::fs::read(&auth).unwrap(),
        );
        assert_eq!(code(&request, &root).await.as_deref(), Some("approval"));
        assert_eq!(
            (
                std::fs::read(&pending).unwrap(),
                std::fs::read(&auth).unwrap()
            ),
            before
        );
        std::fs::write(&enrolled, &original).unwrap();
        assert_eq!(code(&request, &root).await.as_deref(), Some("approval"));
        assert_eq!(
            observe_certificates(&request, Some("another-code".into()), required(&root))
                .await
                .unwrap()
                .approval_code,
            None
        );
        assert_eq!(
            observe_certificates(
                &request,
                Some("approval".into()),
                vec![
                    (CertificatePurpose::Image, root.join("certificate.der")),
                    (CertificatePurpose::Modules, root.join("replacement.der")),
                ]
            )
            .await
            .unwrap()
            .approval_code,
            None
        );
        request
            .submit(&[root.join("replacement.der")], ordinary_hash.trim())
            .await
            .unwrap();
        assert_eq!(code(&request, &root).await, None);
        request
            .submit_setup(&[root.join("other.der")], hash.trim(), "approval")
            .await
            .unwrap();
        assert_eq!(code(&request, &root).await.as_deref(), Some("approval"));
        std::fs::remove_file(&auth).unwrap();
        std::fs::create_dir(&auth).unwrap();
        assert!(
            request
                .submit_setup(&[root.join("other.der")], hash.trim(), "approval")
                .await
                .is_err()
        );
        assert!(
            request
                .import_pending(&root.join("other.der"))
                .await
                .unwrap()
        );
        assert_eq!(code(&request, &root).await, None);
        std::fs::remove_dir(&auth).unwrap();
        request
            .submit_setup(&[root.join("other.der")], hash.trim(), "approval")
            .await
            .unwrap();
        assert_eq!(code(&request, &root).await.as_deref(), Some("approval"));
        let proof_path = root.join("reservation/introductions.json");
        let proof_bytes = std::fs::read(&proof_path).unwrap();
        let mut proof: serde_json::Value = serde_json::from_slice(&proof_bytes).unwrap();
        proof["bootId"] = "another kernel boot".into();
        std::fs::write(&proof_path, serde_json::to_vec(&proof).unwrap()).unwrap();
        assert_eq!(code(&request, &root).await, None);
        std::fs::write(&proof_path, &proof_bytes).unwrap();
        proof = serde_json::from_slice(&proof_bytes).unwrap();
        proof.as_object_mut().unwrap().remove("approvalCodeSha256");
        std::fs::write(&proof_path, serde_json::to_vec(&proof).unwrap()).unwrap();
        assert_eq!(code(&request, &root).await, None);
        std::fs::write(&proof_path, &proof_bytes).unwrap();
        std::fs::remove_file(&pending).unwrap();
        assert_eq!(code(&request, &root).await, None);
        request
            .submit(&[root.join("other.der")], ordinary_hash.trim())
            .await
            .unwrap();
        assert_eq!(code(&request, &root).await, None);
        request
            .submit_setup(&[root.join("other.der")], hash.trim(), "approval")
            .await
            .unwrap();
        assert_eq!(code(&request, &root).await.as_deref(), Some("approval"));
        std::fs::write(&enrolled, std::fs::read(&pending).unwrap()).unwrap();
        assert_eq!(code(&request, &root).await, None);

        assert!(!Path::new(DKMS_MOK_PUB).exists());
        let (db, _) = recovery_tests::database(&root).await;
        let host_request = MokRequest::acquire().await.unwrap();
        let idle = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            super::super::api::read_status(&db),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!idle.enable_requested);
        drop(host_request);
        std::fs::remove_file(&pending).unwrap();
        std::fs::remove_file(&enrolled).unwrap();
        setup
            .reserve(&request, &image, None, Some("approval"))
            .await
            .unwrap();
        request
            .submit_setup(&[root.join("certificate.der")], hash.trim(), "approval")
            .await
            .unwrap();
        for state in [
            SetupState::Enabling,
            SetupState::Pausing,
            SetupState::Paused,
        ] {
            db.mutate(|db| {
                db.as_private_mut()
                    .as_fde_enrollment_mut()
                    .as_value_mut()
                    .clone_from(&to_value(&serde_json::json!({
                        "image_certificate": Pem(X509::from_der(&image).unwrap()),
                        "approval_code": "approval",
                        "state": state,
                        "image_key": "opaque private authority",
                        "manifest_key": "opaque private authority",
                        "policy_key": "opaque private authority",
                        "administrator": "opaque recovery authority"
                    }))?);
                Ok(())
            })
            .await
            .result
            .unwrap();
            let before = (
                std::fs::read(&pending).unwrap(),
                std::fs::read(&auth).unwrap(),
            );
            let status = super::super::api::status_under_request(&db, &request)
                .await
                .unwrap();
            assert_eq!(status.setup_state, Some(state));
            assert!(status.memory_restricted);
            assert!(!status.protection_active);
            assert_eq!(
                status.progress.unwrap().approval_code.as_deref(),
                (state == SetupState::Enabling).then_some("approval")
            );
            assert_eq!(
                (
                    std::fs::read(&pending).unwrap(),
                    std::fs::read(&auth).unwrap()
                ),
                before
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires native systemd ukify, RAM storage and protected process memory"]
    async fn native_signing_identities_are_separate_and_private() {
        let runtime = tempfile::tempdir_in("/dev/shm").unwrap();
        let enrollment = Enrollment::generate(runtime.path()).await.unwrap();
        assert!(enrollment.image_key.rsa().is_ok());
        assert!(
            enrollment
                .image_key
                .public_eq(enrollment.image_certificate.public_key().unwrap().as_ref())
        );
        assert!(!enrollment.policy_key.public_eq(&enrollment.manifest_key));
        assert!(!enrollment.image_key.public_eq(&enrollment.policy_key));
        assert_eq!(enrollment.approval_code.as_ref().unwrap().len(), 16);
        assert!(!format!("{enrollment:?}").contains(enrollment.approval_code.as_ref().unwrap()));
        assert!(std::fs::read_dir(runtime.path()).unwrap().next().is_none());
        let account = crate::account::AccountInfo::new(
            "memory-policy-test-password",
            std::time::SystemTime::now(),
            None,
        )
        .unwrap();
        let initial = crate::db::model::Database::init(&account, false, None, None).unwrap();
        let mut db = crate::db::prelude::Model::new(&initial).unwrap();
        db.as_private_mut()
            .as_fde_enrollment_mut()
            .ser(&Some(enrollment.clone()))
            .unwrap();
        for preference in [false, true] {
            db.as_public_mut()
                .as_server_info_mut()
                .as_zram_mut()
                .ser(&preference)
                .unwrap();
            assert!(super::super::memory::requires_protection(&db));
            super::super::memory::protect_authorities(&db)
                .unwrap()
                .unwrap()
                .check()
                .unwrap();
        }
        let roundtrip: Enrollment =
            serde_json::from_slice(&serde_json::to_vec(&enrollment).unwrap()).unwrap();
        assert!(roundtrip.image_key.public_eq(&enrollment.image_key));
    }
}
