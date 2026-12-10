//! Captures non-interactive command output on independently relayed byte streams.
//!
//! Each relay forwards the bytes queued when it observes command exit, without
//! waiting for descendant EOF. Descendants writing to closed pipes get `EPIPE`.
//! Files and devices are inherited directly; captured streams with the same
//! destination retain their combined write order.

use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::process::{Child, Command, ExitStatus, Stdio};

use nix::errno::Errno;
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::signal::{SigSet, Signal};
use nix::sys::socket::{SockType, getsockopt, sockopt};
use nix::sys::stat::{SFlag, fstat};
use nix::unistd::Pid;

use super::sync::open_pidfd;
use crate::CAP_1_KiB;

const READ_CHUNK: usize = 64 * CAP_1_KiB;

fn wait_ready(fds: &mut [PollFd<'_>]) -> io::Result<()> {
    loop {
        match poll(fds, PollTimeout::NONE) {
            Ok(_) => return Ok(()),
            Err(Errno::EINTR) => continue,
            Err(e) => return Err(e.into()),
        }
    }
}

struct Destination<'a>(BorrowedFd<'a>);

impl<'a> Destination<'a> {
    // Leaves SIGPIPE blocked for this relay thread's lifetime.
    fn on_relay_thread(fd: BorrowedFd<'a>) -> io::Result<Self> {
        let mut mask = SigSet::empty();
        mask.add(Signal::SIGPIPE);
        mask.thread_block()?;
        Ok(Self(fd))
    }

    fn write_once(&self, buf: &[u8]) -> nix::Result<usize> {
        nix::unistd::write(self.0, buf)
    }
}

impl Write for Destination<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        loop {
            match self.write_once(buf) {
                Err(Errno::EAGAIN) => wait_ready(&mut [PollFd::new(self.0, PollFlags::POLLOUT)])?,
                result => return result.map_err(Into::into),
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct BestEffortOutput<'a>(Destination<'a>);

impl Write for BestEffortOutput<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _ = self.0.write_once(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Drops log bytes when a nonblocking destination would block.
pub(super) fn forward_logs(mut source: impl Read, dest: BorrowedFd<'_>) -> io::Result<()> {
    let dest = Destination::on_relay_thread(dest)?;
    io::copy(&mut source, &mut BestEffortOutput(dest))?;
    Ok(())
}

struct Relay<'a> {
    source: PipeReader,
    dest: BorrowedFd<'a>,
}

impl<'a> Relay<'a> {
    fn new(dest: BorrowedFd<'a>) -> io::Result<(Self, PipeWriter)> {
        let (source, sink) = io::pipe()?;
        fcntl(source.as_fd(), FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
        Ok((Self { source, dest }, sink))
    }

    fn forward(mut self, exit: BorrowedFd<'_>) -> io::Result<()> {
        let mut dest = Destination::on_relay_thread(self.dest)?;
        let mut buf = [0; READ_CHUNK];
        loop {
            let mut fds = [
                PollFd::new(exit, PollFlags::POLLIN),
                PollFd::new(self.source.as_fd(), PollFlags::POLLIN),
            ];
            wait_ready(&mut fds)?;
            if fds[0].any() == Some(true) {
                let queued = queued_bytes(&self.source)?;
                let mut tail = Vec::new();
                self.source.take(queued).read_to_end(&mut tail)?;
                return dest.write_all(&tail);
            }
            match self.source.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => dest.write_all(&buf[..n])?,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                    ) => {}
                Err(e) => return Err(e),
            }
        }
    }

    fn run(self, exit: BorrowedFd<'_>) -> io::Result<()> {
        match self.forward(exit) {
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            result => result,
        }
    }
}

fn queued_bytes(source: &PipeReader) -> io::Result<u64> {
    let mut queued: libc::c_int = 0;
    if unsafe { libc::ioctl(source.as_raw_fd(), libc::FIONREAD, &mut queued) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(queued as u64)
}

#[derive(PartialEq, Eq)]
struct StreamId(libc::dev_t, libc::ino_t);

fn stream_dest(dest: BorrowedFd<'_>) -> io::Result<Option<StreamId>> {
    let stat = fstat(dest)?;
    let stream = match SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT {
        SFlag::S_IFIFO => true,
        SFlag::S_IFSOCK => getsockopt(&dest, sockopt::SockType)? == SockType::Stream,
        _ => false,
    };
    Ok(stream.then_some(StreamId(stat.st_dev, stat.st_ino)))
}

pub(super) struct Captured<'a> {
    child: Child,
    relays: Vec<Relay<'a>>,
}

