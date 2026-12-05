use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, CWD, FileType, Mode, OFlags, ResolveFlags, Stat};

use crate::{Entry, Kind, Metadata};

pub(crate) type Fd = OwnedFd;

const RESOLVE: ResolveFlags = ResolveFlags::BENEATH
    .union(ResolveFlags::NO_SYMLINKS)
    .union(ResolveFlags::NO_MAGICLINKS);

pub(crate) fn open_root(path: &Path) -> io::Result<Fd> {
    Ok(rustix::fs::openat(
        CWD,
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?)
}

pub(crate) fn pinned_path(fd: &Fd) -> PathBuf {
    PathBuf::from(format!(
        "/proc/{}/fd/{}",
        std::process::id(),
        fd.as_raw_fd()
    ))
}

pub(crate) fn as_fd(fd: &Fd) -> std::os::fd::BorrowedFd<'_> {
    fd.as_fd()
}

pub(crate) fn dup(fd: &Fd) -> io::Result<Fd> {
    fd.try_clone()
}

fn resolve(dir: &Fd, rel: &Path, flags: OFlags, mode: Mode) -> io::Result<Fd> {
    let rel = if rel.as_os_str().is_empty() {
        Path::new(".")
    } else {
        rel
    };
    Ok(rustix::fs::openat2(
        dir,
        rel,
        flags | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        mode,
        RESOLVE,
    )?)
}

pub(crate) fn open_dir(dir: &Fd, rel: &Path) -> io::Result<Fd> {
    resolve(dir, rel, OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty())
}

pub(crate) fn open_regular(dir: &Fd, rel: &Path, write: bool) -> io::Result<File> {
    let located = resolve(dir, rel, OFlags::PATH, Mode::empty())?;
    if FileType::from_raw_mode(rustix::fs::fstat(&located)?.st_mode) != FileType::RegularFile {
        return Err(not_regular(rel));
    }
    std::fs::OpenOptions::new()
        .read(true)
        .write(write)
        .custom_flags(libc::O_CLOEXEC)
        .open(format!("/proc/self/fd/{}", located.as_raw_fd()))
}

pub(crate) fn create_new(dir: &Fd, rel: &Path, custom_flags: i32) -> io::Result<File> {
    let flags = OFlags::RDWR
        | OFlags::CREATE
        | OFlags::EXCL
        | OFlags::from_bits_retain(custom_flags as u32);
    Ok(resolve(dir, rel, flags, Mode::from_raw_mode(0o666))?.into())
}

pub(crate) fn mkdir(dir: &Fd, name: &OsStr) -> io::Result<()> {
    Ok(rustix::fs::mkdirat(dir, name, Mode::from_raw_mode(0o777))?)
}

pub(crate) fn rename(from: &Fd, from_name: &OsStr, to: &Fd, to_name: &OsStr) -> io::Result<()> {
    Ok(rustix::fs::renameat(from, from_name, to, to_name)?)
}

pub(crate) fn unlink(dir: &Fd, name: &OsStr, directory: bool) -> io::Result<()> {
    let flags = if directory {
        AtFlags::REMOVEDIR
    } else {
        AtFlags::empty()
    };
    Ok(rustix::fs::unlinkat(dir, name, flags)?)
}

fn kind(stat: &Stat) -> Kind {
    match FileType::from_raw_mode(stat.st_mode) {
        FileType::RegularFile => Kind::File,
        FileType::Directory => Kind::Dir,
        FileType::Symlink => Kind::Symlink,
        _ => Kind::Other,
    }
}

fn metadata(stat: Stat) -> Metadata {
    Metadata {
        kind: kind(&stat),
        len: stat.st_size as u64,
    }
}

pub(crate) fn fstat(dir: &Fd) -> io::Result<Metadata> {
    Ok(metadata(rustix::fs::fstat(dir)?))
}

pub(crate) fn lstat(dir: &Fd, name: &OsStr) -> io::Result<Metadata> {
    Ok(metadata(rustix::fs::statat(
        dir,
        name,
        AtFlags::SYMLINK_NOFOLLOW,
    )?))
}

pub(crate) fn read_dir(dir: &Fd, limit: usize) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    let mut listing = rustix::fs::Dir::read_from(dir.as_fd())?;
    while entries.len() < limit {
        let Some(entry) = listing.next() else {
            break;
        };
        let entry = entry?;
        let name = OsStr::from_bytes(entry.file_name().to_bytes());
        if name == "." || name == ".." {
            continue;
        }
        let kind = match entry.file_type() {
            FileType::RegularFile => Kind::File,
            FileType::Directory => Kind::Dir,
            FileType::Symlink => Kind::Symlink,
            FileType::Unknown => lstat(dir, name)?.kind,
            _ => Kind::Other,
        };
        entries.push(Entry {
            name: name.to_owned(),
            kind,
        });
    }
    Ok(entries)
}

pub(crate) fn fsync(dir: &Fd) -> io::Result<()> {
    Ok(rustix::fs::fsync(dir)?)
}

fn not_regular(rel: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{rel:?} is not a regular file"),
    )
}
