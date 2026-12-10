//! Captured output of a non-interactive subcontainer command.
//!
//! The command writes into pipes this process owns, never into the caller's
//! streams. Waiting returns at the command's exit with everything the command
//! wrote and whatever its descendants had queued by then. A descendant that
//! writes after that point gets `EPIPE`: detached daemons must redirect their
//! streams.

use std::io::{self, PipeReader, Read};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::process::{Child, Command, ExitStatus};

use nix::errno::Errno;
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::unistd::Pid;

use super::sync::open_pidfd;
use crate::CAP_1_KiB;

const READ_CHUNK: usize = 64 * CAP_1_KiB;

struct Relay<'a> {
    source: Option<PipeReader>,
    dest: BorrowedFd<'a>,
}

impl Relay<'_> {
    /// Bytes read, 0 at EOF or when nothing is queued.
    fn pump(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(source) = self.source.as_mut() else {
            return Ok(0);
        };
        let n = match source.read(buf) {
            Ok(0) => {
                self.source = None;
                return Ok(0);
            }
            Ok(n) => n,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                return Ok(0);
            }
            Err(e) => return Err(e),
        };
        if write_all(self.dest, &buf[..n]).is_err() {
            // The command sees EPIPE, as it would writing to the closed stream itself.
            self.source = None;
        }
        Ok(n)
    }

    /// Relays the bytes queued at the call, leaving later writes unread.
    fn drain_queued(&mut self, buf: &mut [u8]) -> io::Result<()> {
        let Some(source) = self.source.as_ref() else {
            return Ok(());
        };
        let mut queued: libc::c_int = 0;
        if unsafe { libc::ioctl(source.as_raw_fd(), libc::FIONREAD, &mut queued) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut remaining = queued as usize;
        while remaining > 0 {
            let limit = remaining.min(buf.len());
            match self.pump(&mut buf[..limit])? {
                0 => break,
                n => remaining -= n,
            }
        }
        Ok(())
    }
}

