use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_compression::tokio::bufread::GzipDecoder;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::io::BufReader;
use tokio::process::Command;
use tokio::sync::oneshot;

use crate::PLATFORM;
use crate::context::RpcContext;
use crate::disk::fsck::RequiresReboot;
use crate::notifications::{NotificationLevel, notify};
use crate::prelude::*;
use crate::shutdown::ShutdownSender;
use crate::util::cleanup::{CleanupTasks, spawn_cleanup};
use crate::util::io::{delete_file, maybe_read_file_to_string, open_file, write_file_atomic};
use crate::util::{Invoke, new_guid};

pub(crate) const LIBREM_MINI_V2: &str = "librem_mini_v2";
const FLASH_RECORD_DIR: &str = "/media/startos/config/firmware-updates";

fn new_flash_record_path(directory: &Path) -> PathBuf {
    directory.join(format!("{}.json", new_guid()))
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
enum VersionPrefixes {
    One(String),
    Many(Vec<String>),
}

impl VersionPrefixes {
    fn strip_from<'a>(&self, version: &'a str) -> Option<&'a str> {
        let prefixes = match self {
            Self::One(prefix) => std::slice::from_ref(prefix),
            Self::Many(prefixes) => prefixes.as_slice(),
        };
        prefixes
            .iter()
            .find_map(|prefix| version.strip_prefix(prefix))
    }
}

/// SMBIOS version constraints for a bundled ROM.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct VersionMatcher {
    semver_prefix: Option<VersionPrefixes>,
    semver_range: Option<semver::VersionReq>,
    semver_suffix: Option<String>,
}

/// Each bundled ROM has one manifest entry; BIOS prefixes are alternative selectors.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct Firmware {
    id: String,
    platform: BTreeSet<String>,
    system_product_name: Option<String>,
    bios_version: Option<VersionMatcher>,
    /// SHA-256 of the compressed `.rom.gz` file.
    shasum: String,
    #[serde(skip)]
    installed_bios_version: String,
}

/// Unreported attempts survive automatic retries.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct FlashRecord {
    id: String,
    from: String,
    started_at: DateTime<Utc>,
    /// Absent when the flash never returned.
    finished_at: Option<DateTime<Utc>>,
    error: Option<String>,
}

async fn save_flash_record(path: &Path, record: &FlashRecord) -> Result<(), Error> {
    write_file_atomic(
        path,
        serde_json::to_vec(record).with_kind(ErrorKind::Serialization)?,
    )
    .await?;
    Command::new("sync").invoke(ErrorKind::Filesystem).await?;
    Ok(())
}

pub fn display_firmware_update_result(result: RequiresReboot) {
    if result.0 {
        println!("Firmware successfully updated! Reboot to apply changes.");
    } else {
        println!("No firmware update available.");
    }
}

async fn dmi_string(keyword: &str) -> Result<String, Error> {
    Ok(String::from_utf8(
        Command::new("dmidecode")
            .arg("-s")
            .arg(keyword)
            .invoke(ErrorKind::Firmware)
            .await?,
    )?
    .trim()
    .to_owned())
}

pub(crate) async fn system_product_name() -> Result<String, Error> {
    dmi_string("system-product-name").await
}

/// Board and firmware identity reported by SMBIOS.
#[derive(Debug, Clone, Default, Deserialize, Serialize, VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct SmbiosInfo {
    pub product_name: Option<String>,
    pub bios_vendor: Option<String>,
    pub bios_version: Option<String>,
}

rpc_toolkit::reflect_ts!(SmbiosInfo);
rpc_toolkit::ts_export!(SmbiosInfo, namespaces = [""]);

impl SmbiosInfo {
    /// Fields SMBIOS does not report are absent.
    pub(crate) async fn read(product_name: Option<String>) -> Self {
        let present = |s: String| (!s.is_empty()).then_some(s);
        Self {
            product_name: product_name.and_then(present),
            bios_vendor: dmi_string("bios-vendor").await.ok().and_then(present),
            bios_version: dmi_string("bios-version").await.ok().and_then(present),
        }
    }
}

