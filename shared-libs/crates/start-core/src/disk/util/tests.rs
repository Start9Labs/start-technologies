use super::*;

#[tokio::test]
async fn recovery_discovery_reads_partition_roots_not_nested_backup_folders() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let nested = root.join("nested");
    let metadata = BackupUnencryptedMetadata {
        hostname: ServerHostname::new("backup-fixture".into()).unwrap(),
        version: "0.4.2".parse().unwrap(),
        timestamp: Utc::now(),
        password_hash: Some("private-hash".into()),
        wrapped_key: Some("private-key".into()),
    };
    for (base, server) in [(root, "root-server"), (nested.as_path(), "nested-server")] {
        let path = BackupUnencryptedMetadata::path(base, server);
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(path, serde_json::to_vec(&metadata).unwrap())
            .await
            .unwrap();
    }
    let found = recovery_info(root).await.unwrap();
    assert_eq!(
        found.keys().map(String::as_str).collect::<Vec<_>>(),
        ["root-server"]
    );
    let public = serde_json::to_string(&found).unwrap();
    assert!(!public.contains("private-hash"));
    assert!(!public.contains("private-key"));
    tokio::fs::remove_dir_all(root.join(crate::disk::BACKUP_DIR_NAME))
        .await
        .unwrap();
    assert!(recovery_info(root).await.unwrap().is_empty());
}

#[tokio::test]
async fn recovery_discovery_reads_no_metadata_through_links() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("target");
    let outside = directory.path().join("outside");
    let metadata = BackupUnencryptedMetadata {
        hostname: ServerHostname::new("outside-fixture".into()).unwrap(),
        version: "0.4.2".parse().unwrap(),
        timestamp: Utc::now(),
        password_hash: None,
        wrapped_key: None,
    };
    let path = BackupUnencryptedMetadata::path(&outside, "server");
    tokio::fs::create_dir_all(path.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::write(&path, serde_json::to_vec(&metadata).unwrap())
        .await
        .unwrap();
    tokio::fs::create_dir_all(root.join(crate::disk::BACKUP_DIR_NAME))
        .await
        .unwrap();
    tokio::fs::symlink(
        path.parent().unwrap(),
        root.join(crate::disk::BACKUP_DIR_NAME).join("server"),
    )
    .await
    .unwrap();
    assert!(recovery_info(&root).await.unwrap().is_empty());
    let local = BackupUnencryptedMetadata::path(&root, "healthy");
    let stale = BackupUnencryptedMetadata::path(&root, "stale");
    for path in [&local, &stale] {
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .unwrap();
    }
    tokio::fs::write(local, serde_json::to_vec(&metadata).unwrap())
        .await
        .unwrap();
    tokio::fs::symlink("missing.json", stale).await.unwrap();
    let found = recovery_info(&root).await.unwrap();
    assert_eq!(
        found.keys().map(String::as_str).collect::<Vec<_>>(),
        ["healthy"]
    );
    tokio::fs::create_dir_all(root.join(crate::disk::LEGACY_BACKUP_DIR_NAME))
        .await
        .unwrap();
    tokio::fs::symlink(
        &outside,
        root.join(crate::disk::LEGACY_BACKUP_DIR_NAME)
            .join("server"),
    )
    .await
    .unwrap();
    assert!(!has_legacy_backup(&root, "server").await);
}

#[tokio::test]
async fn parent_drive_resolves_partition_aliases_and_whole_drives() {
    let root = tempfile::tempdir().unwrap();
    let sys_disk = root.path().join("devices/nvme0n1");
    let sys_partition = sys_disk.join("nvme0n1p1");
    let sys_class_block = root.path().join("class/block");
    std::fs::create_dir_all(&sys_partition).unwrap();
    std::fs::write(sys_partition.join("partition"), "1\n").unwrap();
    std::fs::create_dir_all(&sys_class_block).unwrap();
    std::os::unix::fs::symlink(&sys_disk, sys_class_block.join("nvme0n1")).unwrap();
    std::os::unix::fs::symlink(&sys_partition, sys_class_block.join("nvme0n1p1")).unwrap();

    let disk = root.path().join("nvme0n1");
    let partition = root.path().join("nvme0n1p1");
    let alias = root.path().join("by-id-fixture");
    std::fs::File::create(&disk).unwrap();
    std::fs::File::create(&partition).unwrap();
    std::os::unix::fs::symlink(&partition, &alias).unwrap();

    assert_eq!(
        parent_drive_in(&alias, &sys_class_block).await.unwrap(),
        Path::new("/dev/nvme0n1")
    );
    assert_eq!(
        parent_drive_in(&disk, &sys_class_block).await.unwrap(),
        disk.canonicalize().unwrap()
    );
}

#[tokio::test]
async fn setup_inventory_adds_only_the_blank_data_partition_on_the_boot_disk() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let by_path = root.join("by-path");
    std::fs::create_dir(&by_path).unwrap();
    for name in [
        "external",
        "external-part1",
        "os",
        "os-part1",
        "os-part2",
        "os-part3",
        "os-part4",
    ] {
        let device = root.join(name);
        std::fs::File::create(&device).unwrap();
        std::os::unix::fs::symlink(device, by_path.join(name)).unwrap();
    }
    let os = OsPartitionInfo {
        bios: Some(root.join("os-part1")),
        boot: root.join("os-part2"),
        root: root.join("os-part3"),
        ..Default::default()
    };

    let setup = inventory_at(&by_path, BTreeMap::new(), &os, None, true)
        .await
        .unwrap();
    assert_eq!(setup.len(), 2);
    assert_eq!(setup[0].stable_path, by_path.join("external"));
    assert!(setup[0].partitions.is_empty());
    assert_eq!(setup[1].stable_path, by_path.join("os-part4"));
    assert_eq!(setup[1].logicalname, root.join("os-part4"));
    assert_eq!(setup[1].partitions.len(), 1);
    assert_eq!(setup[1].partitions[0].used, None);
    assert_eq!(setup[1].guid, None);

    let backup = inventory_at(&by_path, BTreeMap::new(), &os, None, false)
        .await
        .unwrap();
    assert_eq!(backup.len(), 1);
    assert_eq!(backup[0].stable_path, by_path.join("external"));
    assert!(backup[0].partitions.is_empty());
}
