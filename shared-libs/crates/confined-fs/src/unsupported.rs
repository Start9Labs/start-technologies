use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use crate::{Entry, Metadata};

#[derive(Debug)]
pub(crate) enum Fd {}

pub(crate) fn open_root(_: &Path) -> io::Result<Fd> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "confined directories require Linux",
    ))
}

pub(crate) fn pinned_path(fd: &Fd) -> PathBuf {
    match *fd {}
}

pub(crate) fn as_fd(fd: &Fd) -> std::os::fd::BorrowedFd<'_> {
    match *fd {}
}

pub(crate) fn dup(fd: &Fd) -> io::Result<Fd> {
    match *fd {}
}

pub(crate) fn open_dir(fd: &Fd, _: &Path) -> io::Result<Fd> {
    match *fd {}
}

pub(crate) fn open_regular(fd: &Fd, _: &Path, _: bool) -> io::Result<File> {
    match *fd {}
}

pub(crate) fn create_new(fd: &Fd, _: &Path, _: i32) -> io::Result<File> {
    match *fd {}
}

pub(crate) fn mkdir(fd: &Fd, _: &OsStr) -> io::Result<()> {
    match *fd {}
}

pub(crate) fn rename(fd: &Fd, _: &OsStr, _: &Fd, _: &OsStr) -> io::Result<()> {
    match *fd {}
}

pub(crate) fn unlink(fd: &Fd, _: &OsStr, _: bool) -> io::Result<()> {
    match *fd {}
}

pub(crate) fn fstat(fd: &Fd) -> io::Result<Metadata> {
    match *fd {}
}

pub(crate) fn lstat(fd: &Fd, _: &OsStr) -> io::Result<Metadata> {
    match *fd {}
}

pub(crate) fn read_dir(fd: &Fd, _: &mut impl FnMut() -> io::Result<()>) -> io::Result<Vec<Entry>> {
    match *fd {}
}

pub(crate) fn fsync(fd: &Fd) -> io::Result<()> {
    match *fd {}
}
