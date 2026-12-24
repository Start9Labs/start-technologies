//! Recoverable setup withdrawal under the host request lease.
//! Callers supply current authentication on every attempt; the journal contains no credential.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::setup::{SetupRequest, boot_id, request_marker};
use super::{MokRequest, password_hash_file};
use crate::prelude::*;
use crate::util::Invoke;
use crate::util::io::{TmpDir, write_file_private_atomic};

#[derive(Deserialize, Serialize)]
#[serde(
    tag = "stage",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Withdrawal {
    Withdrawing {
        boot_id: String,
        certificates: Vec<Vec<u8>>,
    },
    Handoff,
}

impl SetupRequest {
    pub(crate) async fn withdrawal_pending(&self) -> Result<bool, Error> {
        request_marker(&self.withdrawal).await
    }

    pub(super) async fn require_no_withdrawal(&self) -> Result<(), Error> {
        if self.withdrawal_pending().await? {
            return Err(Error::new(
                eyre!(t!("error.invalid-request")),
                ErrorKind::Bios,
            ));
        }
        Ok(())
    }

    async fn read_withdrawal(&self) -> Result<Option<Withdrawal>, Error> {
        if !self.withdrawal_pending().await? {
            return Ok(None);
        }
        serde_json::from_slice(&tokio::fs::read(&self.withdrawal).await?)
            .map(Some)
            .map_err(|_| Error::new(eyre!(t!("error.invalid-request")), ErrorKind::Filesystem))
    }

    async fn write_withdrawal(&self, withdrawal: &Withdrawal) -> Result<(), Error> {
        write_file_private_atomic(
            &self.withdrawal,
            serde_json::to_vec(withdrawal).with_kind(ErrorKind::Serialization)?,
        )
        .await?;
        self.sync().await
    }
}

impl MokRequest {
    /// Persists owned subjects before withdrawal; enrolled keys and unknown requests survive.
    /// The caller supplies a hash of the freshly verified password or current console credential.
    pub(crate) async fn withdraw_setup(&self, current_hash: &str) -> Result<(), Error> {
        self.require_withdrawal_support().await?;
        self.prepare_setup_withdrawal().await?;
        self.resume_setup_withdrawal(current_hash).await
    }

    async fn prepare_setup_withdrawal(&self) -> Result<(), Error> {
        let setup = self.setup();
        if setup.read_withdrawal().await?.is_some() {
            return Ok(());
        }
        let mut certificates = Vec::new();
        for path in setup.owned_pending(self).await? {
            certificates.push(tokio::fs::read(path).await?);
        }
        setup
            .write_withdrawal(&Withdrawal::Withdrawing {
                boot_id: boot_id().await?,
                certificates,
            })
            .await
    }

    /// Resumes persisted withdrawal before managed submissions, including with a changed password.
    /// A different kernel boot relinquishes withdrawal permission, preserving all pending subjects.
    pub(crate) async fn resume_setup_withdrawal(&self, current_hash: &str) -> Result<(), Error> {
        if !self.setup().withdrawal_pending().await? {
            return Ok(());
        }
        let (hash_file, _cleanup) = password_hash_file(Path::new("/run"), current_hash).await?;
        self.finish_setup_withdrawal(&hash_file).await
    }

    /// The caller has confirmed that this host has no EFI runtime services.
    pub(crate) async fn forget_setup_without_firmware(&self) -> Result<(), Error> {
        self.setup().read_withdrawal().await?;
        self.clear_setup_withdrawal().await
    }

    async fn clear_setup_withdrawal(&self) -> Result<(), Error> {
        let setup = self.setup();
        let pending = setup.withdrawal_pending().await?;
        setup.clear_coverage().await?;
        if pending {
            tokio::fs::remove_file(&setup.withdrawal).await?;
        }
        setup.sync().await
    }

    async fn require_withdrawal_support(&self) -> Result<(), Error> {
        self.require_support(&["--refresh-import-auth", "--test-import", "--cancel-import"])
            .await
    }

