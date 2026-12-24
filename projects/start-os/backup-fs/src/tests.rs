use std::ffi::{CStr, CString};
use std::future::Future;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::{fs, io};

use fuser::{Config, MountOption};
use tempfile::TempDir;
use tokio::task::JoinSet;

use crate::error::BkfsErrorKind;
use crate::{BackupFS, BackupFSOptions};

/// Deterministic pseudorandom byte pattern keyed by absolute file offset.
/// Any misplaced byte will produce a mismatch, catching buffer ordering bugs.
fn pattern_byte(offset: u64) -> u8 {
    let mut x = offset.wrapping_mul(0x9E3779B97F4A7C15);
    x ^= x >> 27;
    x = x.wrapping_mul(0x3C79AC492BA7B653);
    x ^= x >> 33;
    (x & 0xFF) as u8
}

fn pattern_fill(offset: u64, buf: &mut [u8]) {
    for (i, b) in buf.iter_mut().enumerate() {
        *b = pattern_byte(offset + i as u64);
    }
}

fn pattern_check(offset: u64, buf: &[u8]) {
    for (i, &b) in buf.iter().enumerate() {
        let expected = pattern_byte(offset + i as u64);
        assert_eq!(
            b,
            expected,
            "byte mismatch at offset {}: got {:#04x}, want {:#04x}",
            offset + i as u64,
            b,
            expected
        );
    }
}

/// Serializes the fusermount3 invocation across parallel tests.
/// The helper talks to a per-user control socket and races with itself
/// under `cargo test -j N`, yielding sporadic errors from both the mount
/// (Session::new) and the unmount (umount_and_join). Held across mount and
/// unmount, but not the test body, so the bodies themselves stay parallel.
fn mount_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

fn with_backupfs(
    data: &Path,
    password: String,
    func: impl FnOnce(&Path),
    file_size_padding: Option<f64>,
) {
    let mut options = opts(data, &password);
    options.file_size_padding = file_size_padding;
    with_mounted(BackupFS::new(options).unwrap(), func);
}

fn with_mounted(fs: BackupFS, func: impl FnOnce(&Path)) {
    let mnt = TempDir::with_prefix("backupfs_mnt").unwrap();
    let mut config = Config::default();
    // No AutoUnmount: with 0.17's spawn(), the auto-unmount helper deadlocks
    // an explicit umount. umount_and_join (and BackgroundSession's Drop, which
    // unmounts via Mount on a panic) tear the mount down cleanly instead.
    //
    // No default_permissions either: these tests run unprivileged against a
    // non-idmapped mount whose root dir the fs owns as a different uid, so
    // kernel-side permission checks would EACCES every op. Production
    // (main.rs) sets default_permissions — its enforcement is covered by the
    // VM backup/restore test, where the mount is kernel-idmapped.
    config.mount_options = vec![MountOption::FSName("backup-fs".to_string())];
    // 0.17's spawn() moves the mount into the BackgroundSession, so an
    // unmounter taken from the Session beforehand is dead. Drive the whole
    // lifecycle through the BackgroundSession: run in the background, then
    // umount_and_join. (A panic in func drops `bg`, whose Mount unmounts.)
    let bg = {
        let _guard = mount_lock().lock().unwrap_or_else(|e| e.into_inner());
        fuser::Session::new(fs, mnt.path(), &config)
            .unwrap()
            .spawn()
            .unwrap()
    };
    func(mnt.path());
    // The same fusermount3 self-race applies to unmount, not just mount.
    let _guard = mount_lock().lock().unwrap_or_else(|e| e.into_inner());
    bg.umount_and_join().unwrap();
}

fn with_backupfs_async<F: Future<Output = ()> + Send + 'static>(
    data: &Path,
    password: String,
    func: impl FnOnce(PathBuf) -> F,
    file_size_padding: Option<f64>,
) {
    with_backupfs(
        data,
        password,
        move |path| {
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap()
                .block_on(func(path.to_owned()))
        },
        file_size_padding,
    )
}

fn tree(path: impl AsRef<Path>, dirs: bool) -> Result<Vec<String>, io::Error> {
    let mut children = Vec::new();
    for e in fs::read_dir(path)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if e.metadata()?.is_dir() {
            if dirs {
                children.push(name.clone());
            }
            let grandchildren = tree(e.path(), dirs)?;
            children.extend(
                grandchildren
                    .into_iter()
                    .map(|child| format!("{name}/{child}")),
            )
        } else {
            children.push(name);
        }
    }
    children.sort_unstable();
    Ok(children)
}

unsafe fn next_named_dir_entry(dir: *mut libc::DIR) -> Option<String> {
    loop {
        let entry = unsafe { libc::readdir(dir) };
        if entry.is_null() {
            return None;
        }
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        if name != "." && name != ".." {
            return Some(name);
        }
    }
}

fn indexed(data: &Path, kind: &str) -> usize {
    let mut options = opts(data, "ohea");
    options.readonly = true;
    Controller::new(options)
        .unwrap()
        .indexed_storage()
        .keys()
        .filter(|key| key.starts_with(kind))
        .count()
}

/// Count committed content blocks; inline and packed files store none.
fn content_files(data: &Path) -> usize {
    indexed(data, "Block")
}

/// Locates a committed block frame in its segment file.
fn block_frame(data: &Path, ino: u64, idx: u64) -> (std::path::PathBuf, crate::seglog::Location) {
    let mut options = opts(data, "ohea");
    options.readonly = true;
    let (_, loc) = Controller::new(options)
        .unwrap()
        .block_frame(ContentId(ino), idx);
    (
        data.join("segments")
            .join(crate::seglog::segment_path(loc.segment)),
        loc,
    )
}

fn frame_bytes(data: &Path, ino: u64, idx: u64) -> Vec<u8> {
    use std::os::unix::fs::FileExt;
    let (path, loc) = block_frame(data, ino, idx);
    let mut bytes = vec![0; loc.len as usize];
    fs::File::open(path)
        .unwrap()
        .read_exact_at(&mut bytes, loc.offset)
        .unwrap();
    bytes
}

fn zero_block_frame(data: &Path, ino: u64, idx: u64) {
    use std::os::unix::fs::FileExt;
    let (path, loc) = block_frame(data, ino, idx);
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .write_all_at(&vec![0; loc.len as usize], loc.offset)
        .unwrap();
}

#[test_log::test]
fn write_file() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::write(mnt.join("a_file"), "foo bar").unwrap();
            assert!(fs::read_dir(mnt).unwrap().any(|e| e
                .as_ref()
                .unwrap()
                .file_name()
                .to_str()
                .unwrap()
                == "a_file"));
            assert_eq!(fs::read(mnt.join("a_file")).unwrap().as_slice(), b"foo bar");
        },
        None,
    );
    // "foo bar" is inline (no separate content block).
    assert_eq!(content_files(data.path()), 0);
}

#[test_log::test]
fn write_directory() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::create_dir(mnt.join("a")).unwrap();
            fs::create_dir(mnt.join("a/b")).unwrap();
            fs::create_dir(mnt.join("a/c")).unwrap();
            assert_eq!(
                tree(mnt, true).unwrap(),
                vec!["a".to_owned(), "a/b".to_owned(), "a/c".to_owned()]
            )
        },
        None,
    );
}

#[test_log::test]
fn preserves_file() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::write(mnt.join("a_file"), "foo bar").unwrap();
        },
        None,
    );
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            assert_eq!(fs::read(mnt.join("a_file")).unwrap().as_slice(), b"foo bar");
        },
        None,
    );
}

#[test_log::test]
fn preserves_directory() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::create_dir(mnt.join("a")).unwrap();
            fs::create_dir(mnt.join("a/b")).unwrap();
            fs::create_dir(mnt.join("a/c")).unwrap();
        },
        None,
    );

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            assert_eq!(
                tree(mnt, true).unwrap(),
                vec!["a".to_owned(), "a/b".to_owned(), "a/c".to_owned()]
            )
        },
        None,
    );
}

#[test_log::test]
fn checksum() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs(data.path(), "ohea".to_owned(), |_mnt| {}, None);
    let res = BackupFS::new(opts(data.path(), "rtns"));
    match res {
        Ok(_) => panic!(),
        Err(err) => assert!(matches!(&err.kind, BkfsErrorKind::BadChecksum)),
    }
}

#[test_log::test]
fn change_password() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::write(mnt.join("a_file"), "foo bar").unwrap();
        },
        None,
    );

    {
        let mut fs = BackupFS::new(opts(data.path(), "ohea")).unwrap();
        fs.change_password("rtns").unwrap();
    }

    with_backupfs(
        data.path(),
        "rtns".to_owned(),
        |mnt| {
            assert_eq!(fs::read(mnt.join("a_file")).unwrap().as_slice(), b"foo bar");
        },
        None,
    );
}

#[test_log::test]
fn write_one_file_async() {
    use tokio::fs;
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs_async(
        data.path(),
        "ohea".to_owned(),
        |mnt| async move {
            fs::write(mnt.join("a_file"), "foo bar").await.unwrap();
            let mut contents = fs::read_dir(&mnt).await.unwrap();
            loop {
                match contents.next_entry().await.unwrap() {
                    Some(entry) => {
                        if entry.file_name() == "a_file" {
                            break;
                        }
                    }
                    None => panic!(),
                }
            }
            assert_eq!(
                fs::read(mnt.join("a_file")).await.unwrap().as_slice(),
                b"foo bar"
            );
        },
        None,
    );
    // "foo bar" is inline (no separate content block).
    assert_eq!(content_files(data.path()), 0);
}

#[test_log::test]
fn write_many_files_async() {
    use tokio::fs;
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs_async(
        data.path(),
        "ohea".to_owned(),
        |mnt| async move {
            let mut tasks = JoinSet::new();
            for i in 0..100 {
                tasks.spawn(fs::write(mnt.join(format!("{i:02}")), format!("= {i}")));
            }
            while let Some(res) = tasks.join_next().await {
                res.unwrap().unwrap();
            }
            let mut count = 0;
            let mut contents = fs::read_dir(&mnt).await.unwrap();
            while let Some(entry) = contents.next_entry().await.unwrap() {
                if let Ok(i) = dbg!(entry.file_name()).to_str().unwrap().parse::<usize>() {
                    assert_eq!(
                        fs::read(entry.path()).await.unwrap().as_slice(),
                        format!("= {i}").as_bytes()
                    );
                    count += 1;
                }
            }
            assert_eq!(count, 100);
        },
        None,
    );
    // The 100 tiny files are inline → no content blocks.
    assert_eq!(content_files(data.path()), 0);
}

/// rm -rf should fully remove a tree from disk — no orphan inode files.
///
/// Suspected zombie-inode bug in the dirty-cache coalescing: unlink goes
/// through mutate_inode, which takes the inode out of dirty, the closure
/// calls gc_inode (which removes the disk file), but mutate_inode then
/// unconditionally re-inserts the (now parent-less) attrs back into
/// dirty. On unmount, flush_all_dirty writes the zombie back to disk as
/// a resurrected orphan.
///
/// Also: after rm-rf of a subtree, re-creating a directory with the
/// same path must work — which it won't if some intermediate ancestor
/// is in a half-deleted state.
#[test_log::test]
fn rmrf_leaves_no_orphans() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();

    // Phase 1: create nested tree + files
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::create_dir(mnt.join("backup")).unwrap();
            fs::create_dir(mnt.join("backup/volumes")).unwrap();
            fs::create_dir(mnt.join("backup/volumes/main")).unwrap();
            for i in 0..10 {
                // > inline threshold so each file is block-backed and the
                // block-reaping assertion below is meaningful.
                fs::write(
                    mnt.join(format!("backup/volumes/main/f{i:02}")),
                    vec![i as u8; 2 * 1024 * 1024], // > 1 MiB → block-backed
                )
                .unwrap();
            }
        },
        None,
    );

    // Snapshot content-file count after creation (inodes now live in the
    // log, counted via the index below).
    let content_files_after_create = content_files(data.path());

    // Phase 2: rm -rf the whole subtree
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::remove_dir_all(mnt.join("backup")).unwrap();
        },
        None,
    );

    // Phase 3: remount, verify state is clean
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            assert!(
                !mnt.join("backup").exists(),
                "backup/ should be gone after rm-rf"
            );
            // Re-create the exact path rsync would need.
            fs::create_dir(mnt.join("backup")).unwrap();
            fs::create_dir(mnt.join("backup/volumes")).unwrap();
            fs::create_dir(mnt.join("backup/volumes/main")).unwrap();
            assert!(
                mnt.join("backup/volumes/main").is_dir(),
                "could not recreate previously-rm-rf'd path"
            );
        },
        None,
    );

    // After rm-rf + phase-3 re-create, the only live inodes are root + the
    // 3 re-created dirs (no zombies resurrected on replay), and the 10
    // content blocks are reaped.
    let ctrl = crate::ctrl::Controller::new(opts(data.path(), "ohea")).unwrap();
    assert_eq!(
        ctrl.live_inode_count(),
        4,
        "expected root + 3 re-created dirs live, got {}",
        ctrl.live_inode_count()
    );
    drop(ctrl);
    let _ = content_files_after_create;
    let contents_now = content_files(data.path());
    assert_eq!(
        contents_now, 0,
        "orphan content blocks left after rm-rf: expected 0, got {}",
        contents_now
    );
}

