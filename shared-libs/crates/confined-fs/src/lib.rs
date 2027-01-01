//! Directory handles for trees that another party controls, such as backup
//! targets.
//!
//! Every path a [`Dir`] method takes is relative to that directory and resolves
//! without following symbolic links or leaving the directory. File operations
//! accept only regular files, so a device node or FIFO placed in the tree is
//! never opened for I/O.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::path::{Component, Path, PathBuf};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as sys;
#[cfg(not(target_os = "linux"))]
mod unsupported;
#[cfg(not(target_os = "linux"))]
use unsupported as sys;

#[cfg(all(test, target_os = "linux"))]
mod tests;

/// An open directory confining the paths resolved through it.
#[derive(Debug)]
pub struct Dir {
    inner: sys::Fd,
    path: PathBuf,
}

/// The type of a directory entry, read without following links.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: OsString,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug)]
pub struct Metadata {
    pub kind: Kind,
    pub len: u64,
}

impl Dir {
    /// Opens a trusted directory, following links in the given path.
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        Ok(Self {
            inner: sys::open_root(path)?,
            path: path.to_owned(),
        })
    }

    /// The path this handle was opened as, for messages only.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A path naming this directory for another process while the handle stays open.
    pub fn pinned_path(&self) -> PathBuf {
        sys::pinned_path(&self.inner)
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            inner: sys::dup(&self.inner)?,
            path: self.path.clone(),
        })
    }

    pub fn open_dir(&self, rel: impl AsRef<Path>) -> io::Result<Self> {
        let rel = relative(rel.as_ref())?;
        if rel.as_os_str().is_empty() {
            return self.try_clone();
        }
        Ok(Self {
            inner: sys::open_dir(&self.inner, rel)?,
            path: self.path.join(rel),
        })
    }

    /// Creates each missing component, returning the deepest directory.
    pub fn create_dir_all(&self, rel: impl AsRef<Path>) -> io::Result<Self> {
        let rel = relative(rel.as_ref())?;
        let mut dir = self.try_clone()?;
        for name in rel.iter() {
            match sys::mkdir(&dir.inner, name) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                result => result?,
            }
            dir = dir.open_dir(name)?;
        }
        Ok(dir)
    }

    pub fn create_dir(&self, rel: impl AsRef<Path>) -> io::Result<()> {
        let (parent, name) = self.parent(rel.as_ref())?;
        sys::mkdir(&parent.inner, name)
    }

    /// Opens an existing regular file for reading.
    pub fn open_file(&self, rel: impl AsRef<Path>) -> io::Result<File> {
        sys::open_regular(&self.inner, relative(rel.as_ref())?, false)
    }

    /// Opens an existing regular file for reading and writing.
    pub fn open_file_rw(&self, rel: impl AsRef<Path>) -> io::Result<File> {
        sys::open_regular(&self.inner, relative(rel.as_ref())?, true)
    }

    /// Creates a file for reading and writing, failing when the name exists.
    pub fn create_new(&self, rel: impl AsRef<Path>, custom_flags: i32) -> io::Result<File> {
        sys::create_new(&self.inner, relative(rel.as_ref())?, custom_flags)
    }

    /// Opens a regular file for reading and writing, creating it when missing.
    pub fn open_or_create(&self, rel: impl AsRef<Path>) -> io::Result<File> {
        let rel = rel.as_ref();
        match self.create_new(rel, 0) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => self.open_file_rw(rel),
            result => result,
        }
    }

    pub fn read(&self, rel: impl AsRef<Path>) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        io::Read::read_to_end(&mut self.open_file(rel)?, &mut bytes)?;
        Ok(bytes)
    }

    /// Returns the complete file, or an error if it exceeds the byte limit.
    pub fn read_limited(&self, rel: impl AsRef<Path>, limit: usize) -> io::Result<Vec<u8>> {
        use std::io::Read;

        let mut bytes = Vec::new();
        self.open_file(rel)?
            .take((limit as u64).saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("file exceeds {limit} bytes"),
            ));
        }
        Ok(bytes)
    }

    /// Replaces the destination without following links.
    pub fn rename(&self, from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
        let (from_parent, from_name) = self.parent(from.as_ref())?;
        let (to_parent, to_name) = self.parent(to.as_ref())?;
        sys::rename(&from_parent.inner, from_name, &to_parent.inner, to_name)
    }

    /// Removes a file or link without following it.
    pub fn remove_file(&self, rel: impl AsRef<Path>) -> io::Result<()> {
        let (parent, name) = self.parent(rel.as_ref())?;
        sys::unlink(&parent.inner, name, false)
    }

    pub fn remove_dir(&self, rel: impl AsRef<Path>) -> io::Result<()> {
        let (parent, name) = self.parent(rel.as_ref())?;
        sys::unlink(&parent.inner, name, true)
    }

    /// Removes a tree, unlinking rather than entering any link inside it.
    pub fn remove_dir_all(&self, rel: impl AsRef<Path>) -> io::Result<()> {
        self.remove_dir_all_checked(rel, || Ok(()))
    }

    /// Removes a tree without following links. Checkpoint errors stop further removal.
    pub fn remove_dir_all_checked(
        &self,
        rel: impl AsRef<Path>,
        mut checkpoint: impl FnMut() -> io::Result<()>,
    ) -> io::Result<()> {
        self.remove_tree(rel.as_ref(), &mut checkpoint)
    }

    fn remove_tree(
        &self,
        rel: &Path,
        checkpoint: &mut impl FnMut() -> io::Result<()>,
    ) -> io::Result<()> {
        checkpoint()?;
        let (parent, name) = self.parent(rel)?;
        let directory = parent.metadata(name)?.kind == Kind::Dir;
        if directory {
            let dir = parent.open_dir(name)?;
            for entry in sys::read_dir(&dir.inner, checkpoint)? {
                if entry.kind == Kind::Dir {
                    dir.remove_tree(Path::new(&entry.name), checkpoint)?;
                } else {
                    checkpoint()?;
                    sys::unlink(&dir.inner, &entry.name, false)?;
                }
            }
        }
        checkpoint()?;
        sys::unlink(&parent.inner, name, directory)
    }

    pub fn read_dir(&self, rel: impl AsRef<Path>) -> io::Result<Vec<Entry>> {
        let dir = self.open_dir(rel)?;
        sys::read_dir(&dir.inner, &mut || Ok(()))
    }

    /// Describes the named entry itself, not a link's target.
    pub fn metadata(&self, rel: impl AsRef<Path>) -> io::Result<Metadata> {
        let rel = relative(rel.as_ref())?;
        if rel.as_os_str().is_empty() {
            return sys::fstat(&self.inner);
        }
        let (parent, name) = self.parent(rel)?;
        sys::lstat(&parent.inner, name)
    }

    /// Whether the named entry exists, a link included.
    pub fn try_exists(&self, rel: impl AsRef<Path>) -> io::Result<bool> {
        match self.metadata(rel) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Flushes the directory's entries to storage.
    pub fn sync(&self) -> io::Result<()> {
        sys::fsync(&self.inner)
    }

    /// Durably replaces the named entry, a link included, with a regular file.
    pub fn replace_file(
        &self,
        rel: impl AsRef<Path>,
        contents: &[u8],
        owner: Option<(u32, u32)>,
    ) -> io::Result<()> {
        let (parent, name) = self.parent(rel.as_ref())?;
        let temporary = temporary_name(name);
        let mut file = parent.create_new(&temporary, 0)?;
        let result = (|| {
            if let Some((uid, gid)) = owner {
                std::os::unix::fs::fchown(&file, Some(uid), Some(gid))?;
            }
            io::Write::write_all(&mut file, contents)?;
            file.sync_all()?;
            drop(file);
            parent.rename(&temporary, name)?;
            parent.sync()
        })();
        if result.is_err() {
            let _ = parent.remove_file(&temporary);
        }
        result
    }

    fn parent<'a>(&self, rel: &'a Path) -> io::Result<(Self, &'a OsStr)> {
        let rel = relative(rel)?;
        let name = rel.file_name().ok_or_else(|| invalid(rel))?;
        let parent = rel.parent().unwrap_or(Path::new(""));
        Ok((self.open_dir(parent)?, name))
    }
}

impl std::os::fd::AsFd for Dir {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        sys::as_fd(&self.inner)
    }
}

fn temporary_name(name: &OsStr) -> OsString {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut temporary = OsString::from(".");
    temporary.push(name);
    temporary.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    temporary
}

fn relative(rel: &Path) -> io::Result<&Path> {
    if rel.components().all(|c| matches!(c, Component::Normal(_))) {
        Ok(rel)
    } else {
        Err(invalid(rel))
    }
}

fn invalid(rel: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("{rel:?} is not a plain relative path"),
    )
}
