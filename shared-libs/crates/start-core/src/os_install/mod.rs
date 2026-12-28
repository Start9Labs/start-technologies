use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Parser;
use color_eyre::eyre::eyre;
use futures::FutureExt;
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::Error;
use crate::context::config::ServerConfig;
use crate::context::{CliContext, SetupContext};
use crate::disk::main::probe_setup_package_data_fs;
use crate::disk::mount::filesystem::bind::Bind;
use crate::disk::mount::filesystem::block_dev::BlockDev;
use crate::disk::mount::filesystem::efivarfs::EfiVarFs;
use crate::disk::mount::filesystem::overlayfs::OverlayFs;
use crate::disk::mount::filesystem::{MountType, ReadWrite};
use crate::disk::mount::guard::{GenericMountGuard, MountGuard, TmpMountGuard};
use crate::disk::util::{DiskInfo, PartitionTable, is_startos_pool_guid};
use crate::disk::{LIVE_MEDIUM_PATH, OsPartitionInfo};
use crate::prelude::*;
use crate::s9pk::merkle_archive::source::multi_cursor_file::MultiCursorFile;
use crate::setup::SetupInfo;
use crate::util::Invoke;
use crate::util::future::NonDetachingJoinHandle;
use crate::util::io::{TmpDir, delete_dir, delete_file, open_file, write_file_atomic};
use crate::util::serde::IoFormat;

pub(crate) mod gpt;
mod mbr;
pub(crate) mod quiesce;

/// Probe a squashfs image to determine its target architecture
async fn probe_squashfs_arch(squashfs_path: &Path) -> Result<InternedString, Error> {
    let output = String::from_utf8(
        Command::new("unsquashfs")
            .arg("-cat")
            .arg(squashfs_path)
            .arg("usr/lib/startos/PLATFORM.txt")
            .invoke(ErrorKind::ParseSysInfo)
            .await?,
    )?;
    Ok(crate::platform_to_arch(&output.trim()).into())
}

pub fn partition_for(disk: impl AsRef<Path>, idx: u32) -> PathBuf {
    let disk_path = disk.as_ref();
    let (root, leaf) = if let (Some(root), Some(leaf)) = (
        disk_path.parent(),
        disk_path.file_name().and_then(|s| s.to_str()),
    ) {
        (root, leaf)
    } else {
        return Default::default();
    };
    if root.parent() == Some(Path::new("/dev/disk")) {
        root.join(format!("{}-part{}", leaf, idx))
    } else if leaf.ends_with(|c: char| c.is_ascii_digit()) {
        root.join(format!("{}p{}", leaf, idx))
    } else {
        root.join(format!("{}{}", leaf, idx))
    }
}

pub fn same_device(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn parse_partuuid(output: &[u8]) -> Option<&str> {
    let partuuid = std::str::from_utf8(output).ok()?.trim();
    (!partuuid.is_empty() && !partuuid.contains(char::is_whitespace)).then_some(partuuid)
}

async fn fstab_source(partition: &Path) -> Result<String, Error> {
    let output = Command::new("blkid")
        .args(["-p", "-s", "PART_ENTRY_UUID", "-o", "value"])
        .arg(partition)
        .invoke(ErrorKind::BlockDevice)
        .await?;
    let partuuid = parse_partuuid(&output).ok_or_else(|| {
        Error::new(
            eyre!(t!(
                "os-install.invalid-partuuid",
                partition = partition.display()
            )),
            ErrorKind::BlockDevice,
        )
    })?;
    Ok(format!("PARTUUID={partuuid}"))
}

async fn partition(
    disk_path: &Path,
    capacity: u64,
    partition_table: Option<PartitionTable>,
    protect: Option<&Path>,
    use_efi: bool,
) -> Result<OsPartitionInfo, Error> {
    let partition_type = match (protect.is_none(), partition_table) {
        (true, _) | (_, None) => PartitionTable::Gpt,
        (_, Some(t)) => t,
    };
    match partition_type {
        PartitionTable::Gpt => gpt::partition(disk_path, capacity, protect, use_efi).await,
        PartitionTable::Mbr => mbr::partition(disk_path, capacity, protect).await,
    }
}

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct InstallOsParams {
    #[arg(help = "help.arg.os-drive-path")]
    os_drive: Option<PathBuf>,
    #[command(flatten)]
    data_drive: Option<DataDrive>,
}

rpc_toolkit::reflect_ts!(InstallOsParams);

#[derive(Deserialize, Serialize, Parser, VisitFields)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
struct DataDrive {
    #[arg(long = "data-drive", help = "help.arg.data-drive-path")]
    stable_path: PathBuf,
    #[arg(long, help = "help.arg.wipe-drive")]
    wipe: bool,
}

rpc_toolkit::reflect_ts!(DataDrive);

/// What install-os will do with the data drive, decided before any disk is
/// written to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DataDrivePlan {
    /// Provision a fresh pool (the user chose "Overwrite").
    Create,
    /// Attach the existing pool with this VG guid (the user chose "Preserve").
    Attach(InternedString),
}

/// The whole disk holding the installer's live medium, which may be mounted from a partition.
async fn live_medium_disk() -> Result<Option<PathBuf>, Error> {
    let Some(source) = crate::disk::util::get_mount_source(LIVE_MEDIUM_PATH).await? else {
        return Ok(None);
    };
    let sys = crate::util::io::canonicalize(
        Path::new("/sys/class/block").join(source.file_name().unwrap_or_default()),
        false,
    )
    .await?;
    Ok(containing_disk(&sys).await)
}