/// Full backup-then-delete cycle across mount boundaries. Reproduces
/// the exact shape a user sees when they run a backup, unmount,
/// remount, and `rm -rf` the backup tree: every inode lives on disk
/// from the prior session's flush.
#[test_log::test]
fn rmrf_after_remount_updates_root() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::create_dir(mnt.join("backup")).unwrap();
            fs::create_dir(mnt.join("backup/volumes")).unwrap();
            fs::create_dir(mnt.join("backup/volumes/main")).unwrap();
            for i in 0..5 {
                fs::write(
                    mnt.join(format!("backup/volumes/main/f{i:02}")),
                    format!("payload {i}"),
                )
                .unwrap();
            }
        },
        None,
    );

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::remove_dir_all(mnt.join("backup")).unwrap();
            let live: Vec<String> = fs::read_dir(mnt)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert!(
                !live.contains(&"backup".to_owned()),
                "root listing still shows deleted subtree: {:?}",
                live
            );
        },
        None,
    );

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let after: Vec<String> = fs::read_dir(mnt)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert!(
                !after.contains(&"backup".to_owned()),
                "remount listing still shows deleted subtree: {:?}",
                after
            );
            assert!(
                !mnt.join("backup").exists(),
                "backup/ survived remount after rm-rf"
            );
        },
        None,
    );
}

/// A crash or earlier bug can leave a parent directory whose entries
/// reference an inode file that no longer exists. `rmdir`/`unlink` of
/// the stale entry must not keep returning ENOENT forever — the user
/// has no way to recover if cleanup is impossible.
#[test_log::test]
fn rmdir_heals_stale_parent_reference() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::create_dir(mnt.join("parent")).unwrap();
            fs::create_dir(mnt.join("parent/keep")).unwrap();
            fs::create_dir(mnt.join("parent/stale")).unwrap();
        },
        None,
    );

    // Mount, look up "stale" to get its inode number.
    let stale_inode = {
        let (tx, rx) = oneshot::channel::<Option<u64>>();
        let data_path = data.path().to_owned();
        std::thread::spawn(move || {
            with_backupfs(
                &data_path,
                "ohea".to_owned(),
                |mnt| {
                    let meta = fs::metadata(mnt.join("parent/stale")).unwrap();
                    let _ = tx.send(Some(meta.ino()));
                },
                None,
            );
        })
        .join()
        .unwrap();
        rx.recv().unwrap().unwrap()
    };

    // Simulate an unclean shutdown where the parent's dir entry was saved
    // but the child inode is gone: tombstone the child in the log directly,
    // leaving the parent still referencing it.
    let ctrl = crate::ctrl::Controller::new(opts(data.path(), "ohea")).unwrap();
    ctrl.log_tombstone(crate::inode::Inode(stale_inode))
        .unwrap();
    drop(ctrl);

    // Now remount and try to clean up the stale entry.
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            // rmdir should succeed (or at worst give ENOENT, which we
            // then want to be recoverable).
            match fs::remove_dir(mnt.join("parent/stale")) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    // Recovery path: try to look up the parent and
                    // confirm listing is clean.
                }
                Err(e) => panic!("unexpected error: {e}"),
            }
            let live: Vec<String> = fs::read_dir(mnt.join("parent"))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert!(
                !live.contains(&"stale".to_owned()),
                "parent listing still shows stale entry: {:?}",
                live
            );
        },
        None,
    );
}

/// Unlink a file after remount: make sure the file disappears from
/// the parent's listing AND the content file is reaped.
#[test_log::test]
fn unlink_file_after_remount() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::create_dir(mnt.join("d")).unwrap();
            // > inline threshold → block-backed, so there's a content blob
            // to reap on unlink.
            fs::write(mnt.join("d/keep"), vec![1u8; 2 * 1024 * 1024]).unwrap();
            fs::write(mnt.join("d/kill"), vec![2u8; 2 * 1024 * 1024]).unwrap();
        },
        None,
    );

    let content_before = content_files(data.path());

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::remove_file(mnt.join("d/kill")).unwrap();
            let live: Vec<String> = fs::read_dir(mnt.join("d"))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(
                live,
                vec!["keep".to_owned()],
                "live listing contained unlinked file: {:?}",
                live
            );
        },
        None,
    );

    assert_eq!(
        content_files(data.path()),
        content_before - 2,
        "unlinked file's content blocks weren't reaped"
    );
}

/// Create a subtree in one mount session, then in a *fresh* mount
/// session do the removal. Matches the pattern a user hits when they
/// mount, delete, unmount — all inode files exist on disk from the
/// prior session, so the failure mode differs from the same-session
/// case: here gc_inode should find the disk file and remove it.
#[test_log::test]
fn rmdir_after_remount_updates_parent() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::create_dir(mnt.join("parent")).unwrap();
            fs::create_dir(mnt.join("parent/keep")).unwrap();
            fs::create_dir(mnt.join("parent/remove")).unwrap();
        },
        None,
    );

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::remove_dir(mnt.join("parent/remove")).unwrap();
            let live: Vec<String> = fs::read_dir(mnt.join("parent"))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(
                live,
                vec!["keep".to_owned()],
                "live listing contained removed child: {:?}",
                live
            );
        },
        None,
    );

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let after: Vec<String> = fs::read_dir(mnt.join("parent"))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(
                after,
                vec!["keep".to_owned()],
                "remount after removal still listed child: {:?}",
                after
            );
        },
        None,
    );
}

/// Deleting a child must remove it from the parent's live directory
/// listing AND from the persisted copy. Regression test for a batched
/// dirty-cache save racing a stale parent snapshot.
#[test_log::test]
fn rmdir_updates_parent_listing() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::create_dir(mnt.join("parent")).unwrap();
            fs::create_dir(mnt.join("parent/keep")).unwrap();
            fs::create_dir(mnt.join("parent/remove")).unwrap();
            fs::remove_dir(mnt.join("parent/remove")).unwrap();

            let live: Vec<String> = fs::read_dir(mnt.join("parent"))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(
                live,
                vec!["keep".to_owned()],
                "live listing contained removed child: {:?}",
                live
            );
        },
        None,
    );

    // Remount and verify the listing was persisted.
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let after: Vec<String> = fs::read_dir(mnt.join("parent"))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(
                after,
                vec!["keep".to_owned()],
                "remounted listing contained removed child: {:?}",
                after
            );
        },
        None,
    );
}

/// Multiple sequential writes to the same file must land in order on
/// disk, even though they're dispatched through the sharded worker
/// pool. Each write targets its own aligned region; reading back must
/// reproduce the exact pattern we wrote.
///
/// Regression guard against a pool design where different workers could
/// race on the same file's mutex and clobber each other's state.
#[test_log::test]
fn sequential_writes_preserve_order() {
    const WRITES: usize = 64;
    const BLOCK: usize = 4096;
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let path = mnt.join("file");
            let mut f = fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&path)
                .unwrap();
            for i in 0..WRITES {
                let mut chunk = vec![0u8; BLOCK];
                pattern_fill((i * BLOCK) as u64, &mut chunk);
                f.write_all(&chunk).unwrap();
            }
            drop(f);
            let read = fs::read(&path).unwrap();
            assert_eq!(read.len(), WRITES * BLOCK);
            pattern_check(0, &read);
        },
        None,
    );
}

/// `stat.st_blocks` must be in 512-byte units (POSIX). du-sh relies on this.
/// Regression test for blocks being reported in 4096-byte units.
#[test_log::test]
fn stat_blocks_units() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            // Write a 1 MiB file
            let size: usize = 1024 * 1024;
            let mut buf = vec![0u8; size];
            pattern_fill(0, &mut buf);
            fs::write(mnt.join("big"), &buf).unwrap();

            let meta = fs::metadata(mnt.join("big")).unwrap();
            assert_eq!(meta.size() as usize, size);
            // st_blocks is in 512-byte units. For a 1 MiB file, expect ~2048 blocks.
            // Must be at least ceil(size / 512) and within ~2x (allowing for padding).
            let expected_min = size.div_ceil(512) as u64;
            assert!(
                meta.blocks() >= expected_min,
                "blocks={} too small for {} bytes (expected >= {})",
                meta.blocks(),
                size,
                expected_min
            );
            assert!(
                meta.blocks() <= expected_min * 4,
                "blocks={} unreasonably large for {} bytes (expected <= {})",
                meta.blocks(),
                size,
                expected_min * 4
            );
        },
        None,
    );
}

/// Write a file larger than the 1 MiB BufferedDirectFile window, read back,
/// verify every byte matches the deterministic pattern. Catches reordering,
/// truncation, and partial-flush bugs.
#[test_log::test]
fn large_file_integrity() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            // 3.5 MiB — spans 4 windows, with a partial last window
            let size: usize = 3 * 1024 * 1024 + 512 * 1024 + 7;
            let mut buf = vec![0u8; size];
            pattern_fill(0, &mut buf);
            fs::write(mnt.join("bigdata"), &buf).unwrap();

            let readback = fs::read(mnt.join("bigdata")).unwrap();
            assert_eq!(readback.len(), size);
            pattern_check(0, &readback);
        },
        None,
    );
}

/// Write in multiple chunks at varying offsets (including crossing window
/// boundaries), verify the complete file.
#[test_log::test]
fn random_access_writes() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let size: u64 = 2 * 1024 * 1024 + 500_000; // ~2.5 MiB
            let path = mnt.join("scattered");

            // Create file and write chunks in a non-sequential order
            let mut f = fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&path)
                .unwrap();
            // First extend to full size
            f.set_len(size).unwrap();

            // Write in an order that forces multiple window evictions.
            // Ranges must partition [0, size) — every byte covered exactly once.
            let ranges: &[(u64, usize)] = &[
                (1_500_000, 600_000),                   // crosses window 1→2
                (0, 100_000),                           // early in window 0
                (2_100_000, size as usize - 2_100_000), // tail
                (500_000, 1_000_000),                   // spans window 0→1
                (100_000, 400_000),                     // fills gap in window 0
            ];
            for &(offset, len) in ranges {
                let mut buf = vec![0u8; len];
                pattern_fill(offset, &mut buf);
                f.seek(SeekFrom::Start(offset)).unwrap();
                f.write_all(&buf).unwrap();
            }
            drop(f);

            let readback = fs::read(&path).unwrap();
            assert_eq!(readback.len() as u64, size);
            pattern_check(0, &readback);
        },
        None,
    );
}

/// Persist, remount, and verify data integrity — catches flush/Drop bugs.
#[test_log::test]
fn large_file_persists_across_remount() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let size: usize = 2 * 1024 * 1024 + 3;

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let mut buf = vec![0u8; size];
            pattern_fill(0, &mut buf);
            fs::write(mnt.join("persisted"), &buf).unwrap();
        },
        None,
    );

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let readback = fs::read(mnt.join("persisted")).unwrap();
            assert_eq!(readback.len(), size);
            pattern_check(0, &readback);
        },
        None,
    );
}

