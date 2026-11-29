//! Running a CLI: its environment, private folders, commands and deadlines. [`live`] wraps
//! every check of an agent CLI. Also holds helpers that several agents' checks share.

use std::cell::Cell;
use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_link::agent::{AgentProfile, Permissions, ProfileRegistry, RpcLaunch, RpcLaunchOptions};
use agent_link::env::EnvPolicy;
use agent_link::rpc::{RpcEvent, RpcSpawnSpec};
use agent_link::shell::{login_shell, login_shell_argv};
use crossbeam_channel::Receiver;
use serde_json::Value;
use tempfile::TempDir;

use super::output::{Check, Label, Stop, say, yes};
use super::processes::{Processes, lock};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Agent {
    Claude,
    Codex,
    OpenCode,
    Pi,
    Antigravity,
}

impl Agent {
    const ALL: [Self; 5] = [
        Self::Claude,
        Self::Codex,
        Self::OpenCode,
        Self::Pi,
        Self::Antigravity,
    ];

    fn profile(self) -> Check<Arc<dyn AgentProfile>> {
        let id = match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Pi => "pi",
            Self::Antigravity => "antigravity",
        };
        ProfileRegistry::builtin()
            .get(id)
            .ok_or(Stop(Label::ProgramMissing))
    }

    /// Per-process settings that turn updates off, also for `--version`. The vendors
    /// document the ones for Claude and Antigravity. OpenCode's docs list its variable only
    /// for 1.x, but the 2.4.2 binary also skips its update check when it is `1` or `true`.
    /// `docs/agent-launch-validation.md` covers the CLIs without one.
    pub(super) fn updates_off(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Claude => &[("DISABLE_AUTOUPDATER", "1")],
            Self::OpenCode => &[("OPENCODE_DISABLE_AUTOUPDATE", "1")],
            Self::Antigravity => &[("AGY_CLI_DISABLE_AUTO_UPDATE", "true")],
            _ => &[],
        }
    }
}

/// What a child inherits. The login shell's startup files add the user's own settings.
pub(super) const BASE_ENV: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TMPDIR",
    "SSH_AUTH_SOCK",
    "__CF_USER_TEXT_ENCODING",
];
const SYSTEM_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

pub(super) fn child_env(agent: Agent) -> EnvPolicy {
    let mut env = EnvPolicy {
        inherit: false,
        ..EnvPolicy::default()
    };
    for name in BASE_ENV {
        if let Some(value) = std::env::var_os(name) {
            env.set(*name, value);
        }
    }
    env.set("PATH", SYSTEM_PATH);
    for (name, value) in agent.updates_off() {
        env.set(*name, *value);
    }
    env
}

/// A new, empty folder that only this user can open. It is deleted when dropped.
pub(super) fn private_folder() -> Check<TempDir> {
    let failed = |_| Stop(Label::PrivateFolder);
    let folder = tempfile::Builder::new()
        .prefix("evidence-")
        .tempdir()
        .map_err(failed)?;
    std::fs::set_permissions(folder.path(), PermissionsExt::from_mode(0o700)).map_err(failed)?;
    let mode = folder
        .path()
        .metadata()
        .map_err(failed)?
        .permissions()
        .mode();
    let empty = std::fs::read_dir(folder.path())
        .map_err(failed)?
        .next()
        .is_none();
    if mode & 0o777 != 0o700 || !empty {
        return Err(Stop(Label::PrivateFolder));
    }
    Ok(folder)
}

/// The folder's path without symlinks, as the CLIs report it.
pub(super) fn real(folder: &TempDir) -> Check<PathBuf> {
    std::fs::canonicalize(folder.path()).map_err(|_| Stop(Label::PrivateFolder))
}

pub(super) struct Output {
    pub(super) success: bool,
    pub(super) stdout: String,
    pub(super) stderr: String,
}

const OUTPUT_LIMIT: usize = 1024 * 1024;

/// Runs `argv` through the login shell like a launch, with a deadline. Output from the
/// shell's startup files is dropped: only text after a marker unique to this run is kept.
pub(super) fn run_command(
    shell: &str,
    env: &EnvPolicy,
    folder: &Path,
    argv: &[&str],
    limit: Duration,
) -> Check<Output> {
    let since = std::time::SystemTime::UNIX_EPOCH
        .elapsed()
        .map_or(0, |t| t.as_nanos());
    let marker = format!("<evidence-{}-{since}>", std::process::id());
    let script = r#"printf %s "$0"; printf %s "$0" >&2; exec "$@""#;
    let (program, args) = login_shell_argv(shell, script);
    let mut command = Command::new(program);
    command.args(args).arg(&marker).args(argv);
    env.apply(&mut command);
    command.current_dir(folder).stdin(Stdio::null());
    let output = agent_link::proc::output_with_timeout(command, limit)
        .map_err(|_| Stop(Label::StartFailed))?
        .ok_or(Stop(Label::NoAnswer))?;
    let text = |bytes: Vec<u8>| {
        if bytes.len() > OUTPUT_LIMIT {
            return Err(Stop(Label::OutputTooLarge));
        }
        let text = String::from_utf8(bytes).map_err(|_| Stop(Label::OutputUnreadable))?;
        let (_, kept) = text
            .split_once(&marker)
            .ok_or(Stop(Label::OutputUnreadable))?;
        Ok(kept.to_owned())
    };
    Ok(Output {
        success: output.status.success(),
        stdout: text(output.stdout)?,
        stderr: text(output.stderr)?,
    })
}

