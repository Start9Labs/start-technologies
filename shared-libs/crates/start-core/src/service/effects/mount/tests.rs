use std::os::fd::AsFd;
use std::path::{Path, PathBuf};

use super::place::{bind_replacing, require_descendant};
use crate::disk::mount::filesystem::bind::{Bind, FileType};
use crate::disk::mount::filesystem::idmapped::IdMap;
use crate::disk::mount::filesystem::syscall::{open_beneath, open_beneath_entry};
use crate::prelude::*;

#[test]
fn bind_replacing_refuses_paths_that_leave_their_base() {
    let tmp = tempfile::tempdir().unwrap();
    let volume = tmp.path().join("volume");
    let rootfs = tmp.path().join("rootfs");
    let outside = tmp.path().join("outside");
    for dir in [&volume, &rootfs, &outside] {
        std::fs::create_dir(dir).unwrap();
    }
    std::fs::write(volume.join("data"), b"data").unwrap();
    std::os::unix::fs::symlink(&outside, rootfs.join("link")).unwrap();
    std::os::unix::fs::symlink(&outside, volume.join("link")).unwrap();
    let userns = std::fs::File::open("/dev/null").unwrap();
    let volume = open_beneath(&volume, Path::new("")).unwrap();
    let root = open_beneath(&rootfs, Path::new("")).unwrap();
    for (subpath, location) in [
        ("data", "link/mnt"),
        ("link", "mnt"),
        ("../outside", "mnt"),
        ("data", "../outside/mnt"),
        ("data", ""),
    ] {
        assert!(
            bind_replacing(
                volume.as_fd(),
                Path::new(subpath),
                true,
                root.as_fd(),
                Path::new(location),
                FileType::Infer,
                false,
                userns.as_fd(),
            )
            .is_err(),
            "{subpath} -> {location}"
        );
    }
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    assert!(!rootfs.join("mnt").exists());
}

#[test]
fn a_directory_mount_does_not_replace_an_existing_file() {
    let volume = tempfile::tempdir().unwrap();
    let rootfs = tempfile::tempdir().unwrap();
    let target = rootfs.path().join("settings");
    std::fs::write(&target, b"configured").unwrap();
    let source = open_beneath(volume.path(), Path::new("")).unwrap();
    let root = open_beneath(rootfs.path(), Path::new("")).unwrap();
    let userns = std::fs::File::open("/dev/null").unwrap();
    let error = bind_replacing(
        source.as_fd(),
        Path::new(""),
        false,
        root.as_fd(),
        Path::new("settings"),
        FileType::Directory,
        true,
        userns.as_fd(),
    )
    .unwrap_err();
    assert_eq!(error.kind, ErrorKind::InvalidRequest);
    assert_eq!(std::fs::read(&target).unwrap(), b"configured");
}

#[test]
fn mount_locations_must_resolve_strictly_below_the_root() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("child")).unwrap();
    std::os::unix::fs::symlink("child", tmp.path().join("child-name")).unwrap();
    std::os::unix::fs::symlink(".", tmp.path().join("root-name")).unwrap();
    let root = open_beneath(tmp.path(), Path::new("")).unwrap();
    let child = open_beneath_entry(root.as_fd(), Path::new("child-name")).unwrap();
    require_descendant(root.as_fd(), child.as_fd()).unwrap();
    let same = open_beneath_entry(root.as_fd(), Path::new("root-name")).unwrap();
    assert_eq!(
        require_descendant(root.as_fd(), same.as_fd())
            .unwrap_err()
            .kind,
        ErrorKind::InvalidRequest
    );
}

fn idmap(from_id: u32, to_id: u32, range: u32) -> IdMap {
    IdMap {
        from_id,
        to_id,
        range,
    }
}