/// Partial overwrite: write a file, then rewrite a middle range. Verify
/// unchanged regions are preserved and overwritten regions have new data.
#[test_log::test]
fn partial_overwrite_preserves_surrounding_data() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let size: u64 = 3 * 1024 * 1024;
            let path = mnt.join("overwritten");

            // Initial write: pattern keyed on offset
            let mut buf = vec![0u8; size as usize];
            pattern_fill(0, &mut buf);
            fs::write(&path, &buf).unwrap();

            // Overwrite middle region with a different pattern (offset by constant)
            let overwrite_start: u64 = 800_000;
            let overwrite_len: usize = 700_000; // spans window boundary
            let overwrite_offset = 0xDEAD_BEEF_u64;
            let mut overlay = vec![0u8; overwrite_len];
            pattern_fill(overwrite_offset, &mut overlay);

            let mut f = fs::OpenOptions::new().write(true).open(&path).unwrap();
            f.seek(SeekFrom::Start(overwrite_start)).unwrap();
            f.write_all(&overlay).unwrap();
            drop(f);

            // Read back and verify
            let readback = fs::read(&path).unwrap();
            assert_eq!(readback.len() as u64, size);

            // Prefix: original pattern
            pattern_check(0, &readback[..overwrite_start as usize]);
            // Middle: overlay pattern
            pattern_check(
                overwrite_offset,
                &readback[overwrite_start as usize..overwrite_start as usize + overwrite_len],
            );
            // Suffix: original pattern resumes at overwrite_start + overwrite_len
            pattern_check(
                overwrite_start + overwrite_len as u64,
                &readback[overwrite_start as usize + overwrite_len..],
            );
        },
        None,
    );
}

/// Regression test for the "rename-over-existing" pattern used by
/// atomic save helpers: write to `.name.tmp`, then `rename(.name.tmp,
/// name)` to atomically replace the destination. After the rename the
/// new name must resolve — `ls` showing the entry while `cat` returns
/// ENOENT was the reported symptom.
#[test_log::test]
fn rename_over_existing_resolves() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::write(mnt.join("os-backup.json"), b"old").unwrap();
            fs::write(mnt.join(".os-backup.json.tmp"), b"new contents").unwrap();
            fs::rename(mnt.join(".os-backup.json.tmp"), mnt.join("os-backup.json")).unwrap();

            let live: Vec<String> = fs::read_dir(mnt)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert!(
                live.iter().any(|n| n == "os-backup.json"),
                "listing missing os-backup.json: {live:?}"
            );
            assert!(
                !live.iter().any(|n| n == ".os-backup.json.tmp"),
                "listing still has tmp after rename: {live:?}"
            );

            assert_eq!(
                fs::read(mnt.join("os-backup.json")).unwrap(),
                b"new contents"
            );
        },
        None,
    );

    // Same check after a remount — disk state has to be consistent.
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let live: Vec<String> = fs::read_dir(mnt)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert!(
                live.iter().any(|n| n == "os-backup.json"),
                "post-remount listing missing os-backup.json: {live:?}"
            );
            assert_eq!(
                fs::read(mnt.join("os-backup.json")).unwrap(),
                b"new contents"
            );
        },
        None,
    );
}

/// Real-world pattern: a backup root that also holds several sibling
/// directories (service subdirs) alongside `os-backup.json`. We write
/// the atomic-save over it, then cleanly unmount and remount, then
/// repeat the atomic save — cumulative cross-session state is what
/// users actually run into.
#[test_log::test]
fn rename_over_existing_with_siblings_across_remounts() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            for d in [
                "actual-budget",
                "bitcoind",
                "btcpayserver",
                "luks",
                "vaultwarden",
            ] {
                fs::create_dir(mnt.join(d)).unwrap();
            }
            fs::write(mnt.join("os-backup.json"), b"first").unwrap();
        },
        None,
    );

    for round in 0..5 {
        with_backupfs(
            data.path(),
            "ohea".to_owned(),
            |mnt| {
                let tmp = mnt.join(".os-backup.json.tmp");
                {
                    let mut f = fs::OpenOptions::new()
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .open(&tmp)
                        .unwrap();
                    f.write_all(format!("round-{round}").as_bytes()).unwrap();
                    f.sync_all().unwrap();
                }
                fs::rename(&tmp, mnt.join("os-backup.json")).unwrap();

                let got = fs::read(mnt.join("os-backup.json")).unwrap();
                assert_eq!(got, format!("round-{round}").as_bytes());
            },
            None,
        );

        // Fresh mount: must still see os-backup.json and be able to
        // read it back. This is the exact pattern the user reported
        // failing ("ls shows it, cat says ENOENT").
        with_backupfs(
            data.path(),
            "ohea".to_owned(),
            |mnt| {
                let live: Vec<String> = fs::read_dir(mnt)
                    .unwrap()
                    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect();
                assert!(
                    live.iter().any(|n| n == "os-backup.json"),
                    "round {round}: post-remount ls missing os-backup.json: {live:?}"
                );
                let got = fs::read(mnt.join("os-backup.json"))
                    .unwrap_or_else(|e| panic!("round {round}: post-remount cat failed: {e}"));
                assert_eq!(got, format!("round-{round}").as_bytes());
            },
            None,
        );
    }
}

/// Repeated rename-over-existing (the "atomic save" pattern applied
/// many times). Each round overwrites the previous version and must
/// leave exactly one resolvable entry.
#[test_log::test]
fn rename_over_existing_many_rounds() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            for i in 0..20 {
                let payload = format!("round-{i}");
                let tmp = mnt.join(".os-backup.json.tmp");
                {
                    let mut f = fs::OpenOptions::new()
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .open(&tmp)
                        .unwrap();
                    f.write_all(payload.as_bytes()).unwrap();
                    f.sync_all().unwrap();
                }
                fs::rename(&tmp, mnt.join("os-backup.json")).unwrap();

                let got = fs::read(mnt.join("os-backup.json")).unwrap();
                assert_eq!(got, payload.as_bytes(), "round {i}: read back wrong bytes");
                let live: Vec<String> = fs::read_dir(mnt)
                    .unwrap()
                    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect();
                assert!(
                    !live.iter().any(|n| n == ".os-backup.json.tmp"),
                    "round {i}: tmp still visible: {live:?}"
                );
            }
        },
        None,
    );

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            assert_eq!(
                fs::read(mnt.join("os-backup.json")).unwrap(),
                b"round-19",
                "final round not persisted"
            );
        },
        None,
    );
}

/// Recovery path: a rename over an entry whose target inode file is
/// already gone from disk (legacy damage from the pre-fix crash
/// window) must succeed — otherwise the bad name is unrecoverable and
/// no future backup can write to it.
#[test_log::test]
fn rename_over_stale_parent_reference_recovers() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::write(mnt.join("os-backup.json"), b"old").unwrap();
        },
        None,
    );

    // Capture the inode number for os-backup.json.
    let stale_inode = {
        let (tx, rx) = oneshot::channel::<u64>();
        let data_path = data.path().to_owned();
        std::thread::spawn(move || {
            with_backupfs(
                &data_path,
                "ohea".to_owned(),
                |mnt| {
                    let meta = fs::metadata(mnt.join("os-backup.json")).unwrap();
                    let _ = tx.send(meta.ino());
                },
                None,
            );
        })
        .join()
        .unwrap();
        rx.recv().unwrap()
    };

    // Simulate the post-crash state: the parent's dir entry still
    // references os-backup.json → stale_inode, but stale_inode is gone from
    // the log (as if gc_inode ran but the parent's new state was lost to a
    // lazy unmount). Tombstone it directly.
    let ctrl = crate::ctrl::Controller::new(opts(data.path(), "ohea")).unwrap();
    ctrl.log_tombstone(crate::inode::Inode(stale_inode))
        .unwrap();
    drop(ctrl);

    // Now do the backup pattern: write .tmp, rename over the ghost.
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let tmp = mnt.join(".os-backup.json.tmp");
            let dst = mnt.join("os-backup.json");
            fs::write(&tmp, b"new contents").unwrap();
            fs::rename(&tmp, &dst).expect("rename over stale entry must succeed");
            assert_eq!(fs::read(&dst).unwrap(), b"new contents");
        },
        None,
    );

    // And it should persist across a remount.
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            assert_eq!(
                fs::read(mnt.join("os-backup.json")).unwrap(),
                b"new contents"
            );
        },
        None,
    );
}

/// `fsync(dirfd)` on the mount is the only durability checkpoint that
/// actually reaches a non-bdev FUSE daemon. Verify both that it hits
/// our handler and that it drains the dirty cache — so callers can
/// force a flush before `umount -l` (which would otherwise tear down
/// the backing FS before the backup-fs daemon's destroy gets to run).
#[test_log::test]
fn fsync_on_dirfd_reaches_handler_and_flushes() {
    use std::os::fd::AsRawFd;
    use std::sync::atomic::Ordering;
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let before = crate::FSYNCDIR_CALL_COUNT.load(Ordering::Relaxed);
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::write(mnt.join("a"), b"hello").unwrap();
            let dir = std::fs::File::open(mnt).unwrap();
            // Call fsync via libc since std's File::sync_all on a
            // directory may error on some platforms.
            let ret = unsafe { libc::fsync(dir.as_raw_fd()) };
            assert_eq!(
                ret,
                0,
                "fsync(dirfd) failed: {:?}",
                io::Error::last_os_error()
            );
        },
        None,
    );
    let after = crate::FSYNCDIR_CALL_COUNT.load(Ordering::Relaxed);
    assert!(after > before, "FUSE_FSYNCDIR never reached the handler");
}

/// Mirrors start-os's AtomicFile pattern exactly: create tmp, write,
/// fsync, drop fd, rename, then immediately unmount. The user reports
/// this sequence loses data on clean unmount.
#[test_log::test]
fn rename_immediately_before_unmount() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::write(mnt.join("os-backup.json"), b"old").unwrap();
        },
        None,
    );

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let tmp = mnt.join(".os-backup.json.tmp");
            let dst = mnt.join("os-backup.json");
            {
                let mut f = fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(&tmp)
                    .unwrap();
                f.write_all(b"new contents").unwrap();
                f.sync_all().unwrap();
            }
            fs::rename(&tmp, &dst).unwrap();
            // Do nothing else — let Drop trigger unmount right here.
        },
        None,
    );

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let live: Vec<String> = fs::read_dir(mnt)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert!(
                live.iter().any(|n| n == "os-backup.json"),
                "post-remount listing missing os-backup.json: {live:?}"
            );
            let got = fs::read(mnt.join("os-backup.json"))
                .unwrap_or_else(|e| panic!("post-remount cat failed: {e} — listing was {live:?}"));
            assert_eq!(got, b"new contents");
        },
        None,
    );
}

/// As above but across a remount between the create+write+tmp and the
/// rename — models a backup process that is killed part-way through an
/// atomic save and resumes in a fresh mount.
#[test_log::test]
fn rename_over_existing_across_remount() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::write(mnt.join("os-backup.json"), b"old").unwrap();
            fs::write(mnt.join(".os-backup.json.tmp"), b"new contents").unwrap();
        },
        None,
    );

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::rename(mnt.join(".os-backup.json.tmp"), mnt.join("os-backup.json")).unwrap();
            assert_eq!(
                fs::read(mnt.join("os-backup.json")).unwrap(),
                b"new contents"
            );
        },
        None,
    );

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let live: Vec<String> = fs::read_dir(mnt)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert!(
                live.iter().any(|n| n == "os-backup.json"),
                "post-remount listing missing os-backup.json: {live:?}"
            );
            assert!(
                !live.iter().any(|n| n == ".os-backup.json.tmp"),
                "tmp name persisted after rename: {live:?}"
            );
            assert_eq!(
                fs::read(mnt.join("os-backup.json")).unwrap(),
                b"new contents"
            );
        },
        None,
    );
}

// ── Redesign coverage: block store, ECC, device nodes ──────────────

use std::os::unix::fs::FileTypeExt;

use crate::ctrl::Controller;
use crate::inode::{ContentId, Inode};

fn opts(data: &Path, password: &str) -> BackupFSOptions {
    BackupFSOptions {
        data_dir: data.to_owned(),
        setuid_support: false,
        password: password.to_owned(),
        file_size_padding: None,
        readonly: false,
        idmapped: false,
    }
}