/// The `/dev` path of the whole disk owning a canonical sysfs block device directory.
async fn containing_disk(sys: &Path) -> Option<PathBuf> {
    let disk = if tokio::fs::metadata(sys.join("partition")).await.is_ok() {
        sys.parent().unwrap_or(sys)
    } else {
        sys
    };
    disk.file_name().map(|d| Path::new("/dev").join(d))
}

/// Every disk StartOS may be installed to or provision as a data drive.
pub async fn installable_disks(os: &OsPartitionInfo) -> Result<Vec<DiskInfo>, Error> {
    let mut disks = crate::disk::util::list(os, None).await?;
    if let Some(live) = live_medium_disk().await? {
        disks.retain(|disk| disk.logicalname != live);
    }
    Ok(disks)
}

pub(crate) async fn setup_disk_inventory(ctx: &SetupContext) -> Result<Vec<DiskInfo>, Error> {
    ctx.inspect_disks(async {
        let os = OsPartitionInfo::from_fstab().await.unwrap_or_default();
        let mut disks = installable_disks(&os).await?;
        inspect_setup_pool_filesystems(&mut disks, probe_setup_package_data_fs).await;
        Ok(disks)
    })
    .await
}

async fn inspect_setup_pool_filesystems<F>(
    disks: &mut [DiskInfo],
    mut probe: impl FnMut(InternedString) -> F,
) where
    F: Future<Output = Option<String>>,
{
    let mut probed = BTreeMap::new();
    for (guid, filesystem) in disks.iter_mut().flat_map(DiskInfo::pool_filesystems_mut) {
        if filesystem.is_some() || !is_startos_pool_guid(guid) {
            continue;
        }
        let observed = match probed.entry(guid.clone()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(probe(guid.clone()).await),
        };
        filesystem.clone_from(observed);
    }
}

fn unknown_disk(requested: &Path) -> Error {
    Error::new(
        eyre!(t!("os-install.unknown-disk", disk = requested.display())),
        ErrorKind::DiskManagement,
    )
}

fn is_listed(disks: &[DiskInfo], requested: &Path) -> bool {
    disks.iter().any(|disk| {
        disk.stable_path == requested
            || disk
                .partitions
                .iter()
                .any(|partition| partition.stable_path == requested)
    })
}

/// Resolves preservation before installation mutates disks.
fn plan_data_drive(
    disks: &[DiskInfo],
    os_drive: Option<&Path>,
    data_drive: &DataDrive,
) -> Result<DataDrivePlan, Error> {
    if data_drive.wipe {
        return Ok(DataDrivePlan::Create);
    }
    let target = data_drive.stable_path.as_path();
    let disk = disks.iter().find(|d| d.stable_path == target);
    let disk_pool = disk.and_then(|d| d.guid.as_ref().filter(|g| is_startos_pool_guid(g)).cloned());
    let partition_pool = disk.and_then(|d| {
        d.partitions.iter().find_map(|p| {
            p.guid
                .as_ref()
                .filter(|g| is_startos_pool_guid(g))
                .cloned()
                .map(|g| (p.stable_path.clone(), g))
        })
    });

    // A pre-installed device (e.g. a Raspberry Pi) offers its data partition as
    // its own drive, so `target` can be a partition path that this enumeration
    // lists only nested under its disk, not as a top-level DiskInfo. Resolve the
    // pool on that exact partition directly so Preserve attaches it.
    if disk.is_none() {
        if let Some(guid) = disks.iter().find_map(|d| {
            d.partitions
                .iter()
                .find(|p| p.stable_path == target)
                .and_then(|p| p.guid.as_ref().filter(|g| is_startos_pool_guid(g)).cloned())
        }) {
            return Ok(DataDrivePlan::Attach(guid));
        }
    }

    let same_drive = os_drive == Some(target);
    match (same_drive, disk_pool, partition_pool) {
        // Pool spans the whole data drive: preservable only if the OS goes
        // elsewhere — OS partitions can't be carved out of a whole-disk PV.
        (false, Some(guid), _) => Ok(DataDrivePlan::Attach(guid)),
        (true, Some(_), _) => Err(Error::new(
            eyre!(
                "{}",
                t!(
                    "os-install.whole-disk-pool-cannot-share-drive",
                    disk = target.display()
                )
            ),
            ErrorKind::InvalidRequest,
        )),
        // Pool on a partition of the data drive: preservable only if the OS
        // shares the drive, where that partition gets protected.
        (true, None, Some((_, guid))) => Ok(DataDrivePlan::Attach(guid)),
        (false, None, Some((partition, _))) if os_drive.is_some() => Err(Error::new(
            eyre!(
                "{}",
                t!(
                    "os-install.partitioned-pool-needs-same-drive",
                    disk = target.display(),
                    partition = partition.display()
                )
            ),
            ErrorKind::InvalidRequest,
        )),
        (false, None, Some((partition, _))) => Err(Error::new(
            eyre!(
                "{}",
                t!(
                    "os-install.partitioned-pool-unsupported-layout",
                    disk = target.display(),
                    partition = partition.display()
                )
            ),
            ErrorKind::InvalidRequest,
        )),
        (_, None, None) => Err(Error::new(
            eyre!(
                "{}",
                t!(
                    "os-install.no-startos-data-to-preserve",
                    disk = target.display()
                )
            ),
            ErrorKind::InvalidRequest,
        )),
    }
}

pub struct InstallOsResult {
    pub part_info: OsPartitionInfo,
    pub rootfs: TmpMountGuard,
    pub mok_enrolled: bool,
}

