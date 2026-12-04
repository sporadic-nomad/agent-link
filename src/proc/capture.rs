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
    /// The output was still open when its process group was killed, so its end can be
    /// missing: another process may not have passed all of it on. Only
    /// [`capture_until_exit`] sets this. A process that only keeps the output open sets it
    /// too, because the two look the same.
    // Read by probes only.
    #[cfg_attr(not(feature = "probe"), allow(dead_code))]
    pub cut_short: bool,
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
/// output didn't finish in time. On Unix, it runs in its own session, and teardown signals
/// the owned process group. Descendants that leave the group can survive. On Windows,
/// teardown attempts a best-effort process-tree kill unless the child's exit is confirmed.
#[cfg(any(test, feature = "probe"))]
pub(crate) fn capture(
    cmd: Command,
    timeout: Duration,
    limit: usize,
) -> io::Result<Option<Captured>> {
    run(cmd, timeout, limit, None)
}

/// [`capture`] that doesn't wait for another process to close the output. Once `cmd` exits,
/// the output gets time to close, as [`Leftover`] describes, and `cmd`'s process group is
/// killed. Then this returns what was read, even if a process outside the group still has
/// the output open. That process can't write to it any more: on Unix, it gets `SIGPIPE` or
/// an error. If `cmd` exits before the deadline, its output is kept, but the waits end there.
#[cfg(unix)]
pub(crate) fn capture_until_exit(
    cmd: Command,
    timeout: Duration,
    limit: usize,
) -> io::Result<Option<Captured>> {
    run(cmd, timeout, limit, Some(LEFTOVER))
}

/// How long the output gets to close once `cmd` has exited. Neither wait is used if it
/// closes straight away.
#[derive(Clone, Copy)]
struct Leftover {
    /// Before the process group is killed. A process in it can still be passing on the
    /// output of `cmd`, such as `tee` after `exec > >(tee log)`.
    before_kill: Duration,
    /// After that, in case a process outside the group is doing the same.
    after_kill: Duration,
}

#[cfg(unix)]
const LEFTOVER: Leftover = Leftover {
    before_kill: Duration::from_millis(200),
    after_kill: Duration::from_millis(500),
};

/// A targeted probe must distinguish a spawn failure from a later pipe/wait error.
#[cfg(feature = "probe")]
pub(crate) fn observe_spawn(
    cmd: Command,
    timeout: Duration,
    limit: usize,
) -> (bool, io::Result<Option<Captured>>) {
    #[cfg(unix)]
    let leftover = Some(LEFTOVER);
    #[cfg(not(unix))]
    let leftover = None;
    let mut started = false;
    let output = run_observed(cmd, timeout, limit, leftover, &mut started);
    (started, output)
}

fn run(
    cmd: Command,
    timeout: Duration,
    limit: usize,
    leftover: Option<Leftover>,
) -> io::Result<Option<Captured>> {
    run_observed(cmd, timeout, limit, leftover, &mut false)
}

