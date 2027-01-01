use super::*;

#[cfg(target_os = "linux")]
#[tokio::test]
async fn pinned_directory_keeps_identity_after_name_replacement() {
    let root = tempfile::tempdir().unwrap();
    let selected = root.path().join("selected");
    std::fs::create_dir(&selected).unwrap();
    std::fs::write(selected.join("marker"), b"original").unwrap();
    let directory = PinnedEntry::open(root.path(), Path::new("selected")).unwrap();
    std::fs::rename(&selected, root.path().join("old")).unwrap();
    std::fs::create_dir(&selected).unwrap();
    std::fs::write(selected.join("marker"), b"replacement").unwrap();
    assert_eq!(
        tokio::fs::read(directory.path().join("marker"))
            .await
            .unwrap(),
        b"original"
    );
    assert_eq!(
        std::fs::read(selected.join("marker")).unwrap(),
        b"replacement"
    );
}

#[test]
fn volume_paths_reject_traversal_and_normalize_container_roots() {
    assert_eq!(
        confined_relative(Path::new("/data/photos")).unwrap(),
        Path::new("data/photos")
    );
    assert_eq!(confined_relative(Path::new("/")).unwrap(), Path::new(""));
    for path in [
        "..",
        "../elsewhere",
        "/data/../elsewhere",
        "data/../../elsewhere",
    ] {
        assert!(confined_relative(Path::new(path)).is_err());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn pinned_paths_reject_symlink_and_absolute_escapes() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("inside")).unwrap();
    symlink(outside.path(), root.path().join("escape")).unwrap();
    symlink("inside", root.path().join("safe")).unwrap();
    assert!(open_beneath(root.path(), Path::new("inside")).is_ok());
    assert!(open_beneath(root.path(), Path::new("safe")).is_ok());
    for path in ["escape", "../", "/etc", "missing"] {
        assert!(matches!(
            open_beneath(root.path(), Path::new(path)).unwrap_err().kind,
            ErrorKind::InvalidRequest
        ));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn mount_identity_distinguishes_mounts_not_directories() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("child")).unwrap();
    let parent = open_beneath(root.path(), Path::new("")).unwrap();
    let child = open_beneath(root.path(), Path::new("child")).unwrap();
    let procfs = open_beneath(Path::new("/proc"), Path::new("")).unwrap();
    assert!(same_mount(parent.as_fd(), child.as_fd()).unwrap());
    assert!(!same_mount(parent.as_fd(), procfs.as_fd()).unwrap());
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires root and STARTOS_TEST_USERNS_HELPER"]
async fn package_idmaps_remap_container_ids_and_leave_host_views_unmapped() {
    use std::os::unix::fs::MetadataExt;

    use crate::disk::mount::filesystem::ReadWrite;
    use crate::disk::mount::filesystem::bind::Bind;
    use crate::disk::mount::filesystem::idmapped::IdMap;
    use crate::lxc::BASE_IDMAP;

    let fixture = tempfile::tempdir().unwrap();
    for (name, id) in [("by0", 0), ("by33", 33), ("by1000", 1000)] {
        std::fs::write(fixture.path().join(name), b"x").unwrap();
        std::os::unix::fs::chown(fixture.path().join(name), Some(id), Some(id)).unwrap();
    }
    let source = TmpMountGuard::mount(&Bind::new(fixture.path()), ReadWrite)
        .await
        .unwrap();
    const WWW_DATA: &[IdMap] = &[IdMap {
        from_id: 1000,
        to_id: 33,
        range: 1,
    }];
    let owners = |prepared: PreparedSource, idmap: &'static [IdMap]| async move {
        let target = tempfile::tempdir().unwrap();
        let destination = open_beneath(target.path(), Path::new("")).unwrap();
        let attachment = prepared.prepare_attachment(idmap).await.unwrap();
        let attached = attachment
            .detached
            .attach_to_fd(destination.as_fd())
            .unwrap();
        let owners = ["by0", "by33", "by1000"].map(|name| {
            let metadata = std::fs::metadata(target.path().join(name)).unwrap();
            (metadata.uid(), metadata.gid())
        });
        unmount_fd(attached.as_fd()).unwrap();
        owners
    };
    let prepared = || async { PreparedSource::open(source.clone(), None).await.unwrap() };
    let base = BASE_IDMAP.to_id;
    assert_eq!(
        owners(prepared().await.storing_container_ids(), &[]).await,
        [
            (base, base),
            (base + 33, base + 33),
            (base + 1000, base + 1000)
        ]
    );
    assert_eq!(
        owners(prepared().await.storing_container_ids(), WWW_DATA).await,
        [(base, base), (65534, 65534), (base + 33, base + 33)]
    );
    assert_eq!(
        owners(prepared().await, WWW_DATA).await,
        [(0, 0), (33, 33), (1000, 1000)]
    );
    assert!(
        prepared()
            .await
            .storing_container_ids()
            .prepare_attachment(&[IdMap {
                from_id: 0,
                to_id: u32::MAX,
                range: 1,
            }])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn backup_restore_scope_blocks_staging_until_explicitly_reenabled() {
    let mut mounts = SharedVolumeMounts::default();
    assert!(mounts.check_allowed().is_ok());
    mounts.block();
    assert!(mounts.check_allowed().is_err());
    mounts.allow();
    assert!(mounts.check_allowed().is_ok());
    mounts.clear().await.unwrap();
    assert!(mounts.check_allowed().is_err());
}

/// Places a layer with a host directory standing in for the service root.
#[cfg(target_os = "linux")]
pub(crate) async fn place_in_host_root(
    mounts: &mut SharedVolumeMounts,
    service_root: &Path,
    location: &str,
    kind: Option<bool>,
    layer: Option<Layer>,
) -> Result<Placed, Unplaced> {
    mounts
        .place(
            None,
            Path::new(location),
            service_root,
            Path::new(""),
            kind,
            Arc::new(MountNamespace::for_process(std::process::id()).unwrap()),
            layer,
            None,
        )
        .await
}

/// Mounts a shared source at a location below a host directory standing in for a service root.
#[cfg(target_os = "linux")]
pub(crate) async fn mount_in_host_root(
    mounts: &mut SharedVolumeMounts,
    service_root: &Path,
    location: &str,
    source: &TmpMountGuard,
) {
    place_in_host_root(
        mounts,
        service_root,
        location,
        Some(true),
        Some(shared_layer(source).await),
    )
    .await
    .unwrap();
}

/// A writable whole-source placement of a mounted shared source.
#[cfg(target_os = "linux")]
pub(crate) async fn shared_data(source: &TmpMountGuard) -> SharedData {
    SharedData {
        id: SharedVolumeId::new(),
        attachment: PreparedSource::open(source.clone(), None)
            .await
            .unwrap()
            .prepare_attachment(&[])
            .await
            .unwrap(),
        readonly: false,
    }
}

#[cfg(target_os = "linux")]
pub(crate) async fn shared_layer(source: &TmpMountGuard) -> Layer {
    Layer::Shared(shared_data(source).await)
}

/// A detached-mount handle every mount operation rejects.
pub(crate) fn unattachable() -> DetachedMount {
    DetachedMount::from_fd(nix::unistd::pipe().unwrap().0)
}

/// Writable package data cloned from a directory.
#[cfg(target_os = "linux")]
pub(crate) fn package_layer(path: &Path) -> Layer {
    let source = open_beneath(path, Path::new("")).unwrap();
    let detached = DetachedMount::from_fd(open_tree_clone_fd(source.as_fd(), true).unwrap());
    detached.configure_bind(false).unwrap();
    Layer::PackageData {
        detached,
        readonly: false,
    }
}

fn mounts_here(path: &Path) -> usize {
    mounts_in(std::process::id(), path)
}

/// Whether a slot has visible data, and how many layers it hides beneath it.
fn tracked(mounts: &SharedVolumeMounts, location: &str) -> (bool, usize) {
    let slot = &mounts.slots[Path::new(location)];
    (slot.data.is_some(), usize::from(slot.hidden.is_some()))
}

/// An attachment watching a host file, as a file mount's would.
#[cfg(target_os = "linux")]
async fn watched_attachment(
    mountpoints: &crate::service::effects::Mountpoints,
    location: &str,
    file: &Path,
) -> Guid {
    use futures::FutureExt;
    let placed =
        PlacedFile::opened(file.to_owned(), std::fs::File::open(file).unwrap().as_fd()).unwrap();
    mountpoints
        .lock((None, PathBuf::from(location)))
        .await
        .replace(
            Some(placed),
            Box::new(|_| async { Ok(Ok(Placed::default())) }.boxed()),
        )
        .await
        .unwrap()
        .mounted_attachment()
}

/// Settles a placement outcome on the attachment as the mount effect does.
#[cfg(target_os = "linux")]
async fn settle(
    mountpoints: &crate::service::effects::Mountpoints,
    location: &str,
    placed: Result<Placed, Unplaced>,
) -> Result<Guid, Error> {
    use futures::FutureExt;
    mountpoints
        .lock((None, PathBuf::from(location)))
        .await
        .settle(
            placed.map(Ok),
            Box::new(|_| async { Ok(Ok(Placed::default())) }.boxed()),
        )
        .await
        .map(|mounted| mounted.mounted_attachment())
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires root + mount privileges"]
async fn a_replacement_that_fails_to_prepare_or_attach_leaves_the_previous_mount() {
    let (_shared_fixture, shared) = bind_source("shared").await;
    let package = tempfile::tempdir().unwrap();
    std::fs::write(package.path().join("sentinel"), "package").unwrap();
    let rootfs = tempfile::tempdir().unwrap();
    let rootfs = std::fs::canonicalize(rootfs.path()).unwrap();
    let mut mounts = SharedVolumeMounts::new(&rootfs).await.unwrap();
    let read = |location: &str| std::fs::read_to_string(rootfs.join(location).join("sentinel"));

    mount_in_host_root(&mut mounts, &rootfs, "shared", &shared).await;
    let unstageable = Layer::PackageData {
        detached: unattachable(),
        readonly: false,
    };
    assert!(
        place_in_host_root(
            &mut mounts,
            &rootfs,
            "shared",
            Some(true),
            Some(unstageable)
        )
        .await
        .is_err()
    );
    FAIL_LAYER_ATTACH.set(true);
    let attached = place_in_host_root(
        &mut mounts,
        &rootfs,
        "shared",
        Some(true),
        Some(package_layer(package.path())),
    )
    .await;
    FAIL_LAYER_ATTACH.set(false);
    assert!(attached.is_err());
    assert_eq!(read("shared").unwrap(), "shared");
    assert_eq!(mounts_here(&rootfs.join("shared")), 2);
    assert_eq!(tracked(&mounts, "shared"), (true, 0));
    assert!(
        mounts.slots[Path::new("shared")]
            .data
            .as_ref()
            .unwrap()
            .shared
            .is_some()
    );

    place_in_host_root(
        &mut mounts,
        &rootfs,
        "package",
        Some(true),
        Some(package_layer(package.path())),
    )
    .await
    .unwrap();
    let unstageable = Layer::Shared(SharedData {
        id: SharedVolumeId::new(),
        attachment: PreparedAttachment {
            detached: unattachable(),
            source: PreparedSource::open(shared.clone(), None).await.unwrap(),
        },
        readonly: false,
    });
    assert!(
        place_in_host_root(
            &mut mounts,
            &rootfs,
            "package",
            Some(true),
            Some(unstageable)
        )
        .await
        .is_err()
    );
    FAIL_LAYER_ATTACH.set(true);
    let attached = place_in_host_root(
        &mut mounts,
        &rootfs,
        "package",
        Some(true),
        Some(shared_layer(&shared).await),
    )
    .await;
    FAIL_LAYER_ATTACH.set(false);
    assert!(attached.is_err());
    assert_eq!(read("package").unwrap(), "package");
    assert_eq!(mounts_here(&rootfs.join("package")), 2);
    assert_eq!(tracked(&mounts, "package"), (true, 0));

    mounts.clear().await.unwrap();
    assert_eq!(mounts_here(&rootfs.join("shared")), 0);
    assert_eq!(mounts_here(&rootfs.join("package")), 0);
    drop(mounts);
    shared.unmount().await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires root + mount privileges"]
async fn a_replacement_that_cannot_detach_its_predecessor_is_not_committed() {
    let (_fixture, shared) = bind_source("shared").await;
    let package = tempfile::tempdir().unwrap();
    std::fs::write(package.path().join("sentinel"), "package").unwrap();
    std::fs::write(package.path().join("config"), "config").unwrap();
    let rootfs = tempfile::tempdir().unwrap();
    let rootfs = std::fs::canonicalize(rootfs.path()).unwrap();
    let mut mounts = SharedVolumeMounts::new(&rootfs).await.unwrap();
    let mountpoints = crate::service::effects::Mountpoints::new(Default::default());
    let key = (None, PathBuf::from("data"));
    let target = rootfs.join("data");
    let read = || std::fs::read_to_string(target.join("sentinel"));

    place_in_host_root(
        &mut mounts,
        &rootfs,
        "data",
        Some(true),
        Some(package_layer(package.path())),
    )
    .await
    .unwrap();
    let visible = watched_attachment(&mountpoints, "data", &package.path().join("config")).await;

    let data = shared_data(&shared).await;
    let id = data.id.clone();
    FAIL_LAYER_DETACH.set(true);
    let placed = place_in_host_root(
        &mut mounts,
        &rootfs,
        "data",
        Some(true),
        Some(Layer::Shared(data)),
    )
    .await;
    FAIL_LAYER_DETACH.set(false);
    assert!(matches!(placed, Err(Unplaced { removed: false, .. })));
    assert!(settle(&mountpoints, "data", placed).await.is_err());
    assert!(mountpoints.refresh(&key, &visible).await.unwrap());
    assert_eq!(read().unwrap(), "package");
    assert_eq!(tracked(&mounts, "data"), (true, 1));
    assert_eq!(mounts_here(&target), 3);
    let slot = &mounts.slots[&key.1];
    assert!(slot.data.as_ref().unwrap().shared.is_none());
    assert_eq!(
        slot.hidden.as_ref().unwrap().shared.as_ref().unwrap().id,
        id
    );

    assert!(
        place_in_host_root(
            &mut mounts,
            &rootfs,
            "data",
            Some(true),
            Some(package_layer(package.path())),
        )
        .await
        .is_err()
    );
    assert!(
        place_in_host_root(&mut mounts, &rootfs, "data", Some(true), None)
            .await
            .is_err()
    );
    assert!(mounts.reconcile_grant(&id, None).await.is_err());
    let hidden = mounts.slots[&key.1].hidden.as_ref().unwrap();
    let grant = hidden.shared.as_ref().unwrap();
    assert_eq!(grant.id, id);
    assert!(grant.staged.is_none());
    assert_eq!(read().unwrap(), "package");
    assert_eq!(tracked(&mounts, "data"), (true, 1));
    assert_eq!(mounts_here(&target), 3);
    assert!(mountpoints.refresh(&key, &visible).await.unwrap());

    mounts.clear().await.unwrap();
    assert_eq!(read().unwrap(), "package");
    assert_eq!(tracked(&mounts, "data"), (true, 1));
    assert_eq!(mounts_here(&target), 3);
    mounts.teardown().await.unwrap();
    assert!(mounts.slots.is_empty());
    assert_eq!(mounts_here(&target), 0);
    drop(mounts);
    shared.unmount().await.unwrap();
}

/// Covers package data with a replacement that stays hidden beneath it.
#[cfg(target_os = "linux")]
async fn cover(
    mounts: &mut SharedVolumeMounts,
    guid: Option<&Guid>,
    service_root: &Path,
    container_root: &Path,
    visible: &Path,
    rejected: &Path,
) {
    for (source, hidden) in [(visible, false), (rejected, true)] {
        FAIL_LAYER_DETACH.set(hidden);
        let placed = mounts
            .place(
                guid,
                Path::new("data"),
                service_root,
                container_root,
                Some(true),
                Arc::new(MountNamespace::for_process(std::process::id()).unwrap()),
                Some(package_layer(source)),
                None,
            )
            .await;
        FAIL_LAYER_DETACH.set(false);
        if hidden {
            assert!(matches!(placed, Err(Unplaced { removed: false, .. })));
        } else {
            placed.unwrap();
        }
    }
}

/// Two package-data directories whose sentinels read `visible` and `rejected`.
fn covering_sources() -> (tempfile::TempDir, tempfile::TempDir) {
    let visible = tempfile::tempdir().unwrap();
    std::fs::write(visible.path().join("sentinel"), "visible").unwrap();
    let rejected = tempfile::tempdir().unwrap();
    std::fs::write(rejected.path().join("sentinel"), "rejected").unwrap();
    (visible, rejected)
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires root + mount privileges"]
async fn live_clearing_and_dropping_leave_a_covered_slot_attached() {
    let (visible, rejected) = covering_sources();
    let rootfs = tempfile::tempdir().unwrap();
    let rootfs = std::fs::canonicalize(rootfs.path()).unwrap();
    let mut mounts = SharedVolumeMounts::new(&rootfs).await.unwrap();
    let target = rootfs.join("data");
    let read = || std::fs::read_to_string(target.join("sentinel")).unwrap();
    cover(
        &mut mounts,
        None,
        &rootfs,
        Path::new(""),
        visible.path(),
        rejected.path(),
    )
    .await;

    mounts.clear().await.unwrap();
    assert_eq!(read(), "visible");
    assert_eq!(tracked(&mounts, "data"), (true, 1));
    drop(mounts);
    assert_eq!(read(), "visible");
    assert_eq!(mounts_here(&target), 3);
    for _ in 0..3 {
        assert!(run(std::process::Command::new("umount")
            .arg("--lazy")
            .arg(&target)));
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires root + mount privileges"]
async fn a_covered_subcontainer_slot_waits_for_its_root_to_detach() {
    let (visible, rejected) = covering_sources();
    let rootfs = tempfile::tempdir().unwrap();
    let rootfs = std::fs::canonicalize(rootfs.path()).unwrap();
    let mut mounts = SharedVolumeMounts::new(&rootfs).await.unwrap();
    let subroot = rootfs.join("subcontainer");
    std::fs::create_dir(&subroot).unwrap();
    assert!(run(std::process::Command::new("mount")
        .arg("--bind")
        .arg(&subroot)
        .arg(&subroot)));
    assert!(run(std::process::Command::new("mount")
        .arg("--make-private")
        .arg(&subroot)));
    let guid = Guid::new();
    let target = subroot.join("data");
    cover(
        &mut mounts,
        Some(&guid),
        &rootfs,
        Path::new("subcontainer"),
        visible.path(),
        rejected.path(),
    )
    .await;

    assert!(mounts.remove_subcontainer(&guid).await.is_err());
    let pid = std::process::id();
    assert!(mounts.release_subcontainer(&guid, pid).await.is_err());
    assert_eq!(
        std::fs::read_to_string(target.join("sentinel")).unwrap(),
        "visible"
    );
    assert_eq!(mounts_here(&target), 3);
    assert!(mounts.slots.contains_key(Path::new("subcontainer/data")));

    assert!(run(std::process::Command::new("umount")
        .arg("--lazy")
        .arg(&subroot)));
    assert_eq!(mounts_here(&target), 0);
    mounts.release_subcontainer(&guid, pid).await.unwrap();
    assert!(mounts.slots.is_empty());
    mounts.teardown().await.unwrap();
}

/// The lease of package data placed at a location below a host directory standing in for a service root.
#[cfg(target_os = "linux")]
async fn place_package(
    mounts: &mut SharedVolumeMounts,
    service_root: &Path,
    location: &str,
    source: &Path,
) -> LayerLease {
    place_in_host_root(
        mounts,
        service_root,
        location,
        Some(true),
        Some(package_layer(source)),
    )
    .await
    .unwrap()
    .lease
    .unwrap()
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires root + mount privileges"]
async fn changing_a_directory_mount_ends_the_leases_of_mounts_inside_it() {
    let outer = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(outer.path().join("subcontainer/nested")).unwrap();
    let inner = tempfile::tempdir().unwrap();
    std::fs::write(inner.path().join("sentinel"), "inner").unwrap();
    let rootfs = tempfile::tempdir().unwrap();
    let rootfs = std::fs::canonicalize(rootfs.path()).unwrap();
    let mut mounts = SharedVolumeMounts::new(&rootfs).await.unwrap();
    let parent = place_package(&mut mounts, &rootfs, "data", outer.path()).await;
    let nested = mounts
        .place(
            Some(&Guid::new()),
            Path::new("nested"),
            &rootfs,
            Path::new("data/subcontainer"),
            Some(true),
            Arc::new(MountNamespace::for_process(std::process::id()).unwrap()),
            Some(package_layer(inner.path())),
            None,
        )
        .await
        .unwrap()
        .lease
        .unwrap();
    let sibling = place_package(&mut mounts, &rootfs, "database", inner.path()).await;
    assert!(mounts.holds(&nested));
    assert_eq!(
        std::fs::read_to_string(rootfs.join("data/subcontainer/nested/sentinel")).unwrap(),
        "inner"
    );

    let replaced = place_package(&mut mounts, &rootfs, "data", outer.path()).await;
    assert!(!mounts.holds(&parent));
    assert!(mounts.holds(&replaced));
    assert!(!mounts.holds(&nested));
    assert!(mounts.holds(&sibling));
    assert!(std::fs::read_to_string(rootfs.join("data/subcontainer/nested/sentinel")).is_err());

    let nested = place_package(
        &mut mounts,
        &rootfs,
        "data/subcontainer/nested",
        inner.path(),
    )
    .await;
    place_in_host_root(&mut mounts, &rootfs, "data", Some(true), None)
        .await
        .unwrap();
    assert!(!mounts.holds(&replaced));
    assert!(!mounts.holds(&nested));
    assert!(mounts.holds(&sibling));
    mounts.teardown().await.unwrap();
}

/// Re-places a shared source at `data` as a refresh does, replacing the leased layer.
#[cfg(target_os = "linux")]
async fn refresh_in_host_root(
    mounts: &mut SharedVolumeMounts,
    service_root: &Path,
    source: &TmpMountGuard,
    lease: &LayerLease,
) -> Result<Placed, Unplaced> {
    mounts
        .place(
            None,
            Path::new("data"),
            service_root,
            Path::new(""),
            Some(true),
            Arc::new(MountNamespace::for_process(std::process::id()).unwrap()),
            Some(shared_layer(source).await),
            Some(lease),
        )
        .await
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires root + mount privileges"]
async fn a_refresh_cannot_replace_a_revoked_layer_after_a_regrant() {
    let (_fixture, shared) = bind_source("shared").await;
    let rootfs = tempfile::tempdir().unwrap();
    let rootfs = std::fs::canonicalize(rootfs.path()).unwrap();
    let mut mounts = SharedVolumeMounts::new(&rootfs).await.unwrap();
    let target = rootfs.join("data");
    let data = shared_data(&shared).await;
    let id = data.id.clone();
    let revoked = place_in_host_root(
        &mut mounts,
        &rootfs,
        "data",
        Some(true),
        Some(Layer::Shared(data)),
    )
    .await
    .unwrap()
    .lease
    .unwrap();
    mounts.reconcile_grant(&id, None).await.unwrap();
    assert!(!mounts.holds(&revoked));

    let refreshed = refresh_in_host_root(&mut mounts, &rootfs, &shared, &revoked).await;
    assert!(matches!(refreshed, Err(Unplaced { removed: true, .. })));
    assert_eq!(mounts_here(&target), 1);

    let regranted = place_in_host_root(
        &mut mounts,
        &rootfs,
        "data",
        Some(true),
        Some(shared_layer(&shared).await),
    )
    .await
    .unwrap()
    .lease
    .unwrap();
    let refreshed = refresh_in_host_root(&mut mounts, &rootfs, &shared, &revoked).await;
    assert!(matches!(refreshed, Err(Unplaced { removed: true, .. })));
    assert!(mounts.holds(&regranted));
    refresh_in_host_root(&mut mounts, &rootfs, &shared, &regranted)
        .await
        .unwrap();
    assert!(!mounts.holds(&regranted));
    assert_eq!(
        std::fs::read_to_string(target.join("sentinel")).unwrap(),
        "shared"
    );
    assert_eq!(mounts_here(&target), 2);
    mounts.teardown().await.unwrap();
    drop(mounts);
    shared.unmount().await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_replacement_needs_the_lease_its_slot_holds() {
    let rootfs = tempfile::tempdir().unwrap();
    let placed = SharedVolumeMounts::default()
        .place(
            None,
            Path::new("data"),
            rootfs.path(),
            Path::new(""),
            Some(true),
            Arc::new(MountNamespace::for_process(std::process::id()).unwrap()),
            None,
            Some(&LayerLease::default()),
        )
        .await;
    assert!(matches!(placed, Err(Unplaced { removed: true, .. })));
    assert!(!rootfs.path().join("data").exists());
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires root + mount privileges"]
async fn revocation_ends_the_attachment_and_reports_stage_detach_failure() {
    use futures::FutureExt;

    let (_fixture, shared) = bind_source("shared").await;
    let rootfs = tempfile::tempdir().unwrap();
    let rootfs = std::fs::canonicalize(rootfs.path()).unwrap();
    let mut mounts = SharedVolumeMounts::new(&rootfs).await.unwrap();
    let mountpoints = crate::service::effects::Mountpoints::new(Default::default());
    let key = (None, PathBuf::from("config"));
    let id = SharedVolumeId::new();
    let attachment = PreparedSource::open(shared.clone(), None)
        .await
        .unwrap()
        .into_subpath(Some("sentinel".into()))
        .await
        .unwrap()
        .prepare_attachment(&[])
        .await
        .unwrap();
    let placed = place_in_host_root(
        &mut mounts,
        &rootfs,
        "config",
        Some(false),
        Some(Layer::Shared(SharedData {
            id: id.clone(),
            attachment,
            readonly: true,
        })),
    )
    .await
    .unwrap();
    assert!(placed.file.is_some());
    let attachment = mountpoints
        .lock(key.clone())
        .await
        .replace(
            placed,
            Box::new(|_| async { Ok(Ok(Placed::default())) }.boxed()),
        )
        .await
        .unwrap()
        .mounted_attachment();
    assert!(mountpoints.refresh(&key, &attachment).await.unwrap());
    let stage = mounts.slots[&key.1]
        .data
        .as_ref()
        .unwrap()
        .shared
        .as_ref()
        .unwrap()
        .staged
        .as_ref()
        .unwrap()
        .stage
        .host_path
        .clone();

    FAIL_STAGE_RETIREMENT.set(true);
    let revoked = mounts.reconcile_grant(&id, None).await;
    FAIL_STAGE_RETIREMENT.set(false);
    assert!(revoked.is_err());
    assert!(!mountpoints.refresh(&key, &attachment).await.unwrap());
    assert!(stage.exists());

    mounts.reconcile_grant(&id, None).await.unwrap();
    assert!(!stage.exists());
    mounts.clear().await.unwrap();
    drop(mounts);
    shared.unmount().await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires root + mount privileges"]
async fn a_stale_slot_keeps_its_identity_until_it_is_removed() {
    let package = tempfile::tempdir().unwrap();
    std::fs::write(package.path().join("sentinel"), "package").unwrap();
    std::fs::write(package.path().join("config"), "config").unwrap();
    let rootfs = tempfile::tempdir().unwrap();
    let rootfs = std::fs::canonicalize(rootfs.path()).unwrap();
    let mut mounts = SharedVolumeMounts::new(&rootfs).await.unwrap();
    let mountpoints = crate::service::effects::Mountpoints::new(Default::default());
    let key = (None, PathBuf::from("parent/data"));
    let moved = rootfs.join("moved/data");

    let lease = place_in_host_root(
        &mut mounts,
        &rootfs,
        "parent/data",
        Some(true),
        Some(package_layer(package.path())),
    )
    .await
    .unwrap()
    .lease
    .unwrap();
    let visible =
        watched_attachment(&mountpoints, "parent/data", &package.path().join("config")).await;
    std::fs::rename(rootfs.join("parent"), rootfs.join("moved")).unwrap();
    std::fs::create_dir_all(rootfs.join("parent/data")).unwrap();

    let refresh = mounts
        .place(
            None,
            Path::new("parent/data"),
            &rootfs,
            Path::new(""),
            Some(true),
            Arc::new(MountNamespace::for_process(std::process::id()).unwrap()),
            Some(package_layer(package.path())),
            Some(&lease),
        )
        .await;
    assert!(matches!(refresh, Err(Unplaced { removed: true, .. })));
    assert_eq!(mounts_here(&rootfs.join("parent/data")), 0);
    assert_eq!(mounts_here(&moved), 2);

    FAIL_LAYER_DETACH.set(true);
    let placed = place_in_host_root(
        &mut mounts,
        &rootfs,
        "parent/data",
        Some(true),
        Some(package_layer(package.path())),
    )
    .await;
    FAIL_LAYER_DETACH.set(false);
    assert!(matches!(placed, Err(Unplaced { removed: false, .. })));
    assert!(settle(&mountpoints, "parent/data", placed).await.is_err());
    assert!(mountpoints.refresh(&key, &visible).await.unwrap());
    assert_eq!(mounts_here(&moved), 2);
    assert!(mounts.slots.contains_key(&key.1));

    FAIL_PLACEHOLDER_DETACH.set(true);
    let placed = place_in_host_root(
        &mut mounts,
        &rootfs,
        "parent/data",
        Some(true),
        Some(package_layer(package.path())),
    )
    .await;
    FAIL_PLACEHOLDER_DETACH.set(false);
    assert!(matches!(placed, Err(Unplaced { removed: true, .. })));
    assert!(settle(&mountpoints, "parent/data", placed).await.is_err());
    assert!(!mountpoints.refresh(&key, &visible).await.unwrap());
    assert_eq!(mounts_here(&moved), 1);
    assert!(mounts.slots.contains_key(&key.1));

    FAIL_LAYER_ATTACH.set(true);
    let placed = place_in_host_root(
        &mut mounts,
        &rootfs,
        "parent/data",
        Some(true),
        Some(package_layer(package.path())),
    )
    .await;
    FAIL_LAYER_ATTACH.set(false);
    assert!(matches!(placed, Err(Unplaced { removed: true, .. })));
    assert!(settle(&mountpoints, "parent/data", placed).await.is_err());
    assert!(!mountpoints.refresh(&key, &visible).await.unwrap());
    assert_eq!(mounts_here(&moved), 0);
    assert_eq!(mounts_here(&rootfs.join("parent/data")), 0);
    assert!(mounts.slots.is_empty());
    mounts.clear().await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires root + mount privileges"]
async fn failed_revocation_and_subcontainer_cleanup_keep_the_layer_for_retry() {
    let (_fixture, shared) = bind_source("shared").await;
    let rootfs = tempfile::tempdir().unwrap();
    let rootfs = std::fs::canonicalize(rootfs.path()).unwrap();
    let mut mounts = SharedVolumeMounts::new(&rootfs).await.unwrap();
    let target = rootfs.join("data");
    let guid = Guid::new();
    let key = Path::new("data");
    let data = shared_data(&shared).await;
    let id = data.id.clone();
    mounts
        .place(
            Some(&guid),
            Path::new("data"),
            &rootfs,
            Path::new(""),
            Some(true),
            Arc::new(MountNamespace::for_process(std::process::id()).unwrap()),
            Some(Layer::Shared(data)),
            None,
        )
        .await
        .unwrap();
    FAIL_LAYER_DETACH.set(true);
    let revoked = mounts.reconcile_grant(&id, None).await;
    let removed = mounts.remove_subcontainer(&guid).await;
    FAIL_LAYER_DETACH.set(false);
    assert!(revoked.is_err());
    assert!(removed.is_err());
    assert!(mounts.slots[key].data.is_some());
    assert_eq!(mounts_here(&target), 2);
    mounts.reconcile_grant(&id, None).await.unwrap();
    assert!(mounts.slots[key].data.is_none());
    assert_eq!(mounts_here(&target), 1);
    mounts.remove_subcontainer(&guid).await.unwrap();
    mounts.remove_subcontainer(&guid).await.unwrap();
    assert!(mounts.slots.is_empty());
    assert_eq!(mounts_here(&target), 0);
    mounts.clear().await.unwrap();
    drop(mounts);
    shared.unmount().await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires root + mount privileges"]
async fn switching_source_kinds_keeps_one_data_layer_over_the_placeholder() {
    let (_fixture, shared) = bind_source("shared").await;
    let package = tempfile::tempdir().unwrap();
    std::fs::write(package.path().join("sentinel"), "package").unwrap();
    let rootfs = tempfile::tempdir().unwrap();
    let rootfs = std::fs::canonicalize(rootfs.path()).unwrap();
    let mut mounts = SharedVolumeMounts::new(&rootfs).await.unwrap();
    let target = rootfs.join("data");
    for round in 0..4 {
        let (layer, contents) = if round % 2 == 0 {
            (package_layer(package.path()), "package")
        } else {
            (shared_layer(&shared).await, "shared")
        };
        place_in_host_root(&mut mounts, &rootfs, "data", Some(true), Some(layer))
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(target.join("sentinel")).unwrap(),
            contents
        );
        assert_eq!(mounts_here(&target), 2, "{round}");
        assert_eq!(tracked(&mounts, "data"), (true, 0));
    }
    mounts.clear().await.unwrap();
    assert_eq!(mounts_here(&target), 0);
    drop(mounts);
    shared.unmount().await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires root + mount privileges"]
async fn an_unavailable_slot_shows_data_once_its_source_is_available() {
    let (_first_fixture, first) = bind_source("first").await;
    let (_second_fixture, second) = bind_source("second").await;
    let rootfs = tempfile::tempdir().unwrap();
    let rootfs = std::fs::canonicalize(rootfs.path()).unwrap();
    let mut mounts = SharedVolumeMounts::new(&rootfs).await.unwrap();
    let target = rootfs.join("data");
    let read = || std::fs::read_to_string(target.join("sentinel"));
    place_in_host_root(&mut mounts, &rootfs, "data", Some(true), None)
        .await
        .unwrap();
    assert!(read().is_err());
    assert_eq!(mounts_here(&target), 1);
    for (source, contents) in [(&first, "first"), (&second, "second")] {
        mount_in_host_root(&mut mounts, &rootfs, "data", source).await;
        assert_eq!(read().unwrap(), contents);
        assert_eq!(mounts_here(&target), 2);
        assert_eq!(tracked(&mounts, "data"), (true, 0));
    }
    mounts.clear().await.unwrap();
    drop(mounts);
    first.unmount().await.unwrap();
    second.unmount().await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires root + mount privileges"]
async fn a_committed_switch_survives_failed_stage_cleanup() {
    let (_shared_fixture, shared) = bind_source("shared").await;
    let (_other_fixture, other) = bind_source("other").await;
    let package = tempfile::tempdir().unwrap();
    std::fs::write(package.path().join("sentinel"), "package").unwrap();
    let rootfs = tempfile::tempdir().unwrap();
    let rootfs = std::fs::canonicalize(rootfs.path()).unwrap();
    let mut mounts = SharedVolumeMounts::new(&rootfs).await.unwrap();
    let read = |location: &str| std::fs::read_to_string(rootfs.join(location).join("sentinel"));

    mount_in_host_root(&mut mounts, &rootfs, "data", &shared).await;
    FAIL_STAGE_RETIREMENT.set(true);
    let placed = place_in_host_root(
        &mut mounts,
        &rootfs,
        "data",
        Some(true),
        Some(shared_layer(&other).await),
    )
    .await;
    let package_placed = place_in_host_root(
        &mut mounts,
        &rootfs,
        "package",
        Some(true),
        Some(package_layer(package.path())),
    )
    .await;
    let replaced = place_in_host_root(
        &mut mounts,
        &rootfs,
        "data",
        Some(true),
        Some(package_layer(package.path())),
    )
    .await;
    FAIL_STAGE_RETIREMENT.set(false);
    placed.unwrap();
    package_placed.unwrap();
    replaced.unwrap();
    assert_eq!(read("package").unwrap(), "package");
    assert_eq!(read("data").unwrap(), "package");
    assert!(!mounts.unretired.is_empty());
    assert_eq!(mounts_here(&rootfs.join("data")), 2);
    assert_eq!(tracked(&mounts, "data"), (true, 0));

    mounts.clear().await.unwrap();
    drop(mounts);
    shared.unmount().await.ok();
    other.unmount().await.ok();
}

#[cfg(target_os = "linux")]
pub(crate) async fn bind_source(contents: &str) -> (tempfile::TempDir, TmpMountGuard) {
    use crate::disk::mount::filesystem::ReadWrite;
    use crate::disk::mount::filesystem::bind::Bind;

    tokio::fs::create_dir_all(crate::disk::mount::guard::TMP_MOUNTPOINT)
        .await
        .unwrap();
    let fixture = tempfile::tempdir().unwrap();
    std::fs::write(fixture.path().join("sentinel"), contents).unwrap();
    let guard = TmpMountGuard::mount(&Bind::new(fixture.path()), ReadWrite)
        .await
        .unwrap();
    (fixture, guard)
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires root + mount privileges"]
async fn writable_staging_preserves_readonly_submounts() {
    use nix::sys::statvfs::{FsFlags, statvfs};

    use crate::disk::mount::confined::ConfinedMount;
    use crate::disk::mount::filesystem::ReadOnly;

    let volume = tempfile::tempdir().unwrap();
    let backing = tempfile::tempdir().unwrap();
    let service = tempfile::tempdir().unwrap();
    let source = confined_fs::Dir::open(volume.path()).unwrap();
    let nested = ConfinedMount::attach(backing.path(), &source, Path::new("nested"), ReadOnly)
        .await
        .unwrap();
    let detached = DetachedMount::from_fd(open_tree_clone_fd(source.as_fd(), true).unwrap());
    let mounts = SharedVolumeMounts::new(service.path()).await.unwrap();
    let stage = mounts
        .root
        .as_ref()
        .unwrap()
        .stage(PACKAGE_DATA_STAGES, detached, true, false)
        .await
        .unwrap();
    let staged = service.path().join(&stage.path);
    let readonly = |path: &Path| statvfs(path).unwrap().flags().contains(FsFlags::ST_RDONLY);
    assert!(!readonly(&staged));
    assert!(readonly(&staged.join("nested")));
    assert!(stage.retire().await.is_ok());
    nested.unmount(true).await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires root and STARTOS_TEST_USERNS_HELPER"]
async fn replacing_a_staged_source_never_exposes_the_placeholder() {
    let (_first_fixture, first) = bind_source("first").await;
    let (_second_fixture, second) = bind_source("second").await;
    let rootfs = tempfile::tempdir().unwrap();
    let mut mounts = SharedVolumeMounts::new(rootfs.path()).await.unwrap();
    mount_in_host_root(&mut mounts, rootfs.path(), "data", &first).await;
    let sentinel = rootfs.path().join("data/sentinel");
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reader = std::thread::spawn({
        let stop = stop.clone();
        let sentinel = sentinel.clone();
        move || {
            let mut exposed = 0;
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                match std::fs::read_to_string(&sentinel).as_deref() {
                    Ok("first" | "second") => {}
                    _ => exposed += 1,
                }
            }
            exposed
        }
    });
    for round in 0..20 {
        let source = if round % 2 == 0 { &second } else { &first };
        mount_in_host_root(&mut mounts, rootfs.path(), "data", source).await;
    }
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(reader.join().unwrap(), 0);
    assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "first");
    mounts
        .place(
            None,
            Path::new("data"),
            rootfs.path(),
            Path::new(""),
            Some(true),
            Arc::new(MountNamespace::for_process(std::process::id()).unwrap()),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(std::fs::read_to_string(&sentinel).is_err());
    mounts.clear().await.unwrap();
    drop(mounts);
    first.unmount().await.unwrap();
    second.unmount().await.unwrap();
}

#[test]
fn only_a_known_kind_or_an_existing_target_fixes_the_target_kind() {
    assert_eq!(target_kind(None, None).unwrap(), None);
    for kind in [false, true] {
        assert_eq!(target_kind(None, Some(kind)).unwrap(), Some(kind));
        assert_eq!(target_kind(Some(kind), None).unwrap(), Some(kind));
        assert_eq!(target_kind(Some(kind), Some(kind)).unwrap(), Some(kind));
        assert!(matches!(
            target_kind(Some(kind), Some(!kind)).unwrap_err().kind,
            ErrorKind::InvalidRequest
        ));
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires root + mount privileges"]
async fn an_inferred_file_mounts_after_its_source_was_unavailable() {
    let (_fixture, source) = bind_source("online").await;
    let rootfs = tempfile::tempdir().unwrap();
    let guid = Guid::new();
    let container_root = PathBuf::from("media/startos/subcontainers").join(guid.as_ref());
    std::fs::create_dir_all(rootfs.path().join(&container_root)).unwrap();
    let mut mounts = SharedVolumeMounts::new(rootfs.path()).await.unwrap();
    let namespace = Arc::new(MountNamespace::for_process(std::process::id()).unwrap());
    let location = Path::new("etc/config");
    let target = rootfs.path().join(&container_root).join(location);
    mounts
        .place(
            Some(&guid),
            location,
            rootfs.path(),
            &container_root,
            None,
            namespace.clone(),
            None,
            None,
        )
        .await
        .unwrap();
    assert!(std::fs::symlink_metadata(&target).is_err());
    let attachment = PreparedSource::open(source.clone(), None)
        .await
        .unwrap()
        .into_subpath(Some("sentinel".into()))
        .await
        .unwrap()
        .prepare_attachment(&[])
        .await
        .unwrap();
    assert!(!attachment.is_directory().unwrap());
    let placed = mounts
        .place(
            Some(&guid),
            location,
            rootfs.path(),
            &container_root,
            Some(false),
            namespace,
            Some(Layer::Shared(SharedData {
                id: SharedVolumeId::new(),
                attachment,
                readonly: true,
            })),
            None,
        )
        .await
        .unwrap();
    assert!(placed.file.is_some());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "online");
    mounts.clear().await.unwrap();
    drop(mounts);
    source.unmount().await.unwrap();
}

fn mounts_in(pid: u32, path: &Path) -> usize {
    std::fs::read_to_string(format!("/proc/{pid}/mountinfo"))
        .unwrap()
        .lines()
        .filter(|line| line.split(' ').nth(4).map(Path::new) == Some(path))
        .count()
}

fn run(command: &mut std::process::Command) -> bool {
    command
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires root + mount privileges"]
async fn package_data_lands_in_the_service_view_under_a_namespace_local_mount() {
    let (_shared_fixture, shared) = bind_source("shared").await;
    let fixture = tempfile::tempdir().unwrap();
    let rootfs = std::fs::canonicalize(fixture.path())
        .unwrap()
        .join("rootfs");
    std::fs::create_dir_all(rootfs.join("data")).unwrap();
    let package = fixture.path().join("package");
    std::fs::create_dir(&package).unwrap();
    std::fs::write(package.join("sentinel"), "package").unwrap();
    assert!(run(std::process::Command::new("mount")
        .arg("--bind")
        .arg(&rootfs)
        .arg(&rootfs)));
    assert!(run(std::process::Command::new("mount")
        .arg("--make-shared")
        .arg(&rootfs)));
    let mut mounts = SharedVolumeMounts::new(&rootfs).await.unwrap();
    let ready = fixture.path().join("ready");
    let mut service = std::process::Command::new("unshare")
        .args([
            "--user",
            "--map-root-user",
            "--mount",
            "--propagation",
            "slave",
            "sh",
            "-ec",
        ])
        .arg("mount -t tmpfs tmpfs \"$0/data\"; touch \"$1\"; exec sleep 300")
        .arg(&rootfs)
        .arg(&ready)
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !ready.exists() {
        assert!(std::time::Instant::now() < deadline, "namespace not ready");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let pid = service.id();
    let service_root = PathBuf::from(format!("/proc/{pid}/root{}", rootfs.display()));
    let namespace = Arc::new(MountNamespace::for_process(pid).unwrap());
    let location = Path::new("data/other");
    let target = rootfs.join(location);
    let sentinel = service_root.join(location).join("sentinel");
    let readonly_package = || {
        let source = open_beneath(&package, Path::new("")).unwrap();
        let detached = DetachedMount::from_fd(open_tree_clone_fd(source.as_fd(), true).unwrap());
        detached.configure_bind(true).unwrap();
        Some(Layer::PackageData {
            detached,
            readonly: true,
        })
    };

    mounts
        .place(
            None,
            location,
            &service_root,
            Path::new(""),
            Some(true),
            namespace.clone(),
            Some(shared_layer(&shared).await),
            None,
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "shared");
    assert_eq!(mounts_in(pid, &target), 2);

    mounts
        .place(
            None,
            location,
            &service_root,
            Path::new(""),
            Some(true),
            namespace.clone(),
            readonly_package(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "package");
    assert_eq!(mounts_in(pid, &target), 2);
    assert!(!target.exists());
    assert_eq!(mounts_in(std::process::id(), &target), 0);
    let inside = |script: &str| {
        run(std::process::Command::new("nsenter")
            .arg(format!("--target={pid}"))
            .args([
                "--user",
                "--mount",
                "--preserve-credentials",
                "sh",
                "-c",
                script,
            ])
            .arg(&target))
    };
    assert!(inside("test -r \"$0/sentinel\""));
    assert!(!inside("touch \"$0/written\""));
    assert!(!inside("mount -o remount,bind,rw \"$0\""));
    assert!(!inside("touch \"$0/written\""));

    mounts
        .place(
            None,
            location,
            &service_root,
            Path::new(""),
            Some(true),
            namespace.clone(),
            readonly_package(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(mounts_in(pid, &target), 2);
    assert!(mounts.retire_slot(location).await.unwrap());
    assert_eq!(mounts_in(pid, &target), 0);
    assert!(std::fs::symlink_metadata(&sentinel).is_err());

    service.kill().unwrap();
    service.wait().unwrap();
    mounts.clear().await.unwrap();
    drop(mounts);
    shared.unmount().await.unwrap();
    assert!(run(std::process::Command::new("umount")
        .arg("--lazy")
        .arg(&rootfs)));
}

async fn grows(path: &Path, previous: u64) -> u64 {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if let Ok(metadata) = tokio::fs::metadata(path).await {
                if metadata.len() > previous {
                    return metadata.len();
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("container heartbeat did not advance")
}

async fn place_in_container(
    container: &crate::lxc::LxcContainer,
    mounts: &mut SharedVolumeMounts,
    guid: &Guid,
    location: &str,
    data: Option<SharedData>,
) {
    container.command(&["mkdir", "-p", location]).await.unwrap();
    let pid = container.pid().await.unwrap();
    mounts
        .place(
            Some(guid),
            Path::new(location),
            &PathBuf::from(format!("/proc/{pid}/root")),
            Path::new(""),
            Some(true),
            Arc::new(MountNamespace::for_process(pid).unwrap()),
            data.map(Layer::Shared),
            None,
        )
        .await
        .unwrap();
}

async fn mount_managed(
    container: &crate::lxc::LxcContainer,
    mounts: &Arc<tokio::sync::Mutex<SharedVolumeMounts>>,
    guid: &Guid,
    location: &str,
    id: &SharedVolumeId,
    source: &TmpMountGuard,
    readonly: bool,
) -> PathBuf {
    let data = SharedData {
        id: id.clone(),
        attachment: PreparedSource::open(source.clone(), None)
            .await
            .unwrap()
            .storing_container_ids()
            .prepare_attachment(&[])
            .await
            .unwrap(),
        readonly,
    };
    place_in_container(
        container,
        &mut *mounts.lock().await,
        guid,
        location,
        Some(data),
    )
    .await;
    PathBuf::from(location)
}

#[tokio::test]
#[ignore = "requires a StartOS VM, BTRFS_TEST_VOLUMES_DIR and STARTOS_TEST_CONTAINER_HELPER"]
async fn real_lxc_best_effort_revocation_preserves_aliases_and_locks_readonly_stages() {
    use crate::disk::mount::filesystem::ReadWrite;
    use crate::disk::mount::filesystem::bind::{Bind, FileType};
    use crate::disk::mount::guard::MountGuard;
    use crate::lxc::{LxcConfig, LxcManager};

    let fixture = crate::util::btrfs::tests::directory();
    std::fs::write(fixture.path().join("sentinel"), b"private data").unwrap();
    std::fs::set_permissions(
        fixture.path().join("sentinel"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let source = TmpMountGuard::mount(&Bind::new(fixture.path()), ReadWrite)
        .await
        .unwrap();
    let manager = Arc::new(LxcManager::new());
    let first = manager.create(None, LxcConfig::default()).await.unwrap();
    let second = manager.create(None, LxcConfig::default()).await.unwrap();
    let helper = std::env::var_os("STARTOS_TEST_CONTAINER_HELPER")
        .expect("STARTOS_TEST_CONTAINER_HELPER must name this build's start-container");
    let mut helper_mounts = Vec::new();
    for container in [&first, &second] {
        helper_mounts.push(
            MountGuard::mount(
                &Bind::new(Path::new(&helper)).with_type(FileType::File),
                container.rootfs_dir().join("usr/bin/start-container"),
                crate::disk::mount::filesystem::ReadOnly,
            )
            .await
            .unwrap(),
        );
    }
    let first_mounts = Arc::new(tokio::sync::Mutex::new(
        SharedVolumeMounts::new(first.rootfs_dir()).await.unwrap(),
    ));
    let second_mounts = Arc::new(tokio::sync::Mutex::new(
        SharedVolumeMounts::new(second.rootfs_dir()).await.unwrap(),
    ));
    let registry = crate::shared_volumes::access::SharedVolumeAccess::default();
    let first_package = "first".parse().unwrap();
    registry.register(&first_package, &first_mounts);
    registry.register(&"second".parse().unwrap(), &second_mounts);
    let id = SharedVolumeId::new();
    let first_guid = Guid::new();
    let second_guid = Guid::new();
    let first_path = mount_managed(
        &first,
        &first_mounts,
        &first_guid,
        "/alias",
        &id,
        &source,
        false,
    )
    .await;
    let second_path = mount_managed(
        &second,
        &second_mounts,
        &second_guid,
        "/alias",
        &id,
        &source,
        false,
    )
    .await;
    let worker = |path: &Path, name: &str| {
        format!(
            "mkdir /independent; start-container bind-mount --source '{}' --target /independent --recursive; unshare --mount --pid --cgroup --fork sh -c 'exec 3>>/independent/{name}; echo ready >&3; while :; do printf x >&3; sleep 0.02; done' >/dev/null 2>&1 </dev/null &",
            path.display(),
        )
    };
    first
        .command(&["sh", "-c", &worker(&first_path, "first")])
        .await
        .unwrap();
    second
        .command(&["sh", "-c", &worker(&second_path, "second")])
        .await
        .unwrap();
    first.command(&["sh", "-ec", &format!(
        "mkdir '{0}/nested'; mount -t tmpfs tmpfs '{0}/nested'; echo nested > '{0}/nested/marker'",
        first_path.display(),
    )]).await.unwrap();
    first
        .command(&["sh", "-ec", &format!(
            "test \"$(cat /alias/nested/marker)\" = nested; mkdir /readonly-tree; start-container bind-mount --source '{}' --target /readonly-tree --recursive --readonly; test \"$(cat /readonly-tree/nested/marker)\" = nested; if touch /readonly-tree/nested/forbidden 2>/dev/null; then exit 110; fi; mkdir '{0}/late-child'; mount -t tmpfs tmpfs '{0}/late-child'; echo late > '{0}/late-child/marker'; test \"$(cat /alias/late-child/marker)\" = late; test ! -e /readonly-tree/late-child/marker",
            first_path.display(),
        )])
        .await
        .unwrap();
    grows(&fixture.path().join("first"), 0).await;
    grows(&fixture.path().join("second"), 0).await;
    let before = std::fs::metadata(fixture.path().join("first"))
        .unwrap()
        .len();
    let read_stage = mount_managed(
        &first,
        &first_mounts,
        &first_guid,
        "/read",
        &id,
        &source,
        true,
    )
    .await;
    let unrelated = SharedVolumeId::new();
    let other_stage = mount_managed(
        &first,
        &first_mounts,
        &first_guid,
        "/other",
        &unrelated,
        &source,
        false,
    )
    .await;
    first.command(&["sh", "-ec", "unshare --mount --propagation slave sh -c 'touch /execution-ready; exec sleep 300' >/dev/null 2>&1 & echo $! > /execution-pid; timeout 5 sh -c 'until test -e /execution-ready; do sleep 0.01; done'"]).await.unwrap();
    registry
        .reconcile_grant(
            &first_package,
            &id,
            Some(&crate::shared_volumes::SharedVolumeGrant { readonly: true }),
        )
        .await
        .unwrap();
    first
        .command(&[
            "sh",
            "-ec",
            &format!(
                "test ! -e '{}/sentinel'; test ! -e /alias/sentinel; test -r /read/sentinel; test -r /other/sentinel; if mount -o remount,bind,rw /read 2>/dev/null; then exit 109; fi; if touch /alias/forbidden 2>/dev/null; then exit 108; fi; test -r '{}/sentinel'; test -r '{}/sentinel'",
                first_path.display(),
                read_stage.display(),
                other_stage.display(),
            ),
        ])
        .await.unwrap();
    first.command(&["sh", "-ec", "nsenter --mount=/proc/$(cat /execution-pid)/ns/mnt -- sh -ec 'test ! -e /alias/sentinel; test -r /read/sentinel; test -r /other/sentinel'; kill $(cat /execution-pid)"]).await.unwrap();
    grows(&fixture.path().join("first"), before).await;
    registry
        .reconcile_grant(&first_package, &id, None)
        .await
        .unwrap();
    first
        .command(&[
            "sh",
            "-ec",
            &format!(
                "test ! -e '{}/sentinel'; test ! -e /read/sentinel; test -r /other/sentinel; test -r '{}/sentinel'",
                read_stage.display(),
                other_stage.display(),
            ),
        ])
        .await
        .unwrap();
    second
        .command(&[
            "sh",
            "-ec",
            &format!(
                "test -r /alias/sentinel; test -r '{}/sentinel'",
                second_path.display()
            ),
        ])
        .await
        .unwrap();
    registry.remove_volume(&id).await.unwrap();
    second
        .command(&[
            "sh",
            "-ec",
            &format!(
                "test ! -e /alias/sentinel; test ! -e '{}/sentinel'",
                second_path.display()
            ),
        ])
        .await
        .unwrap();
    let other = std::fs::metadata(fixture.path().join("second"))
        .unwrap()
        .len();
    grows(&fixture.path().join("second"), other).await;

    let readonly = mount_managed(
        &second,
        &second_mounts,
        &second_guid,
        "/readonly",
        &id,
        &source,
        true,
    )
    .await;
    let probe = format!(
        "set -e; mkdir /readonly-alias; start-container bind-mount --source '{}' --target /readonly-alias --recursive --readonly; test \"$(cat /readonly/sentinel)\" = 'private data'; if mount -o remount,bind,rw /readonly-alias 2>/dev/null; then exit 111; fi; if mount -o remount,bind,rw /readonly 2>/dev/null; then exit 101; fi; if touch /readonly/forbidden 2>/dev/null; then exit 103; fi",
        readonly.display(),
    );
    second.command(&["sh", "-c", &probe]).await.unwrap();
    mount_managed(
        &second,
        &second_mounts,
        &second_guid,
        "/optional",
        &id,
        &source,
        true,
    )
    .await;
    second
        .command(&["sh", "-ec", "test -r /optional/sentinel"])
        .await
        .unwrap();
    {
        let mut mounts = second_mounts.lock().await;
        place_in_container(&second, &mut mounts, &second_guid, "/optional", None).await;
    }
    second.command(&["sh", "-ec", "test ! -e /optional/sentinel; if touch /optional/forbidden 2>/dev/null; then exit 107; fi; if mount -o remount,bind,rw /optional 2>/dev/null; then exit 112; fi"]).await.unwrap();
    mount_managed(
        &second,
        &second_mounts,
        &second_guid,
        "/optional",
        &id,
        &source,
        true,
    )
    .await;
    second
        .command(&["sh", "-ec", "test -r /optional/sentinel"])
        .await
        .unwrap();
    mount_managed(
        &first,
        &first_mounts,
        &first_guid,
        "/moving/data",
        &id,
        &source,
        true,
    )
    .await;
    first
        .command(&["sh", "-ec", "mv /moving /moved; mkdir -p /moving/data"])
        .await
        .unwrap();
    mount_managed(
        &first,
        &first_mounts,
        &first_guid,
        "/moving/data",
        &id,
        &source,
        true,
    )
    .await;
    first.command(&["sh", "-ec", "test -r /moving/data/sentinel; test ! -e /moved/data/sentinel; if touch /moving/data/forbidden 2>/dev/null; then exit 113; fi"]).await.unwrap();
    assert!(first_mounts.lock().await.check_allowed().is_ok());
    first_mounts.lock().await.clear().await.unwrap();
    second_mounts.lock().await.clear().await.unwrap();
    drop(first_mounts);
    drop(second_mounts);
    for helper in helper_mounts {
        helper.unmount(false).await.unwrap();
    }
    first.exit().await.unwrap();
    second.exit().await.unwrap();
    source.unmount().await.unwrap();
}