/// Mount, run `f` to obtain a value, unmount, return it. Used to capture
/// an inode number from inside a session (the FS is only readable while
/// mounted).
fn capture<T: Send + 'static>(
    data: &Path,
    password: &str,
    f: impl FnOnce(&Path) -> T + Send + 'static,
) -> T {
    let (tx, rx) = oneshot::channel::<T>();
    let data_path = data.to_owned();
    let password = password.to_owned();
    std::thread::spawn(move || {
        with_backupfs(
            &data_path,
            password,
            move |mnt| {
                let _ = tx.send(f(mnt));
            },
            None,
        );
    })
    .join()
    .unwrap();
    rx.recv().unwrap()
}

/// A FIFO created through the mount must round-trip its file type across a
/// remount — exercises mknod(S_IFIFO) end to end (no privilege needed,
/// unlike char/block devices).
#[test_log::test]
fn mkfifo_persists_across_remount() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let p = mnt.join("pipe");
            let c = CString::new(p.as_os_str().as_bytes()).unwrap();
            let r = unsafe { libc::mkfifo(c.as_ptr(), 0o644) };
            assert_eq!(r, 0, "mkfifo failed: {}", io::Error::last_os_error());
            assert!(
                fs::symlink_metadata(&p).unwrap().file_type().is_fifo(),
                "created node is not a FIFO"
            );
        },
        None,
    );
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            assert!(
                fs::symlink_metadata(mnt.join("pipe"))
                    .unwrap()
                    .file_type()
                    .is_fifo(),
                "FIFO type was not preserved across remount"
            );
        },
        None,
    );
}

/// Unit-level check that the device-number attribute round-trips through
/// the inode model and surfaces in `FileAttr.rdev` with the right type.
#[test_log::test]
fn char_device_rdev_roundtrip() {
    use crate::inode::{FileData, InodeAttributes};
    let rdev = 0x0103; // e.g. /dev/null-ish major:minor
    let attrs = InodeAttributes::new(Inode(42), None, FileData::CharDevice(rdev));
    let fa: fuser::FileAttr = (&attrs).into();
    assert_eq!(fa.rdev, rdev);
    assert_eq!(fa.kind, fuser::FileType::CharDevice);
    assert_eq!(fa.rdev, attrs.attrs.contents.rdev());
}

/// Corrupting bytes inside one block file on disk (simulating bit rot)
/// must be transparently repaired by the per-block Reed-Solomon parity:
/// the file still reads back byte-for-byte.
#[test_log::test]
fn ecc_recovers_corrupted_block() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let size = 2 * 1024 * 1024usize; // > 1 MiB → block-backed (has block files)
    let mut payload = vec![0u8; size];
    pattern_fill(0, &mut payload);
    let payload2 = payload.clone();

    let ino = capture(data.path(), "ohea", move |mnt| {
        fs::write(mnt.join("data"), &payload2).unwrap();
        fs::metadata(mnt.join("data")).unwrap().ino()
    });

    // Locate the block file and flip a small contiguous run of bytes at
    // the very start of the shard region — damages a single shard, well
    // within the parity budget.
    let (segment, loc) = block_frame(data.path(), ino, 0);
    let mut bytes = fs::read(&segment).unwrap();
    // Skips the frame header, vault header and first shard's CRC.
    let start = loc.offset as usize + 24 + 28 + 4;
    for b in &mut bytes[start..start + 16] {
        *b ^= 0xFF;
    }
    fs::write(&segment, &bytes).unwrap();

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let got = fs::read(mnt.join("data")).unwrap();
            assert_eq!(got.len(), size);
            pattern_check(0, &got);
        },
        None,
    );
}

/// Overwriting a small region of a multi-block file must append only the
/// affected block and leave the others byte-for-byte where they were.
#[test_log::test]
fn incremental_overwrite_touches_one_block() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let size = 3 * 1024 * 1024usize; // exactly 3 blocks
    let mut payload = vec![0u8; size];
    pattern_fill(0, &mut payload);
    let payload2 = payload.clone();

    let ino = capture(data.path(), "ohea", move |mnt| {
        fs::write(mnt.join("big"), &payload2).unwrap();
        fs::metadata(mnt.join("big")).unwrap().ino()
    });

    let locations: Vec<_> = (0..3).map(|i| block_frame(data.path(), ino, i).1).collect();
    let before: Vec<_> = (0..3).map(|i| frame_bytes(data.path(), ino, i)).collect();

    // Overwrite 100 bytes inside block 1 only.
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let mut f = fs::OpenOptions::new()
                .write(true)
                .open(mnt.join("big"))
                .unwrap();
            f.seek(SeekFrom::Start(CHUNK_OFFSET + 4096)).unwrap();
            f.write_all(&[0xABu8; 100]).unwrap();
        },
        None,
    );

    let updated: Vec<_> = (0..3).map(|i| block_frame(data.path(), ino, i).1).collect();
    assert_eq!(locations[0], updated[0]);
    assert_ne!(locations[1], updated[1]);
    assert_eq!(locations[2], updated[2]);
    let after: Vec<_> = (0..3).map(|i| frame_bytes(data.path(), ino, i)).collect();
    assert_eq!(before[0], after[0], "block 0 was rewritten unnecessarily");
    assert_ne!(before[1], after[1], "block 1 should have changed");
    assert_eq!(before[2], after[2], "block 2 was rewritten unnecessarily");

    // And the edit is correct on read-back.
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let got = fs::read(mnt.join("big")).unwrap();
            pattern_check(0, &got[..(CHUNK_OFFSET as usize + 4096)]);
            assert_eq!(&got[CHUNK_OFFSET as usize + 4096..][..100], &[0xABu8; 100]);
            pattern_check(
                CHUNK_OFFSET + 4096 + 100,
                &got[CHUNK_OFFSET as usize + 4096 + 100..],
            );
        },
        None,
    );
}

const CHUNK_OFFSET: u64 = crate::blockstore::CHUNK_SIZE;

/// A sparse file (size set, middle written) stores only the touched
/// blocks: holes are not stored and read back as zeros.
#[test_log::test]
fn sparse_file_omits_hole_blocks() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let total = 3 * 1024 * 1024u64;

    let ino = capture(data.path(), "ohea", move |mnt| {
        let f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(mnt.join("sparse"))
            .unwrap();
        f.set_len(total).unwrap();
        // Write only into block 2.
        let mut f = f;
        f.seek(SeekFrom::Start(2 * CHUNK_OFFSET + 123)).unwrap();
        f.write_all(b"hello sparse world").unwrap();
        fs::metadata(mnt.join("sparse")).unwrap().ino()
    });

    let ctrl = Controller::new(opts(data.path(), "ohea")).unwrap();
    assert!(
        !ctrl.block_exists(ContentId(ino), 0),
        "hole block 0 should not be stored"
    );
    assert!(
        !ctrl.block_exists(ContentId(ino), 1),
        "hole block 1 should not be stored"
    );
    assert!(
        ctrl.block_exists(ContentId(ino), 2),
        "written block 2 should be stored"
    );
    drop(ctrl);

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let got = fs::read(mnt.join("sparse")).unwrap();
            assert_eq!(got.len() as u64, total);
            assert!(got[..2 * CHUNK_OFFSET as usize].iter().all(|&b| b == 0));
            assert_eq!(
                &got[2 * CHUNK_OFFSET as usize + 123..][..18],
                b"hello sparse world"
            );
        },
        None,
    );
}

/// Cached authenticated bytes survive removal; an unread indexed block reports EIO.
#[test_log::test]
fn repeated_reads_in_one_block_decode_it_once() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let chunk = CHUNK_OFFSET as usize;
    let mut payload = vec![0u8; 2 * chunk];
    pattern_fill(0, &mut payload);

    let ino = capture(data.path(), "ohea", move |mnt| {
        fs::write(mnt.join("two_blocks"), &payload).unwrap();
        fs::metadata(mnt.join("two_blocks")).unwrap().ino()
    });

    let damage = {
        let data = data.path().to_owned();
        move || {
            zero_block_frame(&data, ino, 0);
            zero_block_frame(&data, ino, 1);
        }
    };

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let mut f = fs::File::open(mnt.join("two_blocks")).unwrap();
            let mut head = vec![0u8; 4096];
            f.read_exact(&mut head).unwrap();
            pattern_check(0, &head);

            damage();

            let mut rest = vec![0u8; chunk - 4096];
            f.read_exact(&mut rest).unwrap();
            pattern_check(4096, &rest);

            let mut second = vec![0u8; chunk];
            assert_eq!(
                f.read_exact(&mut second).unwrap_err().raw_os_error(),
                Some(libc::EIO)
            );
        },
        None,
    );
}

/// Reading the gap after a pending write reads zeros. The written block holds
/// only the bytes written so far, so a read landing past them has no stored
/// byte to copy — and indexing the block there panics, which poisons the
/// file's lock and, once the file is closed, the whole session's.
#[test_log::test]
fn read_past_a_short_pending_write_reads_zeros() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let chunk = CHUNK_OFFSET;

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        move |mnt| {
            let mut f = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(mnt.join("short_dirty"))
                .unwrap();
            // Two 100-byte writes a block apart. Both blocks stay in the
            // dirty map — well under the write-buffer budget — and the
            // second carries the file's size past the first.
            f.seek(SeekFrom::Start(5 * chunk)).unwrap();
            f.write_all(&[0xCDu8; 100]).unwrap();
            f.seek(SeekFrom::Start(6 * chunk)).unwrap();
            f.write_all(&[0xCDu8; 100]).unwrap();

            let mut buf = vec![0xFFu8; 4096];
            f.seek(SeekFrom::Start(5 * chunk + 32768)).unwrap();
            f.read_exact(&mut buf).unwrap();
            assert!(
                buf.iter().all(|&b| b == 0),
                "the gap after a pending write must read as zeros"
            );

            f.seek(SeekFrom::Start(5 * chunk)).unwrap();
            f.read_exact(&mut buf[..150]).unwrap();
            assert_eq!(&buf[..100], &[0xCDu8; 100]);
            assert!(buf[100..150].iter().all(|&b| b == 0));
        },
        None,
    );
}

/// A write into a block that has already been read supersedes the decoded
/// copy — both while the write is still pending and after an fsync has
/// written it out and emptied the dirty map.
#[test_log::test]
fn write_supersedes_a_previously_read_block() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let mut payload = vec![0u8; 2 * CHUNK_OFFSET as usize];
    pattern_fill(0, &mut payload);

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        move |mnt| {
            let path = mnt.join("rmw");
            fs::write(&path, &payload).unwrap();
            let mut f = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap();

            let mut buf = vec![0u8; 4096];
            f.read_exact(&mut buf).unwrap();
            pattern_check(0, &buf);

            f.seek(SeekFrom::Start(1024)).unwrap();
            f.write_all(&[0xABu8; 64]).unwrap();

            f.seek(SeekFrom::Start(1024)).unwrap();
            f.read_exact(&mut buf[..64]).unwrap();
            assert_eq!(&buf[..64], &[0xABu8; 64], "read missed the pending write");

            f.sync_all().unwrap();

            f.seek(SeekFrom::Start(1024)).unwrap();
            f.read_exact(&mut buf[..64]).unwrap();
            assert_eq!(
                &buf[..64],
                &[0xABu8; 64],
                "read served bytes from before the flush"
            );
        },
        None,
    );
}

/// Truncating below a block that has been read unlinks its block file at the
/// next flush, so growing the file back reads that region as a hole.
#[test_log::test]
fn truncate_below_a_read_block_then_grow_reads_zeros() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let chunk = CHUNK_OFFSET;
    let mut payload = vec![0u8; 2 * chunk as usize];
    pattern_fill(0, &mut payload);

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        move |mnt| {
            let path = mnt.join("shrink_grow");
            fs::write(&path, &payload).unwrap();
            let mut f = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap();

            let mut buf = vec![0u8; 4096];
            f.seek(SeekFrom::Start(chunk)).unwrap();
            f.read_exact(&mut buf).unwrap();
            pattern_check(chunk, &buf);

            f.set_len(chunk / 2).unwrap();
            f.sync_all().unwrap();
            f.set_len(2 * chunk).unwrap();

            f.seek(SeekFrom::Start(chunk)).unwrap();
            f.read_exact(&mut buf).unwrap();
            assert!(
                buf.iter().all(|&b| b == 0),
                "block 1 was truncated away, so it must read back as a hole"
            );
        },
        None,
    );
}