/// The OS root of a previous install on this disk: the first partition whose
/// `config` completed setup (carries a `disk.guid`, written on setup completion).
/// Identified by content rather than by label, so that an install predating any
/// particular labelling scheme is still found. A config without `disk.guid` never
/// reached setup — including the fresh default a failed earlier attempt of this
/// very install left behind, which must not be mistaken for the real config.
/// Only valid before `partition`, which rewrites the OS partitions and takes that
/// filesystem with them.
async fn previous_os_root(disk_path: &Path) -> Option<PathBuf> {
    for idx in 1..=16 {
        let part = partition_for(disk_path, idx);
        if tokio::fs::metadata(&part).await.is_err() {
            continue;
        }
        let guard =
            match TmpMountGuard::mount(&BlockDev::new(part.clone()), MountType::ReadOnly).await {
                Ok(guard) => guard,
                Err(e) => {
                    // Most partitions on the disk legitimately are not a StartOS root.
                    tracing::debug!("not a previous StartOS root: {}: {e}", part.display());
                    continue;
                }
            };
        let has_guid = tokio::fs::metadata(guard.path().join("config/disk.guid"))
            .await
            .map_or(false, |m| m.is_file());
        guard.unmount().await.log_err();
        if has_guid {
            return Some(part);
        }
    }
    None
}

/// The configured image's version, when it belongs to the preserved pool.
async fn previous_os_version(root: PathBuf, guid: &str) -> Option<exver::Version> {
    let guard = TmpMountGuard::mount(&BlockDev::new(root), MountType::ReadOnly)
        .await
        .log_err()?;
    let config = guard.path().join("config");
    let version = async {
        let image = preserved_os_image(&config, guid).await?;
        let version = Command::new("unsquashfs")
            .arg("-cat")
            .arg(image)
            .arg("usr/lib/startos/VERSION.txt")
            .invoke(ErrorKind::ParseSysInfo)
            .await
            .log_err()?;
        String::from_utf8(version).ok()?.trim().parse().ok()
    }
    .await;
    guard.unmount().await.log_err();
    version
}

// The image's version applies to the pool recorded in `disk.guid`.
async fn preserved_os_image(config: &Path, guid: &str) -> Option<PathBuf> {
    let previous_guid = tokio::fs::read_to_string(config.join("disk.guid"))
        .await
        .ok()?;
    if previous_guid.trim() != guid {
        return None;
    }
    let image = tokio::fs::read_link(config.join("current.rootfs"))
        .await
        .ok()?;
    Some(config.join(image))
}

/// Rejects an unmigratable version before installation writes the target.
/// Missing image metadata allows preservation, keeping legacy directory-root installs eligible.
async fn check_preserved_version(disk_path: &Path, guid: &str) -> Result<(), Error> {
    let Some(root) = previous_os_root(disk_path).await else {
        return Ok(());
    };
    match previous_os_version(root, guid).await {
        Some(version) if !crate::version::can_migrate_from(version.clone()) => Err(Error::new(
            eyre!(
                "{}",
                t!(
                    "os-install.preserved-data-from-newer-version",
                    disk = disk_path.display(),
                    version = version,
                    current = crate::bins::startos_version(),
                )
            ),
            ErrorKind::InvalidRequest,
        )),
        _ => Ok(()),
    }
}

const CONFIG_BAK: &str = "/tmp/config.bak";
const CONFIG_BAK_STAGED: &str = "/tmp/config.bak.staged";
/// Records which disk CONFIG_BAK was preserved from: /tmp survives a failed install
/// attempt within one boot, and only a leftover from this same disk may be restored.
const CONFIG_BAK_SRC: &str = "/tmp/config.bak.src";

async fn clear_config_bak() -> Result<(), Error> {
    delete_dir(CONFIG_BAK).await?;
    delete_file(CONFIG_BAK_SRC).await
}

async fn config_bak_matches(disk_path: &Path) -> bool {
    tokio::fs::read_to_string(CONFIG_BAK_SRC)
        .await
        .map_or(false, |s| Path::new(s.trim()) == disk_path)
}

/// Copy the previous install's config aside, for `install_os_to` to restore once the
/// disk has been rewritten.
///
/// Errors fail the install. This runs before `partition` touches a byte, so aborting
/// costs the user a retry, whereas continuing would let `mkfs` destroy the only copy
/// of a config we were asked to keep.
async fn preserve_config(disk_path: &Path) -> Result<(), Error> {
    let Some(old_root) = previous_os_root(disk_path).await else {
        tracing::info!(
            "no previous StartOS root on {}; nothing to preserve",
            disk_path.display()
        );
        // A leftover backup from an earlier attempt in this boot is only this disk's
        // if the marker says so — anything else would restore another disk's config.
        if !config_bak_matches(disk_path).await {
            clear_config_bak().await?;
        }
        return Ok(());
    };
    tracing::info!("preserving config from {}", old_root.display());

    let guard = TmpMountGuard::mount(&BlockDev::new(old_root), MountType::ReadOnly).await?;
    let res = async {
        // Staged, then renamed: the restore takes whatever sits at CONFIG_BAK, so a
        // half-copied tree must never occupy it. Pruning the copy rather than the
        // original also leaves the previous install untouched if this fails.
        // Anything added here must leave overlay/var/lib/dkms and overlay/etc/shadow
        // alone — they hold the Secure Boot MOK key and the password that enrolls it.
        delete_dir(CONFIG_BAK_STAGED).await?;
        clear_config_bak().await?;
        Command::new("cp")
            .arg("-r")
            .arg(guard.path().join("config"))
            .arg(CONFIG_BAK_STAGED)
            .invoke(crate::ErrorKind::Filesystem)
            .await?;
        delete_file(Path::new(CONFIG_BAK_STAGED).join("upgrade")).await?;
        delete_file(Path::new(CONFIG_BAK_STAGED).join("overlay/etc/hostname")).await?;
        delete_file(Path::new(CONFIG_BAK_STAGED).join("disk.guid")).await?;
        delete_dir(Path::new(CONFIG_BAK_STAGED).join("overlay/lib")).await?;
        delete_dir(Path::new(CONFIG_BAK_STAGED).join("overlay/usr/lib")).await?;
        tokio::fs::rename(CONFIG_BAK_STAGED, CONFIG_BAK).await?;
        write_file_atomic(CONFIG_BAK_SRC, format!("{}\n", disk_path.display())).await?;
        Ok::<_, Error>(())
    }
    .await;
    guard.unmount().await?;
    res
}

