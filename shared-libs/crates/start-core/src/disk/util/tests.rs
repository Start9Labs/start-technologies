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

#[tokio::test]
async fn blank_partition_is_listed_only_as_provisionable() {
    let directory = tempfile::tempdir().unwrap();
    let blank = directory.path().join("blank");
    std::fs::File::create(&blank)
        .unwrap()
        .set_len(1 << 20)
        .unwrap();
    let stable = PathBuf::from("/dev/disk/by-path/fixture-part4");

    let listed = part_info(blank.clone(), stable.clone(), None, true)
        .await
        .unwrap();
    assert_eq!(listed.logicalname, blank);
    assert_eq!(listed.stable_path, stable);
    assert_eq!(listed.used, None);
    assert_eq!(listed.guid, None);

    assert!(part_info(blank, stable, None, false).await.is_none());
}