fn run_observed(
    mut cmd: Command,
    timeout: Duration,
    limit: usize,
    leftover: Option<Leftover>,
    started: &mut bool,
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
    *started = true;
    // Piped handles are guaranteed by the command construction above.
    let mut out = Reader::new(owner.child().stdout.take().expect("piped stdout"), limit)?;
    let mut err = Reader::new(owner.child().stderr.take().expect("piped stderr"), limit)?;
    // Set once `cmd` has exited: when to kill its group, and then when to stop waiting for
    // the output to close. Neither is after the deadline, so they replace it.
    let (mut kill_at, mut give_up) = (None, None);
    loop {
        let now = Instant::now();
        if now >= deadline && kill_at.is_none() {
            return Ok(None);
        }
        // Read both, even if the first had something.
        let was_read = out.read_available()? | err.read_available()?;
        let closed = out.is_closed() && err.is_closed();
        if closed || leftover.is_some() {
            if let Some(code) = owner.exit()? {
                if closed || give_up.is_some_and(|at| now >= at) {
                    return Ok(Some(Captured {
                        code,
                        stdout: out.stream,
                        stderr: err.stream,
                        cut_short: give_up.is_some(),
                    }));
                }
                if let Some(wait) = leftover {
                    let kill_at = *kill_at.get_or_insert((now + wait.before_kill).min(deadline));
                    if give_up.is_none() && now >= kill_at {
                        // `exit` didn't reap it on Unix, so its PID still names its group.
                        crate::proc::kill_tree(owner.child().id());
                        give_up = Some((now + wait.after_kill).min(deadline));
                    }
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

    fn leftover(before_kill: u64, after_kill: u64) -> Leftover {
        Leftover {
            before_kill: Duration::from_secs(before_kill),
            after_kill: Duration::from_secs(after_kill),
        }
    }

    /// Runs `script` in Bash, which can give background jobs their own groups.
    fn bash(script: &str) -> Option<Command> {
        if !std::path::Path::new("/bin/bash").exists() {
            eprintln!("skipped: /bin/bash is not installed");
            return None;
        }
        let mut cmd = Command::new("/bin/bash");
        cmd.args(["-c", script]).stdin(Stdio::null());
        Some(cmd)
    }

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
        assert!(output.cut_short, "the output never closed by itself");

        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "printf done"]).stdin(Stdio::null());
        let output = capture_until_exit(cmd, Duration::from_secs(60), 100);
        assert!(!output.unwrap().expect("finished in time").cut_short);

        // Probes still wait for the output to close.
        let output = capture(leaves_a_process(":"), Duration::from_millis(300), 100);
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
        let output = run(cmd, wait, 100, Some(leftover(0, 60))).unwrap();
        let output = output.expect("finished in time");
        assert_eq!(output.code, Some(0));
        assert_eq!(output.stdout.bytes, b"early late");
    }

    /// Without that kill, the output would stay open until the deadline. The time limit is
    /// only half of that, so a slow host can't fail this.
    #[test]
    fn the_group_is_killed_after_the_process_exits() {
        let started = Instant::now();
        let output = run(
            leaves_a_process("printf done"),
            Duration::from_secs(120),
            100,
            Some(leftover(0, 120)),
        );
        let output = output.unwrap().expect("the process finished in time");
        assert_eq!(output.stdout.bytes, b"done");
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the group wasn't killed"
        );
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
        let output = capture(cmd, Duration::from_millis(300), 100).unwrap();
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
        let output = capture_until_exit(cmd, Duration::from_millis(300), 100);
        assert!(output.unwrap().is_none());
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    /// Startup files can send stdout through a process in the same group, such as `tee`.
    /// It needs time to pass on the output. The waits are long, so a slow host can't fail
    /// this, and they end as soon as the relay closes the output.
    #[test]
    fn a_relay_in_the_group_can_pass_on_the_output() {
        let script = "exec > >(/bin/sleep 0.3; exec /bin/cat); printf result";
        let Some(cmd) = bash(script) else { return };
        let wait = Duration::from_secs(60);
        let output = run(cmd, wait, 100, Some(leftover(60, 0))).unwrap();
        let output = output.expect("finished in time");
        assert_eq!(output.code, Some(0));
        assert_eq!(output.stdout.bytes, b"result");
        assert!(!output.cut_short, "the relay closed the output itself");
    }

    /// A relay that is too slow is killed with the group, and what it hadn't passed on is
    /// lost. The capture says so.
    #[test]
    fn a_relay_that_is_killed_marks_the_output_as_cut_short() {
        let script = "exec > >(/bin/cat; /bin/sleep 300); printf 'whole\npart'";
        let Some(cmd) = bash(script) else { return };
        let wait = Duration::from_secs(60);
        let output = run(cmd, wait, 100, Some(leftover(1, 60))).unwrap();
        let output = output.expect("finished in time");
        assert_eq!(output.code, Some(0));
        assert_eq!(output.stdout.bytes, b"whole\npart");
        assert!(output.cut_short);
    }

    /// Whichever wait the deadline falls in, the process had already finished. `sleep` has
    /// its own group, so it keeps the output open. A slow host may need a later deadline.
    #[test]
    fn a_deadline_after_the_process_exits_keeps_its_output() {
        for waits in [leftover(60, 60), leftover(0, 60), leftover(60, 0)] {
            let mut output = None;
            for millis in [500, 2000, 15_000, 45_000] {
                let script = "set -m; /bin/sleep 300 & printf %s $!";
                let Some(cmd) = bash(script) else { return };
                let timeout = Duration::from_millis(millis);
                let started = Instant::now();
                output = run(cmd, timeout, 100, Some(waits)).unwrap();
                assert!(started.elapsed() < timeout + Duration::from_secs(30));
                if output.is_some() {
                    break;
                }
            }
            let output = output.expect("the process finished before the deadline");
            assert_eq!(output.code, Some(0));
            let pid = String::from_utf8(output.stdout.bytes).unwrap();
            let pid: libc::pid_t = pid.parse().expect("a pid");
            assert!(pid > 1);
            // SAFETY: this test started the process. If it had ended, the output would
            // have closed, so it's still running.
            assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        }
    }

    #[test]
    fn capture_until_exit_still_stops_at_the_deadline() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "printf early; exec /bin/sleep 300"])
            .stdin(Stdio::null());
        let output = capture_until_exit(cmd, Duration::from_millis(300), 100);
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
