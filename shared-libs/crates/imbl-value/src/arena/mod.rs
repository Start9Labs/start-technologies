//! A process-wide allocator for `OrdValue` nodes and strings on Linux.
//!
//! [`init`] selects a deleted file on a dedicated ext4 scratch volume. Without initialization,
//! allocations use anonymous memory. The kernel can write back and evict shared file pages without
//! swap. Each file mapping requires a successful reservation; reservation or mapping failure uses
//! anonymous memory for that segment. Existing mappings remain subject to filesystem I/O failures.
//! The arena retains its segments until exit.

mod ptr;
mod str;

use std::alloc::{handle_alloc_error, GlobalAlloc, Layout};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::path::Path;
use std::ptr::NonNull;
use std::sync::atomic::{fence, AtomicUsize, Ordering};

use talc::base::binning::Binning;
use talc::base::Talc;
use talc::source::Source;

pub use self::ptr::ArenaK;
pub use self::str::ArenaStr;

const SEGMENT_SIZE: usize = 64 << 20;

static ARENA: talc::TalcLock<parking_lot::RawMutex, Segments> =
    talc::TalcLock::new(Segments::Uninitialized);

/// Selects a scratch file for the arena before the first allocation.
///
/// The first successful call chooses the directory for the life of the process. Later calls
/// reuse that file. Fails if the arena has already allocated with no backing file.
/// The caller must supply disposable storage on a separately mounted ext4 filesystem.
/// The opened file must report the ext-family filesystem type.
pub fn init(dir: &Path) -> io::Result<()> {
    let mut arena = ARENA.lock();
    match arena.source {
        Segments::Uninitialized => {
            arena.source = Segments::File {
                file: open_backing(dir)?,
                len: 0,
            };
            Ok(())
        }
        Segments::Anonymous => Err(io::Error::other("the value arena uses anonymous memory")),
        Segments::File { .. } => Ok(()),
    }
}

fn open_backing(dir: &Path) -> io::Result<File> {
    if dir.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the arena scratch directory is empty",
        ));
    }
    let file = tempfile::tempfile_in(dir)?;
    check_backing_file(file.as_raw_fd())?;
    Ok(file)
}

fn check_backing_file(fd: RawFd) -> io::Result<()> {
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    if unsafe { libc::fstatfs(fd, stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    check_backing_type(unsafe { stat.assume_init() }.f_type as libc::c_long)
}

fn check_backing_type(fs_type: libc::c_long) -> io::Result<()> {
    // Overlay filesystem types can hide the writable backing.
    if fs_type != libc::EXT4_SUPER_MAGIC as libc::c_long {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the value arena requires a directly mounted ext4 scratch filesystem",
        ));
    }
    Ok(())
}

/// Bytes of file-backed segments mapped so far.
pub fn backing_len() -> usize {
    ARENA.lock().source.backing_len()
}

pub(crate) fn alloc(layout: Layout) -> NonNull<u8> {
    match NonNull::new(unsafe { GlobalAlloc::alloc(&ARENA, layout) }) {
        Some(ptr) => ptr,
        None => handle_alloc_error(layout),
    }
}

/// The caller must pass a pointer [`alloc`] returned for the same layout, exactly once.
pub(crate) unsafe fn dealloc(ptr: NonNull<u8>, layout: Layout) {
    unsafe { GlobalAlloc::dealloc(&ARENA, ptr.as_ptr(), layout) }
}

fn retain(count: &AtomicUsize) {
    if count.fetch_add(1, Ordering::Relaxed) > isize::MAX as usize {
        std::process::abort();
    }
}

fn release(count: &AtomicUsize) -> bool {
    if count.fetch_sub(1, Ordering::Release) != 1 {
        return false;
    }
    fence(Ordering::Acquire);
    true
}

#[derive(Debug)]
enum Segments {
    Uninitialized,
    Anonymous,
    File { file: File, len: usize },
}

impl Segments {
    fn backing_len(&self) -> usize {
        match self {
            Self::File { len, .. } => *len,
            _ => 0,
        }
    }

    fn map(&mut self, size: usize) -> Option<NonNull<u8>> {
        if let Self::File { file, len } = self {
            if let Some(ptr) = map_file(file, len, size) {
                return Some(ptr);
            }
        }
        let ptr = map_segment(size, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0)?;
        if matches!(self, Self::Uninitialized) {
            *self = Self::Anonymous;
        }
        Some(ptr)
    }
}

fn map_file(file: &File, len: &mut usize, size: usize) -> Option<NonNull<u8>> {
    let end = len.checked_add(size)?;
    let offset = libc::off_t::try_from(*len).ok()?;
    let reserve = libc::off_t::try_from(end).ok()? - offset;
    let fd = file.as_raw_fd();
    let ptr = if unsafe { libc::fallocate(fd, 0, offset, reserve) } == 0 {
        map_segment(size, libc::MAP_SHARED, fd, offset)
    } else {
        None
    };
    if ptr.is_some() {
        *len = end;
    } else {
        let _ = file.set_len(*len as u64);
    }
    ptr
}

fn map_segment(
    size: usize,
    flags: libc::c_int,
    fd: RawFd,
    offset: libc::off_t,
) -> Option<NonNull<u8>> {
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            flags,
            fd,
            offset,
        )
    };
    if ptr == libc::MAP_FAILED {
        return None;
    }
    NonNull::new(ptr.cast())
}

unsafe impl Source for Segments {
    fn acquire<B: Binning>(talc: &mut Talc<Self, B>, layout: Layout) -> Result<(), ()> {
        let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).map_err(|_| ())?;
        let wanted = layout
            .size()
            .checked_add(layout.align() + 2 * page)
            .ok_or(())?;
        let size = wanted
            .max(SEGMENT_SIZE)
            .checked_next_multiple_of(page)
            .ok_or(())?;
        let base = talc.source.map(size).ok_or(())?;
        unsafe { talc.claim(base.as_ptr(), size) }
            .map(|_| ())
            .ok_or(())
    }
}

#[cfg(test)]
mod tests;