#[instrument]
pub async fn check_for_firmware_update() -> Result<Option<Firmware>, Error> {
    let system_product_name = system_product_name().await?;
    let bios_version = dmi_string("bios-version").await?;
    if system_product_name.is_empty() || bios_version.is_empty() {
        return Ok(None);
    }

    let firmwares = serde_json::from_str::<Vec<Firmware>>(
        &tokio::fs::read_to_string("/usr/lib/startos/firmware.json").await?,
    )
    .with_kind(ErrorKind::Deserialization)?;

    Ok(
        find_firmware_update(firmwares, &PLATFORM, &system_product_name, &bios_version).map(
            |firmware| Firmware {
                installed_bios_version: bios_version,
                ..firmware
            },
        ),
    )
}

fn find_firmware_update(
    firmwares: Vec<Firmware>,
    platform: &str,
    system_product_name: &str,
    bios_version: &str,
) -> Option<Firmware> {
    firmwares.into_iter().find(|firmware| {
        let matches_product_name = firmware
            .system_product_name
            .as_ref()
            .map_or(true, |spn| spn == system_product_name);
        let matches_bios_version = firmware
            .bios_version
            .as_ref()
            .map_or(Some(true), |bv| {
                let mut semver_str = bios_version;
                if let Some(prefixes) = &bv.semver_prefix {
                    semver_str = prefixes.strip_from(semver_str)?;
                }
                if let Some(suffix) = &bv.semver_suffix {
                    semver_str = semver_str.strip_suffix(suffix)?;
                }
                let semver = semver_str
                    .split(".")
                    .filter_map(|v| v.parse().ok())
                    .chain(std::iter::repeat(0))
                    .take(3)
                    .collect::<Vec<_>>();
                let semver = semver::Version::new(semver[0], semver[1], semver[2]);
                Some(
                    bv.semver_range
                        .as_ref()
                        .map_or(true, |r| r.matches(&semver)),
                )
            })
            .unwrap_or(false);
        firmware.platform.contains(platform) && matches_product_name && matches_bios_version
    })
}

/// Applies an available bundled update and reports whether reboot is required.
pub async fn update(ctx: RpcContext) -> Result<RequiresReboot, Error> {
    let Some(firmware) = check_for_firmware_update().await? else {
        return Ok(RequiresReboot(false));
    };
    let completion =
        start_manual_update(&ctx.shutdown, &ctx.cleanup_tasks, update_firmware(firmware))?;
    drop(ctx);
    completion.await.with_kind(ErrorKind::Cancelled)??;
    Ok(RequiresReboot(true))
}

/// Accepted manual flashes survive caller loss; daemon teardown joins their completion.
fn start_manual_update(
    shutdown: &Arc<ShutdownSender>,
    cleanup: &CleanupTasks,
    update: impl Future<Output = Result<(), Error>> + Send + 'static,
) -> Result<oneshot::Receiver<Result<(), Error>>, Error> {
    let reservation = crate::shutdown::reserve_firmware_update(shutdown)?;
    Ok(spawn_cleanup(cleanup, async move {
        let _reservation = reservation;
        update.await
    }))
}

#[cfg(test)]
mod manual_update_tests;

/// Flashes the bundled ROM after verifying its compressed SHA-256.
#[instrument]
pub async fn update_firmware(firmware: Firmware) -> Result<(), Error> {
    let path = new_flash_record_path(Path::new(FLASH_RECORD_DIR));
    let mut record = FlashRecord {
        id: firmware.id.clone(),
        from: firmware.installed_bios_version.clone(),
        started_at: Utc::now(),
        finished_at: None,
        error: None,
    };
    save_flash_record(&path, &record).await.log_err();
    let res = flash(&firmware).await;
    record.finished_at = Some(Utc::now());
    record.error = res.as_ref().err().map(|e| e.to_string());
    save_flash_record(&path, &record).await.log_err();
    res
}