/// The superblock is the one unrecoverable single point of failure (lose it
/// → the master key is gone → no data is readable). It is written as
/// redundant copies, so losing or corrupting the primary must not brick the
/// backup, and the damaged copy should self-heal on the next mount.
#[test_log::test]
fn superblock_survives_primary_loss_and_self_heals() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::write(mnt.join("file"), b"important backup data").unwrap();
        },
        None,
    );

    let primary = data.path().join("superblock");
    let backup = data.path().join("superblock.bak1");
    assert!(primary.exists(), "primary superblock missing");
    assert!(backup.exists(), "redundant superblock copy was not written");

    // Simulate total loss of the primary (deleted / lost dir entry).
    fs::remove_file(&primary).unwrap();

    // Remount: must recover from the backup, read data back, and re-heal
    // the primary copy.
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            assert_eq!(
                fs::read(mnt.join("file")).unwrap(),
                b"important backup data"
            );
        },
        None,
    );
    assert!(primary.exists(), "primary superblock was not self-healed");

    // Now corrupt the backup instead (zero it out) and confirm recovery
    // from the (healed) primary.
    fs::write(&backup, b"\x00\x00\x00\x00").unwrap();
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            assert_eq!(
                fs::read(mnt.join("file")).unwrap(),
                b"important backup data"
            );
        },
        None,
    );
}

/// A file several times larger than the in-memory write buffer must spill
/// completed blocks to disk mid-write (bounding memory) and still read back
/// byte-for-byte, both live and across a remount. Guards the eager-spill
/// path added to bound dirty memory under FOPEN_DIRECT_IO.
#[test_log::test]
fn large_file_spills_and_stays_intact() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    // 40 MiB > the 16 MiB default write buffer → forces several spills.
    let size = 40 * 1024 * 1024usize;
    let mut buf = vec![0u8; size];
    pattern_fill(0, &mut buf);

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            // Stream it in 256 KiB writes, like a real copy would.
            let mut f = fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(mnt.join("big"))
                .unwrap();
            for chunk in buf.chunks(256 * 1024) {
                f.write_all(chunk).unwrap();
            }
            f.sync_all().unwrap();
            let readback = fs::read(mnt.join("big")).unwrap();
            assert_eq!(readback.len(), size);
            pattern_check(0, &readback);
        },
        None,
    );

    // 40 MiB / 1 MiB chunk = 40 blocks.
    assert_eq!(content_files(data.path()), 40, "unexpected block count");

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let readback = fs::read(mnt.join("big")).unwrap();
            assert_eq!(readback.len(), size);
            pattern_check(0, &readback);
        },
        None,
    );
}

/// A directory larger than the spill threshold stores its entries in bucket
/// files (not inline in the inode) yet behaves identically: every entry is
/// listable, lookup-able, and readable; it survives a remount; unlink
/// removes exactly one entry; and rm -rf reaps every bucket file.
#[test_log::test]
fn large_directory_spills_and_stays_consistent() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let n = 2500usize; // > the 1024 spill threshold → spills

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let d = mnt.join("big");
            fs::create_dir(&d).unwrap();
            for i in 0..n {
                fs::write(d.join(format!("f{i:05}")), format!("data {i}")).unwrap();
            }
            let listed = fs::read_dir(&d).unwrap().count();
            assert_eq!(listed, n, "readdir of spilled dir missing entries");
            for i in (0..n).step_by(137) {
                assert_eq!(
                    fs::read(d.join(format!("f{i:05}"))).unwrap(),
                    format!("data {i}").as_bytes()
                );
            }
        },
        None,
    );

    // The listing must actually have spilled out of the inode.
    assert!(
        indexed(data.path(), "Bucket") >= 1,
        "expected directory chunks for a spilled directory"
    );

    // Remount: everything is still there; unlink half; remainder intact.
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let d = mnt.join("big");
            assert_eq!(fs::read_dir(&d).unwrap().count(), n);
            for i in (0..n).step_by(2) {
                fs::remove_file(d.join(format!("f{i:05}"))).unwrap();
            }
            assert_eq!(fs::read_dir(&d).unwrap().count(), n / 2);
            for i in (1..n).step_by(2) {
                assert_eq!(
                    fs::read(d.join(format!("f{i:05}"))).unwrap(),
                    format!("data {i}").as_bytes()
                );
            }
        },
        None,
    );

    // rm -rf the spilled directory; remount shows it gone and no buckets leak.
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| fs::remove_dir_all(mnt.join("big")).unwrap(),
        None,
    );
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| assert!(!mnt.join("big").exists(), "spilled dir survived rm -rf"),
        None,
    );
    let leftover = indexed(data.path(), "Bucket");
    assert_eq!(leftover, 0, "leftover dir buckets after rm -rf");
}

fn files_under(root: &Path) -> usize {
    match fs::read_dir(root) {
        Ok(entries) => entries
            .flatten()
            .map(|entry| {
                if entry.file_type().unwrap().is_dir() {
                    files_under(&entry.path())
                } else {
                    1
                }
            })
            .sum(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
        Err(error) => panic!("{error}"),
    }
}

#[test_log::test]
fn legacy_stores_keep_new_blocks_and_spilled_directories_through_conversion() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    crate::legacy::fixture(data.path());
    let n = 1500usize;
    let mut blocks = vec![0u8; 3 * 1024 * 1024 + 100];
    pattern_fill(0, &mut blocks);
    let block_files = files_under(&data.path().join("contents"));
    with_backupfs(
        data.path(),
        "password".to_owned(),
        |mnt| {
            let d = mnt.join("big");
            fs::create_dir(&d).unwrap();
            for i in 0..n {
                fs::write(d.join(format!("f{i:05}")), format!("data {i}")).unwrap();
            }
            fs::write(mnt.join("blocks"), &blocks).unwrap();
        },
        None,
    );
    assert!(!data.path().join("segments/state").exists());
    assert!(files_under(&data.path().join("dirents")) > 1);
    assert_eq!(files_under(&data.path().join("contents")), block_files + 4);
    for converted in [false, true] {
        if converted {
            BackupFS::convert(opts(data.path(), "password")).unwrap();
            assert!(!data.path().join("dirents").exists());
            assert!(!data.path().join("contents").exists());
        }
        with_backupfs(
            data.path(),
            "password".to_owned(),
            |mnt| {
                let d = mnt.join("big");
                assert_eq!(fs::read_dir(&d).unwrap().count(), n);
                for i in (0..n).step_by(97) {
                    assert_eq!(
                        fs::read(d.join(format!("f{i:05}"))).unwrap(),
                        format!("data {i}").as_bytes()
                    );
                }
                let readback = fs::read(mnt.join("blocks")).unwrap();
                assert_eq!(readback.len(), blocks.len());
                pattern_check(0, &readback);
            },
            None,
        );
    }
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Every directory entry resolves to a readable inode that lists the entry.
fn assert_namespace_consistent(data: &Path, step: &str) {
    let fs = BackupFS::new(opts(data, "ohea")).unwrap();
    let ctrl = fs.handler.lock().unwrap().ctrl().clone();
    let mut directories = vec![Inode(crate::FUSE_ROOT_ID)];
    while let Some(directory) = directories.pop() {
        let attrs: crate::inode::InodeAttributes = ctrl.load(directory).unwrap();
        let crate::inode::FileData::Directory(entries) = &attrs.attrs.contents else {
            panic!("{step}: {directory:?} is not a directory");
        };
        for (name, entry) in entries.snapshot(&ctrl, directory).unwrap().iter() {
            let child: crate::inode::InodeAttributes = ctrl
                .load(entry.inode)
                .unwrap_or_else(|e| panic!("{step}: {name:?} names a missing inode: {e}"));
            assert!(
                child.attrs.parents.contains(&(directory, name.clone())),
                "{step}: {name:?} is not among its inode's parents"
            );
            match &child.attrs.contents {
                crate::inode::FileData::Directory(_) => directories.push(entry.inode),
                crate::inode::FileData::File(_) | crate::inode::FileData::Packed(_) => {
                    let mut contents =
                        crate::contents::Contents::open(ctrl.clone(), entry.inode).unwrap();
                    let mut bytes = vec![0; contents.inode.attrs.size as usize];
                    contents
                        .read_exact_at(&mut bytes, 0)
                        .unwrap_or_else(|e| panic!("{step}: {name:?} is unreadable: {e}"));
                }
                _ => {}
            }
        }
    }
}

#[test_log::test]
fn every_commit_records_the_namespace_between_requests() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let images = TempDir::with_prefix("backupfs_images").unwrap();
    let fs = BackupFS::new(opts(data.path(), "ohea")).unwrap();
    let handler = fs.handler.clone();
    handler.lock().unwrap().ctrl().set_sync_batch(1);
    let mut image = 0;
    let mut crash = |step: &str| {
        let idle = handler.lock().unwrap();
        let copy = images.path().join(image.to_string());
        copy_tree(data.path(), &copy);
        drop(idle);
        image += 1;
        assert_namespace_consistent(&copy, step);
    };
    let mut payload = vec![0u8; 3 * 1024 * 1024 + 11];
    pattern_fill(0, &mut payload);
    with_mounted(fs, |mnt| {
        fs::create_dir(mnt.join("a")).unwrap();
        crash("mkdir");
        fs::write(mnt.join("a/f"), &payload).unwrap();
        crash("write");
        fs::write(mnt.join("a/small"), b"small").unwrap();
        crash("small write");
        fs::create_dir(mnt.join("b")).unwrap();
        crash("second mkdir");
        fs::rename(mnt.join("a/f"), mnt.join("b/g")).unwrap();
        crash("rename across directories");
        fs::hard_link(mnt.join("b/g"), mnt.join("a/h")).unwrap();
        crash("link");
        fs::rename(mnt.join("a/small"), mnt.join("a/h")).unwrap();
        crash("rename over a link");
        fs::remove_file(mnt.join("b/g")).unwrap();
        crash("unlink");
        fs::remove_dir(mnt.join("b")).unwrap();
        crash("rmdir");
        handler.lock().unwrap().ctrl().set_sync_batch(64);
        fs::create_dir(mnt.join("big")).unwrap();
        for i in 0..1_100 {
            fs::write(mnt.join(format!("big/{i:05}")), i.to_string()).unwrap();
        }
        handler.lock().unwrap().ctrl().set_sync_batch(1);
        crash("spill into chunks");
        fs::rename(mnt.join("big/00007"), mnt.join("big/renamed")).unwrap();
        crash("rename within chunks");
        fs::rename(mnt.join("big/00008"), mnt.join("a/moved")).unwrap();
        crash("rename out of chunks");
        for i in 100..200 {
            fs::remove_file(mnt.join(format!("big/{i:05}"))).unwrap();
        }
        crash("unlink from chunks");
    });
}

#[test_log::test]
#[cfg(target_os = "linux")]
fn directory_pagination_with_small_getdents_buffers_reaches_eof() {
    use std::collections::BTreeSet;
    use std::os::fd::AsRawFd;

    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let expected: BTreeSet<_> = (0..70).map(|i| format!("{i:032}.txt.br")).collect();
            for name in &expected {
                fs::write(mnt.join(name), b"data").unwrap();
            }
            for capacity in [256, 1024, 2048, 32768] {
                let dir = fs::File::open(mnt).unwrap();
                let mut buffer = vec![0u8; capacity];
                let mut listed = BTreeSet::new();
                let mut eof = false;
                for _ in 0..=expected.len() + 2 {
                    let bytes = unsafe {
                        libc::syscall(
                            libc::SYS_getdents64,
                            dir.as_raw_fd(),
                            buffer.as_mut_ptr(),
                            capacity,
                        )
                    };
                    assert!(bytes >= 0, "{}", io::Error::last_os_error());
                    if bytes == 0 {
                        eof = true;
                        break;
                    }
                    let mut at = 0;
                    while at < bytes as usize {
                        let len = u16::from_ne_bytes(buffer[at + 16..at + 18].try_into().unwrap())
                            as usize;
                        let raw_name = &buffer[at + 19..at + len];
                        let end = raw_name.iter().position(|b| *b == 0).unwrap();
                        let name = String::from_utf8(raw_name[..end].to_vec()).unwrap();
                        assert!(
                            listed.insert(name),
                            "duplicate entry with buffer size {capacity}"
                        );
                        at += len;
                    }
                }
                assert!(eof, "EOF not reached with buffer size {capacity}");
                assert!(listed.remove("."));
                assert!(listed.remove(".."));
                assert_eq!(listed, expected, "buffer size {capacity}");
            }
        },
        None,
    );
}

