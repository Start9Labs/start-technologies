use std::path::{Path, PathBuf};
use std::process::Output;

use tokio::process::Command;

use crate::prelude::*;
use crate::util::io::{maybe_open_file, write_file_private_atomic};
use crate::util::{FileLock, GeneralBoxedGuard, Invoke, new_guid};

mod setup;
mod withdrawal;
pub(crate) use setup::request_marker;

pub const DKMS_MOK_KEY: &str = "/var/lib/dkms/mok.key";
pub const DKMS_MOK_PUB: &str = "/var/lib/dkms/mok.pub";

pub async fn is_secure_boot_enabled() -> bool {
    String::from_utf8_lossy(
        &Command::new("mokutil")
            .arg("--sb-state")
            .env("LANG", "C.UTF-8")
            .invoke(ErrorKind::Bios)
            .await
            .unwrap_or_default(),
    )
    .contains("SecureBoot enabled")
}

/// Partial signing identities reject without replacing surviving material.
async fn existing_dkms_keypair(root: &Path) -> Result<bool, Error> {
    let key = maybe_open_file(root.join(DKMS_MOK_KEY.trim_start_matches('/')))
        .await?
        .is_some();
    let certificate = maybe_open_file(root.join(DKMS_MOK_PUB.trim_start_matches('/')))
        .await?
        .is_some();
    if key != certificate {
        return Err(Error::new(
            eyre!("{}", t!("util.mok.incomplete-key-pair")),
            ErrorKind::Bios,
        ));
    }
    Ok(key)
}

/// Generates a DKMS MOK identity when both files are absent.
pub async fn ensure_dkms_key(root: &Path) -> Result<bool, Error> {
    if existing_dkms_keypair(root).await? {
        return Ok(false);
    }
    Command::new("chroot")
        .arg(root)
        .arg("dkms")
        .arg("generate_mok")
        .invoke(ErrorKind::Bios)
        .await?;
    Ok(true)
}

/// Sign all unsigned kernel modules in the given root using the DKMS MOK key.
pub async fn sign_unsigned_modules(root: &Path) -> Result<(), Error> {
    Command::new("chroot")
        .arg(root)
        .arg("/usr/lib/startos/scripts/sign-unsigned-modules")
        .invoke(ErrorKind::OpenSsl)
        .await?;
    Ok(())
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize, visit_rs::VisitVariants,
)]
#[serde(rename_all = "camelCase")]
pub enum MokEnrollment {
    NotEnrolled,
    Pending,
    Enrolled,
}
rpc_toolkit::reflect_ts!(MokEnrollment);

fn parse_enrollment(certificate: &Path, output: Output) -> Result<MokEnrollment, Error> {
    let message = String::from_utf8_lossy(&output.stdout);
    let certificate = certificate.display();
    match output.status.code() {
        Some(1) if message.trim() == format!("{certificate} is already enrolled") => {
            return Ok(MokEnrollment::Enrolled);
        }
        Some(0) if message.trim() == format!("{certificate} is not enrolled") => {
            return Ok(MokEnrollment::NotEnrolled);
        }
        Some(1)
            if message.trim() == format!("{certificate} is already in the enrollment request") =>
        {
            return Ok(MokEnrollment::Pending);
        }
        _ => {}
    }
    super::check_command_output(output, ErrorKind::Bios, "mokutil --test-key")?;
    Err(Error::new(
        eyre!("{}", t!("util.mok.invalid-status")),
        ErrorKind::Bios,
    ))
}

/// Reports enrolled MOKs separately from pending requests.
/// The caller keeps the certificate file stable through the probe.
pub async fn enrollment_status(certificate: &Path) -> Result<MokEnrollment, Error> {
    let output = Command::new("mokutil")
        .arg("--test-key")
        .arg(certificate)
        .env("LC_ALL", "C")
        .kill_on_drop(true)
        .output()
        .await?;
    parse_enrollment(certificate, output)
}

