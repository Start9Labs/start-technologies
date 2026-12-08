//! Detached Linux bind mounts with optional idmaps and read-only attributes.
//! Atomic clone attributes require Linux 6.15 or later.

use std::ffi::{CStr, CString, OsString};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use libc::{
    AT_EMPTY_PATH, AT_FDCWD, AT_RECURSIVE, MOUNT_ATTR_IDMAP, MOUNT_ATTR_RDONLY, OPEN_TREE_CLOEXEC,
    OPEN_TREE_CLONE,
};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::prelude::*;

// libc's musl targets omit these linux/mount.h flags.
const MOVE_MOUNT_F_EMPTY_PATH: libc::c_uint = 0x00000004;
const MOVE_MOUNT_T_EMPTY_PATH: libc::c_uint = 0x00000040;
const MOVE_MOUNT_BENEATH: libc::c_uint = 0x00000200;
const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
const RESOLVE_BENEATH: u64 = 0x08;

// libc omits this syscall on supported StartOS architectures.
const SYS_OPEN_TREE_ATTR: libc::c_long = 467;

#[repr(C)]
#[derive(Default)]
struct MountAttr {
    attr_set: u64,
    attr_clr: u64,
    propagation: u64,
    userns_fd: u64,
}

fn cstr_path(p: &Path) -> Result<CString, Error> {
    CString::new(p.as_os_str().as_bytes())
        .with_ctx(|_| (ErrorKind::Filesystem, format!("path contains NUL: {p:?}")))
}

fn cstr_str(s: &str) -> Result<CString, Error> {
    CString::new(s).with_ctx(|_| (ErrorKind::Filesystem, format!("string contains NUL: {s:?}")))
}

fn fd_from_raw(raw: i64, what: &'static str) -> Result<OwnedFd, Error> {
    if raw < 0 {
        Err(Error::new(
            io::Error::last_os_error(),
            ErrorKind::Filesystem,
        ))
        .with_ctx(|_| (ErrorKind::Filesystem, what))
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(raw as RawFd) })
    }
}

fn check(ret: i64, what: &'static str) -> Result<(), Error> {
    if ret < 0 {
        Err(Error::new(
            io::Error::last_os_error(),
            ErrorKind::Filesystem,
        ))
        .with_ctx(|_| (ErrorKind::Filesystem, what))
    } else {
        Ok(())
    }
}

fn clone_flags(recursive: bool) -> libc::c_uint {
    OPEN_TREE_CLOEXEC
        | OPEN_TREE_CLONE
        | if recursive {
            AT_RECURSIVE as libc::c_uint
        } else {
            0
        }
}

/// A detached clone of the requested directory, optionally including submounts.
pub fn open_tree_clone(path: &Path, recursive: bool) -> Result<OwnedFd, Error> {
    let p = cstr_path(path)?;
    let flags = clone_flags(recursive);
    let r = unsafe { libc::syscall(libc::SYS_open_tree, AT_FDCWD, p.as_ptr(), flags) };
    fd_from_raw(r, "open_tree")
}

/// `open_tree_attr(...)` with `MOUNT_ATTR_IDMAP` set and `attr->userns_fd =
/// userns` (Linux 6.15+).
///
/// The atomic equivalent of `open_tree(OPEN_TREE_CLONE) +
/// mount_setattr(MOUNT_ATTR_IDMAP)` — the cloned fd never exists in a
/// non-idmapped state. Required for the recursive-idmap case (idmapping a
/// clone whose source filesystem is already idmapped); the kernel refuses
/// the two-step pattern there.
pub fn open_tree_attr_idmap(
    path: &Path,
    recursive: bool,
    userns: BorrowedFd,
) -> Result<OwnedFd, Error> {
    open_tree_attr_idmap_at(AT_FDCWD, &cstr_path(path)?, clone_flags(recursive), userns)
}

/// Clones a pinned entry, optionally with its child mounts, idmapped through the user namespace.
pub fn open_tree_attr_idmap_fd(
    source: BorrowedFd,
    userns: BorrowedFd,
    recursive: bool,
) -> Result<OwnedFd, Error> {
    open_tree_attr_idmap_at(
        source.as_raw_fd(),
        &cstr_str("")?,
        clone_flags(recursive) | AT_EMPTY_PATH as libc::c_uint,
        userns,
    )
}

