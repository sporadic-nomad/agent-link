//! Antigravity's dummy-key checks and their sandbox. A stub tests the sandbox before any
//! ACP process starts in it.

use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use agent_link::acp;
use agent_link::agent::Permissions;
use agent_link::rpc::RpcSpawnSpec;

use super::acp::{acp_new, acp_open, acp_refusal};
use super::output::{Check, Label, Stop, count, say};
use super::processes::{Processes, lock};
use super::run::{
    Agent, CLOSE, ONE_AT_A_TIME, REQUEST, Run, live, private_folder, real, require_opt_in,
};

const SANDBOX: &str = "/usr/bin/sandbox-exec";

/// Runs only `program`. It cannot start other programs, open links, use the login
/// keychain, connect anywhere except loopback, read the real home folder or write
/// outside `root`.
fn sandbox_policy(program: &Path, root: &Path, home: &Path) -> Check<String> {
    let quoted = |path: &Path| {
        path.to_str()
            .filter(|p| !p.contains(['"', '\\']) && !p.contains(char::is_control))
            .map(|p| format!("\"{p}\""))
            .ok_or(Stop(Label::SandboxUnproven))
    };
    let (program, root, home) = (quoted(program)?, quoted(root)?, quoted(home)?);
    Ok(format!(
        "(version 1)(allow default)\
         (deny process-fork)(deny process-exec*)(allow process-exec (literal {program}))\
         (deny lsopen)\
         (deny mach-lookup (global-name \"com.apple.SecurityServer\"))\
         (deny network*)\
         (allow network-bind network-inbound (local ip \"localhost:*\"))\
         (allow network-outbound (remote ip \"localhost:*\"))\
         (deny file-read* (subpath {home}))(allow file-read* (literal {program}))\
         (deny file-write*)(allow file-write* (subpath {root}) (literal \"/dev/null\"))"
    ))
}

/// Addresses reserved for documentation (RFC 5737) never reach a real host.
const RESERVED: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 80);
const STUB_PORT: &str = "EVIDENCE_STUB_PORT";
const STUB_HOME: &str = "EVIDENCE_STUB_HOME";
const STUB_OUTSIDE: &str = "EVIDENCE_STUB_OUTSIDE";
const STUB_DONE: &str = "EVIDENCE_STUB_DONE";
pub(super) const STUB_PASSED: i32 = 0b111_1111;
/// How long the stub can take, in seconds.
const STUB: u64 = 30;

/// Runs inside the sandbox, started by [`prove_sandbox`] with the `EVIDENCE_STUB_*`
/// variables. Does nothing without them. Each exit-code bit is one proven limit, but only
/// if the stub also wrote its code to the [`STUB_DONE`] file after its last check.
pub(super) fn sandbox_stub() {
    let (Some(port), Some(home), Some(outside), Some(done)) = (
        std::env::var(STUB_PORT).ok().and_then(|p| p.parse().ok()),
        std::env::var_os(STUB_HOME),
        std::env::var_os(STUB_OUTSIDE),
        std::env::var_os(STUB_DONE),
    ) else {
        return;
    };
    let denied = |error: &std::io::Error| error.kind() == std::io::ErrorKind::PermissionDenied;
    let wait = Duration::from_secs(3);
    let mut forked = Command::new("/usr/bin/true");
    // SAFETY: the hook does nothing; it makes `Command` use fork instead of posix_spawn.
    unsafe { forked.pre_exec(|| Ok(())) };
    let checks = [
        Command::new("/usr/bin/true")
            .status()
            .is_err_and(|e| denied(&e)),
        forked.status().is_err_and(|e| denied(&e)),
        TcpStream::connect_timeout(&RESERVED, wait).is_err_and(|e| denied(&e)),
        TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), wait).is_ok(),
        std::fs::read_dir(home).is_err_and(|e| denied(&e)),
        std::fs::write(outside, "").is_err_and(|e| denied(&e)),
        // Last: if this were allowed, the process would become `true` and exit with 0.
        denied(&Command::new("/usr/bin/true").exec()),
    ];
    let code: i32 = checks
        .iter()
        .enumerate()
        .map(|(bit, passed)| i32::from(*passed) << bit)
        .sum();
    if std::fs::write(done, code.to_string()).is_err() {
        std::process::abort();
    }
    std::process::exit(code);
}

