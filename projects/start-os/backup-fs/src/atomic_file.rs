use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::ops::{Deref, DerefMut};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::FileExt;
use std::path::Path;

use confined_fs::Dir;

use crate::error::BkfsResult;

pub struct AtomicFile {
    dir: Dir,
    tmp_name: OsString,
    name: OsString,
    file: Option<File>,
}
impl AtomicFile {
    /// Creates missing parent directories of the destination.
    pub fn create_buffered(dir: &Dir, path: impl AsRef<Path>) -> BkfsResult<Self> {
        let path = path.as_ref();
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?
            .to_owned();
        let dir = dir.create_dir_all(path.parent().unwrap_or(Path::new("")))?;
        let tmp_name = Path::new(&name).with_extension("tmp").into_os_string();
        match dir.remove_file(&tmp_name) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        let file = dir.create_new(&tmp_name, 0)?;
        Ok(Self {
            dir,
            tmp_name,
            name,
            file: Some(file),
        })
    }

    #[allow(dead_code)]
    pub fn rollback(mut self) -> BkfsResult<()> {
        drop(self.file.take());
        self.dir.remove_file(&self.tmp_name)?;
        Ok(())
    }

    pub fn save(mut self) -> BkfsResult<()> {
        if let Some(file) = self.file.as_mut() {
            file.flush()?;
            file.sync_all()?;
        }
        drop(self.file.take());
        self.dir.rename(&self.tmp_name, &self.name)?;
        Ok(())
    }

    /// Renames without synchronizing; a later filesystem barrier makes it durable.
    pub fn save_fast(mut self) -> BkfsResult<()> {
        if let Some(file) = self.file.as_mut() {
            file.flush()?;
        }
        drop(self.file.take());
        self.dir.rename(&self.tmp_name, &self.name)?;
        Ok(())
    }

    /// Synchronizes file content and the containing directory.
    pub fn save_durable(self) -> BkfsResult<()> {
        let dir = self.dir.try_clone()?;
        self.save()?;
        dir.sync()?;
        Ok(())
    }
}
impl Deref for AtomicFile {
    type Target = File;
    fn deref(&self) -> &Self::Target {
        self.file.as_ref().unwrap()
    }
}
impl DerefMut for AtomicFile {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.file.as_mut().unwrap()
    }
}
impl Drop for AtomicFile {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            drop(file);
            if let Err(e) = self.dir.remove_file(&self.tmp_name) {
                log::error!("failed to clean up tmp file: {e}");
            }
        }
    }
}
impl Read for AtomicFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.deref_mut().read(buf)
    }
    fn read_vectored(&mut self, bufs: &mut [io::IoSliceMut<'_>]) -> io::Result<usize> {
        self.deref_mut().read_vectored(bufs)
    }
    fn read_to_end(&mut self, buf: &mut Vec<u8>) -> io::Result<usize> {
        self.deref_mut().read_to_end(buf)
    }
    fn read_to_string(&mut self, buf: &mut String) -> io::Result<usize> {
        self.deref_mut().read_to_string(buf)
    }
}
impl Write for AtomicFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.deref_mut().write(buf)
    }
    fn write_vectored(&mut self, bufs: &[io::IoSlice<'_>]) -> io::Result<usize> {
        self.deref_mut().write_vectored(bufs)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.deref_mut().flush()
    }
}
impl Seek for AtomicFile {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.deref_mut().seek(pos)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporary_symlinks_cannot_truncate_their_targets() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, b"untouched").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("destination.tmp")).unwrap();
        let root = Dir::open(dir.path()).unwrap();
        let mut file = AtomicFile::create_buffered(&root, "destination").unwrap();
        file.write_all(b"written").unwrap();
        file.save().unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"untouched");
        assert_eq!(
            std::fs::read(dir.path().join("destination")).unwrap(),
            b"written"
        );
    }

    #[test]
    fn linked_parents_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let root = dir.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("linked")).unwrap();
        let root = Dir::open(&root).unwrap();
        assert!(AtomicFile::create_buffered(&root, "linked/destination").is_err());
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    }
}

impl AsRawFd for AtomicFile {
    fn as_raw_fd(&self) -> RawFd {
        self.deref().as_raw_fd()
    }
}
impl FileExt for AtomicFile {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        self.deref().read_at(buf, offset)
    }
    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<usize> {
        self.deref().write_at(buf, offset)
    }
}
