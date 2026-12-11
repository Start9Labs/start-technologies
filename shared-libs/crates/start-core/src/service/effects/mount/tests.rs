use std::path::{Path, PathBuf};

use super::place::{bind_replacing, relative_components, require_descendant};
use crate::disk::mount::filesystem::bind::{Bind, FileType};
use crate::disk::mount::filesystem::idmapped::IdMap;
use crate::prelude::*;

#[test]
fn relative_components_drops_roots_and_dots() {
    assert_eq!(
        relative_components(Path::new("/a/b/./c")),
        PathBuf::from("a/b/c")
    );
    assert_eq!(relative_components(Path::new("")), PathBuf::new());
    assert_eq!(
        relative_components(Path::new("a/../b")),
        PathBuf::from("a/../b")
    );
}

#[cfg(target_os = "linux")]
#[test]
fn bind_replacing_refuses_paths_that_leave_their_base() {
    use std::os::fd::AsFd;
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
    for (subpath, location) in [
        ("data", "link/mnt"),
        ("link", "mnt"),
        ("../outside", "mnt"),
        ("data", "../outside/mnt"),
        ("data", ""),
    ] {
        assert!(
            bind_beneath(
                &volume,
                Path::new(subpath),
                &rootfs,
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

#[cfg(target_os = "linux")]
#[test]
fn mount_locations_must_resolve_strictly_below_the_root() {
    use std::os::fd::AsFd;

    use crate::disk::mount::filesystem::syscall::{open_beneath, open_beneath_entry};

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
    std::fs::set_permissions(&helper, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .unwrap();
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