async fn password_hash_file(
    directory: &Path,
    hash: &str,
) -> Result<(PathBuf, GeneralBoxedGuard), Error> {
    let path = directory.join(format!("startos-mok-{}", new_guid()));
    let cleanup = GeneralBoxedGuard::new({
        let path = path.clone();
        move || {
            let _ = std::fs::remove_file(path);
        }
    });
    write_file_private_atomic(&path, hash).await?;
    Ok((path, cleanup))
}

/// Serializes managed host MOK submissions and their reservation decisions.
/// Acquire after `password_changes` when both are required. External writers must cooperate.
pub(crate) struct MokRequest {
    lease: FileLock,
    setup: setup::SetupRequest,
}

impl MokRequest {
    pub(crate) async fn acquire() -> Result<Self, Error> {
        Self::at_path(Path::new("/run/startos-mok-request.lock")).await
    }

    /// Rejects unsupported tools before the caller changes enrollment state or swap.
    pub(crate) async fn acquire_for_enrollment() -> Result<Self, Error> {
        let request = Self::acquire().await?;
        request.require_enrollment_support().await?;
        Ok(request)
    }

    async fn at_path(path: &Path) -> Result<Self, Error> {
        Self::at_paths(path, Path::new("/media/startos/config/fde")).await
    }

    pub(crate) fn setup(&self) -> &setup::SetupRequest {
        &self.setup
    }

    async fn at_paths(path: &Path, setup_directory: &Path) -> Result<Self, Error> {
        Ok(Self {
            lease: FileLock::new_private(path, true).await?,
            setup: setup::SetupRequest::new(setup_directory),
        })
    }

    #[cfg(test)]
    pub(crate) async fn in_fixture(directory: &Path) -> Result<Self, Error> {
        Self::at_paths(
            &directory.join("request.lock"),
            &directory.join("reservation"),
        )
        .await
    }

    fn command(&self) -> Result<Command, Error> {
        let mut command = Command::new("mokutil");
        command.env("LC_ALL", "C");
        self.lease.inherit(&mut command, "STARTOS_MOK_REQUEST_FD")?;
        Ok(command)
    }

    async fn require_enrollment_support(&self) -> Result<(), Error> {
        self.require_support(&["--refresh-import-auth", "--test-import"])
            .await
    }

    async fn require_support(&self, operations: &[&str]) -> Result<(), Error> {
        let help = self
            .command()?
            .arg("--help")
            .invoke(ErrorKind::Bios)
            .await?;
        let help = String::from_utf8_lossy(&help);
        if !operations.iter().all(|operation| help.contains(operation)) {
            return Err(Error::new(
                eyre!("{}", t!("util.mok.unsupported-auth-refresh")),
                ErrorKind::Bios,
            ));
        }
        Ok(())
    }

    /// Observes pending membership independently of enrolled MOKs and firmware databases.
    /// The caller keeps the certificate file stable through the probe.
    pub(crate) async fn import_pending(&self, certificate: &Path) -> Result<bool, Error> {
        self.require_enrollment_support().await?;
        let output = self
            .command()?
            .arg("--test-import")
            .arg(certificate)
            .kill_on_drop(true)
            .output()
            .await?;
        if output.stdout.is_empty() && output.stderr.is_empty() {
            match output.status.code() {
                Some(0) => return Ok(false),
                Some(1) => return Ok(true),
                _ => {}
            }
        }
        super::check_command_output(output, ErrorKind::Bios, "mokutil --test-import")?;
        Err(Error::new(
            eyre!(t!("util.mok.invalid-status")),
            ErrorKind::Bios,
        ))
    }

    /// Appends certificates and refreshes the shared native request authentication.
    /// A failed firmware write requires retry; pending membership does not confirm authentication.
    pub(crate) async fn submit(&self, certificates: &[PathBuf], hash: &str) -> Result<(), Error> {
        let (hash_file, _cleanup) = self.prepare_submission(hash).await?;
        self.finish_setup_withdrawal(&hash_file).await?;
        self.setup.invalidate_introductions().await?;
        self.import_certificates(certificates, &hash_file).await
    }

