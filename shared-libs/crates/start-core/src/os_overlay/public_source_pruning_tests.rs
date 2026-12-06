use super::*;

struct Fixture {
    _root: tempfile::TempDir,
    _lease: crate::util::FileLock,
    volume: PathBuf,
    cache: SourceCache,
    image: PathBuf,
    source: PathBuf,
}

impl Fixture {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let volume = root.path().join("volume");
        let cache = cache(&volume);
        let lease = volume_lease(&volume).await;
        let key = SigningKey::from_bytes(&[47; 32]);
        let running = fixture(root.path(), "running", "gzip").await;
        let old = fixture(root.path(), "old", "zstd").await;
        let source = cache
            .retain(signed_asset(&old, &key).await, &old)
            .await
            .unwrap()
            .path;
        tokio::fs::rename(root.path().join("running"), volume.join("current"))
            .await
            .unwrap();
        let selected = volume.join("images/current.rootfs");
        tokio::fs::rename(running, &selected).await.unwrap();
        tokio::fs::symlink(selected, volume.join("config/current.rootfs"))
            .await
            .unwrap();
        let image = volume.join("images/old.rootfs");
        tokio::fs::rename(old, &image).await.unwrap();
        Self {
            _root: root,
            _lease: lease,
            volume,
            cache,
            image,
            source,
        }
    }

    async fn refuses(&self) {
        let error = self.cache.prune_image(&self.image).await.unwrap_err();
        assert!(
            error.to_string().contains("Cannot reclaim image space"),
            "{error}"
        );
        assert!(
            error.to_string().contains(&format!("{:?}", self.image)),
            "{error}"
        );
        assert!(self.image.is_file());
        assert!(self.source.is_file());
    }
}

#[tokio::test]
async fn final_cache_alias_retires_with_its_image_without_a_link_count_blanket_refusal() {
    let f = Fixture::new().await;
    assert_eq!(tokio::fs::metadata(&f.image).await.unwrap().nlink(), 2);
    f.cache.prune_image(&f.image).await.unwrap();
    assert!(!f.image.exists());
    assert!(!f.source.exists());
    assert!(f.volume.join("images/current.rootfs").is_file());
}

#[tokio::test]
async fn mutable_repacks_preserve_rollback_names_but_allow_unlinked_private_images_to_retire() {
    let f = Fixture::new().await;
    let workspace = f.volume.join("upper");
    tokio::fs::create_dir(&workspace).await.unwrap();
    tokio::fs::write(workspace.join("private-config"), b"pending repack")
        .await
        .unwrap();
    f.refuses().await;
    let private = f.volume.join("images/private.squashfs");
    crate::util::io::copy_file(&f.image, &private)
        .await
        .unwrap();
    f.cache.prune_image(&private).await.unwrap();
    assert!(!private.exists());
    assert!(f.image.is_file());
    assert!(f.source.is_file());
    crate::util::io::delete_dir(workspace).await.unwrap();
    f.cache.prune_image(&f.image).await.unwrap();
    assert!(!f.image.exists());
    assert!(!f.source.exists());
}

#[tokio::test]
async fn independent_running_selected_stored_and_published_releases_preserve_cache_linked_names() {
    for root in ["running", "selected", "stored", "published"] {
        let f = Fixture::new().await;
        match root {
            "running" => {
                tokio::fs::write(
                    f.volume.join("current/usr/lib/startos/GIT_HASH.txt"),
                    b"old\n",
                )
                .await
                .unwrap();
            }
            "selected" => {
                let pointer = f.volume.join("config/current.rootfs");
                tokio::fs::remove_file(&pointer).await.unwrap();
                let selected = f.volume.join("selected-independent.rootfs");
                crate::util::io::copy_file(&f.image, &selected)
                    .await
                    .unwrap();
                tokio::fs::symlink(selected, pointer).await.unwrap();
            }
            "stored" => {
                crate::util::io::copy_file(&f.image, f.volume.join("images/independent.squashfs"))
                    .await
                    .unwrap();
            }
            "published" => {
                published_rootfs(&f.volume.join("config"), &f.image).await;
            }
            _ => unreachable!(),
        }
        f.refuses().await;
    }
}

#[tokio::test]
async fn unknown_hardlink_aliases_preserve_rollback_names_until_their_owner_retires() {
    let f = Fixture::new().await;
    let alias = f.volume.join("independent-alias");
    tokio::fs::hard_link(&f.image, &alias).await.unwrap();
    f.refuses().await;
    tokio::fs::remove_file(alias).await.unwrap();
    f.cache.prune_image(&f.image).await.unwrap();
    assert!(!f.image.exists());
    assert!(!f.source.exists());
}

#[tokio::test]
async fn unreadable_and_redirected_retirement_inputs_preserve_rollback_and_cache() {
    let f = Fixture::new().await;
    let bad = f.volume.join("images/bad.rootfs");
    tokio::fs::write(&bad, b"unreadable image").await.unwrap();
    for image in [&f.image, &bad] {
        let error = f.cache.prune_image(image).await.unwrap_err();
        assert!(error.to_string().contains(bad.to_str().unwrap()), "{error}");
        assert!(f.image.is_file());
        assert!(f.source.is_file());
        assert!(bad.is_file());
    }
    tokio::fs::remove_file(&bad).await.unwrap();
    tokio::fs::symlink(&f.image, &bad).await.unwrap();
    assert!(f.cache.prune_image(&bad).await.is_err());
    tokio::fs::remove_file(&bad).await.unwrap();
    tokio::fs::remove_file(&f.source).await.unwrap();
    tokio::fs::symlink(&f.image, &f.source).await.unwrap();
    assert!(f.cache.prune_image(&f.image).await.is_err());
    assert!(f.image.is_file());
}

#[tokio::test]
async fn selected_inode_aliases_and_nonstored_inputs_never_retire() {
    let f = Fixture::new().await;
    let alias = f.volume.join("images/selected-alias.rootfs");
    tokio::fs::hard_link(f.volume.join("images/current.rootfs"), &alias)
        .await
        .unwrap();
    for path in [&alias, &f.source] {
        assert!(f.cache.prune_image(path).await.is_err());
        assert!(path.is_file());
    }
    assert!(f.image.is_file());
    assert!(f.source.is_file());
}
