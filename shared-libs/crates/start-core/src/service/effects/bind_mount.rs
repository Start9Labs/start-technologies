//! `start-container bind-mount`: plain binds attach inside the container; idmapped binds are
//! made by startd in the container's mount namespace.

use std::os::fd::AsFd;
use std::path::{Path, PathBuf};

use clap::Parser;
use rpc_toolkit::HandlerArgs;
use serde::{Deserialize, Serialize};

use crate::disk::mount::filesystem::idmapped::IdMap;
use crate::disk::mount::filesystem::syscall::{self, DetachedMount};
use crate::prelude::*;
use crate::service::effects::ContainerCliContext;
use crate::service::effects::context::EffectContext;

#[derive(Debug, Clone, Deserialize, Serialize, Parser, VisitFields)]
#[command(rename_all = "kebab-case")]
#[serde(rename_all = "camelCase")]
pub struct BindMountParams {
    /// Source path. May be any path on the filesystem; the kernel produces
    /// a detached bind clone via `open_tree(OPEN_TREE_CLONE)`.
    #[arg(long)]
    pub source: PathBuf,
    /// Mountpoint to attach to. Created if it doesn't exist (as a directory,
    /// unless `--file` is set).
    #[arg(long)]
    pub target: PathBuf,
    /// Apply the bind recursively (the `--rbind` semantic).
    #[arg(long, default_value_t = false)]
    pub recursive: bool,
    /// Mark the mount read-only via `mount_setattr(MOUNT_ATTR_RDONLY)`.
    #[arg(long, default_value_t = false)]
    pub readonly: bool,
    /// Insert beneath the top mount; detaching the top reveals this mount.
    #[arg(long, default_value_t = false, help = "help.arg.mount-beneath")]
    pub beneath: bool,
    /// Treat the target as a regular file rather than a directory when
    /// creating it.
    #[arg(long, default_value_t = false)]
    pub file: bool,
    /// Idmap entries remapping on-disk ids before the container's base map; repeat the flag
    /// for each entry. Format `from:to[:range]` (range defaults to 1).
    #[arg(long, value_parser = <IdMap as clap::builder::ValueParserFactory>::value_parser())]
    pub idmap: Vec<IdMap>,
}

rpc_toolkit::reflect_ts!(BindMountParams);

// The concrete context type keeps this subcommand off the RPC server's tree:
// `handler()` only retains subcommands whose context matches the serving one.
pub async fn bind_mount(
    HandlerArgs {
        context,
        parent_method,
        method,
        params,
        ..
    }: HandlerArgs<ContainerCliContext, BindMountParams>,
) -> Result<(), Error> {
    if params.file {
        if let Some(parent) = params.target.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        if tokio::fs::metadata(&params.target).await.is_err() {
            tokio::fs::File::create(&params.target)
                .await?
                .sync_all()
                .await?;
        }
    } else {
        tokio::fs::create_dir_all(&params.target).await?;
    }

    if !params.idmap.is_empty() {
        return crate::context::call_fronted::<EffectContext, ()>(
            &context,
            parent_method,
            method,
            &params,
        )
        .await;
    }

    let detached =
        DetachedMount::from_fd(syscall::open_tree_clone(&params.source, params.recursive)?);
    detached.configure_bind(params.readonly)?;
    if params.beneath {
        detached.attach_beneath(&params.target)
    } else {
        detached.attach(&params.target)
    }
}

/// Idmapped binds need CAP_SYS_ADMIN over the source superblock, held only by the host.
/// Paths resolve beneath the service container's root, rejecting symlinks that leave it.
pub async fn bind_mount_idmapped(
    context: EffectContext,
    BindMountParams {
        source,
        target,
        recursive,
        readonly,
        beneath,
        file: _,
        idmap,
    }: BindMountParams,
) -> Result<(), Error> {
    let service = context.deref()?;
    let pid = service
        .seed
        .persistent_container
        .lxc_container
        .get()
        .or_not_found("lxc container")?
        .pid()
        .await?;
    bind_idmapped_in(pid, &source, &target, &idmap, recursive, readonly, beneath).await
}