/// Relays selected pipes and stream sockets. Other stdio stays as configured.
pub(super) fn spawn_captured<'a>(
    mut cmd: Command,
    stdout: Option<BorrowedFd<'a>>,
    stderr: Option<BorrowedFd<'a>>,
) -> io::Result<Captured<'a>> {
    let mut stderr_stream = stderr.map(stream_dest).transpose()?.flatten();
    let mut relays = Vec::new();
    if let Some(stdout) = stdout
        && let Some(stream) = stream_dest(stdout)?
    {
        let (relay, sink) = Relay::new(stdout)?;
        if stderr_stream.as_ref() == Some(&stream) {
            cmd.stderr(Stdio::from(sink.as_fd().try_clone_to_owned()?));
            stderr_stream = None;
        }
        cmd.stdout(sink);
        relays.push(relay);
    }
    if let Some(stderr) = stderr
        && stderr_stream.is_some()
    {
        let (relay, sink) = Relay::new(stderr)?;
        cmd.stderr(sink);
        relays.push(relay);
    }
    let child = cmd.spawn()?;
    Ok(Captured { child, relays })
}

impl Captured<'_> {
    pub(super) fn id(&self) -> u32 {
        self.child.id()
    }

    /// Reaps the command after forwarding its captured output.
    pub(super) fn wait(mut self) -> io::Result<ExitStatus> {
        if self.relays.is_empty() {
            return self.child.wait();
        }
        let pidfd = open_pidfd(Pid::from_raw(self.child.id() as i32))?;
        let exit = pidfd.as_fd();
        let relayed = std::thread::scope(|scope| {
            let workers: Vec<_> = self
                .relays
                .into_iter()
                .map(|relay| scope.spawn(move || relay.run(exit)))
                .collect();
            workers
                .into_iter()
                .fold(Ok(()), |result, worker| result.and(worker.join().unwrap()))
        });
        // Reaping before forwarding finishes lets the signal target's PID be reused.
        relayed.and(self.child.wait())
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Seek, SeekFrom};
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::ExitStatusExt;
    use std::sync::mpsc;
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use super::*;

    const PROMPT: Duration = Duration::from_secs(5);

    fn becomes_readable(fd: BorrowedFd<'_>) -> bool {
        poll(
            &mut [PollFd::new(fd, PollFlags::POLLIN)],
            PollTimeout::try_from(PROMPT).unwrap(),
        ) == Ok(1)
    }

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

    fn full_pipe() -> (PipeReader, PipeWriter) {
        let (reader, mut writer) = io::pipe().unwrap();
        let capacity = fcntl(writer.as_fd(), FcntlArg::F_GETPIPE_SZ).unwrap() as usize;
        writer.write_all(&vec![0; capacity]).unwrap();
        (reader, writer)
    }

    #[test]
    fn full_nonblocking_log_sink_does_not_block_the_relay() {
        let (reader, writer) = full_pipe();
        fcntl(writer.as_fd(), FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).unwrap();
        let (send, recv) = mpsc::channel();
        let relay = std::thread::spawn(move || {
            send.send(forward_logs(&b"diagnostic"[..], writer.as_fd()))
                .unwrap();
        });
        let result = recv.recv_timeout(PROMPT);
        drop(reader);
        relay.join().unwrap();
        result
            .expect("log relay waited on a full destination")
            .unwrap();
    }

    #[test]
    fn blocked_stdout_does_not_delay_stderr() {
        let (out_r, out_w) = full_pipe();
        let (mut err_r, err_w) = io::pipe().unwrap();
        let (in_r, in_w) = io::pipe().unwrap();
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "printf out; printf ready >&2; read -r _ || :"])
            .stdin(in_r);

        let ready = std::thread::scope(|scope| {
            let exec = scope.spawn(move || {
                spawn_captured(cmd, Some(out_w.as_fd()), Some(err_w.as_fd()))
                    .unwrap()
                    .wait()
                    .unwrap()
            });
            let ready = becomes_readable(err_r.as_fd());
            drop((in_w, out_r));
            assert!(exec.join().unwrap().success());
            ready
        });
        assert!(ready, "blocked stdout prevented delivery to stderr");
        let mut stderr = String::new();
        err_r.read_to_string(&mut stderr).unwrap();
        assert_eq!(stderr, "ready");
    }

    #[test]
    fn preserves_write_order_and_reopenability_on_merged_socket_output() {
        let (mut reader, writer) = UnixStream::pair().unwrap();
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "printf err >/dev/stderr; printf out >/dev/stdout"]);
        let captured = spawn_captured(cmd, Some(writer.as_fd()), Some(writer.as_fd())).unwrap();
        let pidfd = open_pidfd(Pid::from_raw(captured.id() as i32)).unwrap();
        assert!(becomes_readable(pidfd.as_fd()));
        assert!(captured.wait().unwrap().success());
        drop(writer);

        let mut output = String::new();
        reader.read_to_string(&mut output).unwrap();
        assert_eq!(output, "errout");
    }

    #[test]
    fn preserves_direct_file_output() {
        let mut file = tempfile::tempfile().unwrap();
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "test -f /dev/stdout && printf file"])
            .stdout(file.try_clone().unwrap());
        let captured = spawn_captured(cmd, Some(file.as_fd()), None).unwrap();
        assert!(captured.wait().unwrap().success());

        file.seek(SeekFrom::Start(0)).unwrap();
        let mut output = String::new();
        file.read_to_string(&mut output).unwrap();
        assert_eq!(output, "file");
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