fn open_tree_attr_idmap_at(
    source: RawFd,
    path: &CStr,
    flags: libc::c_uint,
    userns: BorrowedFd,
) -> Result<OwnedFd, Error> {
    open_tree_attr(
        source,
        path,
        flags,
        &MountAttr {
            attr_set: MOUNT_ATTR_IDMAP,
            userns_fd: userns.as_raw_fd() as u64,
            ..Default::default()
        },
        "open_tree_attr IDMAP",
    )
}

/// Clones with private propagation and access flags atomically; requires Linux 6.15.
pub fn open_tree_private(path: &Path, recursive: bool, readonly: bool) -> Result<OwnedFd, Error> {
    open_tree_attr(
        AT_FDCWD,
        &cstr_path(path)?,
        clone_flags(recursive),
        &MountAttr {
            attr_set: if readonly { MOUNT_ATTR_RDONLY } else { 0 },
            attr_clr: if readonly { 0 } else { MOUNT_ATTR_RDONLY },
            propagation: libc::MS_PRIVATE as u64,
            ..Default::default()
        },
        "open_tree_attr private",
    )
}

fn open_tree_attr(
    source: RawFd,
    path: &CStr,
    flags: libc::c_uint,
    attr: &MountAttr,
    context: &'static str,
) -> Result<OwnedFd, Error> {
    let raw = unsafe {
        libc::syscall(
            SYS_OPEN_TREE_ATTR,
            source,
            path.as_ptr(),
            flags,
            attr as *const _ as *const libc::c_void,
            std::mem::size_of::<MountAttr>(),
        )
    };
    fd_from_raw(raw, context)
}

/// A detached clone rooted at a pinned directory, optionally including submounts.
pub fn open_tree_clone_fd(source: BorrowedFd, recursive: bool) -> Result<OwnedFd, Error> {
    let empty = cstr_str("")?;
    let raw = unsafe {
        libc::syscall(
            libc::SYS_open_tree,
            source.as_raw_fd(),
            empty.as_ptr(),
            clone_flags(recursive) | AT_EMPTY_PATH as libc::c_uint,
        )
    };
    fd_from_raw(raw, "open_tree fd")
}

/// Pins a directory below the root, rejecting path and symlink escapes.
pub fn open_beneath(base: &Path, relative: &Path) -> Result<OwnedFd, Error> {
    let base = cstr_path(base)?;
    let root = fd_from_raw(
        unsafe {
            libc::open(
                base.as_ptr(),
                libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        } as i64,
        "open root",
    )?;
    open_beneath_dir(root.as_fd(), relative)
}

/// Pins a directory relative to an already-open root.
pub(crate) fn open_beneath_dir(root: BorrowedFd, relative: &Path) -> Result<OwnedFd, Error> {
    open_beneath_with(root, relative, libc::O_DIRECTORY)
}

/// Pins an entry relative to an already-open root.
pub(crate) fn open_beneath_entry(root: BorrowedFd, relative: &Path) -> Result<OwnedFd, Error> {
    open_beneath_with(root, relative, 0)
}

/// Creates missing components and pins the entry beneath an already-open root.
pub(crate) fn create_beneath(
    root: BorrowedFd,
    relative: &Path,
    directory: bool,
) -> Result<OwnedFd, Error> {
    use nix::errno::Errno;
    use nix::fcntl::{OFlag, openat};
    use nix::sys::stat::{Mode, mkdirat};
    let mut parent = std::path::PathBuf::new();
    let mut components = relative.iter().peekable();
    while let Some(name) = components.next() {
        let parent_fd = open_beneath_dir(root, &parent)?;
        let result = if directory || components.peek().is_some() {
            mkdirat(&parent_fd, name, Mode::from_bits_truncate(0o755))
        } else {
            openat(
                &parent_fd,
                name,
                OFlag::O_CREAT
                    | OFlag::O_EXCL
                    | OFlag::O_WRONLY
                    | OFlag::O_NOFOLLOW
                    | OFlag::O_CLOEXEC,
                Mode::from_bits_truncate(0o644),
            )
            .map(drop)
        };
        match result {
            Ok(()) | Err(Errno::EEXIST) => {}
            Err(error) => return Err(Error::new(error, ErrorKind::Filesystem)),
        }
        parent.push(name);
    }
    if directory {
        open_beneath_dir(root, relative)
    } else {
        open_beneath_entry(root, relative)
    }
}

fn open_beneath_with(
    root: BorrowedFd,
    relative: &Path,
    kind: libc::c_int,
) -> Result<OwnedFd, Error> {
    let path = cstr_path(if relative.as_os_str().is_empty() {
        Path::new(".")
    } else {
        relative
    })?;
    #[repr(C)]
    struct OpenHow {
        flags: u64,
        mode: u64,
        resolve: u64,
    }
    let how = OpenHow {
        flags: (libc::O_PATH | kind | libc::O_CLOEXEC) as u64,
        mode: 0,
        resolve: RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS,
    };
    let raw = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            path.as_ptr(),
            &how,
            std::mem::size_of::<OpenHow>(),
        )
    };
    if raw < 0 {
        let error = io::Error::last_os_error();
        let kind = match error.raw_os_error() {
            Some(libc::EXDEV | libc::ELOOP | libc::ENOENT | libc::ENOTDIR | libc::EINVAL) => {
                ErrorKind::InvalidRequest
            }
            _ => ErrorKind::Filesystem,
        };
        return Err(Error::new(error, kind));
    }
    fd_from_raw(raw, "openat2 confined directory")
}