/// Binds within the mount namespace of `pid`, both paths relative to its root.
async fn bind_idmapped_in(
    pid: u32,
    source: &Path,
    target: &Path,
    idmap: &[IdMap],
    recursive: bool,
    readonly: bool,
    beneath: bool,
) -> Result<(), Error> {
    use syscall::{MountNamespace, open_beneath, open_beneath_entry, open_tree_attr_idmap_fd};

    use crate::shared_volumes::mounts::confined_relative;

    let userns = syscall::userns_fd_from_idmap(&crate::lxc::service_idmap(idmap)).await?;
    let source = confined_relative(source)?;
    let target = confined_relative(target)?;
    tokio::task::spawn_blocking(move || {
        let root = open_beneath(Path::new(&format!("/proc/{pid}/root")), Path::new(""))?;
        let source = open_beneath_entry(root.as_fd(), &source)?;
        let target = open_beneath_entry(root.as_fd(), &target)?;
        MountNamespace::for_process(pid)?.run(|| {
            let detached = DetachedMount::from_fd(open_tree_attr_idmap_fd(
                source.as_fd(),
                userns.as_fd(),
                recursive,
            )?);
            detached.configure_bind(readonly)?;
            if beneath {
                detached.attach_beneath_fd(target.as_fd())
            } else {
                detached.attach_to_fd(target.as_fd()).map(drop)
            }
        })
    })
    .await
    .with_kind(ErrorKind::Unknown)?
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt;

    use super::*;
    use crate::lxc::BASE_IDMAP;

    #[tokio::test]
    #[ignore = "requires root and STARTOS_TEST_USERNS_HELPER"]
    async fn host_binds_compose_package_idmaps_over_the_base_map() {
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join("source");
        std::fs::create_dir(&source).unwrap();
        for (name, id) in [("by0", 0), ("by33", 33), ("by1000", 1000)] {
            std::fs::write(source.join(name), b"x").unwrap();
            std::os::unix::fs::chown(source.join(name), Some(id), Some(id)).unwrap();
        }
        std::fs::write(fixture.path().join("file-source"), b"mapped").unwrap();
        std::os::unix::fs::chown(fixture.path().join("file-source"), Some(1000), Some(1000))
            .unwrap();
        let target = fixture.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let file_target = fixture.path().join("file-target");
        std::fs::write(&file_target, b"").unwrap();
        let top = DetachedMount::from_fd(
            syscall::open_tree_clone(&fixture.path().join("file-source"), false).unwrap(),
        );
        top.attach(&file_target).unwrap();
        let www_data = [IdMap {
            from_id: 1000,
            to_id: 33,
            range: 1,
        }];
        let pid = std::process::id();
        bind_idmapped_in(pid, &source, &target, &www_data, true, false, false)
            .await
            .unwrap();
        bind_idmapped_in(
            pid,
            &fixture.path().join("file-source"),
            &file_target,
            &www_data,
            false,
            true,
            true,
        )
        .await
        .unwrap();
        let owner = |path: &Path| {
            let metadata = std::fs::metadata(path).unwrap();
            (metadata.uid(), metadata.gid())
        };
        let base = BASE_IDMAP.to_id;
        let owners = ["by0", "by33", "by1000"].map(|name| owner(&target.join(name)));
        let top_owner = owner(&file_target);
        crate::disk::mount::util::unmount(&file_target, false)
            .await
            .unwrap();
        let beneath_owner = owner(&file_target);
        crate::disk::mount::util::unmount(&file_target, false)
            .await
            .unwrap();
        crate::disk::mount::util::unmount(&target, true)
            .await
            .unwrap();
        assert_eq!(
            owners,
            [(base, base), (65534, 65534), (base + 33, base + 33)]
        );
        assert_eq!(top_owner, (1000, 1000));
        assert_eq!(beneath_owner, (base + 33, base + 33));
    }
}
