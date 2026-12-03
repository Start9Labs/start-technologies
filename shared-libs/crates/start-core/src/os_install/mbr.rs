use std::path::Path;

use color_eyre::eyre::eyre;
use mbrman::{CHS, MBR, MBRPartitionEntry};

use crate::disk::OsPartitionInfo;
use crate::os_install::{PreparedLayout, partition_for, same_device};
use crate::prelude::*;

/// Boot end (exclusive). 2 GiB at 512-byte sectors.
const BOOT_END_SECTOR: u32 = 4196352;
/// Happy-path root end. 14 GiB of root after boot.
const ROOT_TARGET_END_SECTOR: u32 = 33556480;
/// Floor for elastic-root shrink. 12 GiB of root after boot.
const ROOT_MIN_END_SECTOR: u32 = BOOT_END_SECTOR + 12 * 1024 * 1024 * 2;

pub(super) async fn prepare_layout(
    disk_path: &Path,
    protect: &Path,
) -> Result<PreparedLayout, Error> {
    let disk_path = disk_path.to_owned();
    let protect = protect.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&disk_path)?;
        let existing_mbr = MBR::read_from(&mut file, 512)?;
        let kept = (1..=4)
            .find(|&idx| same_device(&partition_for(&disk_path, idx), &protect))
            .map(|idx| &existing_mbr[idx as usize])
            .filter(|part| part.sectors > 0)
            .ok_or_else(|| {
                Error::new(
                    eyre!(
                        "Protected partition {} not found in MBR on {}",
                        protect.display(),
                        disk_path.display()
                    ),
                    ErrorKind::NotFound,
                )
            })?;
        if kept.starting_lba < ROOT_MIN_END_SECTOR {
            return Err(Error::new(
                eyre!(
                    "{}",
                    t!(
                        "os-install.protected-partition-overlaps-os-root-sectors",
                        path = protect.display(),
                        first_lba = kept.starting_lba,
                        min_end_sector = ROOT_MIN_END_SECTOR,
                    )
                ),
                ErrorKind::DiskManagement,
            ));
        }
        let root_end_sector = kept.starting_lba.min(ROOT_TARGET_END_SECTOR);
        let mut mbr = MBR::new_from(&mut file, 512, rand::random())?;
        mbr[1] = MBRPartitionEntry {
            boot: 0x80,
            first_chs: CHS::empty(),
            sys: 0x0b,
            last_chs: CHS::empty(),
            starting_lba: 2048,
            sectors: BOOT_END_SECTOR - 2048,
        };
        mbr[2] = MBRPartitionEntry {
            boot: 0,
            first_chs: CHS::empty(),
            sys: 0x83,
            last_chs: CHS::empty(),
            starting_lba: BOOT_END_SECTOR,
            sectors: root_end_sector - BOOT_END_SECTOR,
        };
        mbr[3] = MBRPartitionEntry {
            boot: 0,
            first_chs: CHS::empty(),
            sys: 0x8e,
            last_chs: CHS::empty(),
            starting_lba: kept.starting_lba,
            sectors: kept.sectors,
        };

        Ok(PreparedLayout {
            partitions: OsPartitionInfo {
                bios: None,
                boot: partition_for(&disk_path, 1),
                root: partition_for(&disk_path, 2),
                extra_boot: Default::default(),
                data: Some(partition_for(&disk_path, 3)),
            },
            commit: Box::new(move || {
                mbr.write_into(&mut file)?;
                Ok(())
            }),
        })
    })
    .await
    .unwrap()
}