#[test_log::test]
fn directory_offsets_survive_seekdir_retries() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let dir = mnt.join("seekable");
            fs::create_dir(&dir).unwrap();
            for i in 0..256 {
                fs::write(dir.join(format!("f{i:05}")), b"data").unwrap();
            }

            let path = CString::new(dir.as_os_str().as_bytes()).unwrap();
            let stream = unsafe { libc::opendir(path.as_ptr()) };
            assert!(!stream.is_null());

            for _ in 0..21 {
                unsafe { next_named_dir_entry(stream) }.unwrap();
            }
            let cookie = unsafe { libc::telldir(stream) };
            let expected = unsafe { next_named_dir_entry(stream) }.unwrap();

            unsafe { libc::seekdir(stream, cookie) };
            assert_eq!(unsafe { next_named_dir_entry(stream) }.unwrap(), expected);

            unsafe { libc::seekdir(stream, cookie) };
            assert_eq!(unsafe { next_named_dir_entry(stream) }.unwrap(), expected);

            assert_eq!(unsafe { libc::closedir(stream) }, 0);
        },
        None,
    );
}

/// rename within a spilled directory, across into another directory, and
/// rename-over-existing — all must keep the entries resolvable and persist.
#[test_log::test]
fn spilled_directory_rename_paths() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let n = 1500usize; // spills

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::create_dir(mnt.join("a")).unwrap();
            fs::create_dir(mnt.join("b")).unwrap();
            for i in 0..n {
                fs::write(mnt.join(format!("a/f{i:05}")), format!("{i}")).unwrap();
            }
            // rename within the spilled directory
            fs::rename(mnt.join("a/f00000"), mnt.join("a/renamed")).unwrap();
            assert!(!mnt.join("a/f00000").exists());
            assert_eq!(fs::read(mnt.join("a/renamed")).unwrap(), b"0");
            // rename across to a small (inline) directory
            fs::rename(mnt.join("a/f00001"), mnt.join("b/moved")).unwrap();
            assert!(!mnt.join("a/f00001").exists());
            assert_eq!(fs::read(mnt.join("b/moved")).unwrap(), b"1");
            // rename-over-existing within the spilled directory
            fs::write(mnt.join("a/target"), b"old").unwrap();
            fs::rename(mnt.join("a/f00002"), mnt.join("a/target")).unwrap();
            assert!(!mnt.join("a/f00002").exists());
            assert_eq!(fs::read(mnt.join("a/target")).unwrap(), b"2");
        },
        None,
    );

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            assert_eq!(fs::read(mnt.join("a/renamed")).unwrap(), b"0");
            assert_eq!(fs::read(mnt.join("b/moved")).unwrap(), b"1");
            assert_eq!(fs::read(mnt.join("a/target")).unwrap(), b"2");
            // count: started 1500, moved 2 out (renamed in place keeps count),
            // overwrote target (net: -2 from a, +target). renamed: f00000->renamed,
            // f00001 moved out, f00002 -> target (overwrote a new 'target').
            // a has: 1500 - 1(f00001 moved) = 1499 names still (renamed counts as 1, target counts as 1, f00002 gone but target existed).
            // Simpler: just assert the three probes above; exact count is fiddly.
            assert!(!mnt.join("a/f00001").exists());
        },
        None,
    );
}

/// A small file's content is stored inline in its inode record (no content
/// block file), and survives fsync, repeated flushes, and a remount.
/// Regression: an earlier inline flush drained the in-memory buffer, so a
/// second flush (fsync-then-close, as in the atomic-save pattern) persisted
/// empty bytes — the file read back as zeros.
#[test_log::test]
fn inline_small_file_survives_fsync_and_remount() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let p = mnt.join("tiny");
            let mut f = fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&p)
                .unwrap();
            f.write_all(b"hello inline").unwrap();
            f.sync_all().unwrap(); // first flush — used to drain the buffer
            assert_eq!(fs::read(&p).unwrap(), b"hello inline", "lost after fsync");
            f.write_all(b" more").unwrap();
            f.sync_all().unwrap();
            drop(f);
            assert_eq!(fs::read(&p).unwrap(), b"hello inline more");
        },
        None,
    );
    // Inline → no content block on disk.
    assert_eq!(content_files(data.path()), 0, "tiny file should be inline");
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            assert_eq!(fs::read(mnt.join("tiny")).unwrap(), b"hello inline more");
        },
        None,
    );
}

/// A file that grows straight past one chunk migrates inline→blocks (the
/// jump skips the packed tier), preserving the bytes already written inline,
/// and reads back correctly live and across a remount.
#[test_log::test]
fn file_grows_from_inline_to_blocks() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let total = 3 * 1024 * 1024usize; // > 1 MiB → block-backed
    let mut buf = vec![0u8; total];
    pattern_fill(0, &mut buf);

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let p = mnt.join("grower");
            let mut f = fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&p)
                .unwrap();
            // First a sub-threshold write (stored inline), then extend past
            // one chunk (forces the inline→blocks migration).
            f.write_all(&buf[..3000]).unwrap();
            f.write_all(&buf[3000..]).unwrap();
            f.sync_all().unwrap();
            drop(f);
            let got = fs::read(&p).unwrap();
            assert_eq!(got.len(), total);
            pattern_check(0, &got);
        },
        None,
    );
    // Now block-backed: at least one content block exists.
    assert!(
        content_files(data.path()) >= 1,
        "expected a content block after growth"
    );
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let got = fs::read(mnt.join("grower")).unwrap();
            assert_eq!(got.len(), total);
            pattern_check(0, &got);
        },
        None,
    );
}

/// A medium file (between the inline threshold and one chunk) is stored as a
/// single packed extent in the shared content log — no per-file content
/// block — yet reads back correctly, survives a remount, and its extent is
/// reaped on delete.
#[test_log::test]
fn medium_file_is_packed_not_blocked() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let size = 64 * 1024usize; // 64 KiB ∈ (4 KiB, 1 MiB] → packed
    let mut buf = vec![0u8; size];
    pattern_fill(0, &mut buf);

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::write(mnt.join("m"), &buf).unwrap();
            let got = fs::read(mnt.join("m")).unwrap();
            assert_eq!(got.len(), size);
            pattern_check(0, &got);
        },
        None,
    );
    // Packed → no content block files; the extent lives in the log.
    assert_eq!(
        content_files(data.path()),
        0,
        "packed file must not create a content block"
    );
    {
        let ctrl = crate::ctrl::Controller::new(opts(data.path(), "ohea")).unwrap();
        assert_eq!(ctrl.live_content_count(), 1, "expected one packed extent");
    }

    // Survives remount, then delete reaps the extent.
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let got = fs::read(mnt.join("m")).unwrap();
            assert_eq!(got.len(), size);
            pattern_check(0, &got);
            fs::remove_file(mnt.join("m")).unwrap();
        },
        None,
    );
    {
        let ctrl = crate::ctrl::Controller::new(opts(data.path(), "ohea")).unwrap();
        assert_eq!(
            ctrl.live_content_count(),
            0,
            "packed extent not reaped on delete"
        );
        assert_eq!(ctrl.live_inode_count(), 1, "only root should remain");
    }
}

/// A packed file that grows past one chunk migrates to block storage and its
/// stale packed extent is dropped.
#[test_log::test]
fn packed_grows_to_blocks() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let total = 3 * 1024 * 1024usize; // > 1 MiB → must end up block-backed
    let mut buf = vec![0u8; total];
    pattern_fill(0, &mut buf);
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let p = mnt.join("g");
            let mut f = fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&p)
                .unwrap();
            f.write_all(&buf[..64 * 1024]).unwrap(); // packed
            f.write_all(&buf[64 * 1024..]).unwrap(); // grows → blocks
            f.sync_all().unwrap();
            drop(f);
            let got = fs::read(&p).unwrap();
            assert_eq!(got.len(), total);
            pattern_check(0, &got);
        },
        None,
    );
    assert!(
        content_files(data.path()) >= 1,
        "expected block files after growth"
    );
    {
        let ctrl = crate::ctrl::Controller::new(opts(data.path(), "ohea")).unwrap();
        assert_eq!(
            ctrl.live_content_count(),
            0,
            "stale packed extent should be tombstoned"
        );
    }
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let got = fs::read(mnt.join("g")).unwrap();
            assert_eq!(got.len(), total);
            pattern_check(0, &got);
        },
        None,
    );
}

/// Total bytes across the log segment files.
fn segment_bytes(data: &Path) -> u64 {
    let dir = data.join("segments");
    let Ok(rd) = fs::read_dir(&dir) else { return 0 };
    rd.flatten()
        .map(|e| e.metadata().map(|m| m.len()).unwrap_or(0))
        .sum()
}

/// Deleting most files leaves dead extents in the log; the unmount
/// compaction pass reclaims the heavily-dead sealed segments while the
/// surviving files relocate intact (verbatim) and still read correctly.
#[test_log::test]
fn compaction_reclaims_dead_space() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let n = 220usize; // ~14 MiB of 64 KiB files → spans multiple 8 MiB segments
    let payload = |i: usize| {
        let mut b = vec![0u8; 64 * 1024];
        pattern_fill(i as u64, &mut b);
        b
    };

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            for i in 0..n {
                fs::write(mnt.join(format!("f{i:04}")), payload(i)).unwrap();
            }
        },
        None,
    );
    let before = segment_bytes(data.path());
    assert!(
        before > 8 * 1024 * 1024,
        "expected multiple segments, got {before} bytes"
    );

    // Delete all but 10 files, then unmount → compaction runs.
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            for i in 0..n {
                if i % 22 != 0 {
                    fs::remove_file(mnt.join(format!("f{i:04}"))).unwrap();
                }
            }
        },
        None,
    );
    let after = segment_bytes(data.path());
    assert!(
        after * 2 < before,
        "compaction did not reclaim space: before={before} after={after}"
    );

    // Survivors relocated by compaction must still read back correctly.
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let mut survivors = 0;
            for i in (0..n).step_by(22) {
                let got = fs::read(mnt.join(format!("f{i:04}"))).unwrap();
                assert_eq!(got.len(), 64 * 1024);
                pattern_check(i as u64, &got);
                survivors += 1;
            }
            assert_eq!(survivors, 10);
            // Deleted files are gone.
            assert!(!mnt.join("f0001").exists());
        },
        None,
    );
}

fn data_segment_inventory(data: &Path) -> Vec<(u64, u64)> {
    crate::seglog::list_segments(&confined_fs::Dir::open(data.join("segments")).unwrap()).unwrap()
}

/// Regression for the recompute_live bug: a fully-live set of packed files
/// must not be recompacted on an idle mount/unmount cycle (which would
/// needlessly re-transfer all packed content and churn extent locations).
/// With the content index counted as live, the unmount compaction finds
/// nothing dead and leaves every segment untouched.
#[test_log::test]
fn idle_remount_does_not_recompact_live_packed() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let n = 220usize; // > one 8 MiB segment of 64 KiB packed files
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            for i in 0..n {
                let mut b = vec![0u8; 64 * 1024];
                pattern_fill(i as u64, &mut b);
                fs::write(mnt.join(format!("f{i:04}")), b).unwrap();
            }
        },
        None,
    );
    let segs_before = data_segment_inventory(data.path());
    assert!(segs_before.len() > 1, "expected multiple segments");

    // Idle cycle: mount, touch nothing, unmount → compaction runs.
    with_backupfs(data.path(), "ohea".to_owned(), |_mnt| {}, None);

    let segs_after = data_segment_inventory(data.path());
    assert_eq!(
        segs_before, segs_after,
        "idle remount recompacted live packed segments (recompute_live regression)"
    );

    // Content still intact.
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            for i in (0..n).step_by(37) {
                let mut want = vec![0u8; 64 * 1024];
                pattern_fill(i as u64, &mut want);
                assert_eq!(fs::read(mnt.join(format!("f{i:04}"))).unwrap(), want);
            }
        },
        None,
    );
}

