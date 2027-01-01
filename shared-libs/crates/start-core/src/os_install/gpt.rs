use std::path::{Path, PathBuf};

use gpt::GptConfig;
use gpt::disk::LogicalBlockSize;

use crate::disk::OsPartitionInfo;
use crate::disk::format::supported_block_size;
use crate::os_install::{PreparedLayout, partition_for, same_device};
use crate::prelude::*;

const ROOT_TARGET_BYTES: u64 = 14 * 1024 * 1024 * 1024;
/// Floor for elastic-root shrink when a protected partition is in the way.
const ROOT_MIN_BYTES: u64 = 12 * 1024 * 1024 * 1024;
/// 1 MiB at 512-byte sectors.
pub(crate) const PARTITION_ALIGNMENT_LBA: u64 = 2048;

pub(crate) type Device = Box<dyn gpt::DiskDevice + Send>;

fn empty_gpt(device: Device, block_size: LogicalBlockSize) -> Result<gpt::GptDisk<Device>, Error> {
    Ok(GptConfig::new()
        .writable(true)
        .logical_block_size(block_size)
        .create_from_device(device, None)?)
}

fn write_protective_mbr(gpt: &mut gpt::GptDisk<Device>, capacity: u64) -> Result<(), Error> {
    let block_size = u64::from(*gpt.logical_block_size());
    let mbr = gpt::mbr::ProtectiveMBR::with_lb_size(
        u32::try_from((capacity / block_size) - 1).unwrap_or(u32::MAX),
    );
    mbr.overwrite_lba0(gpt.device_mut())?;
    Ok(())
}

pub(crate) fn fresh_gpt(
    device: Device,
    capacity: u64,
    block_size: LogicalBlockSize,
) -> Result<gpt::GptDisk<Device>, Error> {
    let mut gpt = empty_gpt(device, block_size)?;
    write_protective_mbr(&mut gpt, capacity)?;
    Ok(gpt)
}

pub(crate) fn largest_aligned_free_bytes(gpt: &gpt::GptDisk<Device>) -> Result<u64, Error> {
    let lb_size_bytes: u64 = (*gpt.logical_block_size()).into();
    gpt.find_free_sectors()
        .iter()
        .map(|(start, length_lba)| {
            let alignment_offset = (PARTITION_ALIGNMENT_LBA - (start % PARTITION_ALIGNMENT_LBA))
                % PARTITION_ALIGNMENT_LBA;
            length_lba.saturating_sub(alignment_offset) * lb_size_bytes
        })
        .max()
        .filter(|s| *s > 0)
        .ok_or_else(|| {
            Error::new(
                eyre!("No free space left on device"),
                crate::ErrorKind::BlockDevice,
            )
        })
}