pub async fn install_os_to(
    squashfs_path: impl AsRef<Path>,
    disk_path: impl AsRef<Path>,
    capacity: u64,
    partition_table: Option<PartitionTable>,
    protect: Option<impl AsRef<Path>>,
    arch: &str,
    use_efi: bool,
) -> Result<InstallOsResult, Error> {
    let squashfs_path = squashfs_path.as_ref();
    let disk_path = disk_path.as_ref();
    let protect = protect.as_ref().map(|p| p.as_ref());

    // Must precede `partition`, which rewrites the OS partitions: afterwards the
    // previous root is gone, so the backup finds nothing and a preserve install comes
    // back with an empty config — taking with it, among other things, the MOK key whose
    // certificate is already enrolled in firmware, leaving Secure Boot refusing every
    // module signed with its replacement.
    if protect.is_some() {
        preserve_config(disk_path).await?;
    } else {
        // The restore below is unconditional, so a run that preserves nothing must not
        // inherit a backup an earlier attempt in this boot left behind.
        clear_config_bak().await?;
    }

    let part_info = partition(disk_path, capacity, partition_table, protect, use_efi).await?;

    if let Some(efi) = part_info.extra_boot.get("efi") {
        Command::new("mkfs.vfat")
            .arg(efi)
            .invoke(crate::ErrorKind::DiskManagement)
            .await?;
        Command::new("fatlabel")
            .arg(efi)
            .arg("efi")
            .invoke(crate::ErrorKind::DiskManagement)
            .await?;
    }

    Command::new("mkfs.vfat")
        .arg(&part_info.boot)
        .invoke(crate::ErrorKind::DiskManagement)
        .await?;
    Command::new("fatlabel")
        .arg(&part_info.boot)
        .arg("boot")
        .invoke(crate::ErrorKind::DiskManagement)
        .await?;

    Command::new("mkfs.btrfs")
        .arg("-f")
        .arg(&part_info.root)
        .invoke(crate::ErrorKind::DiskManagement)
        .await?;
    Command::new("btrfs")
        .arg("property")
        .arg("set")
        .arg(&part_info.root)
        .arg("label")
        .arg("rootfs")
        .invoke(crate::ErrorKind::DiskManagement)
        .await?;
    let rootfs = TmpMountGuard::mount(&BlockDev::new(&part_info.root), ReadWrite).await?;

    let config_path = rootfs.path().join("config");

    if tokio::fs::metadata(CONFIG_BAK).await.is_ok() {
        crate::util::io::delete_dir(&config_path).await?;
        Command::new("cp")
            .arg("-r")
            .arg(CONFIG_BAK)
            .arg(&config_path)
            .invoke(crate::ErrorKind::Filesystem)
            .await?;
    } else {
        tokio::fs::create_dir_all(&config_path).await?;
    }

    let images_path = rootfs.path().join("images");
    tokio::fs::create_dir_all(&images_path).await?;
    let image_path = images_path
        .join(hex::encode(
            &MultiCursorFile::from(open_file(squashfs_path).await?)
                .blake3_mmap()
                .await?
                .as_bytes()[..16],
        ))
        .with_extension("rootfs");
    tokio::fs::copy(squashfs_path, &image_path).await?;
    // TODO: check hash of fs
    let unsquash_target = TmpDir::new().await?;
    let bootfs = MountGuard::mount(
        &BlockDev::new(&part_info.boot),
        unsquash_target.join("boot"),
        ReadWrite,
    )
    .await?;
    Command::new("unsquashfs")
        .arg("-n")
        .arg("-f")
        .arg("-d")
        .arg(&*unsquash_target)
        .arg(squashfs_path)
        .arg("boot")
        .invoke(crate::ErrorKind::Filesystem)
        .await?;
    bootfs.unmount(true).await?;
    unsquash_target.delete().await?;
    Command::new("ln")
        .arg("-rsf")
        .arg(&image_path)
        .arg(config_path.join("current.rootfs"))
        .invoke(ErrorKind::DiskManagement)
        .await?;

    tokio::fs::write(
        rootfs.path().join("config/config.yaml"),
        IoFormat::Yaml.to_vec(&ServerConfig::default())?,
    )
    .await?;

    let lower = TmpMountGuard::mount(&BlockDev::new(&image_path), MountType::ReadOnly).await?;
    let work = config_path.join("work");
    let upper = config_path.join("overlay");
    let overlay = TmpMountGuard::mount(
        &OverlayFs::new(vec![lower.path()], &upper, &work),
        ReadWrite,
    )
    .await?;

    let boot = MountGuard::mount(
        &BlockDev::new(&part_info.boot),
        overlay.path().join("boot"),
        ReadWrite,
    )
    .await?;
    let efi = if let Some(efi) = part_info.extra_boot.get("efi") {
        Some(
            MountGuard::mount(
                &BlockDev::new(efi),
                overlay.path().join("boot/efi"),
                ReadWrite,
            )
            .await?,
        )
    } else {
        None
    };
    let start_os_fs = MountGuard::mount(
        &Bind::new(rootfs.path()),
        overlay.path().join("media/startos/root"),
        MountType::ReadOnly,
    )
    .await?;
    let dev = MountGuard::mount(&Bind::new("/dev"), overlay.path().join("dev"), ReadWrite).await?;
    let proc =
        MountGuard::mount(&Bind::new("/proc"), overlay.path().join("proc"), ReadWrite).await?;
    let sys = MountGuard::mount(&Bind::new("/sys"), overlay.path().join("sys"), ReadWrite).await?;
    let efivarfs = if tokio::fs::metadata("/sys/firmware/efi").await.is_ok() {
        Some(
            MountGuard::mount(
                &EfiVarFs,
                overlay.path().join("sys/firmware/efi/efivars"),
                ReadWrite,
            )
            .await?,
        )
    } else {
        None
    };

    let boot_source = fstab_source(&part_info.boot).await?;
    let efi_source = match part_info.extra_boot.get("efi") {
        Some(efi) => fstab_source(efi).await?,
        None => "# N/A".to_owned(),
    };
    tokio::fs::write(
        overlay.path().join("etc/fstab"),
        format!(
            include_str!("fstab.template"),
            boot = boot_source,
            efi = efi_source,
        ),
    )
    .await?;

    Command::new("chroot")
        .arg(overlay.path())
        .arg("systemd-machine-id-setup")
        .invoke(crate::ErrorKind::Systemd)
        .await?;

    Command::new("chroot")
        .arg(overlay.path())
        .arg("ssh-keygen")
        .arg("-A")
        .invoke(crate::ErrorKind::OpenSsh)
        .await?;

    // Secure Boot: generate MOK key, sign unsigned modules, enroll MOK
    let mut mok_enrolled = false;
    if use_efi && crate::util::mok::is_secure_boot_enabled().await {
        let new_key = crate::util::mok::ensure_dkms_key(overlay.path()).await?;
        tracing::info!(
            "DKMS MOK key: {}",
            if new_key {
                "generated"
            } else {
                "already exists"
            }
        );

        crate::util::mok::sign_unsigned_modules(overlay.path()).await?;

        // Only stages an enrollment if the target already carries a password; a fresh
        // install has none until setup, which enrolls it then.
        match crate::util::mok::enroll_mok(overlay.path()).await {
            Ok(enrolled) => mok_enrolled = enrolled,
            Err(e) => tracing::warn!("MOK enrollment failed: {e}"),
        }
    }

    let mut install = Command::new("chroot");
    install.arg(overlay.path()).arg("grub-install");
    if !use_efi {
        match arch {
            "x86_64" => install.arg("--target=i386-pc"),
            _ => &mut install,
        };
    } else {
        install.arg("--force-extra-removable");
        match arch {
            "x86_64" => install.arg("--target=x86_64-efi"),
            "aarch64" => install.arg("--target=arm64-efi"),
            "riscv64" => install.arg("--target=riscv64-efi"),
            _ => &mut install,
        };
    }
    install
        .arg(disk_path)
        .invoke(crate::ErrorKind::Grub)
        .await?;

    Command::new("chroot")
        .arg(overlay.path())
        .arg("update-grub")
        .invoke(crate::ErrorKind::Grub)
        .await?;
    dev.unmount(false).await?;
    if let Some(efivarfs) = efivarfs {
        efivarfs.unmount(false).await?;
    }
    sys.unmount(false).await?;
    proc.unmount(false).await?;
    start_os_fs.unmount(false).await?;
    if let Some(efi) = efi {
        efi.unmount(false).await?;
    }
    boot.unmount(false).await?;

    overlay.unmount().await?;
    tokio::fs::remove_dir_all(&work).await?;
    lower.unmount().await?;

    Ok(InstallOsResult {
        part_info,
        rootfs,
        mok_enrolled,
    })
}

