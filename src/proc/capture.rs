//! Bounded output capture, shared by probes and program lookups. The caller sets the
//! limit for each stream. Readers keep a prefix and drain the remainder.
//! The owner retains the Unix PID until teardown; no user callbacks run here.
use std::io::{self, Read};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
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

/// One stream, read on its own thread. What was read so far can be taken at any time.
struct Reader {
    stream: Arc<Mutex<Stream>>,
    closed: Receiver<io::Result<()>>,
    is_closed: bool,
}

impl Reader {
    fn start(mut pipe: impl Read + Send + 'static, limit: usize) -> io::Result<Self> {
        let stream = Arc::new(Mutex::new(Stream::default()));
        let shared = Arc::clone(&stream);
        let (tx, closed) = sync_channel(1);
        std::thread::Builder::new()
            .name("agent-link-capture".into())
            .spawn(move || {
                let mut buf = [0; 4096];
                let result = loop {
                    match pipe.read(&mut buf) {
                        Ok(0) => break Ok(()),
                        Ok(n) => {
                            let mut stream = shared.lock().unwrap_or_else(PoisonError::into_inner);
                            let keep = n.min(limit.saturating_sub(stream.bytes.len()));
                            stream.bytes.extend_from_slice(&buf[..keep]);
                            stream.truncated |= keep < n;
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) => break Err(e),
                    }
                };
                let _ = tx.send(result);
            })?;
        Ok(Self {
            stream,
            closed,
            is_closed: false,
        })
    }

    fn is_closed(&mut self) -> io::Result<bool> {
        if let Ok(result) = self.closed.try_recv() {
            result?;
            self.is_closed = true;
        }
        Ok(self.is_closed)
    }

    fn take(&self) -> Stream {
        std::mem::take(&mut *self.stream.lock().unwrap_or_else(PoisonError::into_inner))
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
/// returns what was read, even if a process outside the group still has it open.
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
    let mut out = Reader::start(owner.child().stdout.take().expect("piped stdout"), limit)?;
    let mut err = Reader::start(owner.child().stderr.take().expect("piped stderr"), limit)?;
    // Set once `cmd` has exited: when to stop waiting for the output to close.
    let mut give_up = None;
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Ok(None);
        }
        let out_closed = out.is_closed()?;
        let closed = err.is_closed()? && out_closed;
        if closed || leftover_grace.is_some() {
            if let Some(code) = owner.exit()? {
                if closed || give_up.is_some_and(|at| now >= at) {
                    return Ok(Some(Captured {
                        code,
                        stdout: out.take(),
                        stderr: err.take(),
                    }));
                }
                if let (None, Some(grace)) = (give_up, leftover_grace) {
                    // `exit` didn't reap it on Unix, so its PID still names its group.
                    crate::proc::kill_tree(owner.child().id());
                    give_up = Some(now + grace);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(5));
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