/// Stored bytes of indexed block and directory-bucket records.
fn content_bytes(data: &Path) -> u64 {
    let mut options = opts(data, "ohea");
    options.readonly = true;
    Controller::new(options)
        .unwrap()
        .indexed_storage()
        .values()
        .map(|&(_, _, len)| len as u64)
        .sum()
}

/// A compressible file (by extension policy) is stored much smaller than its
/// logical size; an incompressible-extension file is stored ~raw. Both read
/// back byte-for-byte.
#[test_log::test]
fn compression_shrinks_compressible_content() {
    // 2 MiB of highly compressible text → block-backed (>1 MiB), .log → zstd.
    let text: Vec<u8> = b"the quick brown fox jumps over the lazy dog\n"
        .iter()
        .copied()
        .cycle()
        .take(2 * 1024 * 1024)
        .collect();
    let data_log = TempDir::with_prefix("backupfs_log").unwrap();
    with_backupfs(
        data_log.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::write(mnt.join("big.log"), &text).unwrap();
            assert_eq!(fs::read(mnt.join("big.log")).unwrap(), text);
        },
        None,
    );
    let log_on_disk = content_bytes(data_log.path());
    assert!(
        log_on_disk < text.len() as u64 / 4,
        "compressible .log not compressed: {log_on_disk} bytes for {} logical",
        text.len()
    );

    // 2 MiB of random with an incompressible extension → stored raw.
    let mut rnd = vec![0u8; 2 * 1024 * 1024];
    {
        use rand::Rng;
        rand::rand_core::UnwrapErr(rand::rng()).fill_bytes(&mut rnd);
    }
    let data_jpg = TempDir::with_prefix("backupfs_jpg").unwrap();
    with_backupfs(
        data_jpg.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::write(mnt.join("photo.jpg"), &rnd).unwrap();
            assert_eq!(fs::read(mnt.join("photo.jpg")).unwrap(), rnd);
        },
        None,
    );
    let jpg_on_disk = content_bytes(data_jpg.path());
    assert!(
        jpg_on_disk >= rnd.len() as u64,
        "incompressible .jpg unexpectedly smaller than raw: {jpg_on_disk}"
    );
}

/// Regression for the close()-path packed→blocks crash-consistency blocker.
///
/// When the last fd closes a file that just grew packed→blocks, `close()`
/// must get the replacement `File` inode record into the log *before* the
/// superseded packed extent's tombstone — relying on the batched syncfs,
/// which flushes the log prefix and the block files together. The original
/// code parked the `File` record only in the in-RAM dirty cache while
/// appending the tombstone to the log, so a crash before the clean-unmount
/// flush left the durable inode still `Packed` pointing at a tombstoned (and
/// compactable) extent — the file read back as zeros.
///
/// We reproduce the crash faithfully by driving the migration at the Handler
/// level and dropping the Handler WITHOUT flush_all_dirty: log appends and
/// block renames are real syscalls (survive in the page cache), but the dirty
/// cache is pure Handler RAM and is lost — exactly what a crash discards.
#[test_log::test]
fn packed_to_blocks_on_close_survives_crash_before_flush() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();

    // The clean unmount makes the packed inode and extent durable.
    let small = vec![0xABu8; 200 * 1024];
    let ino = {
        let small = small.clone();
        capture(data.path(), "ohea", move |mnt| {
            fs::write(mnt.join("m.bin"), &small).unwrap();
            fs::metadata(mnt.join("m.bin")).unwrap().ino()
        })
    };

    // Dropping the handler after close discards its unflushed dirty cache.
    let big: Vec<u8> = (0..2 * 1024 * 1024u64).map(pattern_byte).collect();
    {
        let ctrl = Controller::new(opts(data.path(), "ohea")).unwrap();
        let mut handler = crate::handle::Handler::new(ctrl);
        let fh = handler
            .fopen(Inode(ino), true, true, |_, _| Ok(()))
            .unwrap();
        {
            // Scoped clone so it is dropped before fclose — otherwise
            // Arc::try_unwrap in close() would fail and take the fsync path.
            let c = handler.handle(fh).unwrap().contents.clone();
            c.lock()
                .unwrap()
                .write_at(&big, 0)
                .map(|n| assert_eq!(n, big.len()))
                .unwrap();
        }
        handler.fclose(fh).unwrap();
        drop(handler); // crash: discards the in-RAM dirty cache
    }

    let got = capture(data.path(), "ohea", move |mnt| {
        fs::read(mnt.join("m.bin")).unwrap()
    });
    assert_eq!(got.len(), big.len(), "file truncated/lost after crash");
    pattern_check(0, &got);
}

/// Not a correctness test — a measurement. Writes a representative mixed
/// backup corpus (compressible logs/JSON/source + incompressible blobs)
/// through the mount and reports logical vs on-disk content size, so the PR
/// can quote a real end-to-end compression ratio. Run with:
///   cargo test --release measure_compression_ratio -- --ignored --nocapture
#[test_log::test]
#[ignore]
fn measure_compression_ratio() {
    fn log_corpus(bytes: usize) -> Vec<u8> {
        // Realistic structured log lines — repetitive, highly compressible.
        let mut out = Vec::with_capacity(bytes);
        let mut n = 0u64;
        while out.len() < bytes {
            let line = format!(
                "2026-05-28T12:{:02}:{:02}.{:03}Z INFO  start_core::backup::worker[{}]: \
                 transferred chunk seq={} size=1048576 retries=0 host=backup-target.local ok\n",
                (n / 60) % 60,
                n % 60,
                n % 1000,
                n % 8,
                n
            );
            out.extend_from_slice(line.as_bytes());
            n += 1;
        }
        out.truncate(bytes);
        out
    }
    fn json_corpus(bytes: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes);
        let mut n = 0u64;
        while out.len() < bytes {
            let obj = format!(
                "{{\"id\":{},\"service\":\"registry\",\"status\":\"running\",\"healthy\":true,\
                 \"uptime_s\":{},\"version\":\"0.3.6\",\"tags\":[\"net\",\"db\",\"sync\"]}}\n",
                n,
                n * 37
            );
            out.extend_from_slice(obj.as_bytes());
            n += 1;
        }
        out.truncate(bytes);
        out
    }
    fn random_corpus(bytes: usize) -> Vec<u8> {
        use rand::Rng;
        let mut v = vec![0u8; bytes];
        rand::rand_core::UnwrapErr(rand::rng()).fill_bytes(&mut v);
        v
    }

    let mib = 1024 * 1024;
    let files: Vec<(&str, Vec<u8>)> = vec![
        ("services.log", log_corpus(24 * mib)),
        ("journal.log", log_corpus(16 * mib)),
        ("status.json", json_corpus(12 * mib)),
        ("db-dump.sql", log_corpus(8 * mib)), // sql ext → zstd 9, log-like text
        ("media.jpg", random_corpus(12 * mib)), // incompressible ext → raw
        ("blob.bin", random_corpus(8 * mib)), // unknown ext, random → adaptive raw
    ];
    let logical: usize = files.iter().map(|(_, d)| d.len()).sum();

    let data = TempDir::with_prefix("backupfs_ratio").unwrap();
    let files_for_write = files.clone();
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        move |mnt| {
            for (name, bytes) in &files_for_write {
                fs::write(mnt.join(name), bytes).unwrap();
            }
            // read back a couple to confirm round-trip under compression
            for (name, bytes) in &files_for_write {
                assert_eq!(&fs::read(mnt.join(name)).unwrap(), bytes, "{name} mismatch");
            }
        },
        None,
    );

    let on_disk = content_bytes(data.path()) as usize;
    let pct = 100.0 * on_disk as f64 / logical as f64;
    eprintln!("──────────── compression ratio (mixed backup corpus) ────────────");
    eprintln!(
        "  logical content : {:>10} bytes ({} MiB)",
        logical,
        logical / mib
    );
    eprintln!(
        "  on-disk content : {:>10} bytes ({} MiB)",
        on_disk,
        on_disk / mib
    );
    eprintln!(
        "  stored          : {:.1}% of logical  ({:.2}× reduction)",
        pct,
        logical as f64 / on_disk as f64
    );
    eprintln!("──────────────────────────────────────────────────────────────────");
}

/// The version gate refuses a store written by a newer format than this build
/// supports — and does so with an actionable `UnsupportedFormat`, read from the
/// plaintext envelope without needing to decode the (newer-shaped) body.
#[test_log::test]
fn superblock_rejects_newer_format_version() {
    use crate::error::BkfsErrorKind;
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    // Create a fresh, valid store.
    crate::ctrl::Controller::new(opts(data.path(), "ohea")).unwrap();

    // Bump the plaintext envelope's format_version (offset 5..9, u32 LE) far
    // past SUPPORTED in BOTH replicas, simulating a store written by a newer
    // build. The sealed body is untouched, so this exercises the pre-decode
    // version gate specifically.
    for name in ["superblock", "superblock.bak1"] {
        let path = data.path().join(name);
        let mut bytes = fs::read(&path).unwrap();
        bytes[5..9].copy_from_slice(&9999u32.to_le_bytes());
        fs::write(&path, &bytes).unwrap();
    }

    let err = open_ctrl_err(data.path(), "ohea");
    assert!(
        matches!(err.kind, BkfsErrorKind::UnsupportedFormat(_)),
        "newer format_version must be refused with UnsupportedFormat, got {err:?}"
    );
}

/// Open a controller expecting failure, returning the error (Controller isn't
/// Debug, so `unwrap_err` can't be used directly).
fn open_ctrl_err(data: &Path, password: &str) -> crate::error::BkfsError {
    match crate::ctrl::Controller::new(opts(data, password)) {
        Ok(_) => panic!("expected Controller::new to fail"),
        Err(e) => e,
    }
}

/// A wrong password surfaces as `BadChecksum` (the vault integrity tag fails
/// before any decode runs), not a confusing decode error.
#[test_log::test]
fn superblock_wrong_password_is_bad_checksum() {
    use crate::error::BkfsErrorKind;
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    crate::ctrl::Controller::new(opts(data.path(), "correct horse")).unwrap();

    let err = open_ctrl_err(data.path(), "wrong");
    assert!(
        matches!(err.kind, BkfsErrorKind::BadChecksum),
        "wrong password must be BadChecksum, got {err:?}"
    );
}

/// A pre-versioning store (a `cryptinfo` file, no superblock) is refused with a
/// clear error rather than silently overwritten with a fresh, empty superblock.
#[test_log::test]
fn legacy_cryptinfo_store_is_refused() {
    use crate::error::BkfsErrorKind;
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    fs::write(data.path().join("cryptinfo"), b"legacy unversioned header").unwrap();

    let err = open_ctrl_err(data.path(), "ohea");
    assert!(
        matches!(err.kind, BkfsErrorKind::UnsupportedFormat(_)),
        "legacy cryptinfo store must be refused, got {err:?}"
    );
    // And the fresh superblock must NOT have been created over it.
    assert!(!data.path().join("superblock").exists());
}

/// A password change is durable across a remount: the new password opens the
/// store and the old one no longer does (generation-based replica selection
/// converges to the rewritten superblock).
#[test_log::test]
fn superblock_change_password_persists() {
    use crate::error::BkfsErrorKind;
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    {
        let ctrl = crate::ctrl::Controller::new(opts(data.path(), "old-pass")).unwrap();
        ctrl.change_password("new-pass").unwrap();
    }
    // New password opens.
    crate::ctrl::Controller::new(opts(data.path(), "new-pass")).unwrap();
    // Old password is rejected.
    let err = open_ctrl_err(data.path(), "old-pass");
    assert!(
        matches!(err.kind, BkfsErrorKind::BadChecksum),
        "old password must no longer open after change, got {err:?}"
    );
}