fn real_home() -> Check<PathBuf> {
    let home = std::env::var_os("HOME").ok_or(Stop(Label::SandboxUnproven))?;
    std::fs::canonicalize(home).map_err(|_| Stop(Label::SandboxUnproven))
}

fn prove_sandbox(home: &Path) -> Check<()> {
    let unproven = |_| Stop(Label::SandboxUnproven);
    let program = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(unproven)?;
    let (root, other) = (private_folder()?, private_folder()?);
    let outside = real(&other)?.join("blocked");
    let done = real(&root)?.join("stub-done");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(unproven)?;
    let port = listener.local_addr().map_err(unproven)?.port();
    let mut stub = Command::new(SANDBOX);
    stub.arg("-p")
        .arg(sandbox_policy(&program, &real(&root)?, home)?)
        .arg(&program)
        .args(["--exact", "sandbox_stub", "--test-threads=1"])
        .env_clear()
        .env(STUB_PORT, port.to_string())
        .env(STUB_HOME, home)
        .env(STUB_OUTSIDE, &outside)
        .env(STUB_DONE, &done)
        .env("TMPDIR", real(&root)?)
        .current_dir(real(&root)?)
        .stdin(Stdio::null());
    let output = agent_link::proc::output_with_timeout(stub, Duration::from_secs(STUB))
        .map_err(unproven)?
        .ok_or(Stop(Label::SandboxUnproven))?;
    let rows = proven_limits(output.status.code(), &done).ok_or(Stop(Label::SandboxUnproven))?;
    for (row, label) in rows {
        say(row, label);
    }
    if output.status.code() == Some(STUB_PASSED) && !outside.exists() {
        Ok(())
    } else {
        Err(Stop(Label::SandboxUnproven))
    }
}

/// The limits that a finished stub proved, or `None` if it didn't finish. A failed program
/// can exit with any code: 127, which shells use for a missing program, sets every bit.
pub(super) fn proven_limits(code: Option<i32>, done: &Path) -> Option<Vec<(&'static str, Label)>> {
    let code = code?;
    if std::fs::read_to_string(done).ok()? != code.to_string() {
        return None;
    }
    let rows = [
        "sandbox-program",
        "sandbox-fork",
        "sandbox-remote-connection",
        "sandbox-loopback-allowed",
        "sandbox-home-read",
        "sandbox-outside-write",
        "sandbox-replace-program",
    ];
    let label = |bit: usize, row: &str| match (code & (1 << bit) != 0, row) {
        (true, "sandbox-loopback-allowed") => Label::Yes,
        (true, _) => Label::Blocked,
        (false, _) => Label::NotProven,
    };
    let rows = rows.into_iter().enumerate();
    Some(rows.map(|(bit, row)| (row, label(bit, row))).collect())
}