pub async fn install_os(ctx: SetupContext, params: InstallOsParams) -> Result<SetupInfo, Error> {
    let fut = ctx.install_os_future.mutate(|slot| {
        if let Some(existing) = slot.as_ref() {
            if existing.peek().is_none() {
                return existing.clone();
            }
        }
        // Own the task via NonDetachingJoinHandle inside the Shared so it survives
        // dropped awaiters but is aborted when the last reference goes away.
        let ctx = ctx.clone();
        let handle: NonDetachingJoinHandle<Result<SetupInfo, Arc<Error>>> =
            tokio::spawn(async move { install_os_inner(ctx, params).await.map_err(Arc::new) })
                .into();
        let new_fut = async move {
            match handle.await {
                Ok(res) => res,
                Err(join_err) => Err(Arc::new(Error::new(
                    eyre!("install_os task did not complete: {join_err}"),
                    ErrorKind::Unknown,
                ))),
            }
        }
        .boxed()
        .shared();
        *slot = Some(new_fut.clone());
        new_fut
    });
    fut.await.map_err(|e| e.clone_output())
}

async fn install_os_inner(
    ctx: SetupContext,
    InstallOsParams {
        os_drive,
        data_drive,
    }: InstallOsParams,
) -> Result<SetupInfo, Error> {
    let _access = ctx.disk_access.lock().await;
    let disks = installable_disks(&Default::default()).await?;
    let os_disk = os_drive
        .as_deref()
        .map(|requested| {
            disks
                .iter()
                .find(|disk| disk.stable_path == requested)
                .ok_or_else(|| unknown_disk(requested))
        })
        .transpose()?;
    if let Some(dd) = &data_drive {
        if !is_listed(&disks, &dd.stable_path) {
            return Err(unknown_disk(&dd.stable_path));
        }
    }

    // Decide the data-drive plan before any disk is written: if "Preserve"
    // can't resolve to an existing pool, fail here — never fall through to
    // reformatting a drive the user asked to keep.
    let data_plan = match &data_drive {
        Some(dd) => Some(plan_data_drive(&disks, os_drive.as_deref(), dd)?),
        None => None,
    };

    // With an os_drive we install StartOS onto it; without one we're already
    // booted from the installed OS, so we load the running setup.json and just
    // provision the data drive into it. `data_part` is the data partition the
    // installer carved on the OS drive (install path only).
    let (mut setup_info, data_part) = if let Some(disk) = os_disk {
        let identity = ctx.startup_rpc.key()?;
        // Drop any rootfs/config mounts a prior install left pinned, so a retry
        // doesn't fight itself for the target partition.
        let prior = ctx.install_rootfs.mutate(|s| s.take());
        if let Some((rootfs, config)) = prior {
            if let Err(e) = config.unmount(false).await {
                tracing::warn!("failed to unmount stale install config bind: {e}");
            }
            if let Err(e) = rootfs.unmount().await {
                tracing::warn!("failed to unmount stale install rootfs: {e}");
            }
        }

        if let Some(DataDrivePlan::Attach(guid)) = &data_plan {
            check_preserved_version(&disk.stable_path, guid).await?;
        }

        let protect: Option<PathBuf> = data_drive.as_ref().and_then(|dd| {
            if dd.wipe {
                return None;
            }
            if disk
                .guid
                .as_ref()
                .map_or(false, |g| is_startos_pool_guid(g))
                && disk.stable_path == dd.stable_path
            {
                return Some(disk.stable_path.clone());
            }
            disk.partitions
                .iter()
                .find(|p| p.guid.as_ref().map_or(false, |g| is_startos_pool_guid(g)))
                .map(|p| p.stable_path.clone())
        });

        let use_efi = tokio::fs::metadata("/sys/firmware/efi").await.is_ok();

        let InstallOsResult {
            part_info,
            rootfs,
            mok_enrolled,
        } = install_os_to(
            "/run/live/medium/live/filesystem.squashfs",
            &disk.stable_path,
            disk.capacity,
            disk.partition_table,
            protect.as_ref(),
            crate::ARCH,
            use_efi,
        )
        .await?;

        let config = MountGuard::mount(
            &Bind::new(rootfs.path().join("config")),
            "/media/startos/config",
            ReadWrite,
        )
        .await?;

        crate::context::startup::persist_setup_identity(&identity).await?;

        let mut info = SetupInfo::default();
        info.mok_enrolled = mok_enrolled;
        info.os_drive = os_drive.clone();
        ctx.install_rootfs.replace(Some((rootfs, config)));

        (info, part_info.data)
    } else {
        let info = IoFormat::Json.from_slice(
            tokio::fs::read_to_string("/media/startos/config/setup.json")
                .await
                .with_ctx(|_| (ErrorKind::Filesystem, "setup.json"))?
                .as_bytes(),
        )?;
        (info, None)
    };

    if let Some(data_drive) = data_drive {
        match data_plan {
            // Validated pre-install: the pool this resolves to was protected
            // during the install (same-drive) or on a drive left untouched.
            Some(DataDrivePlan::Attach(guid)) => {
                setup_info.guid = Some(guid);
                setup_info.attach = true;
            }
            _ => {
                let mut logicalname = &*data_drive.stable_path;
                if Some(logicalname) == os_drive.as_deref() {
                    logicalname = data_part.as_deref().ok_or_else(|| {
                        Error::new(
                            eyre!("not enough room on OS drive for data"),
                            ErrorKind::InvalidRequest,
                        )
                    })?;
                }
                let guid = crate::setup::setup_data_drive(&ctx, logicalname).await?;
                setup_info.guid = Some(guid);
            }
        }
    }

    write_file_atomic(
        "/media/startos/config/setup.json",
        IoFormat::JsonPretty.to_vec(&setup_info)?,
    )
    .await?;

    Ok(setup_info)
}

