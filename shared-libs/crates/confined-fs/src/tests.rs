use std::io::Write;
use std::os::unix::fs::symlink;

use super::*;

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    outside: PathBuf,
}

fn fixture() -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("root");
    let outside = temp.path().join("outside");
    std::fs::create_dir_all(root.join("inner")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret"), b"server secret").unwrap();
    std::fs::write(root.join("inner/file"), b"stored").unwrap();
    Fixture {
        _temp: temp,
        root,
        outside,
    }
}

#[test]
fn reads_regular_files_beneath_the_root() {
    let f = fixture();
    let dir = Dir::open(&f.root).unwrap();
    assert_eq!(dir.read("inner/file").unwrap(), b"stored");
    assert_eq!(dir.metadata("inner").unwrap().kind, Kind::Dir);
    assert!(!dir.try_exists("missing").unwrap());
}

#[test]
fn refuses_a_linked_file() {
    let f = fixture();
    symlink(f.outside.join("secret"), f.root.join("link")).unwrap();
    let dir = Dir::open(&f.root).unwrap();
    assert!(dir.read("link").is_err());
    assert!(dir.open_file_rw("link").is_err());
    assert!(dir.open_or_create("link").is_err());
    assert_eq!(dir.metadata("link").unwrap().kind, Kind::Symlink);
}

#[test]
fn refuses_a_linked_directory_on_every_operation() {
    let f = fixture();
    symlink(&f.outside, f.root.join("linked")).unwrap();
    let dir = Dir::open(&f.root).unwrap();
    assert!(dir.read("linked/secret").is_err());
    assert!(dir.open_dir("linked").is_err());
    assert!(dir.read_dir("linked").is_err());
    assert!(dir.create_new("linked/created", 0).is_err());
    assert!(dir.create_dir_all("linked/sub").is_err());
    assert!(dir.remove_file("linked/secret").is_err());
    assert!(dir.rename("inner/file", "linked/moved").is_err());
    assert!(dir.rename("linked/secret", "stolen").is_err());
    assert_eq!(
        std::fs::read(f.outside.join("secret")).unwrap(),
        b"server secret"
    );
    assert_eq!(std::fs::read_dir(&f.outside).unwrap().count(), 1);
}

#[test]
fn refuses_paths_that_leave_the_root() {
    let f = fixture();
    symlink("../../outside", f.root.join("inner/up")).unwrap();
    let dir = Dir::open(&f.root).unwrap();
    assert!(dir.read("../outside/secret").is_err());
    assert!(dir.read("/etc/hostname").is_err());
    assert!(dir.read("inner/up/secret").is_err());
}

#[test]
fn refuses_non_regular_files() {
    let f = fixture();
    let fifo =
        std::ffi::CString::new(f.root.join("fifo").into_os_string().into_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let dir = Dir::open(&f.root).unwrap();
    let error = dir.read("fifo").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(dir.open_or_create("fifo").is_err());
    assert_eq!(dir.metadata("fifo").unwrap().kind, Kind::Other);
}

#[test]
fn remove_dir_all_unlinks_links_without_entering_them() {
    let f = fixture();
    symlink(&f.outside, f.root.join("inner/linked")).unwrap();
    symlink(&f.outside, f.root.join("top")).unwrap();
    let dir = Dir::open(&f.root).unwrap();
    dir.remove_dir_all("inner").unwrap();
    dir.remove_dir_all("top").unwrap();
    assert!(!f.root.join("inner").exists());
    assert!(!f.root.join("top").exists());
    assert_eq!(
        std::fs::read(f.outside.join("secret")).unwrap(),
        b"server secret"
    );
}

#[test]
fn checked_removal_stops_mid_tree_and_can_resume() {
    let f = fixture();
    let first = f.root.join("inner/file");
    let second = f.root.join("inner/second");
    std::fs::write(&second, b"stored").unwrap();
    let dir = Dir::open(&f.root).unwrap();
    let error = dir
        .remove_dir_all_checked("inner", || {
            if !first.exists() || !second.exists() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert_ne!(first.exists(), second.exists());
    dir.remove_dir_all("inner").unwrap();
    assert!(!f.root.join("inner").exists());
}

#[test]
fn creates_renames_and_lists() {
    let f = fixture();
    let dir = Dir::open(&f.root).unwrap();
    let nested = dir.create_dir_all("a/b").unwrap();
    nested
        .create_new("tmp", 0)
        .unwrap()
        .write_all(b"x")
        .unwrap();
    assert_eq!(
        dir.create_new("a/b/tmp", 0).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    dir.rename("a/b/tmp", "a/done").unwrap();
    dir.sync().unwrap();
    let mut names: Vec<_> = dir
        .read_dir("a")
        .unwrap()
        .into_iter()
        .map(|e| (e.name, e.kind))
        .collect();
    names.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        names,
        [("b".into(), Kind::Dir), ("done".into(), Kind::File)]
    );
    assert_eq!(dir.read("a/done").unwrap(), b"x");
    let pinned = Dir::open(nested.pinned_path()).unwrap();
    assert!(pinned.read_dir("").unwrap().is_empty());
}

#[test]
fn limited_read_returns_no_partial_contents() {
    let f = fixture();
    let dir = Dir::open(&f.root).unwrap();
    assert_eq!(dir.read_limited("inner/file", 6).unwrap(), b"stored");
    assert_eq!(
        dir.read_limited("inner/file", 5).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn replace_file_replaces_a_link_without_writing_through_it() {
    let f = fixture();
    symlink(f.outside.join("secret"), f.root.join("inner/linked")).unwrap();
    let dir = Dir::open(&f.root).unwrap();
    let owner = std::fs::metadata(&f.root).unwrap();
    use std::os::unix::fs::MetadataExt;
    dir.replace_file(
        "inner/linked",
        b"replaced",
        Some((owner.uid(), owner.gid())),
    )
    .unwrap();
    assert_eq!(dir.metadata("inner/linked").unwrap().kind, Kind::File);
    assert_eq!(dir.read("inner/linked").unwrap(), b"replaced");
    assert_eq!(
        std::fs::read(f.outside.join("secret")).unwrap(),
        b"server secret"
    );
    assert_eq!(dir.read_dir("inner").unwrap().len(), 2);
}