/// A protected data partition retains its existing LBAs.
fn prepare_gpt_layout(
    device: Device,
    capacity: u64,
    block_size: LogicalBlockSize,
    disk_path: &Path,
    protected_partition_info: Option<(u64, u64, PathBuf)>,
    use_efi: bool,
) -> Result<PreparedLayout, Error> {
    let mut gpt = empty_gpt(device, block_size)?;

    let firmware_partition = partition_for(disk_path, 1);
    let mut extra_boot = std::collections::BTreeMap::new();
    let bios = if use_efi {
        gpt.add_partition(
            "efi",
            100 * 1024 * 1024,
            gpt::partition_types::EFI,
            0,
            Some(PARTITION_ALIGNMENT_LBA),
        )?;
        extra_boot.insert("efi".to_string(), firmware_partition);
        None
    } else {
        gpt.add_partition(
            "bios-grub",
            8 * 1024 * 1024,
            gpt::partition_types::BIOS,
            0,
            Some(PARTITION_ALIGNMENT_LBA),
        )?;
        Some(firmware_partition)
    };
    gpt.add_partition(
        "boot",
        2 * 1024 * 1024 * 1024,
        gpt::partition_types::LINUX_FS,
        0,
        Some(PARTITION_ALIGNMENT_LBA),
    )?;

    // Elastic root: shrink within [ROOT_MIN_BYTES, ROOT_TARGET_BYTES] if a
    // protected partition's first_lba sits inside the planned root region.
    let lb_size: u64 = (*gpt.logical_block_size()).into();
    let target_root_lba = ROOT_TARGET_BYTES.div_ceil(lb_size);
    let min_root_lba = ROOT_MIN_BYTES.div_ceil(lb_size);
    let root_size_bytes = if let Some((protect_first_lba, _, ref path)) = protected_partition_info {
        // Earlier alignment gaps can overestimate space before the protected partition.
        let last_free_start = gpt
            .find_free_sectors()
            .into_iter()
            .filter(|(start, _)| *start < protect_first_lba)
            .map(|(start, _)| start)
            .max()
            .ok_or_else(|| {
                Error::new(
                    eyre!("{}", t!("os-install.no-free-space-for-os-root")),
                    crate::ErrorKind::BlockDevice,
                )
            })?;
        let aligned_start = last_free_start.next_multiple_of(PARTITION_ALIGNMENT_LBA);
        let available_lba = protect_first_lba.saturating_sub(aligned_start);
        if available_lba < min_root_lba {
            let available_bytes = available_lba.saturating_mul(lb_size);
            return Err(Error::new(
                eyre!(
                    "{}",
                    t!(
                        "os-install.protected-partition-overlaps-os-root-bytes",
                        path = path.display(),
                        first_lba = protect_first_lba,
                        available_bytes = available_bytes,
                        min_bytes = ROOT_MIN_BYTES,
                    )
                ),
                crate::ErrorKind::DiskManagement,
            ));
        }
        available_lba.min(target_root_lba).saturating_mul(lb_size)
    } else {
        ROOT_TARGET_BYTES
    };
    gpt.add_partition(
        "root",
        root_size_bytes,
        match crate::ARCH {
            "x86_64" => gpt::partition_types::LINUX_ROOT_X64,
            "aarch64" => gpt::partition_types::LINUX_ROOT_ARM_64,
            _ => gpt::partition_types::LINUX_FS,
        },
        0,
        Some(PARTITION_ALIGNMENT_LBA),
    )?;

    let data_part = if let Some((first_lba, last_lba, _)) = protected_partition_info {
        let length_lba = last_lba - first_lba + 1;
        let next_id = gpt.partitions().keys().max().map(|k| k + 1).unwrap_or(1);
        gpt.add_partition_at(
            "data",
            next_id,
            first_lba,
            length_lba,
            gpt::partition_types::LINUX_LVM,
            0,
        )?;
        Some(partition_for(disk_path, next_id))
    } else {
        gpt.add_partition(
            "data",
            largest_aligned_free_bytes(&gpt)?,
            gpt::partition_types::LINUX_LVM,
            0,
            Some(PARTITION_ALIGNMENT_LBA),
        )?;
        gpt.partitions()
            .last_key_value()
            .map(|(num, _)| partition_for(disk_path, *num))
    };

    Ok(PreparedLayout {
        partitions: OsPartitionInfo {
            bios,
            boot: partition_for(disk_path, 2),
            root: partition_for(disk_path, 3),
            extra_boot,
            data: data_part,
        },
        commit: Box::new(move || {
            write_protective_mbr(&mut gpt, capacity)?;
            gpt.write()?;
            Ok(())
        }),
    })
}

fn existing_partition_lbas(
    device: Device,
    block_size: LogicalBlockSize,
    is_wanted: impl Fn(u32) -> bool,
) -> Result<Option<(u64, u64)>, Error> {
    let existing_gpt = GptConfig::new()
        .writable(false)
        .logical_block_size(block_size)
        .open_from_device(device)?;
    Ok(existing_gpt
        .partitions()
        .iter()
        .find(|(num, _)| is_wanted(**num))
        .map(|(_, p)| (p.first_lba, p.last_lba)))
}