/// Detaches the pinned mount, including when its directory has moved.
pub fn unmount_fd(mount: BorrowedFd) -> Result<(), Error> {
    let path = cstr_path(Path::new(&format!("/proc/self/fd/{}", mount.as_raw_fd())))?;
    let raw = unsafe { libc::umount2(path.as_ptr(), libc::MNT_DETACH) };
    if raw < 0
        && matches!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::EINVAL | libc::ENOENT)
        )
    {
        return Ok(());
    }
    check(raw as i64, "umount fd")
}

fn mount_id(fd: BorrowedFd) -> Result<u64, Error> {
    let empty = cstr_str("")?;
    let mut stat = std::mem::MaybeUninit::<libc::statx>::zeroed();
    check(
        unsafe {
            libc::syscall(
                libc::SYS_statx,
                fd.as_raw_fd(),
                empty.as_ptr(),
                AT_EMPTY_PATH,
                libc::STATX_MNT_ID,
                stat.as_mut_ptr(),
            )
        },
        "statx mount",
    )?;
    Ok(unsafe { stat.assume_init() }.stx_mnt_id)
}

pub(crate) fn same_mount(left: BorrowedFd, right: BorrowedFd) -> Result<bool, Error> {
    Ok(mount_id(left)? == mount_id(right)?)
}

pub(crate) struct MountNamespace(OwnedFd);

impl MountNamespace {
    pub(crate) fn for_process(pid: u32) -> Result<Self, Error> {
        Ok(Self(
            std::fs::File::open(format!("/proc/{pid}/ns/mnt"))?.into(),
        ))
    }

    pub(crate) fn run<T: Send>(
        &self,
        operation: impl FnOnce() -> Result<T, Error> + Send,
    ) -> Result<T, Error> {
        let root = std::fs::File::open("/")?;
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .spawn_scoped(scope, || {
                    use nix::sched::{CloneFlags, setns, unshare};
                    unshare(CloneFlags::CLONE_FS).with_kind(ErrorKind::Filesystem)?;
                    setns(&self.0, CloneFlags::CLONE_NEWNS).with_kind(ErrorKind::Filesystem)?;
                    // The service's procfs cannot resolve this host thread's PID.
                    nix::unistd::fchdir(&root).with_kind(ErrorKind::Filesystem)?;
                    nix::unistd::chroot(".").with_kind(ErrorKind::Filesystem)?;
                    operation()
                })
                .with_kind(ErrorKind::Filesystem)?
                .join()
                .unwrap()
        })
    }
}

fn move_mount(detached: BorrowedFd, to: &Path, flags: libc::c_uint) -> Result<(), Error> {
    move_mount_at(detached, AT_FDCWD, to, flags)
}

fn move_mount_at(
    detached: BorrowedFd,
    target: RawFd,
    to: &Path,
    flags: libc::c_uint,
) -> Result<(), Error> {
    let empty = cstr_str("")?;
    let t = cstr_path(to)?;
    let r = unsafe {
        libc::syscall(
            libc::SYS_move_mount,
            detached.as_raw_fd(),
            empty.as_ptr(),
            target,
            t.as_ptr(),
            MOVE_MOUNT_F_EMPTY_PATH | flags,
        )
    };
    check(r, "move_mount")
}