    async fn prepare_submission(&self, hash: &str) -> Result<(PathBuf, GeneralBoxedGuard), Error> {
        self.require_enrollment_support().await?;
        password_hash_file(Path::new("/run"), hash).await
    }

    /// The caller durably replaces or clears setup introductions before firmware mutation.
    async fn import_certificates(
        &self,
        certificates: &[PathBuf],
        hash_file: &Path,
    ) -> Result<(), Error> {
        self.command()?
            .arg("--import")
            .args(certificates)
            .arg("--hash-file")
            .arg(hash_file)
            .invoke(ErrorKind::Bios)
            .await?;
        if !self.refresh_import_authentication(hash_file).await? {
            return Err(Error::new(
                eyre!(t!("util.mok.invalid-status")),
                ErrorKind::Bios,
            ));
        }
        Ok(())
    }

    /// False when no request is pending. Output beside exit 1 is an error.
    async fn refresh_import_authentication(&self, hash_file: &Path) -> Result<bool, Error> {
        let output = self
            .command()?
            .args(["--refresh-import-auth", "--hash-file"])
            .arg(hash_file)
            .kill_on_drop(true)
            .output()
            .await?;
        match output.status.code() {
            Some(0) => return Ok(true),
            Some(1) if output.stdout.is_empty() && output.stderr.is_empty() => return Ok(false),
            _ => {}
        }
        super::check_command_output(output, ErrorKind::Bios, "mokutil --refresh-import-auth")?;
        Err(Error::new(
            eyre!(t!("util.mok.invalid-status")),
            ErrorKind::Bios,
        ))
    }
}

/// Stages DKMS enrollment using the start9 user's password.
/// The root holds both the certificate and `etc/shadow`.
/// FDE-owned authentication remains unchanged. Returns request submission, not enrollment.
/// Unset or locked credentials leave enrollment unchanged.
/// The caller must retry after writing the start9 password.
pub(crate) async fn efi_available() -> bool {
    tokio::fs::metadata("/sys/firmware/efi").await.is_ok()
}

pub async fn enroll_mok(root: &Path) -> Result<bool, Error> {
    tracing::info!("enroll_mok: checking EFI");
    if !efi_available().await {
        tracing::info!("enroll_mok: no EFI, skipping");
        return Ok(false);
    }
    let request = MokRequest::acquire().await?;
    enroll_dkms(root, &request).await
}

async fn enroll_dkms(root: &Path, request: &MokRequest) -> Result<bool, Error> {
    let mok_pub = &root.join(DKMS_MOK_PUB.trim_start_matches('/'));
    if request.setup().withdrawal_pending().await? {
        let Some(hash) = crate::auth::start9_password_hash(root).await? else {
            return Ok(false);
        };
        request.resume_setup_withdrawal(&hash).await?;
    }
    if maybe_open_file(mok_pub).await?.is_none() {
        tracing::info!("enroll_mok: mok_pub not found, skipping");
        return Ok(false);
    }
    if enrollment_status(mok_pub).await? == MokEnrollment::Enrolled {
        tracing::info!("enroll_mok: already enrolled, skipping");
        return Ok(false);
    }

    if request.setup().is_live(request).await? {
        return Ok(false);
    }

    let Some(hash) = crate::auth::start9_password_hash(root).await? else {
        tracing::info!("enroll_mok: start9 user password not set, skipping");
        return Ok(false);
    };

    tracing::info!("Enrolling DKMS MOK certificate");
    request.submit(&[mok_pub.to_owned()], &hash).await?;
    Ok(true)
}

#[cfg(test)]
mod enrollment_tests {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::ExitStatusExt;

    use super::*;