/// A loopback server that answers every request with 404. It counts requests, keeps
/// nothing from them and stops when dropped.
struct Server {
    port: u16,
    requests: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Server {
    fn start() -> Check<Self> {
        let failed = |_| Stop(Label::StartFailed);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(failed)?;
        listener.set_nonblocking(true).map_err(failed)?;
        let port = listener.local_addr().map_err(failed)?.port();
        let requests = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen, stopped) = (Arc::clone(&requests), Arc::clone(&stop));
        let worker = std::thread::Builder::new()
            .name("evidence-server".into())
            .spawn(move || {
                while !stopped.load(Ordering::Acquire) {
                    let Ok((mut stream, _)) = listener.accept() else {
                        std::thread::sleep(Duration::from_millis(10));
                        continue;
                    };
                    let wait = Some(Duration::from_secs(1));
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(wait);
                    let _ = stream.set_write_timeout(wait);
                    if matches!(stream.read(&mut [0u8; 4096]), Ok(n) if n > 0) {
                        seen.fetch_add(1, Ordering::AcqRel);
                        let reply = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\
                                     Connection: close\r\n\r\n";
                        let _ = stream.write_all(reply.as_bytes());
                    }
                }
            })
            .map_err(failed)?;
        Ok(Self {
            port,
            requests,
            stop,
            worker: Some(worker),
        })
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// What a key check changes from a cleared environment and an empty temporary home.
#[derive(Clone, Copy)]
struct Setup<'a> {
    /// A loopback server to use instead of Google's.
    server: Option<&'a Server>,
    /// Whether the home holds [`PROVIDER_SETTING`].
    provider: bool,
}

/// The only file, and the only setting, that the 1.5.17 check put in its temporary home.
pub(super) const SETTINGS_FILE: &str = ".gemini/antigravity-cli/settings.json";
pub(super) const PROVIDER_SETTING: &str = "{\"modelProvider\":\"gemini\"}\n";

/// Writes [`PROVIDER_SETTING`] to `root`, a new temporary home. Refuses any folder that
/// isn't empty or is inside the real home, so it can't change the user's settings.
pub(super) fn write_provider_setting(root: &Path, real_home: &Path) -> Check<()> {
    let failed = |_| Stop(Label::FileWrite);
    let root = std::fs::canonicalize(root).map_err(failed)?;
    let used = std::fs::read_dir(&root).map_err(failed)?.next().is_some();
    if used || root.starts_with(real_home) || real_home.starts_with(&root) {
        return Err(Stop(Label::FileWrite));
    }
    let file = root.join(SETTINGS_FILE);
    let folder = file.parent().ok_or(Stop(Label::FileWrite))?;
    std::fs::create_dir_all(folder)
        .and_then(|()| std::fs::write(&file, PROVIDER_SETTING))
        .map_err(failed)
}

/// Starts one sandboxed ACP process in its own temporary home and tries `session/new`.
fn antigravity_session(run: &Run, home: &Path, key: bool, setup: Setup<'_>) -> Check<Label> {
    let folder = private_folder()?;
    let root = real(&folder)?;
    if setup.provider {
        write_provider_setting(&root, home)?;
    }
    let program = std::fs::canonicalize(&run.program).map_err(|_| Stop(Label::ProgramMissing))?;
    let program_text = program.to_str().ok_or(Stop(Label::ProgramMissing))?;
    let mut launch = run.launch(Permissions::Unattended)?;
    let policy = sandbox_policy(&program, &root, home)?;
    let mut args = vec!["-p".into(), policy, program_text.into()];
    args.append(&mut launch.args);
    args.push("--disable-telemetry".into());
    launch.args = args;
    launch.launcher = SANDBOX.into();
    let mut spec = RpcSpawnSpec::new(launch, &root);
    spec.log_key = "evidence".into();
    // No startup files, and nothing inherited.
    spec.shell = Some("/bin/sh".into());
    spec.env.inherit = false;
    spec.env
        .set("HOME", &root)
        .set("TMPDIR", &root)
        .set("PATH", &root);
    for (name, value) in run.agent.updates_off() {
        spec.env.set(*name, *value);
    }
    if key {
        spec.env
            .set("GEMINI_API_KEY", "dummy-key-for-a-local-check");
    }
    if let Some(server) = setup.server {
        spec.env.set("GOOGLE_GEMINI_BASE_URL", server.url());
    }
    let before = lock(&run.processes.seen).len();
    let result = {
        // Any failure before `session/new` means that the CLI can't run inside these
        // limits. Too little time left for a whole step stops the check instead.
        let by = run.by(REQUEST)?;
        match acp_open(spec, by) {
            Err(_) => Label::CouldNotRun,
            Ok((client, events)) => {
                let by = run.by(REQUEST)?;
                match acp_new(&client, &events, &root, by) {
                    Ok(outcome) => match &*outcome {
                        acp::RequestOutcome::Response(_) => Label::Started,
                        acp::RequestOutcome::RemoteError(error) => acp_refusal(error),
                        _ => Label::SessionFailed,
                    },
                    Err(Stop(label)) => label,
                }
            }
        }
    };
    run.finish_process()?;
    // `sh` and `sandbox-exec` replace themselves, so one process is the expected count.
    let started = lock(&run.processes.seen).len().saturating_sub(before);
    count("processes-in-sandbox", started);
    Ok(result)
}

/// What the two `session/new` results show about the key. The two processes differ only
/// in the key. If both were refused, the key may never have been checked, so that proves
/// nothing.
pub(super) fn key_result(without: Label, with: Label) -> Label {
    match (without, with) {
        (Label::CouldNotRun, _) | (_, Label::CouldNotRun) => Label::CouldNotRun,
        (Label::RefusedAuthentication | Label::RefusedOther, Label::Started) => {
            Label::WorksOnlyWithKey
        }
        (Label::Started, Label::Started) => Label::StartsWithoutKey,
        _ => Label::NotProven,
    }
}

/// The sandbox's stub, then a session without the key and one with it.
const KEY_CHECK: u64 = STUB + CLOSE + 2 * (2 * REQUEST + CLOSE);

/// Tries `session/new` without and then with the dummy key. No prompt is sent.
fn antigravity_key_check(run: &Run, setup: Setup<'_>) -> Check<()> {
    let home = real_home()?;
    run.by(STUB)?;
    prove_sandbox(&home)?;
    say("sandbox", Label::Passed);
    run.finish_process()?;
    let requests = || {
        setup
            .server
            .map_or(0, |s| s.requests.load(Ordering::Acquire))
    };
    let without = antigravity_session(run, &home, false, setup)?;
    say("session-without-key", without);
    let before = requests();
    let with = antigravity_session(run, &home, true, setup)?;
    say("session-with-dummy-key", with);
    if setup.server.is_some() {
        count("server-requests-without-key", before);
        count("server-requests-with-dummy-key", requests() - before);
    }
    let row = if setup.provider {
        "key-with-provider-setting"
    } else {
        "key-with-empty-home"
    };
    say(row, key_result(without, with));
    Ok(())
}

pub(super) fn antigravity_key_session() {
    let name = "antigravity_key_session";
    live(name, Agent::Antigravity, KEY_CHECK, |run| {
        let setup = Setup {
            server: None,
            provider: false,
        };
        antigravity_key_check(run, setup)
    });
}

pub(super) fn antigravity_key_session_with_server() {
    let name = "antigravity_key_session_with_server";
    live(name, Agent::Antigravity, KEY_CHECK, |run| {
        let server = Server::start()?;
        let setup = Setup {
            server: Some(&server),
            provider: false,
        };
        antigravity_key_check(run, setup)
    });
}

pub(super) fn antigravity_key_session_with_provider_setting() {
    let name = "antigravity_key_session_with_provider_setting";
    live(name, Agent::Antigravity, KEY_CHECK, |run| {
        let server = Server::start()?;
        let setup = Setup {
            server: Some(&server),
            provider: true,
        };
        antigravity_key_check(run, setup)
    });
}

/// Runs only harmless stubs, so it also shows the limits before any CLI runs.
pub(super) fn sandbox_blocks_programs_and_remote_connections() {
    require_opt_in("sandbox_blocks_programs_and_remote_connections");
    let _only = lock(&ONE_AT_A_TIME);
    let processes = Processes::follow().expect("follow processes");
    let proven = real_home().and_then(|home| prove_sandbox(&home));
    assert_eq!(processes.end_all().ok(), Some(0));
    assert!(proven.is_ok());
}
