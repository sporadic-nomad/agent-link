//! Bounded output capture, shared by probes and program lookups. The caller sets the
//! limit for each stream. Each stream keeps a prefix and drains the remainder.
//! The owner retains the Unix PID until teardown; no user callbacks run here.
//!
//! **No thread reads the output.** A process that left the group can keep a pipe open for
//! as long as it runs, and a blocking read would wait for it. So the capture only reads
//! what is already in the pipes, and closes them when it returns.
use std::io::{self, Read};
#[cfg(unix)]
use std::os::fd::AsRawFd as AsRawPipe;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle as AsRawPipe;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct Stream {
    pub bytes: Vec<u8>,
    pub truncated: bool,
}
pub(crate) struct Captured {
    pub code: Option<i32>,
    pub stdout: Stream,
    pub stderr: Stream,
}

/// How much one pass reads from a stream. It's more than a pipe holds by default, so the
/// pass after `cmd` exits reads the rest of its output. Without a limit, a process that
/// keeps writing could hold up the deadline.
const PASS_LIMIT: usize = 256 * 1024;

/// One stream, read without blocking.
struct Reader<P> {
    /// `None` once the output has closed.
    pipe: Option<P>,
    stream: Stream,
    limit: usize,
}

impl<P: Read + AsRawPipe> Reader<P> {
    fn new(pipe: P, limit: usize) -> io::Result<Self> {
        #[cfg(unix)]
        set_nonblocking(&pipe)?;
        Ok(Self {
            pipe: Some(pipe),
            stream: Stream::default(),
            limit,
        })
    }

    /// Reads what is there now, up to [`PASS_LIMIT`]. Returns whether there was anything.
    fn read_available(&mut self) -> io::Result<bool> {
        let mut buf = [0; 4096];
        let mut total = 0;
        while let Some(pipe) = self.pipe.as_mut().filter(|_| total < PASS_LIMIT) {
            match read_now(pipe, &mut buf)? {
                None => break,
                Some(0) => self.pipe = None,
                Some(n) => {
                    total += n;
                    let keep = n.min(self.limit.saturating_sub(self.stream.bytes.len()));
                    self.stream.bytes.extend_from_slice(&buf[..keep]);
                    self.stream.truncated |= keep < n;
                }
            }
        }
        Ok(total > 0)
    }

    fn is_closed(&self) -> bool {
        self.pipe.is_none()
    }
}

/// Only changes this end: the child's end is a separate file description.
#[cfg(unix)]
fn set_nonblocking(pipe: &impl AsRawPipe) -> io::Result<()> {
    let fd = pipe.as_raw_fd();
    // SAFETY: `pipe` keeps `fd` open for both calls, which only read and set its flags.
    let result = unsafe {
        match libc::fcntl(fd, libc::F_GETFL) {
            -1 => -1,
            flags => libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK),
        }
    };
    if result == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Reads without blocking. `None` means that there is nothing to read yet, and `Some(0)`
/// that every writer has closed the pipe.
#[cfg(unix)]
fn read_now(pipe: &mut impl Read, buf: &mut [u8]) -> io::Result<Option<usize>> {
    loop {
        match pipe.read(buf) {
            Ok(n) => return Ok(Some(n)),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

/// As on Unix. Nothing else reads this pipe, so bytes that are there stay there, and
/// reading no more than that can't block.
#[cfg(windows)]
fn read_now(pipe: &mut (impl Read + AsRawPipe), buf: &mut [u8]) -> io::Result<Option<usize>> {
    use windows_sys::Win32::Foundation::ERROR_BROKEN_PIPE;
    use windows_sys::Win32::System::Pipes::PeekNamedPipe;

    let mut available = 0;
    // SAFETY: `pipe` keeps the handle open for the call. The null pointers mean that only
    // the number of bytes is returned, in `available`.
    let ok = unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &mut available,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(code) if code == ERROR_BROKEN_PIPE as i32 => Ok(Some(0)),
            _ => Err(error),
        };
    }
    if available == 0 {
        return Ok(None);
    }
    let len = buf.len().min(available as usize);
    match pipe.read(&mut buf[..len]) {
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(None),
        result => result.map(Some),
    }
}

struct Owner(Option<Child>);
impl Owner {
    fn child(&mut self) -> &mut Child {
        self.0.as_mut().expect("owner holds child until drop")
    }
    fn exit(&mut self) -> io::Result<Option<Option<i32>>> {
        #[cfg(unix)]
        {
            crate::pty::peek_exit(self.child().id()).map(|exit| exit.map(|e| e.status))
        }
        #[cfg(not(unix))]
        {
            self.child().try_wait().map(|exit| exit.map(|e| e.code()))
        }
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        let Some(mut child) = self.0.take() else {
            return;
        };
        #[cfg(unix)]
        {
            // Recheck ownership immediately before signalling. An external reaper can
            // still race this check; PID checks and signals are not atomic.
            if matches!(crate::pty::peek_exit(child.id()), Err(e) if e.raw_os_error() == Some(libc::ECHILD))
            {
                return;
            }
            crate::proc::kill_tree(child.id());
        }
        #[cfg(windows)]
        if !matches!(child.try_wait(), Ok(Some(_))) {
            crate::proc::kill_process_tree(child.id());
        }
        let _ = child.kill();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match child.try_wait() {
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                Ok(None) => {
                    let _ = std::thread::Builder::new()
                        .name("agent-link-reaper".into())
                        .spawn(move || {
                            let _ = child.wait();
                        });
                    break;
                }
                _ => break,
            }
        }
    }
}