fn mount_setattr(fd: BorrowedFd, attr: &MountAttr) -> Result<(), Error> {
    let empty = cstr_str("")?;
    let r = unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            fd.as_raw_fd(),
            empty.as_ptr(),
            AT_EMPTY_PATH | AT_RECURSIVE,
            attr as *const _ as *const libc::c_void,
            std::mem::size_of::<MountAttr>(),
        )
    };
    check(r, "mount_setattr")
}

fn set_propagation(fd: BorrowedFd, propagation: libc::c_ulong) -> Result<(), Error> {
    mount_setattr(
        fd,
        &MountAttr {
            propagation: propagation as u64,
            ..Default::default()
        },
    )
}

const SECBIT_NO_SETUID_FIXUP: libc::c_int = 1 << 2;

fn prctl(
    option: libc::c_int,
    argument: libc::c_ulong,
    name: &'static str,
) -> Result<libc::c_int, Error> {
    let zero = 0 as libc::c_ulong;
    let result = unsafe { libc::prctl(option, argument, zero, zero, zero) };
    check(result as i64, name)?;
    Ok(result)
}

fn dumpability() -> Result<libc::c_int, Error> {
    prctl(libc::PR_GET_DUMPABLE, 0, "PR_GET_DUMPABLE")
}

fn set_dumpability(mode: libc::c_ulong) -> Result<(), Error> {
    prctl(libc::PR_SET_DUMPABLE, mode, "PR_SET_DUMPABLE").map(drop)
}

struct DumpabilityWorkers {
    active: usize,
    restore_target: libc::c_int,
}

// Outside forked children, process dumpability changes only through this state.
static DUMPABILITY_WORKERS: Mutex<DumpabilityWorkers> = Mutex::new(DumpabilityWorkers {
    active: 0,
    restore_target: 0,
});

/// Disables dumpability through completion of overlapping filesystem-ID workers.
pub(crate) fn disable_dumpability() -> Result<(), Error> {
    let mut workers = DUMPABILITY_WORKERS.lock().unwrap();
    set_dumpability(0)?;
    workers.restore_target = 0;
    Ok(())
}

fn with_dumpability_restore<T>(run_worker: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
    {
        let mut workers = DUMPABILITY_WORKERS.lock().unwrap();
        if workers.active == 0 {
            workers.restore_target = dumpability()?;
        }
        workers.active += 1;
    }
    let result = run_worker();
    let restore = (|| {
        let mut workers = DUMPABILITY_WORKERS.lock().unwrap();
        workers.active -= 1;
        if workers.active == 0 && dumpability()? != workers.restore_target {
            // Only the kernel can set mode 2.
            set_dumpability((workers.restore_target == 1) as libc::c_ulong)?;
        }
        Ok::<_, Error>(())
    })();
    if result.is_err() {
        restore.log_err();
    } else {
        restore?;
    }
    result
}

/// Runs with the given filesystem IDs and unchanged effective capabilities on a fresh thread.
/// Restores dumpability after the last overlapping worker unless [`disable_dumpability`] ran meanwhile.
pub(crate) fn with_fs_ids<T: Send + 'static>(
    uid: u32,
    gid: u32,
    operation: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    let worker = move || {
        let bits = prctl(libc::PR_GET_SECUREBITS, 0, "PR_GET_SECUREBITS")?;
        prctl(
            libc::PR_SET_SECUREBITS,
            (bits | SECBIT_NO_SETUID_FIXUP) as libc::c_ulong,
            "PR_SET_SECUREBITS",
        )?;
        unsafe {
            libc::setfsgid(gid);
            libc::setfsuid(uid);
        }
        // An all-ones ID queries the current value without changing it.
        if unsafe { libc::setfsgid(u32::MAX) } as u32 != gid
            || unsafe { libc::setfsuid(u32::MAX) } as u32 != uid
        {
            return Err(Error::new(
                eyre!("failed to set filesystem IDs to {uid}:{gid}"),
                ErrorKind::Filesystem,
            ));
        }
        operation()
    };
    with_dumpability_restore(|| {
        std::thread::Builder::new()
            .spawn(worker)
            .with_kind(ErrorKind::Filesystem)?
            .join()
            .map_err(|_| Error::new(eyre!("filesystem ID thread panicked"), ErrorKind::Unknown))?
    })
}