    fn output(code: i32, suffix: &str) -> Output {
        Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: format!("/test/mok.pub {suffix}\n").into_bytes(),
            stderr: Vec::new(),
        }
    }

    #[test]
    fn enrollment_probe_distinguishes_enrolled_pending_and_absent_certificates() {
        let certificate = Path::new("/test/mok.pub");
        for (code, message, enrollment) in [
            (1, "is already enrolled", MokEnrollment::Enrolled),
            (0, "is not enrolled", MokEnrollment::NotEnrolled),
            (
                1,
                "is already in the enrollment request",
                MokEnrollment::Pending,
            ),
        ] {
            assert_eq!(
                parse_enrollment(certificate, output(code, message)).unwrap(),
                enrollment
            );
        }
        for (code, message) in [
            (1, "is blocked in dbx"),
            (1, "is blocked in MokListX"),
            (1, "is already in db"),
            (0, "unexpected output"),
            (0, "is already enrolled"),
            (1, "is not enrolled"),
            (255, "is already enrolled"),
        ] {
            assert!(parse_enrollment(certificate, output(code, message)).is_err());
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn enrollment_admission_rejects_unsupported_tools_and_releases_the_request_lease() {
        const CHILD: &str = "STARTOS_TEST_MOK_ADMISSION";
        if let Some(root) = std::env::var_os(CHILD) {
            let root = PathBuf::from(root);
            let supported = root.file_name().unwrap() == "supported";
            let result = MokRequest::acquire_for_enrollment().await;
            if supported {
                let request = result.unwrap();
                assert!(
                    FileLock::new("/run/startos-mok-request.lock", false)
                        .await
                        .is_err()
                );
                drop(request);
            } else {
                let error = match result {
                    Ok(_) => panic!("unsupported enrollment tool admitted"),
                    Err(error) => error,
                };
                if root.file_name().unwrap() == "stock" {
                    assert_eq!(
                        error.source.to_string(),
                        t!("util.mok.unsupported-auth-refresh").to_string()
                    );
                }
            }
            assert!(
                FileLock::new("/run/startos-mok-request.lock", false)
                    .await
                    .is_ok()
            );
            let calls = std::fs::read_to_string(root.join("calls")).unwrap_or_default();
            assert_eq!(
                calls,
                if root.file_name().unwrap() == "missing" {
                    ""
                } else {
                    "--help\n"
                }
            );
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        for (name, body) in [
            ("missing", None),
            ("stock", Some("printf 'ordinary mokutil\\n'\n")),
            (
                "failed",
                Some("printf -- '--refresh-import-auth\\n'\nexit 1\n"),
            ),
            (
                "refresh-only",
                Some("printf -- '--refresh-import-auth\\n'\n"),
            ),
            (
                "supported",
                Some("printf -- '--refresh-import-auth --test-import\\n'\n"),
            ),
        ] {
            let root = directory.path().join(name);
            std::fs::create_dir(&root).unwrap();
            if let Some(body) = body {
                let tool = root.join("mokutil");
                std::fs::write(
                    &tool,
                    format!(
                        r#"#!/bin/sh
[ "$#" = 1 ] && [ "$1" = --help ] || exit 90
[ -e /proc/self/fd/"$STARTOS_MOK_REQUEST_FD" ] || exit 91
printf '%s\n' "$1" >> "$STARTOS_TEST_MOK_ADMISSION/calls"
{body}"#
                    ),
                )
                .unwrap();
                std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "util::mok::enrollment_tests::enrollment_admission_rejects_unsupported_tools_and_releases_the_request_lease",
                    "--nocapture",
                ])
                .env(CHILD, &root)
                .env("PATH", &root)
                .invoke(ErrorKind::Filesystem)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn managed_request_lease_is_private_and_keeps_existing_contents_and_identity() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("request.lock");
        let request = MokRequest::at_path(&path).await.unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(FileLock::new(&path, false).await.is_err());
        drop(request);
        std::fs::write(&path, b"existing reservation").unwrap();
        let identity = crate::util::io::file_identity(&path).await.unwrap();
        let request = MokRequest::at_path(&path).await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"existing reservation");
        assert_eq!(
            crate::util::io::file_identity(&path).await.unwrap(),
            identity
        );
        drop(request);
        assert!(FileLock::new(&path, false).await.is_ok());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn managed_request_lease_excludes_independent_processes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("request.lock");
        let request = MokRequest::at_path(&path).await.unwrap();
        assert!(
            Command::new("flock")
                .args(["--exclusive", "--nonblock"])
                .arg(&path)
                .arg("true")
                .invoke(ErrorKind::Filesystem)
                .await
                .is_err()
        );
        drop(request);
        Command::new("flock")
            .args(["--exclusive", "--nonblock"])
            .arg(&path)
            .arg("true")
            .invoke(ErrorKind::Filesystem)
            .await
            .unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn native_request_child_keeps_admission_after_the_owner_is_dropped() {
        use std::process::Stdio;

        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        if crate::util::file_lock_tests::isolated_test(
            "util::mok::enrollment_tests::native_request_child_keeps_admission_after_the_owner_is_dropped",
        ).await { return; }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("request.lock");
        let tool = directory.path().join("mokutil");
        std::fs::write(&tool, "#!/bin/sh\nprintf ready\nread -r release\n").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let request = MokRequest::at_path(&path).await.unwrap();
        let mut command = request.command().unwrap();
        command
            .env("PATH", directory.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn().unwrap();
        drop(command);
        let mut ready = [0; 5];
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            child.stdout.as_mut().unwrap().read_exact(&mut ready),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(&ready, b"ready");
        drop(request);
        let excluded = FileLock::new(&path, false).await.is_err();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"release\n")
            .await
            .unwrap();
        assert!(child.wait().await.unwrap().success());
        assert!(excluded);
        assert!(FileLock::new(&path, false).await.is_ok());
    }

    #[tokio::test]
    async fn partial_dkms_identities_reject_generation_and_preserve_surviving_files() {
        for (key_exists, certificate_exists) in
            [(true, false), (false, true), (true, true), (false, false)]
        {
            let root = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(root.path().join("var/lib/dkms")).unwrap();
            let key = root.path().join(DKMS_MOK_KEY.trim_start_matches('/'));
            let certificate = root.path().join(DKMS_MOK_PUB.trim_start_matches('/'));
            if key_exists {
                std::fs::write(&key, b"retained key").unwrap();
            }
            if certificate_exists {
                std::fs::write(&certificate, b"retained certificate").unwrap();
            }
            if key_exists != certificate_exists {
                assert_eq!(
                    ensure_dkms_key(root.path())
                        .await
                        .unwrap_err()
                        .source
                        .to_string(),
                    t!("util.mok.incomplete-key-pair").to_string()
                );
            } else {
                assert_eq!(
                    existing_dkms_keypair(root.path()).await.unwrap(),
                    key_exists
                );
                if key_exists {
                    assert!(!ensure_dkms_key(root.path()).await.unwrap());
                }
            }
            if key_exists {
                assert_eq!(std::fs::read(&key).unwrap(), b"retained key");
            } else {
                assert!(!key.exists());
            }
            if certificate_exists {
                assert_eq!(
                    std::fs::read(&certificate).unwrap(),
                    b"retained certificate"
                );
            } else {
                assert!(!certificate.exists());
            }
        }
    }

    #[tokio::test]
    async fn refresh_accepts_successful_output_and_requires_silent_absence() {
        const CHILD: &str = "STARTOS_TEST_MOK_REFRESH";
        if let Some(root) = std::env::var_os(CHILD).map(PathBuf::from) {
            let request = MokRequest::in_fixture(&root).await.unwrap();
            let refreshed = request
                .refresh_import_authentication(&root.join("hash"))
                .await;
            match root.file_name().unwrap().to_str().unwrap() {
                "refreshed-with-output" => assert!(refreshed.unwrap()),
                "absent" => assert!(!refreshed.unwrap()),
                "unsupported" | "failed" => assert!(refreshed.is_err()),
                name => panic!("unexpected case {name}"),
            }
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        for (name, body) in [
            ("refreshed-with-output", "echo warning >&2\nexit 0"),
            ("absent", "exit 1"),
            (
                "unsupported",
                "echo 'EFI variables are not supported on this system' >&2\nexit 1",
            ),
            ("failed", "echo 'Failed to write MokAuth' >&2\nexit 255"),
        ] {
            let root = directory.path().join(name);
            std::fs::create_dir(&root).unwrap();
            let tool = root.join("mokutil");
            std::fs::write(
                &tool,
                format!("#!/bin/sh\n[ \"$1\" = --refresh-import-auth ] || exit 90\n{body}\n"),
            )
            .unwrap();
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "util::mok::enrollment_tests::refresh_accepts_successful_output_and_requires_silent_absence",
                    "--nocapture",
                ])
                .env(CHILD, &root)
                .env("PATH", &root)
                .invoke(ErrorKind::Filesystem)
                .await
                .unwrap();
            assert!(String::from_utf8_lossy(&output).contains("test result: ok. 1 passed;"));
        }
    }

    fn native_fixture() -> (PathBuf, PathBuf, PathBuf, PathBuf, String) {
        let root = PathBuf::from(std::env::var_os("FDE_MOK_NATIVE_ROOT").unwrap());
        let variables = root.join("efivars");
        let certificate = root.join("certificate.der");
        let request = variables.join("MokNew-605dab50-e046-4300-abb6-3dd810dd8b23");
        let auth = variables.join("MokAuth-605dab50-e046-4300-abb6-3dd810dd8b23");
        let hash = std::fs::read_to_string(root.join("new.hash")).unwrap();
        (root, certificate, request, auth, hash.trim().to_owned())
    }

    #[tokio::test]
    #[ignore = "requires the native mokutil component fixture"]
    async fn native_pending_refresh_preserves_subjects_and_changes_authentication() {
        let (_, certificate, request, auth, hash) = native_fixture();
        let lease = MokRequest::acquire_for_enrollment().await.unwrap();
        let original_request = std::fs::read(&request).unwrap();
        let original_auth = std::fs::read(&auth).unwrap();
        assert_eq!(
            enrollment_status(&certificate).await.unwrap(),
            MokEnrollment::Pending
        );
        lease.submit(&[certificate.clone()], &hash).await.unwrap();
        assert_eq!(std::fs::read(&request).unwrap(), original_request);
        let changed_auth = std::fs::read(&auth).unwrap();
        assert_ne!(changed_auth, original_auth);
        lease.submit(&[certificate], &hash).await.unwrap();
        assert_eq!(std::fs::read(&request).unwrap(), original_request);
        assert_eq!(std::fs::read(&auth).unwrap(), changed_auth);
    }

    #[tokio::test]
    #[ignore = "requires the unpatched native mokutil component fixture"]
    async fn native_unpatched_tool_rejects_before_request_mutation() {
        let (_, certificate, request, auth, hash) = native_fixture();
        let original_request = std::fs::read(&request).unwrap();
        let original_auth = std::fs::read(&auth).unwrap();
        assert!(MokRequest::acquire_for_enrollment().await.is_err());
        let lease = MokRequest::acquire().await.unwrap();
        assert!(lease.submit(&[certificate], &hash).await.is_err());
        assert_eq!(std::fs::read(&request).unwrap(), original_request);
        assert_eq!(std::fs::read(&auth).unwrap(), original_auth);
    }

    #[tokio::test]
    #[ignore = "requires the native mokutil component fixture"]
    async fn native_auth_failure_preserves_other_subjects_and_retry_finishes() {
        let (_, certificate, request, auth, hash) = native_fixture();
        let lease = MokRequest::acquire().await.unwrap();
        let original_request = std::fs::read(&request).unwrap();
        let original_auth = std::fs::read(&auth).unwrap();
        std::fs::remove_file(&auth).unwrap();
        std::fs::create_dir(&auth).unwrap();
        let other = certificate.with_file_name("other.der");
        assert!(lease.submit(&[other.clone()], &hash).await.is_err());
        let pending = std::fs::read(&request).unwrap();
        assert!(pending.len() > original_request.len());
        assert!(pending.ends_with(&original_request[4..]));
        assert_eq!(
            enrollment_status(&other).await.unwrap(),
            MokEnrollment::Pending
        );
        std::fs::remove_dir(&auth).unwrap();
        std::fs::write(&auth, original_auth).unwrap();
        lease.submit(&[other], &hash).await.unwrap();
        assert_eq!(std::fs::read(&request).unwrap(), pending);
        assert_eq!(
            enrollment_status(&certificate).await.unwrap(),
            MokEnrollment::Pending
        );
    }

    #[tokio::test]
    async fn pending_password_hashes_are_private_independent_and_removed_on_drop() {
        let directory = tempfile::tempdir().unwrap();
        let (one, one_guard) = password_hash_file(directory.path(), "$6$test-hash")
            .await
            .unwrap();
        let (two, two_guard) = password_hash_file(directory.path(), "$6$other-hash")
            .await
            .unwrap();
        assert_ne!(one, two);
        for path in [&one, &two] {
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(std::fs::read(&one).unwrap(), b"$6$test-hash");
        assert_eq!(std::fs::read(&two).unwrap(), b"$6$other-hash");
        drop(one_guard);
        assert!(!one.exists());
        assert!(two.exists());
        drop(two_guard);
        assert!(!two.exists());
    }
}

/// UEFI_VARIABLE_DATA, with GUID bytes in EFI wire order and UTF-16 code-unit lengths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EfiVariable {
    pub vendor: [u8; 16],
    pub name: String,
    pub data: Vec<u8>,
}

impl EfiVariable {
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let vendor = bytes.get(..16)?.try_into().ok()?;
        let name_len =
            usize::try_from(u64::from_le_bytes(bytes.get(16..24)?.try_into().ok()?)).ok()?;
        let data_len =
            usize::try_from(u64::from_le_bytes(bytes.get(24..32)?.try_into().ok()?)).ok()?;
        let name_end = 32usize.checked_add(name_len.checked_mul(2)?)?;
        if name_end.checked_add(data_len)? != bytes.len() {
            return None;
        }
        let units: Vec<_> = bytes
            .get(32..name_end)?
            .chunks_exact(2)
            .map(|u| u16::from_le_bytes([u[0], u[1]]))
            .collect();
        let name = String::from_utf16(&units).ok()?;
        Some(Self {
            vendor,
            name,
            data: bytes[name_end..].to_vec(),
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let units: Vec<_> = self.name.encode_utf16().collect();
        [
            self.vendor.as_slice(),
            &(units.len() as u64).to_le_bytes(),
            &(self.data.len() as u64).to_le_bytes(),
            &units
                .into_iter()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
            &self.data,
        ]
        .concat()
    }
}

/// EFI_SIGNATURE_DATA retains the enrolled owner, not a synthesized GUID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EfiSignature {
    pub kind: [u8; 16],
    pub owner: [u8; 16],
    pub data: Vec<u8>,
    pub first_in_list: bool,
}

impl EfiSignature {
    pub fn is_x509(&self) -> bool {
        self.kind
            == [
                0xa1, 0x59, 0xc0, 0xa5, 0xe4, 0x94, 0xa7, 0x4a, 0x87, 0xb5, 0xab, 0x15, 0x5c, 0x2b,
                0xf0, 0x72,
            ]
    }

    pub fn is_sha256(&self) -> bool {
        self.kind
            == [
                0x26, 0x16, 0xc4, 0xc1, 0x4c, 0x50, 0x92, 0x40, 0xac, 0xa9, 0x41, 0xf9, 0x36, 0x93,
                0x43, 0x28,
            ]
    }

    pub fn is_sha1(&self) -> bool {
        self.kind
            == [
                0x12, 0xa5, 0x6c, 0x82, 0x10, 0xcf, 0xc9, 0x4a, 0xb1, 0x87, 0xbe, 0x01, 0x49, 0x66,
                0x31, 0xbd,
            ]
    }

    pub fn encode(&self) -> Vec<u8> {
        [self.owner.as_slice(), &self.data].concat()
    }
}

/// Decodes EFI_SIGNATURE_LIST without efivarfs' four-byte attributes prefix.
pub(crate) fn signature_entries(mut bytes: &[u8]) -> Option<Vec<EfiSignature>> {
    let mut entries = Vec::new();
    while !bytes.is_empty() {
        let kind = bytes.get(..16)?.try_into().ok()?;
        let list_size = u32::from_le_bytes(bytes.get(16..20)?.try_into().ok()?) as usize;
        let header_size = u32::from_le_bytes(bytes.get(20..24)?.try_into().ok()?) as usize;
        let signature_size = u32::from_le_bytes(bytes.get(24..28)?.try_into().ok()?) as usize;
        let start = 28usize.checked_add(header_size)?;
        if list_size < start || signature_size <= 16 {
            return None;
        }
        let signatures = bytes.get(start..list_size)?;
        if signatures.is_empty() || signatures.len() % signature_size != 0 {
            return None;
        }
        for (index, entry) in signatures.chunks_exact(signature_size).enumerate() {
            entries.push(EfiSignature {
                kind,
                owner: entry[..16].try_into().ok()?,
                data: entry[16..].to_vec(),
                first_in_list: index == 0,
            });
        }
        bytes = bytes.get(list_size..)?;
    }
    Some(entries)
}

#[cfg(test)]
mod signature_tests {
    use super::*;

    #[test]
    fn authority_encoding_uses_efi_guid_and_utf16_lengths_without_a_nul() {
        let variable = EfiVariable {
            vendor: [0x42; 16],
            name: "A𝄞".into(),
            data: vec![0xaa, 0xbb],
        };
        let expected = hex::decode(
            "4242424242424242424242424242424203000000000000000200000000000000410034d81eddaabb",
        )
        .unwrap();
        assert_eq!(variable.encode(), expected);
        assert_eq!(EfiVariable::decode(&expected), Some(variable));
        for end in 0..expected.len() {
            assert!(EfiVariable::decode(&expected[..end]).is_none());
        }
        let mut extra = expected;
        extra.push(0);
        assert!(EfiVariable::decode(&extra).is_none());
    }

    #[test]
    fn signature_lists_preserve_each_owner_and_reject_corrupt_sizes() {
        let bytes = hex::decode("a159c0a5e494a74a87b5ab155c2bf07240000000000000001200000011111111111111111111111111111111aabb22222222222222222222222222222222ccdd").unwrap();
        let entries = signature_entries(&bytes).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries[0].is_x509());
        assert!(entries[0].first_in_list);
        assert!(!entries[1].first_in_list);
        assert_eq!(entries[0].owner, [0x11; 16]);
        assert_eq!(entries[1].owner, [0x22; 16]);
        assert_eq!(
            hex::encode(entries[1].encode()),
            "22222222222222222222222222222222ccdd"
        );
        for offset in [16, 20, 24] {
            for size in [0u32, 1, 16, 17, u32::MAX] {
                if bytes[offset..offset + 4] == size.to_le_bytes() {
                    continue;
                }
                let mut broken = bytes.clone();
                broken[offset..offset + 4].copy_from_slice(&size.to_le_bytes());
                assert!(signature_entries(&broken).is_none());
            }
        }
        let mut twice = bytes.clone();
        twice.extend_from_slice(&bytes);
        assert_eq!(signature_entries(&twice).unwrap().len(), 4);
        assert!(signature_entries(&bytes[..bytes.len() - 1]).is_none());
    }
}