/// The first `1.2.3` in `text`.
pub(super) fn parse_version(text: &str) -> Option<[u32; 3]> {
    text.split(|c: char| !c.is_ascii_digit() && c != '.')
        .find_map(|word| {
            let parts: Vec<u32> = word
                .split('.')
                .map(str::parse)
                .collect::<Result<_, _>>()
                .ok()?;
            <[u32; 3]>::try_from(parts).ok()
        })
}

/// The longest each step can take, in seconds. A check's limit is the sum of its steps,
/// so every wait fits even if all of them take that long. [`SPARE`] covers the rest.
pub(super) const COMMAND: u64 = 60;
/// One request to a session, such as `initialize`.
pub(super) const REQUEST: u64 = 45;
/// Closing a session, then [`Run::finish_process`], which takes about 10 seconds at most.
pub(super) const CLOSE: u64 = 20;
/// Added to every limit, for what happens between steps.
pub(super) const SPARE: u64 = 10;

pub(super) struct Run {
    pub(super) agent: Agent,
    pub(super) program: String,
    end: Instant,
    /// How long the steps so far could have taken, in seconds.
    planned: Cell<u64>,
    pub(super) processes: Processes,
}

impl Run {
    pub(super) fn new(agent: Agent, program: String) -> Check<Self> {
        Ok(Self {
            agent,
            program,
            end: Instant::now(),
            planned: Cell::new(0),
            processes: Processes::follow()?,
        })
    }

    /// Starts a new limit for the next steps.
    pub(super) fn allow(&mut self, seconds: u64) {
        self.end = Instant::now() + Duration::from_secs(seconds + SPARE);
        self.planned.set(0);
    }

    /// Whether a limit of `seconds` covered every step since it started, even if each one
    /// had taken as long as it could.
    pub(super) fn covered(&self, seconds: u64) -> bool {
        self.planned.get() <= seconds
    }

    /// The end of a wait of `seconds`. Stops unless the whole wait fits in the limit. A
    /// shorter wait could report something as not observed too soon, or send a message too
    /// early.
    pub(super) fn by(&self, seconds: u64) -> Check<Instant> {
        self.planned.set(self.planned.get() + seconds);
        let by = Instant::now() + Duration::from_secs(seconds);
        if by > self.end {
            return Err(Stop(Label::NoAnswer));
        }
        Ok(by)
    }

    pub(super) fn command(&self, folder: &Path, args: &[&str], env: &EnvPolicy) -> Check<Output> {
        let mut argv = vec![self.program.as_str()];
        argv.extend(args);
        self.by(COMMAND)?;
        let limit = Duration::from_secs(COMMAND);
        run_command(&login_shell(), env, folder, &argv, limit)
    }

    fn version(&self) -> Check<[u32; 3]> {
        let folder = private_folder()?;
        let output = self.command(&real(&folder)?, &["--version"], &child_env(self.agent))?;
        parse_version(&output.stdout)
            .or_else(|| parse_version(&output.stderr))
            .ok_or(Stop(Label::VersionUnknown))
    }

    pub(super) fn launch(&self, permissions: Permissions) -> Check<RpcLaunch> {
        self.agent
            .profile()?
            .rpc_launch_with_options(&RpcLaunchOptions::default().with_permissions(permissions))
            .map_err(|_| Stop(Label::StartFailed))
    }

    pub(super) fn spec(&self, mut launch: RpcLaunch, folder: &Path) -> RpcSpawnSpec {
        launch.launcher.clone_from(&self.program);
        let mut spec = RpcSpawnSpec::new(launch, folder);
        spec.env = child_env(self.agent);
        spec.log_key = "evidence".into();
        spec
    }

    /// Call after dropping a session and before starting the next: only one agent
    /// process runs at a time. Prints no number of processes, which could show something
    /// about the local setup, such as how many MCP servers it has.
    pub(super) fn finish_process(&self) -> Check<()> {
        self.planned.set(self.planned.get() + CLOSE);
        let killed = self.processes.end_all()?;
        say("processes-killed-after-close", yes(killed > 0));
        Ok(())
    }
}

pub(super) static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Names the one ignored check that may run.
const OPT_IN: &str = "AGENT_LINK_EVIDENCE_CHECK";

/// Fails with fixed text, before anything starts, unless [`OPT_IN`] is exactly `name`.
/// Without it, `--ignored` alone would run every live check.
pub(super) fn require_opt_in(name: &str) {
    if std::env::var_os(OPT_IN).is_none_or(|value| value != name) {
        say("stopped", Label::NotOptedIn);
        panic!("evidence check not opted in");
    }
}

