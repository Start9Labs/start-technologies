//! Setup request coverage and introductions under the host MOK lease.
//! Coverage alone never authorizes withdrawal. Other managed submissions clear introductions first.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::MokRequest;
use crate::prelude::*;
use crate::util::io::{delete_file, maybe_open_file, write_file_private_atomic};

pub(crate) struct SetupRequest {
    certificates: [PathBuf; 2],
    introductions: PathBuf,
    pub(super) withdrawal: PathBuf,
}

/// Subjects setup owned or observed absent before submission.
/// Valid only within the recorded kernel boot and unchanged enrollment identity.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Introductions {
    boot_id: String,
    image: Vec<u8>,
    certificates: Vec<Vec<u8>>,
    #[serde(default)]
    approval_code_sha256: Option<[u8; 32]>,
}

pub(crate) async fn request_marker(path: &Path) -> Result<bool, Error> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) if metadata.file_type().is_file() => Ok(true),
        Ok(_) => Err(Error::new(
            eyre!(t!("error.invalid-request")),
            ErrorKind::Filesystem,
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub(super) async fn boot_id() -> Result<String, Error> {
    crate::util::io::read_file_to_string("/proc/sys/kernel/random/boot_id").await
}

impl SetupRequest {
    pub(super) fn new(directory: &Path) -> Self {
        Self {
            certificates: [
                directory.join("enrollment.der"),
                directory.join("enrollment-modules.der"),
            ],
            introductions: directory.join("introductions.json"),
            withdrawal: directory.join("withdrawal.json"),
        }
    }

    pub(crate) async fn is_live(&self, request: &MokRequest) -> Result<bool, Error> {
        let mut live = self.withdrawal_pending().await?;
        for path in &self.certificates {
            if request_marker(path).await? {
                live |= request.import_pending(path).await?;
            }
        }
        Ok(live)
    }

    /// Records stable subjects before mutation; pending coverage cannot be replaced.
    pub(crate) async fn reserve<'a>(
        &self,
        request: &MokRequest,
        image: &[u8],
        modules: Option<&[u8]>,
        approval_code: Option<&'a str>,
    ) -> Result<&'a str, Error> {
        self.require_no_withdrawal().await?;
        let code = approval_code.ok_or_else(|| {
            Error::new(
                eyre!(t!("fde.enrollment.trusted-reenrollment")),
                ErrorKind::Bios,
            )
        })?;
        let subjects = [Some(image), modules];
        let mut changed = false;
        for (path, proposed) in self.certificates.iter().zip(subjects) {
            let recorded = if request_marker(path).await? {
                Some(tokio::fs::read(path).await?)
            } else {
                None
            };
            if recorded.as_deref() != proposed {
                if recorded.is_some() && request.import_pending(path).await? {
                    return Err(Error::new(
                        eyre!(t!("error.invalid-request")),
                        ErrorKind::Bios,
                    ));
                }
                changed = true;
            }
        }
        if changed {
            self.invalidate_introductions().await?;
        }
        for (path, subject) in self.certificates.iter().zip(subjects).rev() {
            match subject {
                Some(bytes) => write_file_private_atomic(path, bytes).await?,
                None => delete_file(path).await?,
            }
        }
        self.sync().await?;
        Ok(code)
    }

    pub(super) async fn sync(&self) -> Result<(), Error> {
        if let Some(directory) = maybe_open_file(self.introductions.parent().unwrap()).await? {
            directory.sync_all().await?;
        }
        Ok(())
    }

    /// Other managed submissions invalidate proof before entering the native tool.
    pub(super) async fn invalidate_introductions(&self) -> Result<(), Error> {
        match tokio::fs::remove_file(&self.introductions).await {
            Ok(()) => self.sync().await,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    async fn write_introductions(&self, proof: &Introductions) -> Result<(), Error> {
        write_file_private_atomic(
            &self.introductions,
            serde_json::to_vec(proof).with_kind(ErrorKind::Serialization)?,
        )
        .await?;
        self.sync().await
    }

    async fn read_introductions(&self) -> Result<Option<Introductions>, Error> {
        if !request_marker(&self.introductions).await? {
            return Ok(None);
        }
        serde_json::from_slice(&tokio::fs::read(&self.introductions).await?)
            .map(Some)
            .map_err(|_| Error::new(eyre!(t!("error.invalid-request")), ErrorKind::Filesystem))
    }

    /// Successful setup authentication for this code, boot and exact certificate coverage.
    pub(crate) async fn authenticates(
        &self,
        approval_code: &str,
        certificates: &[PathBuf],
    ) -> Result<bool, Error> {
        if self.withdrawal_pending().await? {
            return Ok(false);
        }
        let Some(proof) = self.read_introductions().await? else {
            return Ok(false);
        };
        if proof.boot_id != boot_id().await?
            || proof.approval_code_sha256 != Some(openssl::sha::sha256(approval_code.as_bytes()))
        {
            return Ok(false);
        }
        let mut recorded = Vec::new();
        for path in &self.certificates {
            if request_marker(path).await? {
                recorded.push(tokio::fs::read(path).await?);
            }
        }
        let mut required = Vec::new();
        for path in certificates {
            required.push(tokio::fs::read(path).await?);
        }
        Ok(recorded.first() == Some(&proof.image) && recorded == required)
    }

    /// Setup introductions still pending in this boot; unknown subjects stay unowned.
    pub(crate) async fn owned_pending(&self, request: &MokRequest) -> Result<Vec<PathBuf>, Error> {
        let Some(proof) = self.read_introductions().await? else {
            return Ok(Vec::new());
        };
        if proof.boot_id != boot_id().await?
            || !request_marker(&self.certificates[0]).await?
            || tokio::fs::read(&self.certificates[0]).await? != proof.image
        {
            return Ok(Vec::new());
        }
        let mut owned = Vec::new();
        for path in &self.certificates {
            if request_marker(path).await?
                && proof.certificates.contains(&tokio::fs::read(path).await?)
                && request.import_pending(path).await?
            {
                owned.push(path.clone());
            }
        }
        Ok(owned)
    }

    pub(crate) async fn clear(&self) -> Result<(), Error> {
        self.require_no_withdrawal().await?;
        self.clear_coverage().await
    }

    pub(super) async fn clear_coverage(&self) -> Result<(), Error> {
        self.invalidate_introductions().await?;
        for path in self.certificates.iter().rev() {
            delete_file(path).await?;
        }
        self.sync().await
    }
}

impl MokRequest {
    /// Records eligible subjects before firmware mutation, retaining ownership after interruption.
    /// The supplied hash authenticates the approval code; failed submissions never confirm it.
    /// Pre-existing pending subjects without proof stay unowned.
    pub(crate) async fn submit_setup(
        &self,
        certificates: &[PathBuf],
        hash: &str,
        approval_code: &str,
    ) -> Result<(), Error> {
        self.setup().require_no_withdrawal().await?;
        let setup = self.setup();
        let (hash_file, _cleanup) = self.prepare_submission(hash).await?;
        let boot_id = boot_id().await?;
        let owned = setup.owned_pending(self).await?;
        let image = tokio::fs::read(&setup.certificates[0]).await?;
        let mut introduced = Vec::new();
        for path in &setup.certificates {
            if request_marker(path).await?
                && (owned.contains(path) || !self.import_pending(path).await?)
            {
                introduced.push(tokio::fs::read(path).await?);
            }
        }
        let mut proof = Introductions {
            boot_id,
            image,
            certificates: introduced,
            approval_code_sha256: None,
        };
        setup.write_introductions(&proof).await?;
        self.import_certificates(certificates, &hash_file).await?;
        proof.approval_code_sha256 = Some(openssl::sha::sha256(approval_code.as_bytes()));
        setup.write_introductions(&proof).await
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    async fn native_fixture() -> (PathBuf, MokRequest, String) {
        let root = PathBuf::from(std::env::var_os("FDE_MOK_NATIVE_ROOT").unwrap());
        let request = MokRequest::in_fixture(&root).await.unwrap();
        let image = std::fs::read(root.join("other.der")).unwrap();
        let modules = std::fs::read(root.join("certificate.der")).unwrap();
        request
            .setup()
            .reserve(&request, &image, Some(&modules), Some("approval"))
            .await
            .unwrap();
        let hash = std::fs::read_to_string(root.join("new.hash")).unwrap();
        (root, request, hash.trim().to_owned())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn missing_stale_and_redirected_provenance_never_grants_withdrawal() {
        let root = tempfile::tempdir().unwrap();
        let request = MokRequest::in_fixture(root.path()).await.unwrap();
        let setup = request.setup();
        assert!(setup.owned_pending(&request).await.unwrap().is_empty());
        setup.clear().await.unwrap();
        std::fs::create_dir(setup.introductions.parent().unwrap()).unwrap();
        std::fs::write(&setup.certificates[0], b"image certificate").unwrap();
        let mut proof = Introductions {
            boot_id: "another boot".into(),
            image: b"image certificate".to_vec(),
            certificates: vec![b"image certificate".to_vec()],
            approval_code_sha256: None,
        };
        std::fs::write(&setup.introductions, serde_json::to_vec(&proof).unwrap()).unwrap();
        assert!(setup.owned_pending(&request).await.unwrap().is_empty());
        proof.boot_id = boot_id().await.unwrap();
        proof.image = b"another image".to_vec();
        std::fs::write(&setup.introductions, serde_json::to_vec(&proof).unwrap()).unwrap();
        assert!(setup.owned_pending(&request).await.unwrap().is_empty());
        std::fs::write(&setup.introductions, b"broken record").unwrap();
        assert!(setup.owned_pending(&request).await.is_err());
        std::fs::remove_file(&setup.introductions).unwrap();
        let unrelated = root.path().join("unrelated");
        std::fs::write(&unrelated, b"retained").unwrap();
        std::os::unix::fs::symlink(&unrelated, &setup.introductions).unwrap();
        assert!(setup.owned_pending(&request).await.is_err());
        setup.clear().await.unwrap();
        assert_eq!(std::fs::read(unrelated).unwrap(), b"retained");
    }

    #[tokio::test]
    #[ignore = "requires the native mokutil component fixture"]
    async fn native_setup_provenance_preserves_preexisting_subjects_across_reopen() {
        let (root, request, hash) = native_fixture().await;
        assert!(
            request
                .setup()
                .owned_pending(&request)
                .await
                .unwrap()
                .is_empty()
        );
        request
            .submit_setup(&[root.join("other.der")], &hash, "approval")
            .await
            .unwrap();
        assert_eq!(
            request.setup().owned_pending(&request).await.unwrap(),
            vec![request.setup.certificates[0].clone()],
        );
        assert!(
            request
                .import_pending(&root.join("certificate.der"))
                .await
                .unwrap()
        );
        assert_eq!(
            std::fs::metadata(&request.setup.introductions)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        drop(request);
        let request = MokRequest::in_fixture(&root).await.unwrap();
        assert_eq!(
            request.setup().owned_pending(&request).await.unwrap(),
            vec![request.setup.certificates[0].clone()],
        );
        request
            .submit_setup(&[root.join("other.der")], &hash, "approval")
            .await
            .unwrap();
        assert_eq!(
            request.setup().owned_pending(&request).await.unwrap(),
            vec![request.setup.certificates[0].clone()],
        );
    }

    #[tokio::test]
    #[ignore = "requires the native mokutil component fixture"]
    async fn native_failed_setup_submission_keeps_introduced_subjects_owned() {
        let (root, request, hash) = native_fixture().await;
        let auth = root.join("efivars/MokAuth-605dab50-e046-4300-abb6-3dd810dd8b23");
        std::fs::remove_file(&auth).unwrap();
        std::fs::create_dir(&auth).unwrap();
        assert!(
            request
                .submit_setup(&[root.join("other.der")], &hash, "approval")
                .await
                .is_err()
        );
        assert!(
            request
                .import_pending(&root.join("other.der"))
                .await
                .unwrap()
        );
        let introduced = vec![request.setup.certificates[0].clone()];
        assert_eq!(
            request.setup().owned_pending(&request).await.unwrap(),
            introduced
        );
        drop(request);
        let request = MokRequest::in_fixture(&root).await.unwrap();
        std::fs::remove_dir(&auth).unwrap();
        assert_eq!(
            request.setup().owned_pending(&request).await.unwrap(),
            introduced
        );
        request.withdraw_setup(&hash).await.unwrap();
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
        request
            .submit_setup(&[root.join("other.der")], &hash, "approval")
            .await
            .unwrap();
        assert_eq!(
            request.setup().owned_pending(&request).await.unwrap(),
            introduced
        );
        request.setup.invalidate_introductions().await.unwrap();
        assert!(
            request
                .setup()
                .owned_pending(&request)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    #[ignore = "requires the native mokutil component fixture"]
    async fn native_managed_writes_invalidate_setup_provenance_before_firmware_mutation() {
        let (root, request, hash) = native_fixture().await;
        request
            .submit_setup(&[root.join("other.der")], &hash, "approval")
            .await
            .unwrap();
        assert_eq!(
            request.setup().owned_pending(&request).await.unwrap().len(),
            1
        );
        let pending = root.join("efivars/MokNew-605dab50-e046-4300-abb6-3dd810dd8b23");
        let before = std::fs::read(&pending).unwrap();
        std::fs::remove_file(&request.setup.introductions).unwrap();
        std::fs::create_dir(&request.setup.introductions).unwrap();
        assert!(
            request
                .submit(&[root.join("replacement.der")], &hash)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(&pending).unwrap(), before);
        std::fs::remove_dir(&request.setup.introductions).unwrap();
        request
            .submit_setup(&[root.join("other.der")], &hash, "approval")
            .await
            .unwrap();
        assert!(
            request
                .setup()
                .owned_pending(&request)
                .await
                .unwrap()
                .is_empty()
        );
        std::fs::remove_file(&pending).unwrap();
        request
            .submit_setup(&[root.join("other.der")], &hash, "approval")
            .await
            .unwrap();
        assert_eq!(
            request.setup().owned_pending(&request).await.unwrap().len(),
            1
        );
        request
            .submit(&[root.join("replacement.der")], &hash)
            .await
            .unwrap();
        assert!(!request.setup.introductions.exists());
        assert!(
            request
                .setup()
                .owned_pending(&request)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            request
                .import_pending(&root.join("other.der"))
                .await
                .unwrap()
        );
        assert!(
            request
                .import_pending(&root.join("replacement.der"))
                .await
                .unwrap()
        );
    }
}
