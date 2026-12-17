use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::{DeviceConnection, DiscFormat};

const SCSI_TYPE_MMC: &str = "5";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct OpticalNode {
    pub path: PathBuf,
    pub ty: char,
    pub major: u32,
    pub minor: u32,
}

fn parse_devt(raw: &str) -> Option<(u32, u32)> {
    let (major, minor) = raw.trim().split_once(':')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

async fn read_trimmed(path: impl AsRef<Path>) -> Option<String> {
    tokio::fs::read_to_string(path)
        .await
        .ok()
        .map(|s| s.trim().to_owned())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpticalDrive {
    /// Stable across replugs: vendor, model and serial, else the port it is plugged into.
    pub id: String,
    /// The id follows the port, so another drive identified this way there has the same id.
    pub identified_by_port: bool,
    pub name: String,
    pub nodes: BTreeSet<OpticalNode>,
    pub connection: DeviceConnection,
    pub format: Option<DiscFormat>,
}

fn slug(parts: &[&str]) -> String {
    parts
        .join(" ")
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

/// The nearest ancestor that is a USB device.
async fn usb_ancestor<'a>(sys: &Path, device: &'a Path) -> Option<&'a Path> {
    for dir in device.ancestors().take_while(|dir| dir.starts_with(sys)) {
        if tokio::fs::metadata(dir.join("idVendor")).await.is_ok() {
            return Some(dir);
        }
    }
    None
}

/// What udev's `cdrom_id` found the drive able to read.
async fn disc_format(udev: &Path, major: u32, minor: u32) -> Option<DiscFormat> {
    let properties = read_trimmed(udev.join(format!("b{major}:{minor}"))).await?;
    let has = |key: &str| properties.lines().any(|line| line == format!("E:{key}=1"));
    if has("ID_CDROM_BD") {
        Some(DiscFormat::Bluray)
    } else if has("ID_CDROM_DVD") {
        Some(DiscFormat::Dvd)
    } else if has("ID_CDROM") {
        Some(DiscFormat::Cd)
    } else {
        None
    }
}

/// The vendor and model, without a vendor the model already starts with.
fn label(vendor: &str, model: &str) -> String {
    let repeated = model
        .split_whitespace()
        .next()
        .is_some_and(|first| first.eq_ignore_ascii_case(vendor));
    // SATA drives report "ATA" in place of a vendor.
    let vendor = if repeated || vendor == "ATA" {
        ""
    } else {
        vendor
    };
    [vendor, model]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The USB serial of the nearest ancestor that has one, else the SCSI unit serial page.
async fn serial(sys: &Path, device: &Path) -> Option<String> {
    if let Some(dir) = usb_ancestor(sys, device).await {
        if let Some(serial) = read_trimmed(dir.join("serial")).await {
            if !serial.is_empty() {
                return Some(serial);
            }
        }
    }
    let page = tokio::fs::read(device.join("vpd_pg80")).await.ok()?;
    let serial = String::from_utf8_lossy(page.get(4..)?)
        .trim_matches(|c: char| c.is_whitespace() || c == '\0')
        .to_owned();
    (!serial.is_empty()).then_some(serial)
}

/// Where a drive is plugged in: the path up to the SCSI host, then its channel, target and LUN, which
/// tell apart drives sharing a host. The host number is left out because it changes on every replug.
fn port(sys: &Path, device: &Path) -> String {
    let path = device.strip_prefix(sys).unwrap_or(device);
    let mut parts = path
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .take_while(|c| !c.starts_with("host"))
        .collect::<Vec<_>>();
    if let Some((_, address)) = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.split_once(':'))
    {
        parts.push(address);
    }
    slug(&parts)
}

/// Every optical drive under `sys`, with its block and SCSI-generic nodes.
pub async fn scan(sys: &Path, udev: &Path) -> Vec<OpticalDrive> {
    let mut drives = Vec::<OpticalDrive>::new();
    let Ok(sys) = tokio::fs::canonicalize(sys).await else {
        return drives;
    };
    let Ok(mut blocks) = tokio::fs::read_dir(sys.join("class/block")).await else {
        return drives;
    };
    let mut names = Vec::new();
    while let Ok(Some(entry)) = blocks.next_entry().await {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with("sr") {
            names.push(name);
        }
    }
    names.sort();
    for name in names {
        let dir = sys.join("class/block").join(&name);
        if read_trimmed(dir.join("device/type")).await.as_deref() != Some(SCSI_TYPE_MMC) {
            continue;
        }
        let Some((major, minor)) = read_trimmed(dir.join("dev"))
            .await
            .as_deref()
            .and_then(parse_devt)
        else {
            continue;
        };
        let mut nodes = BTreeSet::from([OpticalNode {
            path: Path::new("/dev").join(&name),
            ty: 'b',
            major,
            minor,
        }]);
        if let Ok(mut generic) = tokio::fs::read_dir(dir.join("device/scsi_generic")).await {
            while let Ok(Some(sg)) = generic.next_entry().await {
                let sg_name = sg.file_name();
                let Some((major, minor)) =
                    read_trimmed(sys.join("class/scsi_generic").join(&sg_name).join("dev"))
                        .await
                        .as_deref()
                        .and_then(parse_devt)
                else {
                    continue;
                };
                nodes.insert(OpticalNode {
                    path: Path::new("/dev").join(&sg_name),
                    ty: 'c',
                    major,
                    minor,
                });
            }
        }
        let vendor = read_trimmed(dir.join("device/vendor"))
            .await
            .unwrap_or_default();
        let model = read_trimmed(dir.join("device/model"))
            .await
            .unwrap_or_default();
        let device = tokio::fs::canonicalize(dir.join("device"))
            .await
            .unwrap_or_else(|_| dir.join("device"));
        let by_serial = serial(&sys, &device)
            .await
            .map(|serial| slug(&["optical", &vendor, &model, &serial]))
            // Some bridges give every unit the same serial.
            .filter(|id| !drives.iter().any(|d| d.id == *id));
        let identified_by_port = by_serial.is_none();
        let id = by_serial.unwrap_or_else(|| slug(&["optical port", &port(&sys, &device)]));
        let label = label(&vendor, &model);
        let connection = if usb_ancestor(&sys, &device).await.is_some() {
            DeviceConnection::Usb
        } else {
            DeviceConnection::Builtin
        };
        let format = disc_format(udev, major, minor).await;
        drives.push(OpticalDrive {
            id,
            identified_by_port,
            name: if label.is_empty() {
                name.to_string_lossy().into_owned()
            } else {
                label
            },
            nodes,
            connection,
            format,
        });
    }
    drives
}

/// The nodes to detach, then the nodes to attach, to take `applied` to `desired`. A drive whose
/// node keeps its path but changes numbers is in both lists, so detach before attaching.
pub fn plan(
    applied: &BTreeSet<OpticalNode>,
    desired: &BTreeSet<OpticalNode>,
) -> (Vec<OpticalNode>, Vec<OpticalNode>) {
    (
        applied.difference(desired).cloned().collect(),
        desired.difference(applied).cloned().collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, contents: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn node(path: &str, ty: char, major: u32, minor: u32) -> OpticalNode {
        OpticalNode {
            path: PathBuf::from(path),
            ty,
            major,
            minor,
        }
    }

    async fn nodes(sys: &Path) -> BTreeSet<OpticalNode> {
        scan(sys, &sys.join("udev"))
            .await
            .into_iter()
            .flat_map(|d| d.nodes)
            .collect()
    }

    #[tokio::test]
    async fn identifies_a_drive_by_serial() {
        let sys = tempfile::tempdir().unwrap();
        let root = sys.path();
        write(root, "class/block/sr0/dev", "11:0\n");
        write(root, "class/block/sr0/device/type", "5\n");
        write(root, "class/block/sr0/device/vendor", "HL-DT-ST\n");
        write(root, "class/block/sr0/device/model", "BD-RE\n");
        write(
            root,
            "class/block/sr0/device/vpd_pg80",
            "\0\u{80}\0\u{4}AB12",
        );

        let drives = scan(root, &root.join("udev")).await;
        assert_eq!(drives[0].name, "HL-DT-ST BD-RE");
        assert!(drives[0].id.starts_with("optical-hl-dt-st-bd-re-"));
        assert!(drives[0].id.ends_with("ab12"));
        assert!(!drives[0].identified_by_port);
    }

    #[tokio::test]
    async fn identifies_a_drive_without_a_unique_serial_by_port() {
        let sys = tempfile::tempdir().unwrap();
        let root = sys.path();
        for (name, dev, serial) in [
            ("sr0", "11:0", Some("SAME")),
            ("sr1", "11:1", Some("SAME")),
            ("sr2", "11:2", None),
        ] {
            let dir = format!("class/block/{name}");
            write(root, &format!("{dir}/dev"), dev);
            write(root, &format!("{dir}/device/type"), "5\n");
            if let Some(serial) = serial {
                let page = format!("\0\u{80}\0\u{4}{serial}");
                write(root, &format!("{dir}/device/vpd_pg80"), &page);
            }
        }

        let drives = scan(root, &root.join("udev")).await;
        assert_eq!(
            drives
                .iter()
                .map(|d| d.identified_by_port)
                .collect::<Vec<_>>(),
            [false, true, true]
        );
        assert!(drives[1].id.starts_with("optical-port-"));
        assert_ne!(drives[1].id, drives[2].id);
    }

    #[test]
    fn a_port_id_ignores_the_scsi_host_number() {
        let sys = Path::new("/sys");
        assert_eq!(
            port(
                sys,
                Path::new("/sys/devices/usb2/2-1/host6/target6:0:0/6:0:0:0")
            ),
            port(
                sys,
                Path::new("/sys/devices/usb2/2-1/host9/target9:0:0/9:0:0:0")
            ),
        );
    }

    #[test]
    fn drives_sharing_a_host_have_different_port_ids() {
        let sys = Path::new("/sys");
        assert_ne!(
            port(
                sys,
                Path::new("/sys/devices/virtio3/host0/target0:0:1/0:0:1:0")
            ),
            port(
                sys,
                Path::new("/sys/devices/virtio3/host0/target0:0:2/0:0:2:0")
            ),
        );
    }

    #[tokio::test]
    async fn reads_the_disc_format_from_udev() {
        let udev = tempfile::tempdir().unwrap();
        write(udev.path(), "b11:0", "E:ID_CDROM=1\nE:ID_CDROM_DVD=1\n");
        write(udev.path(), "b11:1", "E:ID_CDROM=1\nE:ID_CDROM_BD=1\n");

        let format = |minor| disc_format(udev.path(), 11, minor);
        assert_eq!(format(0).await, Some(DiscFormat::Dvd));
        assert_eq!(format(1).await, Some(DiscFormat::Bluray));
        assert_eq!(format(2).await, None);
    }

    #[test]
    fn a_label_does_not_repeat_the_vendor() {
        assert_eq!(label("QEMU", "QEMU DVD-ROM"), "QEMU DVD-ROM");
        assert_eq!(label("ATA", "BD-RE"), "BD-RE");
        assert_eq!(label("HL-DT-ST", "BD-RE"), "HL-DT-ST BD-RE");
    }

    #[test]
    fn parses_major_and_minor() {
        assert_eq!(parse_devt("11:0\n"), Some((11, 0)));
        assert_eq!(parse_devt("259:12"), Some((259, 12)));
        assert_eq!(parse_devt("11"), None);
        assert_eq!(parse_devt("a:b"), None);
    }

    #[tokio::test]
    async fn finds_the_drive_and_its_generic_node() {
        let sys = tempfile::tempdir().unwrap();
        let root = sys.path();
        write(root, "class/block/sr0/dev", "11:0\n");
        write(root, "class/block/sr0/device/type", "5\n");
        write(root, "class/block/sr0/device/scsi_generic/sg1/.keep", "");
        write(root, "class/scsi_generic/sg1/dev", "21:1\n");

        assert_eq!(
            nodes(root).await,
            BTreeSet::from([node("/dev/sr0", 'b', 11, 0), node("/dev/sg1", 'c', 21, 1)])
        );
    }

    #[tokio::test]
    async fn ignores_disks_and_non_optical_scsi_devices() {
        let sys = tempfile::tempdir().unwrap();
        let root = sys.path();
        write(root, "class/block/sda/dev", "8:0\n");
        write(root, "class/block/sda/device/type", "0\n");
        write(root, "class/block/sda/device/scsi_generic/sg0/.keep", "");
        write(root, "class/scsi_generic/sg0/dev", "21:0\n");
        write(root, "class/block/sr1/dev", "11:1\n");
        write(root, "class/block/sr1/device/type", "0\n");
        write(root, "class/block/sr1/device/scsi_generic/sg2/.keep", "");
        write(root, "class/scsi_generic/sg2/dev", "21:2\n");

        assert!(scan(root, &root.join("udev")).await.is_empty());
    }

    #[tokio::test]
    async fn a_missing_sysfs_yields_no_drives() {
        let sys = tempfile::tempdir().unwrap();
        assert!(
            scan(&sys.path().join("absent"), sys.path())
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn the_block_node_appears_before_the_generic_one() {
        // `sg` can load after `sr`; the generic node is then picked up by a later scan.
        let sys = tempfile::tempdir().unwrap();
        let root = sys.path();
        write(root, "class/block/sr0/dev", "11:0\n");
        write(root, "class/block/sr0/device/type", "5\n");

        assert_eq!(
            nodes(root).await,
            BTreeSet::from([node("/dev/sr0", 'b', 11, 0)])
        );
    }

    #[test]
    fn plan_adds_and_removes_only_what_changed() {
        let sr0 = node("/dev/sr0", 'b', 11, 0);
        let sg0 = node("/dev/sg0", 'c', 21, 0);
        let sr1 = node("/dev/sr1", 'b', 11, 1);
        let applied = BTreeSet::from([sr0.clone(), sg0.clone()]);

        assert_eq!(plan(&applied, &applied), (vec![], vec![]));
        assert_eq!(
            plan(&BTreeSet::new(), &applied),
            (vec![], vec![sg0.clone(), sr0.clone()])
        );
        assert_eq!(
            plan(&applied, &BTreeSet::new()),
            (vec![sg0.clone(), sr0.clone()], vec![])
        );
        assert_eq!(
            plan(&applied, &BTreeSet::from([sg0, sr1.clone()])),
            (vec![sr0], vec![sr1])
        );
    }

    #[test]
    fn plan_replaces_a_node_whose_numbers_changed() {
        let old = node("/dev/sg0", 'c', 21, 0);
        let new = node("/dev/sg0", 'c', 21, 5);

        assert_eq!(
            plan(
                &BTreeSet::from([old.clone()]),
                &BTreeSet::from([new.clone()])
            ),
            (vec![old], vec![new])
        );
    }
}