#[tokio::test]
#[ignore = "requires root + mount privileges"]
async fn idmap_host_side_remaps_uids() {
    use std::os::unix::fs::MetadataExt;

    use crate::disk::mount::filesystem::{FileSystem, MountType};
    use crate::disk::mount::util::unmount;
    use crate::lxc::service_filesystem;

    tokio::fs::create_dir_all(crate::disk::mount::guard::TMP_MOUNTPOINT)
        .await
        .unwrap();

    // stand-in for the startbox `unshare-userns` applet (see which_self_exe):
    // unshare a userns, print `ready`, block on stdin while the parent maps it.
    let helper = PathBuf::from(format!("/tmp/idmap-it-helper-{}", std::process::id()));
    tokio::fs::write(
        &helper,
        "#!/bin/sh\nexec unshare -U sh -c 'echo ready; exec cat'\n",
    )
    .await
    .unwrap();
    std::fs::set_permissions(&helper, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    unsafe { std::env::set_var("STARTOS_TEST_USERNS_HELPER", &helper) };

    let base = PathBuf::from(format!("/tmp/idmap-it-{}", std::process::id()));
    let src = base.join("src");
    let target = base.join("target");
    tokio::fs::create_dir_all(&src).await.unwrap();
    tokio::fs::create_dir_all(&target).await.unwrap();
    for (name, uid) in [("by0", 0u32), ("by5", 5), ("by1000", 1000)] {
        tokio::fs::write(src.join(name), b"x").await.unwrap();
        std::os::unix::fs::chown(src.join(name), Some(uid), Some(uid)).unwrap();
    }

    service_filesystem(
        Bind::new(&src)
            .with_type(FileType::Directory)
            .recursive(true),
        &[idmap(0, 1000, 1)],
    )
    .mount(&target, MountType::ReadWrite)
    .await
    .unwrap();

    let u0 = std::fs::metadata(target.join("by0")).unwrap().uid();
    let u5 = std::fs::metadata(target.join("by5")).unwrap().uid();
    let u1000 = std::fs::metadata(target.join("by1000")).unwrap().uid();
    unmount(&target, true).await.ok();
    tokio::fs::remove_dir_all(&base).await.ok();
    tokio::fs::remove_file(&helper).await.ok();
    unsafe { std::env::remove_var("STARTOS_TEST_USERNS_HELPER") };

    // override: on-disk 0 -> 0:1000 lifted by the base offset -> host 101000
    assert_eq!(
        u0, 101000,
        "overridden on-disk 0 should surface as host 101000"
    );
    // base preserved: on-disk 5 keeps its base mapping -> host 100005
    assert_eq!(
        u5, 100005,
        "non-overridden on-disk 5 should keep base -> 100005"
    );
    // collision: base target of on-disk 1000 == override target, so it drops
    assert_eq!(u1000, 65534, "colliding on-disk 1000 should drop to nobody");
}

#[test]
fn mount_params_default_to_a_whole_directory_at_the_container_root() {
    let params: super::MountParams = serde_json::from_value(serde_json::json!({
        "mountpoint": "/data",
        "source": { "kind": "dependency", "packageId": "peer", "volumeId": "main" },
        "readonly": true,
    }))
    .unwrap();
    assert_eq!(params.subcontainer, None);
    assert_eq!(params.subpath, None);
    assert!(matches!(params.filetype, FileType::Directory));
    assert!(params.idmap.is_empty());
    assert_eq!(
        params.source,
        super::MountSource::Dependency {
            package_id: "peer".parse().unwrap(),
            volume_id: "main".parse().unwrap(),
        }
    );
    for (source, expected) in [
        (
            serde_json::json!({ "kind": "assets" }),
            super::MountSource::Assets,
        ),
        (
            serde_json::json!({ "kind": "volume", "id": "main" }),
            super::MountSource::Volume {
                id: "main".parse().unwrap(),
            },
        ),
    ] {
        assert_eq!(
            serde_json::from_value::<super::MountSource>(source).unwrap(),
            expected
        );
    }
}

#[tokio::test]
#[ignore = "requires root and STARTOS_TEST_USERNS_HELPER"]
async fn replacing_a_file_mount_never_exposes_the_mountpoint_below() {
    use std::os::unix::fs::MetadataExt;

    use crate::disk::mount::filesystem::syscall::userns_fd_from_idmap;

    let fixture = tempfile::tempdir().unwrap();
    let volume = fixture.path().join("volume");
    let rootfs = fixture.path().join("rootfs");
    std::fs::create_dir_all(&volume).unwrap();
    std::fs::create_dir_all(&rootfs).unwrap();
    std::fs::write(volume.join("config"), b"first").unwrap();
    std::os::unix::fs::chown(volume.join("config"), Some(1000), Some(1000)).unwrap();
    let userns = userns_fd_from_idmap(&crate::lxc::service_idmap(&[IdMap {
        from_id: 1000,
        to_id: 33,
        range: 1,
    }]))
    .await
    .unwrap();
    let source = open_beneath(&volume, Path::new("")).unwrap();
    let root = open_beneath(&rootfs, Path::new("")).unwrap();
    let bind = || {
        bind_replacing(
            source.as_fd(),
            Path::new("config"),
            true,
            root.as_fd(),
            Path::new("etc/config"),
            FileType::Infer,
            true,
            userns.as_fd(),
        )
    };
    bind().unwrap();
    let target = rootfs.join("etc/config");
    assert_eq!(std::fs::read(&target).unwrap(), b"first");
    assert_eq!(
        std::fs::metadata(&target).unwrap().uid(),
        crate::lxc::BASE_IDMAP.to_id + 33
    );
    std::fs::write(volume.join("config.next"), b"second").unwrap();
    std::fs::rename(volume.join("config.next"), volume.join("config")).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"first");
    bind().unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"second");
    crate::disk::mount::util::unmount(&target, false)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"");
}