/// Runs `cmd` and keeps up to `limit` bytes of each stream. `Ok(None)` means it or its
/// output didn't finish in time. On Unix, it runs in its own session, and its process group
/// is always killed at the end. A process that left that group isn't. On Windows, its
/// process tree is killed unless it has already exited.
#[cfg(any(test, feature = "probe"))]
pub(crate) fn capture(
    cmd: Command,
    timeout: Duration,
    limit: usize,
) -> io::Result<Option<Captured>> {
    run(cmd, timeout, limit, None)
}

/// [`capture`] that doesn't wait for another process to close the output. Once `cmd` exits,
/// its process group is killed, and the output gets [`LEFTOVER_GRACE`] to close. Then this
/// returns what was read, even if a process outside the group still has it open. That
/// process can't write to it any more: on Unix, it gets `SIGPIPE` or an error.
#[cfg(unix)]
pub(crate) fn capture_until_exit(
    cmd: Command,
    timeout: Duration,
    limit: usize,
) -> io::Result<Option<Captured>> {
    run(cmd, timeout, limit, Some(LEFTOVER_GRACE))
}

/// Long enough to read what `cmd` wrote before it exited. Only used if a process outside
/// its group keeps the output open.
#[cfg(unix)]
const LEFTOVER_GRACE: Duration = Duration::from_millis(500);