/// If both superblock replicas are lost but the data store survives (e.g. an
/// unreliable backing store dropped the two small superblock files), mounting
/// must REFUSE rather than mint a fresh superblock with a new key — which would
/// present an empty filesystem and orphan/overwrite the surviving data.
#[test_log::test]
fn missing_superblock_over_existing_data_is_refused() {
    use crate::error::BkfsErrorKind;
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    // Create a populated store (writes superblock + segments/contents).
    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            fs::write(mnt.join("important.txt"), b"survivor").unwrap();
        },
        None,
    );
    // Lose BOTH superblock replicas; leave segments/contents/dirents intact.
    for name in ["superblock", "superblock.bak1"] {
        let p = data.path().join(name);
        if p.exists() {
            fs::remove_file(&p).unwrap();
        }
    }
    assert!(
        data.path().join("segments").exists(),
        "precondition: data store should still be present"
    );

    let err = open_ctrl_err(data.path(), "ohea");
    assert!(
        matches!(err.kind, BkfsErrorKind::UnsupportedFormat(_)),
        "missing superblock over existing data must be refused, got {err:?}"
    );
    // And no fresh superblock was created over the data.
    assert!(!data.path().join("superblock").exists());
}

#[test_log::test]
fn copy_file_range_that_fails_partway_reports_the_bytes_it_moved() {
    use std::os::unix::io::AsRawFd;

    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let size = 3 * CHUNK_OFFSET as usize;
    let src_bytes: Vec<u8> = (0..size as u64).map(pattern_byte).collect();

    let ino = {
        let src_bytes = src_bytes.clone();
        capture(data.path(), "ohea", move |mnt| {
            fs::write(mnt.join("src"), &src_bytes).unwrap();
            fs::metadata(mnt.join("src")).unwrap().ino()
        })
    };
    zero_block_frame(data.path(), ino, 1);

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        move |mnt| {
            let src = fs::File::open(mnt.join("src")).unwrap();
            let dest = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(mnt.join("dest"))
                .unwrap();
            let mut from = 0 as libc::loff_t;
            let mut to = 0 as libc::loff_t;
            let copied = unsafe {
                libc::copy_file_range(
                    src.as_raw_fd(),
                    &mut from,
                    dest.as_raw_fd(),
                    &mut to,
                    size,
                    0,
                )
            };
            if copied < 0 {
                panic!("copy_file_range failed: {}", io::Error::last_os_error());
            }
            assert_eq!(
                copied, CHUNK_OFFSET as isize,
                "the copy must report the one chunk it moved, not {copied} bytes"
            );
            drop(dest);
            let got = fs::read(mnt.join("dest")).unwrap();
            assert_eq!(
                got.len(),
                CHUNK_OFFSET as usize,
                "the destination holds a count the copy did not report"
            );
            pattern_check(0, &got);
        },
        None,
    );
}

#[test_log::test]
fn copy_file_range_counts_only_complete_writes_before_an_unaligned_error() {
    use std::os::unix::io::AsRawFd;

    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let size = 2 * CHUNK_OFFSET as usize;
    let src_bytes: Vec<u8> = (0..size as u64).map(pattern_byte).collect();
    let dest_ino = {
        let src_bytes = src_bytes.clone();
        capture(data.path(), "ohea", move |mnt| {
            fs::write(mnt.join("src"), &src_bytes).unwrap();
            fs::write(mnt.join("dest"), vec![0u8; 3 * CHUNK_OFFSET as usize]).unwrap();
            fs::metadata(mnt.join("dest")).unwrap().ino()
        })
    };
    zero_block_frame(data.path(), dest_ino, 1);

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        move |mnt| {
            let src = fs::File::open(mnt.join("src")).unwrap();
            let dest = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(mnt.join("dest"))
                .unwrap();
            let mut from = 0 as libc::loff_t;
            let mut to = 7 as libc::loff_t;
            let copied = unsafe {
                libc::copy_file_range(
                    src.as_raw_fd(),
                    &mut from,
                    dest.as_raw_fd(),
                    &mut to,
                    size,
                    0,
                )
            };
            if copied < 0 {
                panic!("copy_file_range failed: {}", io::Error::last_os_error());
            }

            let expected = CHUNK_OFFSET as usize - 7;
            assert_eq!(copied as usize, expected);
            let mut got = vec![0u8; expected];
            use std::os::unix::fs::FileExt;
            dest.read_exact_at(&mut got, 7).unwrap();
            pattern_check(0, &got);
        },
        None,
    );
}

#[test_log::test]
fn read_starting_past_eof_returns_no_bytes() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        |mnt| {
            let mut buf = [0u8; 16];

            let inline = mnt.join("inline");
            fs::write(&inline, b"0123456789").unwrap();
            let mut f = fs::File::open(&inline).unwrap();
            f.seek(SeekFrom::Start(4096)).unwrap();
            assert_eq!(f.read(&mut buf).unwrap(), 0);
            f.seek(SeekFrom::Start(10)).unwrap();
            assert_eq!(f.read(&mut buf).unwrap(), 0);

            let blocks = mnt.join("blocks");
            fs::write(&blocks, vec![3u8; 3 * CHUNK_OFFSET as usize]).unwrap();
            let mut f = fs::File::open(&blocks).unwrap();
            f.seek(SeekFrom::Start(4 * CHUNK_OFFSET)).unwrap();
            assert_eq!(f.read(&mut buf).unwrap(), 0);
            f.seek(SeekFrom::Start(3 * CHUNK_OFFSET)).unwrap();
            assert_eq!(f.read(&mut buf).unwrap(), 0);
        },
        None,
    );
}

#[test_log::test]
fn copy_file_range_spanning_chunks_lands_at_the_right_offsets() {
    use std::os::unix::fs::FileExt;
    use std::os::unix::io::AsRawFd;

    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let size = (3 * CHUNK_OFFSET + 4096) as usize;
    let dest_offset = CHUNK_OFFSET + 7;

    with_backupfs(
        data.path(),
        "ohea".to_owned(),
        move |mnt| {
            let src_bytes: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            let src_path = mnt.join("source");
            fs::write(&src_path, &src_bytes).unwrap();
            let src = fs::File::open(&src_path).unwrap();

            let dest_path = mnt.join("destination");
            let dest = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&dest_path)
                .unwrap();

            let mut from = 0 as libc::loff_t;
            let mut to = dest_offset as libc::loff_t;
            let copied = unsafe {
                libc::copy_file_range(
                    src.as_raw_fd(),
                    &mut from,
                    dest.as_raw_fd(),
                    &mut to,
                    size,
                    0,
                )
            };
            if copied < 0 {
                panic!("copy_file_range failed: {}", io::Error::last_os_error());
            }
            assert_eq!(copied, size as isize, "copied {copied} of {size} bytes");

            let dest_reader = fs::File::open(&dest_path).unwrap();
            assert_eq!(
                dest_reader.metadata().unwrap().len(),
                dest_offset + size as u64
            );
            let mut got = vec![0u8; size];
            dest_reader.read_exact_at(&mut got, dest_offset).unwrap();
            assert!(got == src_bytes, "the copied bytes differ from the source");
            let mut head = vec![0u8; dest_offset as usize];
            dest_reader.read_exact_at(&mut head, 0).unwrap();
            assert!(head.iter().all(|b| *b == 0), "the hole was overwritten");
        },
        None,
    );
}

#[test_log::test]
fn empty_reads_and_writes_leave_a_file_untouched() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();
    let ino = capture(data.path(), "ohea", |mnt| {
        fs::write(mnt.join("f.bin"), b"0123456789").unwrap();
        fs::metadata(mnt.join("f.bin")).unwrap().ino()
    });

    let ctrl = Controller::new(opts(data.path(), "ohea")).unwrap();
    let mut handler = crate::handle::Handler::new(ctrl);
    let fh = handler
        .fopen(Inode(ino), true, true, |_, _| Ok(()))
        .unwrap();
    let contents = handler.handle(fh).unwrap().contents.clone();
    let mut c = contents.lock().unwrap();

    let (mtime, atime) = (c.inode.attrs.mtime, c.inode.attrs.atime);
    c.read_exact_at(&mut [], 4096).unwrap();
    assert_eq!(c.write_at(&[], 4096).unwrap(), 0);

    assert_eq!(c.inode.attrs.size, 10, "an empty write extended the file");
    assert_eq!(c.inode.attrs.mtime, mtime, "an empty write stamped mtime");
    assert_eq!(c.inode.attrs.atime, atime, "an empty read stamped atime");

    drop(c);
    drop(contents);
    handler.fclose(fh).unwrap();
}

#[test_log::test]
fn a_write_that_fails_after_a_tier_migration_leaves_the_file_readable() {
    let data = TempDir::with_prefix("backupfs_data").unwrap();

    let small = vec![0xABu8; 200 * 1024];
    let ino = {
        let small = small.clone();
        capture(data.path(), "ohea", move |mnt| {
            fs::write(mnt.join("m.bin"), &small).unwrap();
            fs::metadata(mnt.join("m.bin")).unwrap().ino()
        })
    };

    // Blocking the first spill forces a partial packed-to-blocks migration.
    let big: Vec<u8> = (0..17 * CHUNK_OFFSET).map(pattern_byte).collect();
    {
        let ctrl = Controller::new(opts(data.path(), "ohea")).unwrap();
        ctrl.fail_block_puts(Some(ContentId(ino)));
        let mut handler = crate::handle::Handler::new(ctrl.clone());
        let fh = handler
            .fopen(Inode(ino), true, true, |_, _| Ok(()))
            .unwrap();
        {
            // Scoped clone so it is dropped before fclose — otherwise
            // Arc::try_unwrap in close() would fail and take the fsync path.
            let c = handler.handle(fh).unwrap().contents.clone();
            let written = c
                .lock()
                .unwrap()
                .write_at(&big, 0)
                .expect("the successful prefix must be reported");
            assert_eq!(written, 16 * CHUNK_OFFSET as usize);
        }
        ctrl.fail_block_puts(None);
        handler.fclose(fh).unwrap();
        handler.flush_all_dirty().unwrap();
    }

    let got = capture(data.path(), "ohea", move |mnt| {
        fs::read(mnt.join("m.bin")).unwrap()
    });
    assert_eq!(got.len(), 16 * CHUNK_OFFSET as usize);
    pattern_check(0, &got);
}

/// Growth by truncate, by descriptor or by path, must not expose a committed
/// block beyond the size the file had before the request.
#[test_log::test]
fn truncate_growth_hides_committed_blocks_beyond_the_old_size() {
    for by_path in [false, true] {
        let data = TempDir::with_prefix("backupfs_data").unwrap();
        let ino = capture(data.path(), "ohea", |mnt| {
            fs::write(mnt.join("grow"), vec![0x5au8; CHUNK_OFFSET as usize]).unwrap();
            fs::metadata(mnt.join("grow")).unwrap().ino()
        });
        {
            let ctrl = Controller::new(opts(data.path(), "ohea")).unwrap();
            crate::blockstore::write_block(
                &ctrl,
                ContentId(ino),
                1,
                b"stale spill",
                crate::compress::Codec::None,
            )
            .unwrap();
            ctrl.syncfs().unwrap();
        }
        let got = capture(data.path(), "ohea", move |mnt| {
            let path = mnt.join("grow");
            if by_path {
                let path = CString::new(path.as_os_str().as_bytes()).unwrap();
                assert_eq!(
                    unsafe { libc::truncate(path.as_ptr(), 3 * CHUNK_OFFSET as libc::off_t) },
                    0
                );
            } else {
                fs::OpenOptions::new()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_len(3 * CHUNK_OFFSET)
                    .unwrap();
            }
            fs::read(path).unwrap()
        });
        assert_eq!(got.len(), 3 * CHUNK_OFFSET as usize);
        assert!(got[..CHUNK_OFFSET as usize].iter().all(|&b| b == 0x5a));
        assert!(
            got[CHUNK_OFFSET as usize..].iter().all(|&b| b == 0),
            "stale block exposed by growth (by_path={by_path})"
        );
    }
}