fn mounts_at(path: &Path) -> usize {
    let path = std::fs::canonicalize(path).unwrap();
    std::fs::read_to_string("/proc/self/mountinfo")
        .unwrap()
        .lines()
        .filter(|line| line.split(' ').nth(4).map(Path::new) == Some(path.as_path()))
        .count()
}

#[tokio::test]
#[ignore = "requires root and STARTOS_TEST_USERNS_HELPER"]
async fn switching_between_shared_and_package_data_leaves_one_layer() {
    use crate::disk::mount::guard::GenericMountGuard;
    use crate::shared_volumes::mounts::SharedVolumeMounts;
    use crate::shared_volumes::mounts::tests::{bind_source, mount_in_host_root};

    let (_shared_fixture, shared) = bind_source("shared").await;
    let volume = tempfile::tempdir().unwrap();
    std::fs::write(volume.path().join("sentinel"), b"package").unwrap();
    let rootfs = tempfile::tempdir().unwrap();
    let mut mounts = SharedVolumeMounts::new(rootfs.path()).await.unwrap();
    let source = open_beneath(volume.path(), Path::new("")).unwrap();
    let root = open_beneath(rootfs.path(), Path::new("")).unwrap();
    let userns = crate::disk::mount::filesystem::syscall::userns_fd_from_idmap(
        &crate::lxc::service_idmap(&[]),
    )
    .await
    .unwrap();
    let target = rootfs.path().join("data");
    let sentinel = target.join("sentinel");
    let place_package_data = || {
        bind_replacing(
            source.as_fd(),
            Path::new(""),
            false,
            root.as_fd(),
            Path::new("data"),
            FileType::Directory,
            false,
            userns.as_fd(),
        )
        .unwrap()
    };
    mount_in_host_root(&mut mounts, rootfs.path(), "data", &shared).await;
    assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "shared");
    mounts.remove(None, Path::new("data")).await.unwrap();
    place_package_data();
    assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "package");
    assert_eq!(mounts_at(&target), 1);
    super::detach_package_data(rootfs.path(), Path::new("data"), Some(true)).unwrap();
    assert_eq!(mounts_at(&target), 0);
    mount_in_host_root(&mut mounts, rootfs.path(), "data", &shared).await;
    assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "shared");
    assert_eq!(mounts_at(&target), 2);
    mounts.remove(None, Path::new("data")).await.unwrap();
    assert_eq!(mounts_at(&target), 0);
    mounts.clear().await.unwrap();
    drop(mounts);
    shared.unmount().await.unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn absolute_symlinks_in_a_mountpoint_resolve_inside_the_container_root() {
    use std::os::fd::AsFd;

    use crate::disk::mount::filesystem::syscall::open_beneath;

    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("run/app")).unwrap();
    std::fs::create_dir(root.path().join("var")).unwrap();
    std::os::unix::fs::symlink("/run", root.path().join("var/run")).unwrap();
    std::os::unix::fs::symlink("/", root.path().join("var/top")).unwrap();
    let root = open_beneath(root.path(), Path::new("")).unwrap();
    assert_eq!(
        super::place::resolve(root.as_fd(), Path::new("var/run/app/socket")).unwrap(),
        PathBuf::from("run/app/socket")
    );
    assert_eq!(
        super::place::resolve(root.as_fd(), Path::new("var/top/run/app")).unwrap(),
        PathBuf::from("run/app")
    );
}