fn write_all(fd: BorrowedFd<'_>, mut buf: &[u8]) -> io::Result<()> {
    while !buf.is_empty() {
        match nix::unistd::write(fd, buf) {
            Ok(n) => buf = &buf[n..],
            Err(Errno::EINTR) => {}
            Err(Errno::EAGAIN) => poll(&mut [pollfd(fd, libc::POLLOUT)])?,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn pollfd(fd: BorrowedFd<'_>, events: libc::c_short) -> libc::pollfd {
    libc::pollfd {
        fd: fd.as_raw_fd(),
        events,
        revents: 0,
    }
}

fn poll(fds: &mut [libc::pollfd]) -> io::Result<()> {
    loop {
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) } >= 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// A spawned command whose captured streams this process relays.
pub struct Captured<'a> {
    child: Child,
    relays: Vec<Relay<'a>>,
}

/// Spawns the command with each given destination replaced by a relayed pipe.
/// An absent destination leaves that stream as the command configures it.
pub fn spawn_captured<'a>(
    mut cmd: Command,
    stdout: Option<BorrowedFd<'a>>,
    stderr: Option<BorrowedFd<'a>>,
) -> io::Result<Captured<'a>> {
    let mut relays = Vec::new();
    for (dest, is_stdout) in [(stdout, true), (stderr, false)] {
        let Some(dest) = dest else { continue };
        let (source, sink) = std::io::pipe()?;
        fcntl(source.as_fd(), FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
        if is_stdout {
            cmd.stdout(sink);
        } else {
            cmd.stderr(sink);
        }
        relays.push(Relay {
            source: Some(source),
            dest,
        });
    }
    let child = cmd.spawn()?;
    Ok(Captured { child, relays })
}

impl Captured<'_> {
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Returns the command's exit status once it exits and its queued output is relayed.
    pub fn wait(mut self) -> io::Result<ExitStatus> {
        let pidfd = open_pidfd(Pid::from_raw(self.child.id() as i32))?;
        let mut buf = vec![0_u8; READ_CHUNK];
        loop {
            let open: Vec<usize> = (0..self.relays.len())
                .filter(|&i| self.relays[i].source.is_some())
                .collect();
            let mut fds = vec![pollfd(pidfd.as_fd(), libc::POLLIN)];
            fds.extend(open.iter().map(|&i| {
                pollfd(
                    self.relays[i].source.as_ref().unwrap().as_fd(),
                    libc::POLLIN,
                )
            }));
            poll(&mut fds)?;
            for (fd, &i) in fds[1..].iter().zip(&open) {
                if fd.revents != 0 {
                    self.relays[i].pump(&mut buf)?;
                }
            }
            if fds[0].revents != 0 {
                break;
            }
        }
        let status = self.child.wait()?;
        for relay in &mut self.relays {
            relay.drain_queued(&mut buf)?;
        }
        Ok(status)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::unix::process::ExitStatusExt;
    use std::process::Stdio;
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use super::*;

    const PROMPT: Duration = Duration::from_secs(5);

    fn collect(mut reader: PipeReader) -> JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut out = Vec::new();
            reader.read_to_end(&mut out).unwrap();
            out
        })
    }

    struct Run {
        status: ExitStatus,
        elapsed: Duration,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    }

    fn run(script: &str, stdin: Stdio) -> Run {
        run_with(script, stdin, |_| {})
    }

    fn run_with(script: &str, stdin: Stdio, configure: impl FnOnce(&mut Command)) -> Run {
        let (out_r, out_w) = std::io::pipe().unwrap();
        let (err_r, err_w) = std::io::pipe().unwrap();
        let (stdout, stderr) = (collect(out_r), collect(err_r));
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(script).stdin(stdin);
        configure(&mut cmd);
        let start = Instant::now();
        let status = spawn_captured(cmd, Some(out_w.as_fd()), Some(err_w.as_fd()))
            .unwrap()
            .wait()
            .unwrap();
        drop((out_w, err_w));
        let (stdout, stderr) = (stdout.join().unwrap(), stderr.join().unwrap());
        Run {
            status,
            elapsed: start.elapsed(),
            stdout,
            stderr,
        }
    }

    fn kill(pid: &str) {
        nix::sys::signal::kill(
            Pid::from_raw(pid.trim().parse().unwrap()),
            nix::sys::signal::SIGKILL,
        )
        .unwrap();
    }

    fn terminates(pid: &str) -> bool {
        let deadline = Instant::now() + PROMPT;
        while Instant::now() < deadline {
            match std::fs::read_to_string(format!("/proc/{}/stat", pid.trim())) {
                Err(_) => return true,
                Ok(stat) if stat.rsplit(") ").next().unwrap().starts_with('Z') => return true,
                Ok(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        false
    }

    #[test]
    fn relays_output_beyond_pipe_capacity_and_the_trailing_bytes_on_both_streams() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let res = run_with(
            "head -c 300000 /dev/zero | tr '\\0' o; head -c 300000 /dev/zero | tr '\\0' e >&2; \
             head -c 60000 /dev/zero | tr '\\0' O; head -c 60000 /dev/zero | tr '\\0' E >&2; \
             sleep 30 & echo $! >\"$PIDFILE\"; printf end; printf END >&2",
            Stdio::null(),
            |cmd| {
                cmd.env("PIDFILE", &pidfile);
            },
        );
        kill(&std::fs::read_to_string(&pidfile).unwrap());
        assert!(res.status.success());
        assert!(res.elapsed < PROMPT, "{:?}", res.elapsed);
        let expected = |big: u8, tail: u8, end: &str| {
            let mut v = vec![big; 300000];
            v.extend(vec![tail; 60000]);
            v.extend(end.as_bytes());
            v
        };
        assert!(res.stdout == expected(b'o', b'O', "end"));
        assert!(res.stderr == expected(b'e', b'E', "END"));
    }

    #[test]
    fn keeps_the_exit_status() {
        assert_eq!(run("exit 7", Stdio::null()).status.code(), Some(7));
        assert_eq!(
            run("kill -KILL $$", Stdio::null()).status.signal(),
            Some(libc::SIGKILL)
        );
    }

    #[test]
    fn returns_at_exit_while_an_idle_descendant_holds_the_streams() {
        let res = run("sleep 30 & echo $! >&2; echo done", Stdio::null());
        assert!(res.elapsed < PROMPT, "{:?}", res.elapsed);
        assert_eq!(res.stdout, b"done\n");
        kill(&String::from_utf8(res.stderr).unwrap());
    }

    #[test]
    fn returns_at_exit_while_a_descendant_writes_continuously() {
        let res = run("yes & echo $! >&2; echo done; exit 3", Stdio::null());
        assert!(res.elapsed < PROMPT, "{:?}", res.elapsed);
        assert_eq!(res.status.code(), Some(3));
        let stdout = String::from_utf8(res.stdout).unwrap();
        assert!(stdout.contains("done\n"));
        assert!(terminates(&String::from_utf8(res.stderr).unwrap()));
    }

    #[test]
    fn leaves_stdin_to_the_command() {
        let (stdin_r, mut stdin_w) = std::io::pipe().unwrap();
        std::io::Write::write_all(&mut stdin_w, b"input").unwrap();
        drop(stdin_w);
        let res = run("cat", stdin_r.into());
        assert!(res.status.success());
        assert_eq!(res.stdout, b"input");
    }

    #[test]
    fn a_closed_destination_ends_the_command_with_epipe() {
        let (out_r, out_w) = std::io::pipe().unwrap();
        drop(out_r);
        let status = spawn_captured(Command::new("yes"), Some(out_w.as_fd()), None)
            .unwrap()
            .wait()
            .unwrap();
        assert_eq!(status.signal(), Some(libc::SIGPIPE));
    }
}