    pub(super) async fn finish_setup_withdrawal(&self, hash_file: &Path) -> Result<(), Error> {
        let setup = self.setup();
        let Some(withdrawal) = setup.read_withdrawal().await? else {
            return Ok(());
        };
        self.require_withdrawal_support().await?;
        setup.invalidate_introductions().await?;
        if let Withdrawal::Withdrawing {
            boot_id: recorded_boot,
            certificates,
        } = withdrawal
        {
            if recorded_boot == boot_id().await? {
                let workspace = TmpDir::new_in("/run").await?;
                for (index, certificate) in certificates.iter().enumerate() {
                    let path = workspace.join(format!("{index}.der"));
                    write_file_private_atomic(&path, certificate).await?;
                    self.command()?
                        .arg("--cancel-import")
                        .arg(&path)
                        .invoke(ErrorKind::Bios)
                        .await?;
                    if self.import_pending(&path).await? {
                        return Err(Error::new(
                            eyre!(t!("util.mok.invalid-status")),
                            ErrorKind::Bios,
                        ));
                    }
                }
                workspace.delete().await?;
            }
            setup.write_withdrawal(&Withdrawal::Handoff).await?;
        }
        self.refresh_import_authentication(hash_file).await?;
        self.clear_setup_withdrawal().await
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    async fn fixture() -> (PathBuf, MokRequest, String, String) {
        let root = PathBuf::from(std::env::var_os("FDE_MOK_NATIVE_ROOT").unwrap());
        let request = MokRequest::in_fixture(&root).await.unwrap();
        request
            .setup()
            .reserve(
                &request,
                &std::fs::read(root.join("other.der")).unwrap(),
                Some(&std::fs::read(root.join("certificate.der")).unwrap()),
                Some("approval"),
            )
            .await
            .unwrap();
        let current_hash = std::fs::read_to_string(root.join("new.hash"))
            .unwrap()
            .trim()
            .to_owned();
        let original_hash = std::fs::read_to_string(root.join("password-hash"))
            .unwrap()
            .trim()
            .to_owned();
        request
            .submit_setup(&[root.join("other.der")], &original_hash, "approval")
            .await
            .unwrap();
        (root, request, current_hash, original_hash)
    }

    fn variable(root: &Path, name: &str) -> PathBuf {
        root.join(format!(
            "efivars/{name}-605dab50-e046-4300-abb6-3dd810dd8b23"
        ))
    }

    #[tokio::test]
    async fn withdrawal_journal_rejects_redirection_and_blocks_coverage_replacement() {
        let root = tempfile::tempdir().unwrap();
        let request = MokRequest::in_fixture(root.path()).await.unwrap();
        let setup = request.setup();
        assert!(!setup.withdrawal_pending().await.unwrap());
        request.resume_setup_withdrawal("unused").await.unwrap();
        request.prepare_setup_withdrawal().await.unwrap();
        assert!(setup.withdrawal_pending().await.unwrap());
        assert!(
            setup
                .reserve(&request, b"replacement", None, Some("approval"))
                .await
                .is_err()
        );
        assert!(setup.clear().await.is_err());
        setup.write_withdrawal(&Withdrawal::Handoff).await.unwrap();
        std::fs::write(&setup.withdrawal, b"invalid journal").unwrap();
        assert!(request.prepare_setup_withdrawal().await.is_err());
        std::fs::remove_file(&setup.withdrawal).unwrap();
        let unrelated = root.path().join("unrelated");
        std::fs::write(&unrelated, b"retained").unwrap();
        std::os::unix::fs::symlink(&unrelated, &setup.withdrawal).unwrap();
        assert!(request.resume_setup_withdrawal("unused").await.is_err());
        assert_eq!(std::fs::read(unrelated).unwrap(), b"retained");
    }

    #[tokio::test]
    #[ignore = "requires the native mokutil component fixture"]
    async fn native_withdrawal_reopens_exact_subjects_and_hands_off_current_authentication() {
        let (root, request, current_hash, _) = fixture().await;
        let enrolled = variable(&root, "MokListRT");
        let enrolled_bytes = std::fs::read(variable(&root, "MokNew")).unwrap();
        std::fs::write(&enrolled, &enrolled_bytes).unwrap();
        let previous_auth = std::fs::read(variable(&root, "MokAuth")).unwrap();
        request.prepare_setup_withdrawal().await.unwrap();
        request.setup().invalidate_introductions().await.unwrap();
        let journal = std::fs::read_to_string(&request.setup().withdrawal).unwrap();
        assert!(!journal.contains(&current_hash));
        drop(request);
        let request = MokRequest::in_fixture(&root).await.unwrap();
        std::fs::create_dir(root.join("etc")).unwrap();
        std::fs::write(root.join("etc/shadow"), "start9:!:0:0:99999:7:::\n").unwrap();
        let before = std::fs::read(variable(&root, "MokNew")).unwrap();
        assert!(!super::super::enroll_dkms(&root, &request).await.unwrap());
        assert!(request.setup().withdrawal_pending().await.unwrap());
        assert_eq!(std::fs::read(variable(&root, "MokNew")).unwrap(), before);
        std::fs::write(
            root.join("etc/shadow"),
            format!("start9:{current_hash}:0:0:99999:7:::\n"),
        )
        .unwrap();
        assert!(!super::super::enroll_dkms(&root, &request).await.unwrap());
        assert!(
            !request
                .import_pending(&root.join("other.der"))
                .await
                .unwrap()
        );
        assert!(
            request
                .import_pending(&root.join("certificate.der"))
                .await
                .unwrap()
        );
        assert_eq!(std::fs::read(enrolled).unwrap(), enrolled_bytes);
        let current_auth = std::fs::read(variable(&root, "MokAuth")).unwrap();
        assert_ne!(current_auth, previous_auth);
        let remaining = std::fs::read(variable(&root, "MokNew")).unwrap();
        let (hash_file, _cleanup) = password_hash_file(Path::new("/run"), &current_hash)
            .await
            .unwrap();
        assert!(
            request
                .refresh_import_authentication(&hash_file)
                .await
                .unwrap()
        );
        assert_eq!(
            std::fs::read(variable(&root, "MokAuth")).unwrap(),
            current_auth
        );
        assert_eq!(std::fs::read(variable(&root, "MokNew")).unwrap(), remaining);
        assert!(!request.setup().is_live(&request).await.unwrap());
        assert!(!request.setup().withdrawal_pending().await.unwrap());
        request
            .resume_setup_withdrawal(&current_hash)
            .await
            .unwrap();
    }

    #[tokio::test]
    #[ignore = "requires the native mokutil component fixture"]
    async fn native_failed_withdrawal_retains_intent_and_retries_final_request_retirement() {
        let (root, request, current_hash, _) = fixture().await;
        request
            .command()
            .unwrap()
            .arg("--cancel-import")
            .arg(root.join("certificate.der"))
            .invoke(ErrorKind::Bios)
            .await
            .unwrap();
        let auth = variable(&root, "MokAuth");
        std::fs::remove_file(&auth).unwrap();
        std::fs::create_dir(&auth).unwrap();
        assert!(request.withdraw_setup(&current_hash).await.is_err());
        assert!(
            request
                .import_pending(&root.join("other.der"))
                .await
                .unwrap()
        );
        assert!(request.setup().is_live(&request).await.unwrap());
        assert!(matches!(
            request.setup().read_withdrawal().await.unwrap(),
            Some(Withdrawal::Withdrawing { .. })
        ));
        drop(request);
        std::fs::remove_dir(&auth).unwrap();
        let request = MokRequest::in_fixture(&root).await.unwrap();
        request
            .resume_setup_withdrawal(&current_hash)
            .await
            .unwrap();
        assert!(!variable(&root, "MokNew").exists());
        assert!(!auth.exists());
        assert!(!request.setup().withdrawal_pending().await.unwrap());
        assert!(!request.setup().is_live(&request).await.unwrap());
    }

    #[tokio::test]
    #[ignore = "requires the native mokutil component fixture"]
    async fn native_failed_handoff_recovers_before_submission_with_the_latest_password() {
        let (root, request, current_hash, original_hash) = fixture().await;
        let auth = variable(&root, "MokAuth");
        std::fs::remove_file(&auth).unwrap();
        std::fs::create_dir(&auth).unwrap();
        assert!(request.withdraw_setup(&original_hash).await.is_err());
        assert!(
            !request
                .import_pending(&root.join("other.der"))
                .await
                .unwrap()
        );
        assert!(
            request
                .import_pending(&root.join("certificate.der"))
                .await
                .unwrap()
        );
        assert!(matches!(
            request.setup().read_withdrawal().await.unwrap(),
            Some(Withdrawal::Handoff)
        ));
        let pending = std::fs::read(variable(&root, "MokNew")).unwrap();
        assert!(
            request
                .submit(&[root.join("replacement.der")], &current_hash)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(variable(&root, "MokNew")).unwrap(), pending);
        drop(request);
        std::fs::remove_dir(&auth).unwrap();
        let request = MokRequest::in_fixture(&root).await.unwrap();
        request
            .submit(&[root.join("replacement.der")], &current_hash)
            .await
            .unwrap();
        assert!(!request.setup().withdrawal_pending().await.unwrap());
        assert!(
            !request
                .import_pending(&root.join("other.der"))
                .await
                .unwrap()
        );
        assert!(
            request
                .import_pending(&root.join("certificate.der"))
                .await
                .unwrap()
        );
        assert!(
            request
                .import_pending(&root.join("replacement.der"))
                .await
                .unwrap()
        );
        let observed = std::fs::read(&auth).unwrap();
        let (hash_file, _cleanup) = password_hash_file(Path::new("/run"), &current_hash)
            .await
            .unwrap();
        request
            .refresh_import_authentication(&hash_file)
            .await
            .unwrap();
        assert_eq!(std::fs::read(auth).unwrap(), observed);
    }

    #[tokio::test]
    #[ignore = "requires the native mokutil component fixture"]
    async fn native_invalid_withdrawal_state_blocks_managed_mutation_and_preserves_reset() {
        let (root, request, current_hash, _) = fixture().await;
        request.prepare_setup_withdrawal().await.unwrap();
        let proof = root.join("reservation/introductions.json");
        std::fs::remove_file(&proof).unwrap();
        std::fs::create_dir(&proof).unwrap();
        let pending = std::fs::read(variable(&root, "MokNew")).unwrap();
        let auth = std::fs::read(variable(&root, "MokAuth")).unwrap();
        assert!(
            request
                .resume_setup_withdrawal(&current_hash)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(variable(&root, "MokNew")).unwrap(), pending);
        assert_eq!(std::fs::read(variable(&root, "MokAuth")).unwrap(), auth);
        std::fs::remove_dir(&proof).unwrap();
        std::fs::write(&request.setup().withdrawal, b"invalid journal").unwrap();
        assert!(
            request
                .submit(&[root.join("replacement.der")], &current_hash)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(variable(&root, "MokNew")).unwrap(), pending);
        std::fs::remove_file(&request.setup().withdrawal).unwrap();
        std::fs::remove_file(variable(&root, "MokNew")).unwrap();
        request.withdraw_setup(&current_hash).await.unwrap();
        assert_eq!(std::fs::read(variable(&root, "MokAuth")).unwrap(), auth);
        assert!(!request.setup().withdrawal_pending().await.unwrap());
    }

    #[tokio::test]
    #[ignore = "requires the native mokutil component fixture"]
    async fn native_reboot_and_unproved_requests_never_grant_withdrawal() {
        let (root, request, current_hash, _) = fixture().await;
        request.prepare_setup_withdrawal().await.unwrap();
        let Some(Withdrawal::Withdrawing { certificates, .. }) =
            request.setup().read_withdrawal().await.unwrap()
        else {
            panic!("missing withdrawal intent");
        };
        assert_eq!(certificates.len(), 1);
        request
            .setup()
            .write_withdrawal(&Withdrawal::Withdrawing {
                boot_id: "different kernel boot".into(),
                certificates,
            })
            .await
            .unwrap();
        let pending = std::fs::read(variable(&root, "MokNew")).unwrap();
        drop(request);
        let request = MokRequest::in_fixture(&root).await.unwrap();
        request
            .resume_setup_withdrawal(&current_hash)
            .await
            .unwrap();
        assert_eq!(std::fs::read(variable(&root, "MokNew")).unwrap(), pending);
        request.withdraw_setup(&current_hash).await.unwrap();
        assert_eq!(std::fs::read(variable(&root, "MokNew")).unwrap(), pending);
        assert!(!request.setup().withdrawal_pending().await.unwrap());
    }
}