/// Creates a detached overlay with pinned lower layers ordered top to bottom.
/// The mount retains the creating thread's filesystem credentials.
pub(crate) fn create_overlay(
    lower: &[OwnedFd],
    upper: BorrowedFd,
    work: BorrowedFd,
) -> Result<DetachedMount, Error> {
    let fs = fd_from_raw(
        unsafe { libc::syscall(libc::SYS_fsopen, c"overlay".as_ptr(), libc::FSOPEN_CLOEXEC) }
            as i64,
        "fsopen overlay",
    )?;
    let set_layer = |key: &CStr, directory: BorrowedFd<'_>| {
        check(
            unsafe {
                libc::syscall(
                    libc::SYS_fsconfig,
                    fs.as_raw_fd(),
                    libc::FSCONFIG_SET_FD as libc::c_uint,
                    key.as_ptr(),
                    std::ptr::null::<libc::c_void>(),
                    directory.as_raw_fd(),
                )
            } as i64,
            "fsconfig overlay layer",
        )
    };
    for directory in lower {
        set_layer(c"lowerdir+", directory.as_fd())?;
    }
    set_layer(c"upperdir", upper)?;
    set_layer(c"workdir", work)?;
    check(
        unsafe {
            libc::syscall(
                libc::SYS_fsconfig,
                fs.as_raw_fd(),
                libc::FSCONFIG_CMD_CREATE as libc::c_uint,
                std::ptr::null::<libc::c_char>(),
                std::ptr::null::<libc::c_void>(),
                0,
            )
        } as i64,
        "fsconfig create overlay",
    )?;
    let mount = fd_from_raw(
        unsafe {
            libc::syscall(
                libc::SYS_fsmount,
                fs.as_raw_fd(),
                libc::FSMOUNT_CLOEXEC,
                libc::MOUNT_ATTR_RELATIME as libc::c_uint,
            )
        } as i64,
        "fsmount overlay",
    )?;
    Ok(DetachedMount::from_fd(mount))
}

/// A detached mount descriptor. Dropping it before attaching discards the mount.
#[derive(Debug)]
pub struct DetachedMount {
    fd: OwnedFd,
}
impl DetachedMount {
    pub fn from_fd(fd: OwnedFd) -> Self {
        Self { fd }
    }
    /// Sets read-only state across the detached tree.
    pub fn set_readonly(&self, ro: bool) -> Result<(), Error> {
        mount_setattr(
            self.fd.as_fd(),
            &MountAttr {
                attr_set: if ro { MOUNT_ATTR_RDONLY } else { 0 },
                attr_clr: if ro { 0 } else { MOUNT_ATTR_RDONLY },
                ..Default::default()
            },
        )
    }
    /// Isolates the detached tree from source propagation.
    pub fn set_private(&self) -> Result<(), Error> {
        set_propagation(self.fd.as_fd(), libc::MS_PRIVATE)
    }
    /// Receives the source's propagation without propagating back to it.
    pub fn set_slave(&self) -> Result<(), Error> {
        set_propagation(self.fd.as_fd(), libc::MS_SLAVE)
    }

    /// Source-slave for writable trees; private and recursively read-only otherwise.
    /// Bind targets never propagate unmounts back to their sources.
    pub fn configure_bind(&self, readonly: bool) -> Result<(), Error> {
        if readonly {
            self.set_private()?;
            self.set_readonly(true)
        } else {
            self.set_slave()
        }
    }
    /// Attach the detached mount at the requested path.
    pub fn attach(self, mountpoint: &Path) -> Result<(), Error> {
        move_mount(self.fd.as_fd(), mountpoint, 0)
    }
    /// Attaches to a pinned directory and retains a handle to the attached mount.
    pub fn attach_to_fd(self, target: BorrowedFd) -> Result<OwnedFd, Error> {
        move_mount_at(
            self.fd.as_fd(),
            target.as_raw_fd(),
            Path::new(""),
            MOVE_MOUNT_T_EMPTY_PATH,
        )?;
        Ok(self.fd)
    }
    /// Insert beneath the top mount; detaching the top reveals this mount. Requires Linux 6.5+.
    pub fn attach_beneath(self, mountpoint: &Path) -> Result<(), Error> {
        move_mount(self.fd.as_fd(), mountpoint, MOVE_MOUNT_BENEATH)
    }
}