#[derive(Deserialize, Serialize, Parser)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct CliInstallOsParams {
    #[arg(help = "help.arg.squashfs-image-path")]
    squashfs: PathBuf,
    #[arg(help = "help.arg.target-disk")]
    disk: PathBuf,
    #[arg(long, help = "help.arg.use-efi-boot")]
    efi: Option<bool>,
}

pub async fn cli_install_os(
    _ctx: CliContext,
    CliInstallOsParams {
        squashfs,
        disk,
        efi,
    }: CliInstallOsParams,
) -> Result<OsPartitionInfo, Error> {
    let capacity = crate::disk::util::get_capacity(&disk).await?;
    let partition_table = crate::disk::util::get_partition_table(&disk).await?;

    let arch = probe_squashfs_arch(&squashfs).await?;

    let use_efi = efi.unwrap_or_else(|| !matches!(partition_table, Some(PartitionTable::Mbr)));

    let InstallOsResult {
        part_info,
        rootfs,
        mok_enrolled: _,
    } = install_os_to(
        &squashfs,
        &disk,
        capacity,
        partition_table,
        None::<&str>,
        &*arch,
        use_efi,
    )
    .await?;

    rootfs.unmount().await?;

    Ok(part_info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk::util::PartitionInfo;

    #[tokio::test]
    async fn preserved_image_belongs_to_the_selected_pool() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        std::fs::create_dir(&config).unwrap();
        std::fs::write(config.join("disk.guid"), "EMBASSY_AAAA\n").unwrap();
        std::os::unix::fs::symlink("../images/previous.rootfs", config.join("current.rootfs"))
            .unwrap();

        assert_eq!(
            preserved_os_image(&config, "EMBASSY_AAAA").await,
            Some(config.join("../images/previous.rootfs"))
        );
        assert_eq!(preserved_os_image(&config, "EMBASSY_BBBB").await, None);

        std::fs::remove_file(config.join("disk.guid")).unwrap();
        assert_eq!(preserved_os_image(&config, "EMBASSY_AAAA").await, None);
    }

    #[tokio::test]
    async fn legacy_directory_root_remains_eligible_for_preservation() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        std::fs::create_dir(&config).unwrap();
        std::fs::create_dir(root.path().join("current")).unwrap();
        std::fs::create_dir(root.path().join("next")).unwrap();
        std::fs::write(config.join("disk.guid"), "EMBASSY_AAAA").unwrap();

        assert_eq!(preserved_os_image(&config, "EMBASSY_AAAA").await, None);
    }

    #[tokio::test]
    async fn containing_disk_resolves_partitions_to_their_disk() {
        let root = tempfile::tempdir().unwrap();
        let partition = root.path().join("nvme0n1/nvme0n1p1");
        std::fs::create_dir_all(&partition).unwrap();
        std::fs::write(partition.join("partition"), "1\n").unwrap();

        let disk = Path::new("/dev/nvme0n1");
        assert_eq!(containing_disk(&partition).await.as_deref(), Some(disk));
        assert_eq!(
            containing_disk(&root.path().join("nvme0n1"))
                .await
                .as_deref(),
            Some(disk)
        );
    }

    fn partition(logicalname: &str, guid: Option<&str>) -> PartitionInfo {
        partition_with_stable(logicalname, logicalname, guid)
    }

    fn partition_with_stable(
        logicalname: &str,
        stable_path: &str,
        guid: Option<&str>,
    ) -> PartitionInfo {
        PartitionInfo {
            logicalname: PathBuf::from(logicalname),
            stable_path: PathBuf::from(stable_path),
            label: None,
            capacity: 0,
            used: None,
            available: None,
            start_os: BTreeMap::new(),
            legacy_backup: false,
            guid: guid.map(Into::into),
            filesystem: None,
        }
    }

    fn disk(logicalname: &str, guid: Option<&str>, partitions: Vec<PartitionInfo>) -> DiskInfo {
        disk_with_stable(logicalname, logicalname, guid, partitions)
    }

    fn disk_with_stable(
        logicalname: &str,
        stable_path: &str,
        guid: Option<&str>,
        partitions: Vec<PartitionInfo>,
    ) -> DiskInfo {
        DiskInfo {
            logicalname: PathBuf::from(logicalname),
            stable_path: PathBuf::from(stable_path),
            partition_table: None,
            vendor: None,
            model: None,
            partitions,
            capacity: 0,
            guid: guid.map(Into::into),
            filesystem: None,
        }
    }

    fn preserve(logicalname: &str) -> DataDrive {
        DataDrive {
            stable_path: PathBuf::from(logicalname),
            wipe: false,
        }
    }

    /// 0.3.x single-drive layout: OS partitions, then the data partition
    /// holding the pool.
    fn single_drive_035() -> DiskInfo {
        disk(
            "/dev/sda",
            None,
            vec![
                partition("/dev/sda1", None),
                partition("/dev/sda2", None),
                partition("/dev/sda3", None),
                partition("/dev/sda4", Some("EMBASSY_AAAA")),
            ],
        )
    }

    #[test]
    fn partition_paths_follow_device_namespace() {
        assert_eq!(partition_for("/dev/sda", 2), PathBuf::from("/dev/sda2"));
        assert_eq!(
            partition_for("/dev/nvme0n1", 2),
            PathBuf::from("/dev/nvme0n1p2")
        );
        assert_eq!(
            partition_for("/dev/disk/by-path/pci-0000:00:17.0-ata-2", 2),
            PathBuf::from("/dev/disk/by-path/pci-0000:00:17.0-ata-2-part2")
        );
        assert_eq!(
            partition_for("/dev/disk/by-id/nvme-eui.0025385b21b0e6a1", 2),
            PathBuf::from("/dev/disk/by-id/nvme-eui.0025385b21b0e6a1-part2")
        );
    }

    #[tokio::test]
    async fn setup_retries_closed_pools_on_the_next_listing() {
        let mut disks = vec![
            disk("/dev/sdb", Some("EMBASSY_AAAA"), vec![]),
            single_drive_035(),
            disk("/dev/sdc", Some("data"), vec![]),
            disk("/dev/sdd", Some("STARTOS_BBBB"), vec![]),
        ];
        disks[3].filesystem = Some("btrfs".into());

        let mut failed_probes = Vec::new();
        inspect_setup_pool_filesystems(&mut disks, |guid| {
            failed_probes.push(guid);
            std::future::ready(None)
        })
        .await;
        assert_eq!(failed_probes, vec![InternedString::intern("EMBASSY_AAAA")]);
        assert_eq!(disks[0].filesystem, None);
        assert_eq!(disks[1].partitions[3].filesystem, None);

        let mut successful_probes = Vec::new();
        inspect_setup_pool_filesystems(&mut disks, |guid| {
            successful_probes.push(guid);
            std::future::ready(Some("ext2".into()))
        })
        .await;
        assert_eq!(successful_probes, failed_probes);
        assert_eq!(disks[0].filesystem.as_deref(), Some("ext2"));
        assert_eq!(disks[1].partitions[3].filesystem.as_deref(), Some("ext2"));
        assert_eq!(disks[2].filesystem, None);
        assert_eq!(disks[3].filesystem.as_deref(), Some("btrfs"));
    }

    #[test]
    fn install_selection_requires_stable_device_path() {
        let disk = disk_with_stable(
            "/dev/sda",
            "/dev/disk/by-path/pci-0000:00:17.0-ata-2",
            None,
            vec![partition_with_stable(
                "/dev/sda4",
                "/dev/disk/by-path/pci-0000:00:17.0-ata-2-part4",
                None,
            )],
        );
        let disks = [disk];

        assert!(!is_listed(&disks, Path::new("/dev/sda")));
        assert!(is_listed(
            &disks,
            Path::new("/dev/disk/by-path/pci-0000:00:17.0-ata-2")
        ));
        assert!(!is_listed(&disks, Path::new("/dev/sda4")));
        assert!(is_listed(
            &disks,
            Path::new("/dev/disk/by-path/pci-0000:00:17.0-ata-2-part4")
        ));
    }

    #[test]
    fn partuuid_parser_accepts_one_value() {
        assert_eq!(
            parse_partuuid(b"01234567-89ab-cdef\n").unwrap(),
            "01234567-89ab-cdef"
        );
    }

    #[test]
    fn partuuid_parser_rejects_invalid_output() {
        for output in [
            &b""[..],
            &b"\n"[..],
            &b"  \n"[..],
            &b"01234567-01 extra\n"[..],
            &b"01234567-01\n89abcdef-02\n"[..],
            &[0xff][..],
        ] {
            assert!(parse_partuuid(output).is_none());
        }
    }

    #[test]
    fn preserve_single_drive_same_selection_attaches() {
        let disks = vec![single_drive_035()];
        let plan =
            plan_data_drive(&disks, Some(Path::new("/dev/sda")), &preserve("/dev/sda")).unwrap();
        assert_eq!(plan, DataDrivePlan::Attach("EMBASSY_AAAA".into()));
    }

    /// The data-loss case: the pool lives on a partition of the selected data
    /// drive while the OS goes elsewhere — must refuse, not reformat.
    #[test]
    fn preserve_single_drive_split_selection_errors() {
        let disks = vec![single_drive_035(), disk("/dev/sdb", None, vec![])];
        let err = plan_data_drive(&disks, Some(Path::new("/dev/sdb")), &preserve("/dev/sda"))
            .unwrap_err();
        assert!(matches!(err.kind, ErrorKind::InvalidRequest));
    }

    #[test]
    fn preserve_whole_disk_pool_split_attaches() {
        let disks = vec![
            disk("/dev/sda", Some("EMBASSY_AAAA"), vec![]),
            disk("/dev/sdb", None, vec![]),
        ];
        let plan =
            plan_data_drive(&disks, Some(Path::new("/dev/sdb")), &preserve("/dev/sda")).unwrap();
        assert_eq!(plan, DataDrivePlan::Attach("EMBASSY_AAAA".into()));
    }

    #[test]
    fn preserve_whole_disk_pool_same_selection_errors() {
        let disks = vec![disk("/dev/sda", Some("EMBASSY_AAAA"), vec![])];
        let err = plan_data_drive(&disks, Some(Path::new("/dev/sda")), &preserve("/dev/sda"))
            .unwrap_err();
        assert!(matches!(err.kind, ErrorKind::InvalidRequest));
    }

    #[test]
    fn preserve_blank_drive_errors() {
        let disks = vec![disk("/dev/sda", None, vec![])];
        for os_drive in [
            Some(Path::new("/dev/sda")),
            Some(Path::new("/dev/sdb")),
            None,
        ] {
            let err = plan_data_drive(&disks, os_drive, &preserve("/dev/sda")).unwrap_err();
            assert!(matches!(err.kind, ErrorKind::InvalidRequest));
        }
    }

    #[test]
    fn wipe_always_creates() {
        let disks = vec![
            single_drive_035(),
            disk("/dev/sdb", Some("EMBASSY_AAAA"), vec![]),
        ];
        for (os_drive, target) in [
            (Some(Path::new("/dev/sda")), "/dev/sda"),
            (Some(Path::new("/dev/sdb")), "/dev/sdb"),
            (None, "/dev/sda"),
        ] {
            let dd = DataDrive {
                stable_path: PathBuf::from(target),
                wipe: true,
            };
            assert_eq!(
                plan_data_drive(&disks, os_drive, &dd).unwrap(),
                DataDrivePlan::Create
            );
        }
    }

    /// No os_drive (pre-installed OS): whole-disk pools attach; partitioned
    /// pools are refused since the OS can't share the drive.
    #[test]
    fn preinstalled_device_attach_rules() {
        let disks = vec![disk("/dev/sda", Some("EMBASSY_AAAA"), vec![])];
        let plan = plan_data_drive(&disks, None, &preserve("/dev/sda")).unwrap();
        assert_eq!(plan, DataDrivePlan::Attach("EMBASSY_AAAA".into()));

        let disks = vec![single_drive_035()];
        let err = plan_data_drive(&disks, None, &preserve("/dev/sda")).unwrap_err();
        assert!(matches!(err.kind, ErrorKind::InvalidRequest));
    }

    /// Pre-installed device (e.g. Raspberry Pi): the data partition is selected
    /// by its own partition path, and this enumeration lists it only nested
    /// under the OS disk. The pool (here an unencrypted `_UNENC` VG) must still
    /// resolve and attach.
    #[test]
    fn preserve_data_partition_by_path_attaches() {
        let disks = vec![disk(
            "/dev/mmcblk0",
            None,
            vec![
                partition("/dev/mmcblk0p1", None),
                partition("/dev/mmcblk0p4", None),
                partition("/dev/mmcblk0p5", Some("EMBASSY_AAAA_UNENC")),
            ],
        )];
        let plan = plan_data_drive(&disks, None, &preserve("/dev/mmcblk0p5")).unwrap();
        assert_eq!(plan, DataDrivePlan::Attach("EMBASSY_AAAA_UNENC".into()));
    }

    #[test]
    fn non_startos_vg_is_not_preservable() {
        let disks = vec![disk(
            "/dev/sda",
            None,
            vec![partition("/dev/sda1", Some("randomvg"))],
        )];
        let err = plan_data_drive(&disks, Some(Path::new("/dev/sda")), &preserve("/dev/sda"))
            .unwrap_err();
        assert!(matches!(err.kind, ErrorKind::InvalidRequest));
    }
}