/// Runs the live check called `name` between two version checks, and confirms that
/// nothing it started is still running. `seconds` is the limit for the check's own steps:
/// each version check has its own. Everything printed on the way is fixed text, numeric
/// versions, or the sandboxed checks' own counts.
pub(super) fn live(name: &str, agent: Agent, seconds: u64, check: impl FnOnce(&Run) -> Check<()>) {
    // Panic messages can hold child output, so every thread's message becomes fixed text.
    std::panic::set_hook(Box::new(|_| eprintln!("evidence: stopped")));
    require_opt_in(name);
    let _only = lock(&ONE_AT_A_TIME);
    let outcome = catch_unwind(AssertUnwindSafe(|| live_steps(agent, seconds, check)))
        .unwrap_or(Err(Stop(Label::Panicked)));
    match outcome {
        Ok(()) => say("outcome", Label::Completed),
        Err(Stop(label)) => {
            say("stopped", label);
            panic!("evidence check stopped");
        }
    }
}

/// The program to check. Its own file name must be this agent's launcher. If it's a
/// symlink, such as to a versioned file, its target can't be another agent's launcher.
fn program_for(agent: Agent) -> Check<String> {
    let launchers = agent.profile()?.launchers();
    let program = match std::env::var_os("AGENT_LINK_EVIDENCE_PROGRAM") {
        Some(program) => Some(PathBuf::from(program)),
        None => agent_link::resolve::find_on_path(launchers),
    };
    let program = program
        .filter(|p| p.is_absolute() && p.is_file())
        .ok_or(Stop(Label::ProgramMissing))?;
    let target = std::fs::canonicalize(&program).map_err(|_| Stop(Label::ProgramMissing))?;
    let named = |path: &Path, names: &[&str]| {
        let name = path.file_name().and_then(OsStr::to_str);
        name.is_some_and(|name| names.contains(&name))
    };
    for other in Agent::ALL.into_iter().filter(|other| *other != agent) {
        if named(&target, other.profile()?.launchers()) {
            return Err(Stop(Label::ProgramUnexpected));
        }
    }
    if !named(&program, launchers) {
        return Err(Stop(Label::ProgramUnexpected));
    }
    program
        .into_os_string()
        .into_string()
        .map_err(|_| Stop(Label::ProgramMissing))
}

fn live_steps(agent: Agent, seconds: u64, check: impl FnOnce(&Run) -> Check<()>) -> Check<()> {
    let mut run = Run::new(agent, program_for(agent)?)?;
    run.allow(COMMAND + CLOSE);
    println!(
        "evidence platform: {}-{}",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let before = run.version()?;
    let [major, minor, patch] = before;
    println!("evidence version: {major}.{minor}.{patch}");
    if let Ok(expected) = std::env::var("AGENT_LINK_EVIDENCE_VERSION") {
        if parse_version(&expected) != Some(before) {
            return Err(Stop(Label::VersionUnexpected));
        }
    }
    run.finish_process()?;
    run.allow(seconds);
    let result =
        catch_unwind(AssertUnwindSafe(|| check(&run))).unwrap_or(Err(Stop(Label::Panicked)));
    let covered = run.covered(seconds);
    // Clean up before reporting, and check the version even if the test stopped. It may
    // have used up its limit, so this version check gets its own.
    let cleaned = run.finish_process();
    run.allow(COMMAND + CLOSE);
    let after = run.version();
    let version = match after {
        Ok(after) if after == before => Label::Unchanged,
        Ok(_) => Label::VersionChanged,
        Err(_) => Label::VersionUnknown,
    };
    say("version-after", version);
    let cleaned = cleaned.and(run.finish_process());
    say("processes-left", yes(!run.processes.running().is_empty()));
    cleaned?;
    result?;
    if version != Label::Unchanged {
        return Err(Stop(version));
    }
    // The offline stubs' runs fail here if a check's limit is too short.
    if !covered {
        return Err(Stop(Label::LimitTooShort));
    }
    Ok(())
}

pub(super) const PROMPT: &str = "Reply with the single word OK.";

/// Starts as an MCP server or hook, creates `path` and exits. Harmless.
pub(super) const TOUCH: &str = "/usr/bin/touch";

pub(super) fn appears(path: &Path, by: Instant) -> Label {
    loop {
        if path.exists() {
            return Label::Started;
        }
        if Instant::now() >= by {
            return Label::NotObserved;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The next stdout frame, or `None` from the deadline on, even if more are waiting.
pub(super) fn next_frame(events: &Receiver<RpcEvent>, by: Instant) -> Check<Option<Value>> {
    if Instant::now() >= by {
        return Ok(None);
    }
    match events.recv_deadline(by) {
        Ok(RpcEvent::Line { line, .. }) => serde_json::from_str(&line)
            .map(Some)
            .map_err(|_| Stop(Label::OutputUnreadable)),
        Ok(RpcEvent::StdinError { .. }) => Err(Stop(Label::SessionFailed)),
        Ok(_) => Err(Stop(Label::EndedBeforeReady)),
        Err(crossbeam_channel::RecvTimeoutError::Timeout) => Ok(None),
        Err(_) => Err(Stop(Label::EndedBeforeReady)),
    }
}