/// Build a userns whose uid_map/gid_map describes `idmap` and return an owned
/// fd to it, for `open_tree_attr(MOUNT_ATTR_IDMAP, ...)`.
///
/// Spawns the `unshare-userns` helper subcommand, which `unshare`s a userns
/// and pauses; the parent writes its `/proc/<pid>/uid_map` + `gid_map` (it
/// has CAP_SETUID in the parent ns), opens `/proc/<pid>/ns/user`, then closes
/// the helper's stdin to let it exit. The captured fd keeps the namespace
/// alive. Done as a subprocess rather than an in-process fork because forking
/// a multi-threaded tokio runtime is unsound.
pub async fn userns_fd_from_idmap(
    idmap: &[crate::disk::mount::filesystem::idmapped::IdMap],
) -> Result<OwnedFd, Error> {
    // /proc/<pid>/uid_map columns are "id-in-userns id-in-parent range".
    // For an idmapped mount the kernel runs the on-disk id through
    // map_id_down (matched against col1, output col2), so col1 is the
    // on-disk id (IdMap::from_id) and col2 is the id the mount user sees
    // (IdMap::to_id). Order: `from_id to_id range`.
    let uid_map = idmap
        .iter()
        .map(|i| format!("{} {} {}\n", i.from_id, i.to_id, i.range))
        .collect::<String>();
    let gid_map = uid_map.clone();

    let helper = which_self_exe()?;
    // The helper runs `unshare(CLONE_NEWUSER)`, which the kernel rejects
    // (EINVAL) on a multi-threaded process, so it must be a minimal
    // multi-call applet rather than a CLI subcommand: the CLI's main()
    // enables the logger, whose tracing-appender background thread makes
    // the process multi-threaded before any handler runs. The applet does
    // no such global init and stays single-threaded.
    //
    // The MultiExecutable dispatcher selects the applet by argv[0]'s
    // basename, falling through to argv[1] only when argv[0] isn't itself a
    // registered applet. current_exe is `start-container` inside the LXC (a
    // registered, default applet), which would shadow the selector and run
    // the container CLI. Override argv[0] with a non-applet sentinel so
    // dispatch falls through to `unshare-userns` regardless of current_exe's
    // name (busybox-style multi-call selection).
    let mut child = Command::new(&helper)
        .arg0("startos-unshare-userns-helper")
        .arg("unshare-userns")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .with_kind(ErrorKind::Filesystem)?;

    let pid = child.id().ok_or_else(|| {
        Error::new(
            eyre!("helper exited before reporting pid"),
            ErrorKind::Filesystem,
        )
    })?;

    {
        let stdout = child
            .stdout
            .as_mut()
            .ok_or_else(|| Error::new(eyre!("no stdout"), ErrorKind::Filesystem))?;
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        // bounded wait so a wedged helper doesn't hang us forever
        match tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line)).await {
            Ok(Ok(_)) if line.trim() == "ready" => (),
            Ok(Ok(_)) => {
                let mut stderr = String::new();
                if let Some(mut e) = child.stderr.take() {
                    use tokio::io::AsyncReadExt;
                    let _ = e.read_to_string(&mut stderr).await;
                }
                let _ = child.kill().await;
                return Err(Error::new(
                    eyre!(
                        "unshare-userns helper failed (stdout: {:?}, stderr: {})",
                        line.trim(),
                        stderr.trim()
                    ),
                    ErrorKind::Filesystem,
                ));
            }
            Ok(Err(e)) => {
                let _ = child.kill().await;
                return Err(Error::new(e, ErrorKind::Filesystem));
            }
            Err(_) => {
                let _ = child.kill().await;
                return Err(Error::new(
                    eyre!("unshare-userns helper timed out"),
                    ErrorKind::Filesystem,
                ));
            }
        }
    }

    let uid_map_path = format!("/proc/{pid}/uid_map");
    let gid_map_path = format!("/proc/{pid}/gid_map");
    if let Err(e) = tokio::fs::write(&uid_map_path, &uid_map).await {
        let _ = child.kill().await;
        return Err(Error::new(e, ErrorKind::Filesystem))
            .with_ctx(|_| (ErrorKind::Filesystem, format!("write {uid_map_path}")));
    }
    if let Err(e) = tokio::fs::write(&gid_map_path, &gid_map).await {
        let _ = child.kill().await;
        return Err(Error::new(e, ErrorKind::Filesystem))
            .with_ctx(|_| (ErrorKind::Filesystem, format!("write {gid_map_path}")));
    }

    let ns_path = format!("/proc/{pid}/ns/user");
    let userns_fd = tokio::task::spawn_blocking({
        let ns_path = ns_path.clone();
        move || -> Result<OwnedFd, std::io::Error> {
            use std::os::fd::IntoRawFd;
            let f = std::fs::File::open(&ns_path)?;
            Ok(unsafe { OwnedFd::from_raw_fd(f.into_raw_fd()) })
        }
    })
    .await
    .with_kind(ErrorKind::Cancelled)?
    .map_err(|e| Error::new(e, ErrorKind::Filesystem))
    .with_ctx(|_| (ErrorKind::Filesystem, format!("open {ns_path}")))?;

    // signal helper to exit and reap it
    drop(child.stdin.take());
    let _ = child.wait().await;

    Ok(userns_fd)
}