fn run(
    mut cmd: Command,
    timeout: Duration,
    limit: usize,
    leftover_grace: Option<Duration>,
) -> io::Result<Option<Captured>> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and preserves group ownership for teardown.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    crate::proc::no_console_window(&mut cmd);
    let deadline = Instant::now() + timeout;
    let mut owner = Owner(Some(
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?,
    ));
    // Piped handles are guaranteed by the command construction above.
    let mut out = Reader::new(owner.child().stdout.take().expect("piped stdout"), limit)?;
    let mut err = Reader::new(owner.child().stderr.take().expect("piped stderr"), limit)?;
    // Set once `cmd` has exited: when to stop waiting for the output to close.
    let mut give_up = None;
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Ok(None);
        }
        // Read both, even if the first had something.
        let was_read = out.read_available()? | err.read_available()?;
        let closed = out.is_closed() && err.is_closed();
        if closed || leftover_grace.is_some() {
            if let Some(code) = owner.exit()? {
                if closed || give_up.is_some_and(|at| now >= at) {
                    return Ok(Some(Captured {
                        code,
                        stdout: out.stream,
                        stderr: err.stream,
                    }));
                }
                if let (None, Some(grace)) = (give_up, leftover_grace) {
                    // `exit` didn't reap it on Unix, so its PID still names its group.
                    crate::proc::kill_tree(owner.child().id());
                    give_up = Some(now + grace);
                }
            }
        }
        if !was_read {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// `sleep` keeps stdout open after the shell exits.
    fn leaves_a_process(output: &str) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", &format!("/bin/sleep 300 & {output}")])
            .stdin(Stdio::null());
        cmd
    }

    #[test]
    fn only_capture_until_exit_ignores_output_that_another_process_keeps_open() {
        let output = capture_until_exit(
            leaves_a_process("printf done; exit 7"),
            Duration::from_secs(60),
            100,
        );
        let output = output.unwrap().expect("finished in time");
        assert_eq!(output.code, Some(7));
        assert_eq!(output.stdout.bytes, b"done");

        // Probes still wait for the output to close.
        let output = capture(leaves_a_process(":"), Duration::from_secs(1), 100);
        assert!(output.unwrap().is_none());
    }

    /// The grace period is long here, so a slow host can't fail this. Job control gives
    /// the late writer its own group, so it isn't killed, and the output closes when it ends.
    #[test]
    fn output_is_still_read_after_the_process_exits() {
        if !std::path::Path::new("/bin/bash").exists() {
            eprintln!("skipped: /bin/bash is not installed");
            return;
        }
        let mut cmd = Command::new("/bin/bash");
        let script = "set -m; (/bin/sleep 0.3; printf late) & printf 'early '";
        cmd.args(["-c", script]).stdin(Stdio::null());
        let wait = Duration::from_secs(60);
        let output = run(cmd, wait, 100, Some(wait)).unwrap();
        let output = output.expect("finished in time");
        assert_eq!(output.code, Some(0));
        assert_eq!(output.stdout.bytes, b"early late");
    }

    /// Without that kill, the output would stay open until the deadline.
    #[test]
    fn the_group_is_killed_as_soon_as_the_process_exits() {
        let wait = Duration::from_secs(60);
        let output = run(leaves_a_process("printf done"), wait, 100, Some(wait));
        let output = output.unwrap().expect("the group was killed at exit");
        assert_eq!(output.stdout.bytes, b"done");
    }

    /// Job control gives the writer its own group, so it outlives the capture. Its writes
    /// fail only once nothing here has either pipe open. It stops by itself after 30 s.
    #[test]
    fn no_reader_or_pipe_outlives_the_capture() {
        if !std::path::Path::new("/bin/bash").exists() {
            eprintln!("skipped: /bin/bash is not installed");
            return;
        }
        let script = "set -m; (trap '' PIPE; for i in {1..300}; do /bin/sleep 0.1; \
                      printf x 2>/dev/null || printf x >&2 || { : >\"$0\"; exit; }; done) &";
        let dir = tempfile::tempdir().unwrap();
        let start = |name: &str| {
            let closed = dir.path().join(name);
            let mut cmd = Command::new("/bin/bash");
            cmd.args(["-c", script]).arg(&closed).stdin(Stdio::null());
            (cmd, closed)
        };
        let (cmd, after_exit) = start("after-exit");
        let output = capture_until_exit(cmd, Duration::from_secs(60), 100).unwrap();
        assert_eq!(output.expect("finished in time").code, Some(0));
        let (cmd, after_timeout) = start("after-timeout");
        let output = capture(cmd, Duration::from_secs(1), 100).unwrap();
        assert!(output.is_none(), "the writer keeps the output open");

        let deadline = Instant::now() + Duration::from_secs(20);
        for closed in [after_exit, after_timeout] {
            while !closed.exists() {
                assert!(Instant::now() < deadline, "{closed:?}: still being read");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[test]
    fn output_that_never_stops_cannot_delay_the_deadline() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "yes & exec yes >&2"]).stdin(Stdio::null());
        let started = Instant::now();
        let output = capture_until_exit(cmd, Duration::from_secs(1), 100);
        assert!(output.unwrap().is_none());
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn capture_until_exit_still_stops_at_the_deadline() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "printf early; exec /bin/sleep 300"])
            .stdin(Stdio::null());
        let output = capture_until_exit(cmd, Duration::from_secs(1), 100);
        assert!(output.unwrap().is_none());
    }

    #[test]
    fn each_stream_keeps_up_to_the_callers_limit_and_drains_the_rest() {
        for limit in [0, 10, 8 * 1024, 64 * 1024] {
            for extra in [0, 1, 100_000] {
                let mut cmd = Command::new("/bin/sh");
                let script = format!("printf '%{0}s' ''; printf '%{0}s' '' >&2", limit + extra);
                // `%0s` would still be valid, but some shells read the 0 as a flag.
                let script = if limit + extra == 0 { ":" } else { &script };
                cmd.args(["-c", script]).stdin(Stdio::null());
                let output = capture(cmd, Duration::from_secs(60), limit)
                    .unwrap()
                    .expect("finished in time");
                assert_eq!(output.code, Some(0));
                for stream in [output.stdout, output.stderr] {
                    assert_eq!(stream.bytes.len(), limit, "{limit} + {extra}");
                    assert_eq!(stream.truncated, extra > 0, "{limit} + {extra}");
                }
            }
        }
    }
}

/// Windows reads pipes differently (see `read_now`).
#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    fn cmd(script: &str) -> Command {
        let mut cmd = Command::new(crate::proc::system32_program("cmd"));
        cmd.args(["/d", "/c", script]).stdin(Stdio::null());
        cmd
    }

    #[test]
    fn both_streams_and_the_exit_code_are_captured() {
        let script = "echo out& echo err>&2& exit 7";
        let output = capture(cmd(script), Duration::from_secs(60), 100);
        let output = output.unwrap().expect("finished in time");
        assert_eq!(output.code, Some(7));
        assert!(output.stdout.bytes.starts_with(b"out"));
        assert!(output.stderr.bytes.starts_with(b"err"));
        assert!(!output.stdout.truncated && !output.stderr.truncated);
    }

    /// This is more than the pipe holds, so it must be drained for the process to exit.
    #[test]
    fn output_over_the_limit_is_drained() {
        let script = format!("for /L %i in (1,1,2000) do @echo {}", "x".repeat(100));
        let output = capture(cmd(&script), Duration::from_secs(60), 100);
        let output = output.unwrap().expect("finished in time");
        assert_eq!(output.stdout.bytes, [b'x'; 100]);
        assert!(output.stdout.truncated);
    }

    #[test]
    fn a_quiet_process_still_times_out() {
        let script = "ping -n 60 127.0.0.1 >nul";
        let started = Instant::now();
        let output = capture(cmd(script), Duration::from_secs(1), 100);
        assert!(output.unwrap().is_none());
        assert!(started.elapsed() < Duration::from_secs(30));
    }
}
