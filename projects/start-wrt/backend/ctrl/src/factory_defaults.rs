//! The firmware image's factory configuration, which the `startwrt-image`
//! package installs outside `/etc/config` and its uci-defaults hook lays over a
//! fresh configuration at first boot.

use std::path::Path;

use crate::prelude::*;

const FACTORY: &str = "usr/share/startwrt/factory";
/// OpenWrt deletes it once it succeeds. Sorts ahead of the stock hooks that edit
/// `network`.
const HOOK: &str = "etc/uci-defaults/05_startwrt-factory-defaults";

/// Lays the factory configs under the filesystem root unless StartWRT has run
/// on its configuration, returning whether it did. A settings-preserving
/// upgrade keeps that configuration.
pub async fn apply(root: &Path) -> Result<bool, Error> {
    if crate::migrate::has_run_startwrt(root).await {
        return Ok(false);
    }
    let config = root.join("etc/config");
    tokio::fs::create_dir_all(&config).await?;
    let mut entries = tokio::fs::read_dir(root.join(FACTORY)).await?;
    while let Some(entry) = entries.next_entry().await? {
        tokio::fs::copy(entry.path(), config.join(entry.file_name())).await?;
    }
    Ok(true)
}

/// Does first boot's part for a root that has not booted, which must happen
/// before anything edits its configuration.
pub async fn apply_before_first_boot(root: &Path) -> Result<(), Error> {
    apply(root).await?;
    match tokio::fs::remove_file(root.join(HOOK)).await {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let factory = dir.path().join(FACTORY);
        std::fs::create_dir_all(&factory).unwrap();
        std::fs::write(factory.join("network"), "factory network\n").unwrap();
        std::fs::write(factory.join("firewall"), "factory firewall\n").unwrap();
        let hook = dir.path().join(HOOK);
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(hook, "").unwrap();
        dir
    }

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn read(root: &Path, path: &str) -> String {
        std::fs::read_to_string(root.join(path)).unwrap()
    }

    #[tokio::test]
    async fn a_fresh_configuration_takes_the_factory_configs() {
        let root = image();
        write(root.path(), "etc/config/firewall", "stock firewall\n");
        write(root.path(), "etc/config/dropbear", "stock dropbear\n");

        assert!(apply(root.path()).await.unwrap());
        assert_eq!(read(root.path(), "etc/config/network"), "factory network\n");
        assert_eq!(
            read(root.path(), "etc/config/firewall"),
            "factory firewall\n"
        );
        assert_eq!(read(root.path(), "etc/config/dropbear"), "stock dropbear\n");
    }

    #[tokio::test]
    async fn a_kept_configuration_stays() {
        let root = image();
        write(root.path(), "etc/config/firewall", "kept firewall\n");
        let ca = crate::ssl::ca_cert_path();
        write(
            root.path(),
            ca.strip_prefix("/").unwrap().to_str().unwrap(),
            "ca",
        );

        assert!(!apply(root.path()).await.unwrap());
        assert_eq!(read(root.path(), "etc/config/firewall"), "kept firewall\n");
        assert!(!root.path().join("etc/config/network").exists());
    }

    #[tokio::test]
    async fn setup_takes_over_the_first_boot_hook() {
        let root = image();
        apply_before_first_boot(root.path()).await.unwrap();

        assert_eq!(read(root.path(), "etc/config/network"), "factory network\n");
        assert!(!root.path().join(HOOK).exists());
    }

    #[test]
    fn the_image_package_installs_what_this_reads() {
        let makefile = include_str!("../../../package/startwrt/Makefile");
        for path in [FACTORY, HOOK] {
            assert!(makefile.contains(&format!("/{path}")), "{path}");
        }
    }
}