fn which_self_exe() -> Result<OsString, Error> {
    // Tests run outside the multicall binary, so the `unshare-userns` applet
    // isn't reachable via current_exe; let them point at a stand-in helper.
    #[cfg(test)]
    if let Some(p) = std::env::var_os("STARTOS_TEST_USERNS_HELPER") {
        return Ok(p);
    }
    std::env::current_exe()
        .map(|p| p.into_os_string())
        .map_err(|e| Error::new(e, ErrorKind::Filesystem))
        .with_ctx(|_| (ErrorKind::Filesystem, "readlink /proc/self/exe"))
}

/// Body of the `unshare-userns` subcommand: `unshare(CLONE_NEWUSER)`, print
/// `ready\n`, then block until stdin closes.
pub fn unshare_userns_main() -> std::io::Result<()> {
    use std::io::{Read, Write};

    nix::sched::unshare(nix::sched::CloneFlags::CLONE_NEWUSER)
        .map_err(|e| std::io::Error::from_raw_os_error(e as i32))?;

    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    out.write_all(b"ready\n")?;
    out.flush()?;
    drop(out);

    let mut buf = [0u8; 1];
    let _ = std::io::stdin().read(&mut buf);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    fn isolated(name: &str) -> bool {
        const MARKER: &str = "STARTOS_TEST_FS_ID_DUMPABILITY";
        let test = format!("{}::{name}", module_path!().split_once("::").unwrap().1);
        if std::env::var(MARKER).as_deref() == Ok(&test) {
            return true;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test])
            .env(MARKER, &test)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}{stderr}"
        );
        false
    }

    #[test]
    fn dumpability_is_restored_only_after_the_last_fs_id_worker() {
        if !isolated("dumpability_is_restored_only_after_the_last_fs_id_worker") {
            return;
        }

        set_dumpability(1).unwrap();
        let (entered, wait_entered) = mpsc::channel();
        let (release, wait_release) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            with_dumpability_restore(|| {
                set_dumpability(0)?;
                entered.send(()).unwrap();
                wait_release.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(())
            })
        });
        wait_entered.recv_timeout(Duration::from_secs(5)).unwrap();
        with_dumpability_restore(|| Ok(())).unwrap();
        let during = dumpability().unwrap();
        release.send(()).unwrap();
        worker.join().unwrap().unwrap();
        assert_eq!(during, 0);
        assert_eq!(dumpability().unwrap(), 1);

        set_dumpability(0).unwrap();
        let error = with_dumpability_restore(|| {
            set_dumpability(1)?;
            Err::<(), _>(Error::new(eyre!("worker failed"), ErrorKind::Filesystem))
        })
        .unwrap_err();
        assert!(error.to_string().contains("worker failed"));
        assert_eq!(dumpability().unwrap(), 0);
    }

    #[test]
    fn disabled_dumpability_survives_overlapping_fs_id_workers() {
        if !isolated("disabled_dumpability_survives_overlapping_fs_id_workers") {
            return;
        }

        set_dumpability(1).unwrap();
        let (entered, wait_entered) = mpsc::channel();
        let (release, wait_release) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            with_dumpability_restore(|| {
                set_dumpability(0)?;
                entered.send(()).unwrap();
                wait_release.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(())
            })
        });
        wait_entered.recv_timeout(Duration::from_secs(5)).unwrap();
        with_dumpability_restore(|| {
            disable_dumpability()?;
            Ok(())
        })
        .unwrap();
        assert_eq!(dumpability().unwrap(), 0);
        release.send(()).unwrap();
        worker.join().unwrap().unwrap();
        assert_eq!(dumpability().unwrap(), 0);
        with_dumpability_restore(|| Ok(())).unwrap();
        assert_eq!(dumpability().unwrap(), 0);
    }
}