async fn flash(firmware: &Firmware) -> Result<(), Error> {
    let id = &firmware.id;
    let firmware_dir = Path::new("/usr/lib/startos/firmware");
    let filename = format!("{id}.rom.gz");
    let firmware_path = firmware_dir.join(&filename);
    Command::new("sha256sum")
        .arg("-c")
        .input(Some(&mut std::io::Cursor::new(format!(
            "{} {}",
            firmware.shasum,
            firmware_path.display()
        ))))
        .invoke(ErrorKind::Filesystem)
        .await?;
    let mut rdr = if tokio::fs::metadata(&firmware_path).await.is_ok() {
        GzipDecoder::new(BufReader::new(open_file(&firmware_path).await?))
    } else {
        return Err(Error::new(
            eyre!("Firmware {id}.rom.gz not found in {firmware_dir:?}"),
            ErrorKind::NotFound,
        ));
    };
    Command::new("flashrom")
        .arg("-p")
        .arg("internal")
        .arg("-w-")
        .input(Some(&mut rdr))
        .invoke(ErrorKind::Firmware)
        .await?;
    Ok(())
}

fn flash_notification(record: &FlashRecord) -> (NotificationLevel, String, String) {
    let (level, title, message) = match (&record.finished_at, &record.error) {
        (Some(_), None) => (
            NotificationLevel::Success,
            t!("firmware.updated-title"),
            t!(
                "firmware.updated-message",
                from = &record.from,
                id = &record.id
            ),
        ),
        (Some(_), Some(error)) => (
            NotificationLevel::Error,
            t!("firmware.failed-title"),
            t!("firmware.failed-message", id = &record.id, error = error),
        ),
        (None, _) => (
            NotificationLevel::Error,
            t!("firmware.failed-title"),
            t!("firmware.interrupted-message", id = &record.id),
        ),
    };
    (level, title.into(), message.into())
}

async fn pending_flash_records(directory: &Path) -> Result<Vec<(PathBuf, FlashRecord)>, Error> {
    let mut entries = match tokio::fs::read_dir(directory).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut records = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            if let Some(contents) = maybe_read_file_to_string(&path).await? {
                let record: FlashRecord =
                    serde_json::from_str(&contents).with_kind(ErrorKind::Deserialization)?;
                records.push((path, record));
            }
        }
    }
    records.sort_by_key(|(_, record)| record.started_at);
    Ok(records)
}