pub(super) async fn prepare_layout(
    disk_path: &Path,
    capacity: u64,
    protect: Option<&Path>,
    use_efi: bool,
) -> Result<PreparedLayout, Error> {
    let block_size = supported_block_size(disk_path).await?;
    let disk_path = disk_path.to_owned();
    let protect = protect.map(Path::to_owned);
    tokio::task::spawn_blocking(move || {
        let protected_partition_info: Option<(u64, u64, PathBuf)> =
            if let Some(ref protect_path) = protect {
                let info = existing_partition_lbas(
                    Box::new(std::fs::File::options().read(true).open(&disk_path)?),
                    block_size,
                    |num| same_device(&partition_for(&disk_path, num), protect_path),
                )?
                .map(|(first_lba, last_lba)| (first_lba, last_lba, protect_path.clone()));
                if info.is_none() {
                    return Err(Error::new(
                        eyre!(
                            "Protected partition {} not found in GPT on {}",
                            protect_path.display(),
                            disk_path.display()
                        ),
                        crate::ErrorKind::NotFound,
                    ));
                }
                info
            } else {
                None
            };

        let device = Box::new(
            std::fs::File::options()
                .read(true)
                .write(true)
                .open(&disk_path)?,
        );

        prepare_gpt_layout(
            device,
            capacity,
            block_size,
            &disk_path,
            protected_partition_info,
            use_efi,
        )
    })
    .await
    .unwrap()
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::FileExt;
    use std::path::PathBuf;

    use gpt::GptConfig;
    use gpt::disk::LogicalBlockSize;

    use super::*;

    /// Reproduce Embassy 0.3.5.1's GPT layout so we can test the preserve path
    /// against the geometry that 0.3.5.1 actually wrote: efi(100M) + boot(1G) +
    /// root(15G) + data filling the rest, all without 1 MiB partition
    /// alignment. Returns the data partition's first/last LBA.
    fn write_0_3_5_1_layout(disk_path: &Path, capacity: u64) -> (u64, u64) {
        let mut device = Box::new(
            std::fs::File::options()
                .read(true)
                .write(true)
                .open(disk_path)
                .unwrap(),
        );
        let mbr = gpt::mbr::ProtectiveMBR::with_lb_size(
            u32::try_from((capacity / 512) - 1).unwrap_or(0xFF_FF_FF_FF),
        );
        mbr.overwrite_lba0(&mut device).unwrap();
        let mut gpt = GptConfig::new()
            .writable(true)
            .logical_block_size(LogicalBlockSize::Lb512)
            .create_from_device(device, None)
            .unwrap();
        gpt.update_partitions(Default::default()).unwrap();
        gpt.add_partition("efi", 100 * 1024 * 1024, gpt::partition_types::EFI, 0, None)
            .unwrap();
        gpt.add_partition(
            "boot",
            1024 * 1024 * 1024,
            gpt::partition_types::LINUX_FS,
            0,
            None,
        )
        .unwrap();
        gpt.add_partition(
            "root",
            15 * 1024 * 1024 * 1024,
            gpt::partition_types::LINUX_ROOT_X64,
            0,
            None,
        )
        .unwrap();
        let data_size_bytes = gpt
            .find_free_sectors()
            .iter()
            .map(|(_, s)| *s * 512)
            .min()
            .unwrap();
        gpt.add_partition(
            "data",
            data_size_bytes,
            gpt::partition_types::LINUX_LVM,
            0,
            None,
        )
        .unwrap();
        let data = gpt.partitions().get(&4).unwrap();
        let (f, l) = (data.first_lba, data.last_lba);
        gpt.write().unwrap();
        (f, l)
    }

    fn make_sparse(path: &Path, capacity: u64) {
        let f = std::fs::File::create(path).unwrap();
        f.set_len(capacity).unwrap();
    }

    /// Regression test for https://github.com/Start9Labs/start-technologies/pull/3193
    /// preserve path on 0.3.5.1 disks: the .min() that was originally used to
    /// pick the free region before the protected data partition picked the
    /// 2014-LBA sliver between LBA 34 and the new 2048-aligned EFI start, so
    /// `available_lba` was over-reported and root landed 2014 LBAs past
    /// `protect_first_lba`, after which add_partition_at("data", ...) returned
    /// NotEnoughSpace.
    #[test]
    fn preserve_data_partition_from_0_3_5_1_layout() {
        for size_gb in [32u64, 64, 128, 256, 512] {
            let dir = std::env::temp_dir();
            let path = dir.join(format!(
                "startos-gpt-test-{}-{}.img",
                std::process::id(),
                size_gb
            ));
            let capacity = size_gb * 1024 * 1024 * 1024;
            make_sparse(&path, capacity);

            let (old_data_first, old_data_last) = write_0_3_5_1_layout(&path, capacity);
            let protected = (old_data_first, old_data_last, PathBuf::from("/dev/sda4"));

            let device = Box::new(
                std::fs::File::options()
                    .read(true)
                    .write(true)
                    .open(&path)
                    .unwrap(),
            );
            let result = prepare_gpt_layout(
                device,
                capacity,
                LogicalBlockSize::Lb512,
                Path::new("/dev/sda"),
                Some(protected),
                true,
            )
            .and_then(|layout| (layout.commit)());
            assert!(
                result.is_ok(),
                "GPT layout for {} GiB failed: {:?}",
                size_gb,
                result.err()
            );

            // Re-open and inspect the produced GPT.
            let dev = Box::new(std::fs::File::options().read(true).open(&path).unwrap());
            let new_gpt = GptConfig::new()
                .writable(false)
                .logical_block_size(LogicalBlockSize::Lb512)
                .open_from_device(dev)
                .unwrap();
            let parts = new_gpt.partitions();
            assert_eq!(
                parts.len(),
                4,
                "expected 4 partitions on {} GiB disk",
                size_gb
            );
            let data = parts.get(&4).expect("partition 4 (data) missing");
            assert_eq!(
                data.first_lba, old_data_first,
                "data partition first_lba moved on {} GiB disk",
                size_gb
            );
            assert_eq!(
                data.last_lba, old_data_last,
                "data partition last_lba moved on {} GiB disk",
                size_gb
            );
            let root = parts.get(&3).expect("partition 3 (root) missing");
            assert!(
                root.last_lba < data.first_lba,
                "root.last_lba {} >= data.first_lba {} on {} GiB disk",
                root.last_lba,
                data.first_lba,
                size_gb
            );

            std::fs::remove_file(&path).ok();
        }
    }

    #[test]
    fn rejected_layout_leaves_disk_unchanged() {
        let disk = tempfile::tempfile().unwrap();
        let capacity = 15 * 1024 * 1024 * 1024;
        disk.set_len(capacity).unwrap();
        let original = [0x5a; 512];
        disk.write_all_at(&original, 0).unwrap();

        let result = prepare_gpt_layout(
            Box::new(disk.try_clone().unwrap()),
            capacity,
            LogicalBlockSize::Lb512,
            Path::new("/dev/sda"),
            None,
            true,
        );
        let error = result
            .err()
            .expect("an undersized OS disk must be rejected");
        assert!(matches!(
            error.source.downcast_ref::<gpt::GptError>(),
            Some(gpt::GptError::NotEnoughSpace)
        ));

        let mut actual = [0; 512];
        disk.read_exact_at(&mut actual, 0).unwrap();
        assert_eq!(actual, original);
    }

    #[test]
    fn layout_is_written_at_4096_byte_sectors() {
        let block_size = LogicalBlockSize::Lb4096;
        let lb: u64 = block_size.into();
        let path =
            std::env::temp_dir().join(format!("startos-gpt-test-{}-4kn.img", std::process::id()));
        let capacity = 64 * 1024 * 1024 * 1024;
        make_sparse(&path, capacity);
        let open = |writable| -> Device {
            Box::new(
                std::fs::File::options()
                    .read(true)
                    .write(writable)
                    .open(&path)
                    .unwrap(),
            )
        };
        let read_back = || {
            let gpt = GptConfig::new()
                .writable(false)
                .logical_block_size(block_size)
                .open_from_device(open(false))
                .expect("no GPT at 4096-byte LBAs");
            gpt.partitions().clone()
        };

        prepare_gpt_layout(
            open(true),
            capacity,
            block_size,
            Path::new("/dev/sda"),
            None,
            true,
        )
        .and_then(|layout| (layout.commit)())
        .unwrap();
        let parts = read_back();
        let sizes: Vec<u64> = parts
            .values()
            .map(|p| (p.last_lba - p.first_lba + 1) * lb)
            .collect();
        assert_eq!(
            sizes[..3],
            [100 * 1024 * 1024, 2 * 1024 * 1024 * 1024, ROOT_TARGET_BYTES]
        );
        assert_eq!(parts.len(), 4);
        let data = &parts[&4];
        assert_eq!(data.last_lba, capacity / lb - 6);
        let (data_first, data_last) = (data.first_lba, data.last_lba);

        prepare_gpt_layout(
            open(true),
            capacity,
            block_size,
            Path::new("/dev/sda"),
            Some((data_first, data_last, PathBuf::from("/dev/sda4"))),
            true,
        )
        .and_then(|layout| (layout.commit)())
        .unwrap();
        let parts = read_back();
        assert_eq!(parts.len(), 4);
        assert_eq!(
            (parts[&4].first_lba, parts[&4].last_lba),
            (data_first, data_last)
        );

        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn later_pool_uses_the_new_partition_path_without_moving_its_extent() {
        let disk = tempfile::tempfile().unwrap();
        let capacity = 64 * 1024 * 1024 * 1024;
        let block_size = LogicalBlockSize::Lb512;
        disk.set_len(capacity).unwrap();
        let open = || -> Device { Box::new(disk.try_clone().unwrap()) };
        let mut old = fresh_gpt(open(), capacity, block_size).unwrap();
        for (slot, start) in [
            (1, 2048),
            (2, 4096),
            (3, 6144),
            (4, 40 * 1024 * 1024),
            (5, 80 * 1024 * 1024),
        ] {
            old.add_partition_at("old", slot, start, 2048, gpt::partition_types::LINUX_LVM, 0)
                .unwrap();
        }
        old.write().unwrap();
        let kept = existing_partition_lbas(open(), block_size, |slot| slot == 5)
            .unwrap()
            .unwrap();

        let layout = prepare_gpt_layout(
            open(),
            capacity,
            block_size,
            Path::new("/dev/sda"),
            Some((kept.0, kept.1, PathBuf::from("/dev/sda5"))),
            true,
        )
        .unwrap();
        assert_eq!(
            layout.partitions.data.as_deref(),
            Some(Path::new("/dev/sda4"))
        );
        (layout.commit)().unwrap();
        assert_eq!(
            existing_partition_lbas(open(), block_size, |slot| slot == 4).unwrap(),
            Some(kept)
        );
        assert_eq!(
            existing_partition_lbas(open(), block_size, |slot| slot == 5).unwrap(),
            None
        );
    }

    #[test]
    fn existing_partitions_are_read_at_4096_byte_sectors() {
        let block_size = LogicalBlockSize::Lb4096;
        let path = std::env::temp_dir().join(format!(
            "startos-gpt-test-{}-4kn-existing.img",
            std::process::id()
        ));
        let capacity = 8 * 1024 * 1024 * 1024;
        make_sparse(&path, capacity);
        let open = |writable| -> Device {
            Box::new(
                std::fs::File::options()
                    .read(true)
                    .write(writable)
                    .open(&path)
                    .unwrap(),
            )
        };

        let mut gpt = fresh_gpt(open(true), capacity, block_size).unwrap();
        gpt.add_partition(
            "efi",
            100 * 1024 * 1024,
            gpt::partition_types::EFI,
            0,
            Some(PARTITION_ALIGNMENT_LBA),
        )
        .unwrap();
        gpt.add_partition_at("data", 2, 65536, 131072, gpt::partition_types::LINUX_LVM, 0)
            .unwrap();
        gpt.write().unwrap();

        let lbas = existing_partition_lbas(open(false), block_size, |num| num == 2)
            .expect("no GPT read at 4096-byte LBAs");
        assert_eq!(lbas, Some((65536, 196607)));

        std::fs::remove_file(&path).ok();
    }
}