#[test]
fn hard_links_are_distinct_mount_locations() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config"), b"config").unwrap();
    std::fs::hard_link(dir.path().join("config"), dir.path().join("linked")).unwrap();
    let root = open_beneath(dir.path(), Path::new("")).unwrap();
    assert_eq!(
        super::place::require_resolution(root.as_fd(), Path::new("config"), Path::new("linked"))
            .unwrap_err()
            .kind,
        ErrorKind::InvalidRequest,
    );
}

#[test]
fn a_symlink_on_a_resolved_key_rejects_placement() {
    use rust_i18n::t;

    use crate::shared_volumes::mounts::SharedVolumeMounts;

    let tmp = tempfile::tempdir().unwrap();
    let volume = tmp.path().join("volume");
    let rootfs = tmp.path().join("rootfs");
    let outside = tmp.path().join("outside");
    for dir in [&volume, &rootfs.join("opt/app"), &outside] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(volume.join("data"), b"data").unwrap();
    let source = open_beneath(&volume, Path::new("")).unwrap();
    let root = open_beneath(&rootfs, Path::new("")).unwrap();
    let userns = std::fs::File::open("/dev/null").unwrap();
    for (mountpoint, alias) in [
        ("opt/app/config", "moved".into()),
        ("opt/app/config", outside.clone()),
        ("opt/app", "moved".into()),
    ] {
        let (_, key) = super::mountpoints::owner_key(
            root.as_fd(),
            root.as_fd(),
            [],
            None,
            Path::new(mountpoint),
        )
        .unwrap();
        std::fs::rename(rootfs.join("opt/app"), rootfs.join("opt/moved")).unwrap();
        std::os::unix::fs::symlink(&alias, rootfs.join("opt/app")).unwrap();
        let rejected = |error: Error| {
            assert_eq!(error.kind, ErrorKind::InvalidRequest, "{mountpoint}");
            assert_eq!(
                error.source.to_string(),
                t!("service.effects.mount.mountpoint-view-mismatch"),
                "{mountpoint}"
            );
        };
        rejected(
            bind_replacing(
                source.as_fd(),
                Path::new("data"),
                false,
                root.as_fd(),
                &key,
                FileType::Infer,
                false,
                userns.as_fd(),
            )
            .unwrap_err(),
        );
        for kind in [None, Some(false), Some(true)] {
            rejected(
                tokio::runtime::Builder::new_current_thread()
                    .build()
                    .unwrap()
                    .block_on(SharedVolumeMounts::default().prepare_target(
                        None,
                        &key,
                        &rootfs,
                        Path::new(""),
                        kind,
                        std::sync::Arc::new(
                            crate::disk::mount::filesystem::syscall::MountNamespace::for_process(
                                std::process::id(),
                            )
                            .unwrap(),
                        ),
                    ))
                    .unwrap_err(),
            );
        }
        assert_eq!(
            std::fs::read_dir(rootfs.join("opt/moved")).unwrap().count(),
            0
        );
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
        std::fs::remove_file(rootfs.join("opt/app")).unwrap();
        std::fs::rename(rootfs.join("opt/moved"), rootfs.join("opt/app")).unwrap();
    }
}