/// Reports each unreported attempt, including attempts preceding an automatic retry.
pub async fn report_flash(ctx: &RpcContext) -> Result<(), Error> {
    for (path, record) in pending_flash_records(Path::new(FLASH_RECORD_DIR)).await? {
        tracing::debug!("{record:?}");
        let (level, title, message) = flash_notification(&record);
        if level == NotificationLevel::Success {
            tracing::info!("{title}: {message}");
        } else {
            tracing::error!("{title}: {message}");
        }
        ctx.db
            .mutate(|db| notify(db, None, level, title, message, ()))
            .await
            .result?;
        delete_file(&path).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(finished: bool, error: Option<&str>) -> FlashRecord {
        FlashRecord {
            id: "pureboot-start9-30.1.2".into(),
            from: "PureBoot-Release-29".into(),
            started_at: Utc::now(),
            finished_at: finished.then(Utc::now),
            error: error.map(str::to_owned),
        }
    }

    #[test]
    fn a_finished_flash_reports_both_versions() {
        let (level, _, message) = flash_notification(&record(true, None));
        assert_eq!(level, NotificationLevel::Success);
        assert!(message.contains("PureBoot-Release-29"));
        assert!(message.contains("pureboot-start9-30.1.2"));
    }

    #[test]
    fn a_failed_flash_reports_its_error() {
        let (level, _, message) = flash_notification(&record(true, Some("flashrom exited 1")));
        assert_eq!(level, NotificationLevel::Error);
        assert!(message.contains("flashrom exited 1"));
    }

    #[test]
    fn a_flash_that_never_returned_reports_an_interruption() {
        let (level, _, message) = flash_notification(&record(false, None));
        assert_eq!(level, NotificationLevel::Error);
        assert_eq!(
            message,
            t!(
                "firmware.interrupted-message",
                id = "pureboot-start9-30.1.2"
            )
        );
    }

    #[test]
    fn a_flash_record_round_trips() {
        let record = record(false, None);
        let parsed: FlashRecord =
            serde_json::from_slice(&serde_json::to_vec(&record).unwrap()).unwrap();
        assert_eq!(parsed.id, record.id);
        assert_eq!(parsed.from, record.from);
        assert!(parsed.finished_at.is_none());
    }

    #[tokio::test]
    async fn retry_retains_unreported_failed_and_interrupted_attempts() {
        let directory = tempfile::tempdir().unwrap();
        let failed = new_flash_record_path(directory.path());
        let interrupted = new_flash_record_path(directory.path());
        let retry = new_flash_record_path(directory.path());
        assert_ne!(failed, interrupted);
        assert_ne!(interrupted, retry);
        assert_ne!(failed, retry);
        save_flash_record(&failed, &record(true, Some("flashrom exited 1")))
            .await
            .unwrap();
        save_flash_record(&interrupted, &record(false, None))
            .await
            .unwrap();
        save_flash_record(&retry, &record(false, None))
            .await
            .unwrap();
        save_flash_record(&retry, &record(true, None))
            .await
            .unwrap();

        let records = pending_flash_records(directory.path()).await.unwrap();
        assert_eq!(records.len(), 3);
        assert!(records.is_sorted_by_key(|(_, record)| record.started_at));
        assert!(records.iter().any(|(path, record)| {
            path == &failed && record.error.as_deref() == Some("flashrom exited 1")
        }));
        assert!(
            records
                .iter()
                .any(|(path, record)| { path == &interrupted && record.finished_at.is_none() })
        );
        assert!(records.iter().any(|(path, record)| {
            path == &retry && record.finished_at.is_some() && record.error.is_none()
        }));

        for (path, _) in records {
            delete_file(path).await.unwrap();
        }
        assert!(
            pending_flash_records(directory.path())
                .await
                .unwrap()
                .is_empty()
        );
    }

    fn shipped_firmwares() -> Vec<Firmware> {
        serde_json::from_str(include_str!(
            "../../../../projects/start-os/build/lib/firmware.json"
        ))
        .unwrap()
    }

    fn shipped_update(bios_version: &str) -> Option<String> {
        find_firmware_update(shipped_firmwares(), "x86_64", LIBREM_MINI_V2, bios_version)
            .map(|firmware| firmware.id)
    }

    #[test]
    fn shipped_firmware_ids_are_unique() {
        let firmwares = shipped_firmwares();
        let ids: BTreeSet<_> = firmwares.iter().map(|firmware| &firmware.id).collect();
        assert_eq!(ids.len(), firmwares.len());
    }

    #[test]
    fn legacy_single_prefix_remains_supported() {
        let prefixes: VersionPrefixes = serde_json::from_str(r#""PureBoot-Release-""#).unwrap();
        assert_eq!(prefixes.strip_from("PureBoot-Release-29"), Some("29"));
        assert_eq!(prefixes.strip_from("PureBoot-start9-29"), None);
    }

    #[test]
    fn server_pure_updates_to_latest_pureboot() {
        let latest = Some("pureboot-librem_mini_v2-basic_usb_autoboot-start9-30.1.2".to_owned());
        assert_eq!(shipped_update("PureBoot-Release-28"), latest);
        assert_eq!(shipped_update("PureBoot-Release-29"), latest);
        assert_eq!(shipped_update("PureBoot-start9-30.1.1"), latest);
    }

    #[test]
    fn server_pure_on_latest_pureboot_is_left_alone() {
        assert_eq!(shipped_update("PureBoot-start9-30.1.2"), None);
        assert_eq!(shipped_update("PureBoot-Release-31"), None);
        assert_eq!(shipped_update("PureBoot-start9-31"), None);
    }
}
