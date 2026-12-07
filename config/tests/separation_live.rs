//! Live check that an extra account keeps its own login (T-041). The `claude` and `codex`
//! tests are ignored: they run the installed agent, wait for the developer to sign in, and
//! send one short prompt with the new account.
//!
//! Run one agent at a time **from your own terminal**, not from inside an agent session,
//! whose variables would reach the agent. `SEPARATION_AGENT` must name the agent, so a
//! filter that matches both tests never starts the other one:
//!
//! ```text
//! SEPARATION_AGENT=claude SEPARATION_DIR="$HOME/agent-link-separation" cargo test --locked \
//!   -p agent-link-config --all-features --test separation_live -- --ignored --nocapture \
//!   --test-threads=1 --exact claude
//! ```
//!
//! Each step uses the app's own path: a coordinator slot for the new account's version,
//! the `CreateInstance` change for its folder, and `resolve` and `materialize` for every
//! process, with a login shell, the inherited environment and an 8-second check limit.
//! There are exactly four sign-in checks: each account before and after the sign-in.
//!
//! **Privacy:** only fixed `RESULT` lines are printed. Status output, account details and
//! their hashes are never printed or saved. For Claude, each sign-in check's own output
//! gives the verdict and, in memory, `email` and `orgId`; only `same` or `different` leaves
//! that comparison. The account folder stays, and its path is printed for the developer.
#![cfg(unix)]

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_link::agent::compatibility::Compatibility;
use agent_link::agent::{
    AgentProfile, Dialog, DialogKind, LaunchPlan, LoginCheck, ModelChoice, Permissions, RpcLaunch,
    RpcLaunchOptions, RpcOverrides, RpcProtocol, ScreenState, SeparationEvidence, ShellKind,
    SignInCommand, SignInMarker, SignInMethod, SignalHints, TrustPolicy,
};
use agent_link::claude::{self, ClaudeSession};
use agent_link::codex::{self, CodexAppServer, CodexEvents, CodexOptions};
use agent_link::portable::{CompletionStatus, EventKind};
use agent_link::probe::classify_login;
use agent_link::rpc::{RpcChild, RpcEvent, RpcSpawn, RpcUtf8Mode};
use agent_link::{PtySize, SpawnMode, SpawnSpec};
use agent_link_config::{
    AgentSettings, DriverRegistry, Host, HostConfig, InstanceId, LaunchAction, LaunchContext,
    LaunchStatus, LaunchTarget, LoadedSettings, MaterializeError, MaterializedLaunch,
    MutationContext, MutationRequest, Platform, ProgramIdentity, ResolvedLaunch,
    SecretBackendConfig, SettingsStore, StatusCoordinator, Transport, resolve,
};
use common::repository::MemoryRepository;
use serde_json::json;

/// The one prompt, as in agent-link's own live tests.
const PROMPT: &str = "Reply with the single word OK.";
/// A coordinator slot is free at once here; this is the app's own limit.
const SLOT_WAIT: Duration = Duration::from_secs(40);
/// The app caps each lookup and status command at 8 seconds.
const CHECK_LIMIT: Duration = Duration::from_secs(8);
/// The most of Claude's sign-in check output that is read.
const STATUS_BYTES: usize = 64 * 1024;
/// Starting a session, and its one turn.
const START: Duration = Duration::from_secs(90);
const TURN: Duration = Duration::from_secs(180);
const SIZE: PtySize = PtySize { rows: 24, cols: 80 };

/// A failed step. Only this fixed label is printed.
type Step<T> = Result<T, &'static str>;

fn say(agent: &str, step: &str, value: &str) {
    println!("RESULT {agent} {step}: {value}");
}

#[test]
#[ignore = "runs the installed Claude, needs a sign-in, and sends one prompt"]
fn claude() {
    run("claude");
}

#[test]
#[ignore = "runs the installed Codex, needs a sign-in, and sends one prompt"]
fn codex() {
    run("codex");
}

/// What became of the test account's folder.
enum Kept {
    Nothing,
    /// Created, and no sign-in started.
    Unused(PathBuf),
    /// A sign-in started. It may or may not have finished.
    SignInStarted(PathBuf),
}

/// What differs between the developer's run and the fake-agent test.
struct Setup {
    /// `SEPARATION_DIR`. Each agent's run claims its own folder in it.
    root: PathBuf,
    /// The login shell that finds the agent.
    shell: String,
    /// Values that every process gets, such as a test's own `HOME`.
    env: Vec<(&'static str, OsString)>,
    secrets: SecretBackendConfig,
    sign_in: Box<SignIn>,
    prompt: Box<Prompt>,
}

/// Runs the app's sign-in command for an agent.
type SignIn = dyn FnMut(&str, &SpawnSpec) -> Step<()>;
/// Sends the prompt with the extra account's session, in the test's folder.
type Prompt = dyn FnMut(&str, RpcSpawn, &Path) -> Step<()>;

impl Setup {
    /// The installed agent, the developer's terminal and a real prompt.
    fn live() -> Step<Self> {
        let root = std::env::var_os("SEPARATION_DIR").ok_or("SEPARATION_DIR")?;
        Ok(Self {
            root: root.into(),
            shell: agent_link::shell::login_shell(),
            env: Vec::new(),
            secrets: SecretBackendConfig::OsKeychain {
                service: "agent-link-separation-test".into(),
            },
            sign_in: Box::new(|agent, spec| {
                let mut terminal = Terminal::open()?;
                // On the terminal itself, which the developer sees even if the output is
                // redirected.
                terminal.say(&format!(
                    "\nSign in to {agent} now with a DIFFERENT account from your main one. \
                     The app's sign-in command starts here.\n\n"
                ))?;
                sign_in(spec, terminal)
            }),
            prompt: Box::new(|agent, spawn, cwd| match agent {
                "claude" => claude_prompt(spawn),
                _ => codex_prompt(spawn, cwd),
            }),
        })
    }
}

fn run(agent: &'static str) {
    // Only the agent that the developer named, before any process starts.
    match std::env::var("SEPARATION_AGENT") {
        Ok(named) if named == agent => {}
        Ok(_) => {
            println!("Skipped {agent}: SEPARATION_AGENT names another agent.");
            return;
        }
        Err(_) => {
            say(agent, "result", "failed at SEPARATION_AGENT");
            panic!("{agent} failed at SEPARATION_AGENT");
        }
    }
    let mut kept = Kept::Nothing;
    let result = Setup::live().and_then(|setup| separation(agent, &mut kept, setup));
    match &kept {
        Kept::Nothing => {}
        // A new run refuses this agent's folder in `SEPARATION_DIR`, even without it.
        Kept::Unused(folder) => println!(
            "The test account's folder stays at {}. Nothing signed in to it. For another \
             run, choose a new SEPARATION_DIR.",
            folder.display()
        ),
        // No advice to sign out: the agent's sign-out command only reaches this folder with
        // the app's environment, and without it, it signs out the main account.
        Kept::SignInStarted(folder) => println!(
            "The test account's folder stays at {}. It may still be signed in. Never reuse it: \
             for another run, choose a new SEPARATION_DIR.",
            folder.display()
        ),
    }
    match result {
        Ok(()) => say(agent, "result", "passed"),
        Err(step) => {
            say(agent, "result", &format!("failed at {step}"));
            panic!("{agent} failed at {step}");
        }
    }
}

fn separation(agent: &'static str, kept: &mut Kept, mut setup: Setup) -> Step<()> {
    let root = setup.root.clone();
    if !root.is_absolute() {
        return Err("SEPARATION_DIR must be absolute");
    }
    // One folder per run, claimed by a single `mkdir`: two runs can't both get it, and a
    // folder from an earlier run may hold a login.
    private_dirs(&root)?;
    let base = root.join(agent);
    claim_dir(&base)?;
    let cwd = base.join("work");
    private_dirs(&cwd)?;
    let (shell, env) = (setup.shell.clone(), setup.env.clone());
    let context = || {
        let mut context = LaunchContext::new(&cwd);
        context.shell = Some(shell.clone());
        context.timeout = context.timeout.min(CHECK_LIMIT);
        for (name, value) in &env {
            context.env.set(name, value);
        }
        context
    };

    // 1. The new account's version, in a coordinator slot, as the app checks it.
    let plain = engine(DriverRegistry::builtin(), &base, setup.secrets.clone())?;
    let coordinator = StatusCoordinator::new(plain.store.clone(), context(), Instant::now, |_| {})
        .map_err(|_| "coordinator")?;
    let version = coordinator
        .new_account_version(agent, SLOT_WAIT)
        .map_err(|_| "new account's version check")?
        .ok_or("new account's version unreadable")?;
    coordinator.shutdown();
    // Any installed version is tested: the evidence names the version that ran.
    say(agent, "version", &version);

    // 2. A registry whose profile has evidence for exactly this version, and the account.
    let version: &'static str = Box::leak(version.into_boxed_str());
    let date: &'static str = Box::leak(today().into_boxed_str());
    let evidence: &'static [SeparationEvidence] =
        Box::leak(Box::new([SeparationEvidence::passed(
            version,
            std::env::consts::OS,
            std::env::consts::ARCH,
            date,
        )]));
    let drivers = DriverRegistry::builtin_wrapped(Platform::current(), |inner| {
        if inner.id() == agent {
            Arc::new(Evidenced { inner, evidence })
        } else {
            inner
        }
    });
    let mut app = engine(drivers, &base, setup.secrets.clone())?;
    app.context = context();
    app.version = Some(version);
    let extra = app.create_account(agent, version)?;
    let folder = base.join("accounts").join(extra.as_str());
    *kept = Kept::Unused(folder.clone());
    let main = InstanceId::new(agent).map_err(|_| "instance ID")?;

    // 3. Before the sign-in: the main account is signed in, and the new one isn't. For
    // Claude, the main account's identity comes from that same check.
    let main_status = app.check(&main)?;
    expect(agent, "main-before", main_status.signed_in, true)?;
    let extra_status = app.check(&extra)?;
    expect(agent, "extra-before", extra_status.signed_in, false)?;
    let main_before = main_status.identity.transpose()?;

    // 4. The developer signs in with the app's sign-in command.
    let spec = app.sign_in_spec(&extra, &extra_status.launch)?;
    *kept = Kept::SignInStarted(folder);
    (setup.sign_in)(agent, &spec)?;

    // 5. Afterwards both are signed in, and for Claude, as different people.
    let main_status = app.check(&main)?;
    expect(agent, "main-after", main_status.signed_in, true)?;
    let extra_status = app.check(&extra)?;
    expect(agent, "extra-after", extra_status.signed_in, true)?;
    if let Some(before) = main_before {
        // All three first: if one can't be read, neither comparison is shown.
        let after = main_status.identity.ok_or("identity unreadable")??;
        let other = extra_status.identity.ok_or("identity unreadable")??;
        let same = before == after;
        // A different person, not the same email in another organization.
        let different = other.email != after.email;
        say(
            agent,
            "main-identity",
            if same { "same" } else { "different" },
        );
        say(
            agent,
            "main-and-extra",
            if different { "different" } else { "same" },
        );
        if !same || !different {
            return Err("identity comparison");
        }
    }

    // 6. One short prompt with the extra account's app session.
    let session = app.resolve(&extra, Transport::AppSession, Some(&extra_status.launch))?;
    let spawn = match app.materialize(&session, LaunchAction::Session)? {
        MaterializedLaunch::Session(spawn) => spawn,
        _ => return Err("session launch"),
    };
    (setup.prompt)(agent, spawn, &cwd)?;
    say(agent, "prompt", "completed");
    say(
        agent,
        "evidence",
        &format!(
            "SeparationEvidence::passed(\"{version}\", \"{}\", \"{}\", \"{date}\")",
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
    );
    Ok(())
}

#[track_caller]
fn expect(agent: &str, step: &'static str, signed_in: Option<bool>, wanted: bool) -> Step<()> {
    let shown = match signed_in {
        Some(true) => "signed in",
        Some(false) => "signed out",
        None => "unknown",
    };
    say(agent, step, shown);
    if signed_in == Some(wanted) {
        Ok(())
    } else {
        Err(step)
    }
}

/// Creates `path` and the folders above it that are missing, for this user only.
fn private_dirs(path: &Path) -> Step<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|_| "private folder")
}

/// Creates exactly `path`, for this user only. Fails if anything is already there.
fn claim_dir(path: &Path) -> Step<()> {
    use std::os::unix::fs::DirBuilderExt;
    let created = std::fs::DirBuilder::new().mode(0o700).create(path);
    created.map_err(|error| match error.kind() {
        std::io::ErrorKind::AlreadyExists => "an earlier run's folder exists",
        _ => "private folder",
    })
}

/// Today's UTC date as `YYYY-MM-DD`, from the days since 1970 (Howard Hinnant's method).
fn today() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// One engine's settings in memory, with its accounts under the test folder.
struct Engine {
    store: SettingsStore,
    settings: AgentSettings,
    revision: u64,
    context: LaunchContext,
    /// Every check must read exactly this version, so evidence is for the file that ran.
    version: Option<&'static str>,
    /// The file that the first check ran. Every later check must run the same one.
    program: Option<ProgramIdentity>,
}

fn engine(drivers: DriverRegistry, base: &Path, secrets: SecretBackendConfig) -> Step<Engine> {
    let config = HostConfig::new(vec![], base.join("accounts"), secrets);
    let host = Host::new(config, drivers).map_err(|_| "host")?;
    let store = SettingsStore::new(host, MemoryRepository::empty());
    let LoadedSettings::Ready {
        revision, settings, ..
    } = store.load().map_err(|_| "settings")?
    else {
        return Err("settings locked");
    };
    Ok(Engine {
        store,
        settings,
        revision,
        context: LaunchContext::new(base),
        version: None,
        program: None,
    })
}

/// A sign-in check's result, and the launch status that later actions need.
struct Checked {
    signed_in: Option<bool>,
    launch: LaunchStatus,
    /// Claude's identity from the same check's output, if it said signed in.
    identity: Option<Step<Identity>>,
}

impl Engine {
    fn create_account(&mut self, driver: &str, version: &str) -> Step<InstanceId> {
        // The home and variables that the app's processes inherit.
        let env = &self.context.env;
        let home = env.child_var("HOME".as_ref()).map(PathBuf::from);
        let context = MutationContext::new(self.store.host().drivers(), home, |name| {
            env.child_var(name.as_ref())
        })
        .with_cli_version(version);
        let request = MutationRequest::from_json(json!({
            "expected_revision": self.revision,
            "mutation": {
                "type": "create_instance",
                "driver_id": driver,
                "display_name": "Separation test",
            },
        }))
        .map_err(|_| "account request")?;
        let outcome = self
            .store
            .mutate(request, &context)
            .map_err(|_| "create account")?;
        self.revision = outcome.revision;
        self.settings = outcome.settings;
        outcome.created_instance.ok_or("create account")
    }

    fn resolve(
        &self,
        id: &InstanceId,
        transport: Transport,
        status: Option<&LaunchStatus>,
    ) -> Step<ResolvedLaunch> {
        let status: BTreeMap<_, _> = status
            .map(|status| (id.clone(), status.clone()))
            .into_iter()
            .collect();
        resolve(
            self.store.host(),
            &self.settings,
            LaunchTarget::Instance(id.clone()),
            transport,
            Default::default(),
            &status,
        )
        .map_err(|_| "resolve")
    }

    fn materialize(
        &self,
        launch: &ResolvedLaunch,
        action: LaunchAction<'_>,
    ) -> Step<MaterializedLaunch> {
        self.store
            .materialize(launch, action, &self.context)
            .map_err(|error| match error {
                MaterializeError::Account(_) => "account blocked by its version",
                // Also a shared login folder, such as `~/.config/anthropic` for Claude.
                MaterializeError::MissingFolder => "account folder blocked",
                MaterializeError::Program(_) => "program lookup",
                MaterializeError::UncheckedProgram => "program changed",
                _ => "launch refused",
            })
    }

    /// Fails if the version or the file differs from every earlier check's, as after an
    /// update during the sign-in.
    fn same_program(
        &mut self,
        version: Option<&str>,
        program: Option<&ProgramIdentity>,
    ) -> Step<()> {
        let program = program.ok_or("program file unreadable")?;
        if version != self.version {
            return Err("the version changed");
        }
        match &self.program {
            Some(first) if first != program => Err("the program file changed"),
            Some(_) => Ok(()),
            None => {
                self.program = Some(program.clone());
                Ok(())
            }
        }
    }

    /// As the app's status runner: the version first, then one sign-in check of the file
    /// that the version came from.
    fn check(&mut self, id: &InstanceId) -> Step<Checked> {
        let blank = self.resolve(id, Transport::AppSession, None)?;
        let MaterializedLaunch::Status(ready) = self.materialize(&blank, LaunchAction::Version)?
        else {
            return Err("version check");
        };
        let version = ready.run().map_err(|_| "version check")?;
        if version.blocked.is_some() {
            return Err("account blocked by its version");
        }
        self.same_program(
            version.cli_version.as_deref(),
            version.checked_program.as_ref(),
        )?;
        let launch = LaunchStatus {
            cli_version: version.cli_version,
            checked_program: version.checked_program,
            ..Default::default()
        };
        let resolved = self.resolve(id, Transport::AppSession, Some(&launch))?;
        if resolved.profile().id() == "claude" {
            let (signed_in, identity) = self.claude_status(&resolved)?;
            return Ok(Checked {
                signed_in,
                launch,
                identity,
            });
        }
        let MaterializedLaunch::Status(ready) =
            self.materialize(&resolved, LaunchAction::Status)?
        else {
            return Err("status check");
        };
        let status = ready.run().map_err(|_| "status check")?;
        self.same_program(
            status.cli_version.as_deref(),
            status.checked_program.as_ref(),
        )?;
        Ok(Checked {
            signed_in: status.report.result.signed_in,
            launch,
            identity: None,
        })
    }

    fn sign_in_spec(&self, id: &InstanceId, status: &LaunchStatus) -> Step<SpawnSpec> {
        let resolved = self.resolve(id, Transport::Terminal, Some(status))?;
        match self.materialize(&resolved, LaunchAction::SignIn(None, SIZE))? {
            MaterializedLaunch::SignIn(spec) => Ok(spec),
            _ => Err("sign-in launch"),
        }
    }

    /// Claude's sign-in check, run once, so that its verdict and identity come from the
    /// same login. It runs the profile's own check command with the account's app launch:
    /// the login shell, the final environment and the file whose version was just read.
    /// The profile's own rule gives the verdict (Claude's answer is on stdout; stderr is
    /// never read). Only the verdict and the parsed identity leave; the output is dropped.
    fn claude_status(
        &self,
        resolved: &ResolvedLaunch,
    ) -> Step<(Option<bool>, Option<Step<Identity>>)> {
        let check = resolved.profile().login_check().ok_or("status check")?;
        let MaterializedLaunch::Session(mut spawn) =
            self.materialize(resolved, LaunchAction::Session)?
        else {
            return Err("status check");
        };
        // A main account's session lookup isn't checked against the version's file.
        let program = ProgramIdentity::of(Path::new(&spawn.spec.launch.launcher));
        if program.is_none() || program != self.program {
            return Err("the program file changed");
        }
        spawn.spec.launch.args = check.args.iter().map(|arg| arg.to_string()).collect();
        spawn.spec.trace = false;
        spawn.spec.trace_stderr = false;
        // Invalid bytes would otherwise become U+FFFD and could still compare.
        spawn.spec.stdout_utf8 = RpcUtf8Mode::Strict;
        spawn.spec.limits.max_stdout_line_bytes = STATUS_BYTES;
        let run = stdout_and_exit(spawn)?;
        let output = run.as_ref().map(|(_, text)| text.clone());
        let signed_in = classify_login(&check, run);
        let identity = match (signed_in, output) {
            (Some(true), Some(text)) => Some(read_identity(&text)),
            _ => None,
        };
        Ok((signed_in, identity))
    }
}

/// Stdout and whether the process exited with 0, or `None` if it didn't end in time, or
/// gave too much or unreadable output. Dropping the child ends its process group.
fn stdout_and_exit(spawn: RpcSpawn) -> Step<Option<(bool, String)>> {
    let (child, events) = RpcChild::spawn(spawn).map_err(|_| "status check")?;
    let _ = child.close_stdin();
    let by = Instant::now() + CHECK_LIMIT;
    let mut lines = Vec::new();
    let mut size = 0;
    loop {
        // Even while lines keep coming.
        if Instant::now() >= by {
            return Ok(None);
        }
        match events.recv_deadline(by) {
            Ok(RpcEvent::Line { line, .. }) => {
                // An empty line counts too, so many of them can't fill memory.
                size += line.len() + 1;
                if size > STATUS_BYTES {
                    return Ok(None);
                }
                lines.push(line);
            }
            Ok(RpcEvent::StdinError { .. }) => {}
            Ok(RpcEvent::Exit { .. }) => break,
            // A transport error, such as invalid UTF-8, or the time limit.
            _ => return Ok(None),
        }
    }
    // stdout can close a moment before the exit is visible.
    loop {
        match child.try_wait() {
            Ok(Some(code)) => return Ok(Some((code == Some(0), lines.join("\n")))),
            Ok(None) if Instant::now() < by => std::thread::sleep(Duration::from_millis(20)),
            _ => return Ok(None),
        }
    }
}

/// The fields that Claude's sign-in check gives about who is signed in. serde refuses a
/// field that is given twice, so two conflicting values can't be read as one.
#[derive(serde::Deserialize)]
struct AuthStatus {
    email: String,
    #[serde(rename = "orgId", default)]
    org: Option<String>,
}

/// Only one plain email in a JSON object: anything else can't prove who is signed in.
fn read_identity(text: &str) -> Step<Identity> {
    // serde would also read a list of values in the fields' order.
    if !text.trim_start().starts_with('{') {
        return Err("identity unreadable");
    }
    let status: AuthStatus = serde_json::from_str(text).map_err(|_| "identity unreadable")?;
    let email = status.email;
    // No display name, brackets, quotes or spaces: only `name@domain`.
    let plain = match email.split('@').collect::<Vec<_>>()[..] {
        [name, domain] => {
            !name.is_empty()
                && !domain.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || ".!#$%&'*+/=?^_`{|}~-".contains(c))
                && domain
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || ".-".contains(c))
        }
        _ => false,
    };
    if !plain {
        return Err("identity unreadable");
    }
    Ok(Identity {
        // Mail providers ignore case.
        email: email.to_lowercase(),
        org: status.org.filter(|org| !org.trim().is_empty()),
    })
}

/// Who is signed in. No `Debug`, so it can't be printed by mistake.
#[derive(PartialEq, Eq)]
struct Identity {
    email: String,
    org: Option<String>,
}

/// The developer's controlling terminal, opened before anything is shown, so that the
/// sign-in's links and codes go only there, never into the test's own output, which may be
/// saved.
struct Terminal(std::fs::File);

impl Terminal {
    fn say(&mut self, text: &str) -> Step<()> {
        use std::io::Write;
        self.0
            .write_all(text.as_bytes())
            .and_then(|()| self.0.flush())
            .map_err(|_| "no terminal for the sign-in")
    }
    /// The controlling terminal by its own device path, such as `/dev/ttys003`. Not
    /// `/dev/tty`: macOS's kqueue refuses that alias (`EINVAL`), and Bun-built CLIs such
    /// as Claude exit at once when it is their input.
    fn open() -> Step<Self> {
        use std::io::IsTerminal;
        const NONE: &str = "no terminal for the sign-in";
        let pid = std::process::id().to_string();
        let output = Command::new("/bin/ps")
            .args(["-o", "tty=", "-p", &pid])
            .stderr(Stdio::null())
            .output()
            .map_err(|_| NONE)?;
        let name = String::from_utf8(output.stdout).map_err(|_| NONE)?;
        // `??` or `?` when there is none; `pts/3` on Linux.
        let name = name.trim();
        if name.is_empty() || name.starts_with('?') || name.contains("..") {
            return Err(NONE);
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(Path::new("/dev").join(name))
            .map_err(|_| NONE)?;
        if !file.is_terminal() {
            return Err(NONE);
        }
        Ok(Self(file))
    }
}

/// The app's sign-in command, on the developer's terminal. The developer does the sign-in.
fn sign_in(spec: &SpawnSpec, terminal: Terminal) -> Step<()> {
    let SpawnMode::Direct { program, args } = &spec.mode else {
        return Err("sign-in launch");
    };
    let tty = |file: &std::fs::File| file.try_clone().map(Stdio::from);
    let (Ok(input), Ok(output), Ok(errors)) =
        (tty(&terminal.0), tty(&terminal.0), tty(&terminal.0))
    else {
        return Err("no terminal for the sign-in");
    };
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(&spec.cwd)
        .stdin(input)
        .stdout(output)
        .stderr(errors);
    spec.env.apply(&mut command);
    let status = command.status().map_err(|_| "sign-in start")?;
    if status.success() {
        Ok(())
    } else {
        Err("sign-in exit")
    }
}

fn claude_prompt(spawn: RpcSpawn) -> Step<()> {
    let (session, events) =
        ClaudeSession::spawn_with_options(spawn, claude::Options::default(), None)
            .map_err(|_| "session start")?;
    let by = Instant::now() + START;
    let ticket = session.initialize(by).map_err(|_| "session start")?;
    match ticket.wait_until(by).as_deref() {
        Some(claude::Outcome::Response(_)) if session.snapshot().initialized => {}
        _ => return Err("session start"),
    }
    let by = Instant::now() + TURN;
    session
        .send(PROMPT, None, by)
        .map_err(|_| "prompt refused")?;
    while let Some(event) = events.recv_until(by) {
        if let EventKind::TurnCompleted { status } = event.portable.kind {
            return if status == CompletionStatus::Completed {
                Ok(())
            } else {
                Err("prompt failed")
            };
        }
    }
    Err("prompt unanswered")
}

fn codex_prompt(spawn: RpcSpawn, cwd: &Path) -> Step<()> {
    let (app, events) = CodexAppServer::spawn_with_options(spawn, CodexOptions::default())
        .map_err(|_| "session start")?;
    let by = Instant::now() + START;
    let ticket = app
        .initialize("agent-link-separation", env!("CARGO_PKG_VERSION"), by)
        .map_err(|_| "session start")?;
    codex_wait(&ticket, &events, by)?;
    let ticket = app
        .thread_start(json!({ "cwd": cwd }), by)
        .map_err(|_| "thread start")?;
    codex_wait(&ticket, &events, by)?;
    let by = Instant::now() + TURN;
    let ticket = app.turn_start(PROMPT, by).map_err(|_| "prompt refused")?;
    codex_wait(&ticket, &events, by)?;
    loop {
        if let Some(turn) = app.snapshot().last_turn {
            return if turn.status == CompletionStatus::Completed {
                Ok(())
            } else {
                Err("prompt failed")
            };
        }
        if app.failure().is_some() {
            return Err("prompt failed");
        }
        if Instant::now() >= by {
            return Err("prompt unanswered");
        }
        drop(events.recv_until(by.min(Instant::now() + Duration::from_millis(50))));
    }
}

/// Waits for a response, reading events meanwhile. Codex's own error is a failure too.
fn codex_wait(ticket: &codex::RequestTicket, events: &CodexEvents, by: Instant) -> Step<()> {
    loop {
        match ticket.outcome().as_deref() {
            Some(codex::RequestOutcome::Response(_)) => return Ok(()),
            Some(_) => return Err("request refused"),
            None if Instant::now() >= by => return Err("request unanswered"),
            None => drop(events.recv_until(by.min(Instant::now() + Duration::from_millis(50)))),
        }
    }
}

/// A built-in profile with evidence for the installed version. Every other method
/// delegates, so each launch is the built-in's own. The guard test below keeps this list
/// complete.
struct Evidenced {
    inner: Arc<dyn AgentProfile>,
    evidence: &'static [SeparationEvidence],
}

impl AgentProfile for Evidenced {
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn supports_managed_pty(&self) -> bool {
        self.inner.supports_managed_pty()
    }
    fn dialog(&self, text: &str) -> Option<Dialog> {
        self.inner.dialog(text)
    }
    fn leaves_dialog_to_user(&self, kind: DialogKind) -> bool {
        self.inner.leaves_dialog_to_user(kind)
    }
    fn leaving_trust_to_user(&self) -> Option<Arc<dyn AgentProfile>> {
        let inner = self.inner.leaving_trust_to_user()?;
        Some(Arc::new(Self {
            inner,
            evidence: self.evidence,
        }))
    }
    fn input_ready(&self, screen: &str) -> bool {
        self.inner.input_ready(screen)
    }
    fn classify(&self, screen: &str) -> ScreenState {
        self.inner.classify(screen)
    }
    fn pending_input(&self, screen: &str, sent: &str) -> Option<bool> {
        self.inner.pending_input(screen, sent)
    }
    fn reset_rejected(&self, fresh_screen: &str) -> bool {
        self.inner.reset_rejected(fresh_screen)
    }
    fn question_dialog(&self, screen: &str) -> bool {
        self.inner.question_dialog(screen)
    }
    fn compatibility(&self) -> Compatibility {
        self.inner.compatibility()
    }
    fn launchers(&self) -> &'static [&'static str] {
        self.inner.launchers()
    }
    fn launch(
        &self,
        perms: &Permissions,
        trust: &TrustPolicy,
        cwd: &Path,
        shell: ShellKind,
    ) -> LaunchPlan {
        self.inner.launch(perms, trust, cwd, shell)
    }
    fn model_args(
        &self,
        choice: &ModelChoice,
        base_args: &[String],
    ) -> agent_link::Result<Vec<String>> {
        self.inner.model_args(choice, base_args)
    }
    fn efforts(&self) -> &'static [&'static str] {
        self.inner.efforts()
    }
    fn options_end(&self, args: &[String]) -> usize {
        self.inner.options_end(args)
    }
    fn reset_command(&self) -> Option<&'static str> {
        self.inner.reset_command()
    }
    fn signals(&self) -> SignalHints {
        self.inner.signals()
    }
    fn login_check(&self) -> Option<LoginCheck> {
        self.inner.login_check()
    }
    fn sign_in_markers(&self) -> &'static [(SignInMarker, SignInMethod)] {
        self.inner.sign_in_markers()
    }
    fn display_name(&self) -> &str {
        self.inner.display_name()
    }
    fn homepage(&self) -> Option<&str> {
        self.inner.homepage()
    }
    fn no_update_env(&self) -> &'static [(&'static str, &'static str)] {
        self.inner.no_update_env()
    }
    fn config_dir_env(&self) -> Option<&'static str> {
        self.inner.config_dir_env()
    }
    fn default_model_alias(&self) -> Option<&'static str> {
        self.inner.default_model_alias()
    }
    fn default_config_dir(&self) -> Option<&'static str> {
        self.inner.default_config_dir()
    }
    fn shared_login_dirs(&self) -> &'static [&'static str] {
        self.inner.shared_login_dirs()
    }
    fn managed_launch_env(&self) -> &'static [&'static str] {
        self.inner.managed_launch_env()
    }
    fn excluded_model_env(
        &self,
        inherit_credentials: bool,
        choice: Option<&ModelChoice>,
    ) -> Vec<&'static str> {
        self.inner.excluded_model_env(inherit_credentials, choice)
    }
    fn api_key_env(&self) -> &'static [&'static str] {
        self.inner.api_key_env()
    }
    fn routing_env(&self) -> &'static [&'static str] {
        self.inner.routing_env()
    }
    fn login_storage_env(&self) -> &'static [&'static str] {
        self.inner.login_storage_env()
    }
    fn model_list_env(&self) -> &'static [&'static str] {
        self.inner.model_list_env()
    }
    fn sign_in_command(&self) -> Option<SignInCommand> {
        self.inner.sign_in_command()
    }
    fn separation_evidence(&self) -> &'static [SeparationEvidence] {
        self.evidence
    }
    fn check_user_args(&self, args: &[String]) -> agent_link::Result<()> {
        self.inner.check_user_args(args)
    }
    fn check_user_env(&self, name: &str) -> agent_link::Result<()> {
        self.inner.check_user_env(name)
    }
    fn rpc_overrides(&self) -> RpcOverrides {
        self.inner.rpc_overrides()
    }
    fn rpc_launch(&self, resume: bool, probe: bool) -> Option<RpcLaunch> {
        self.inner.rpc_launch(resume, probe)
    }
    fn rpc_launch_with_options(&self, options: &RpcLaunchOptions) -> agent_link::Result<RpcLaunch> {
        self.inner.rpc_launch_with_options(options)
    }
    fn rpc_protocol(&self) -> Option<RpcProtocol> {
        self.inner.rpc_protocol()
    }
}

/// Methods that exist only with agent-link features this crate doesn't turn on. Their
/// defaults are used. None of them matters here: they're for attached tools, PTY questions
/// and ambient transcripts.
const FEATURE_ONLY: &[&str] = &[
    "mcp_backend",
    "question_on_screen",
    "question_shown",
    "answer_keys",
    "ambient_turns",
    "ambient_feed",
    "ambient_feed_launch",
];

/// The names of the `fn`s between `start` and the first line that is only `}` after it.
fn functions(source: &str, start: &str) -> BTreeSet<String> {
    let block = &source[source.find(start).expect(start)..];
    let block = &block[..block.find("\n}\n").expect("the block's end")];
    block
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("fn "))
        .map(|rest| rest[..rest.find(['(', '<']).unwrap()].to_owned())
        .collect()
}

#[test]
fn every_profile_method_is_delegated() {
    let trait_file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/agent/profile.rs");
    let source = std::fs::read_to_string(trait_file).expect("agent-link's profile.rs");
    let all = functions(&source, "pub trait AgentProfile");
    let delegated = functions(
        include_str!("separation_live.rs"),
        "impl AgentProfile for Evidenced",
    );
    for name in FEATURE_ONLY {
        assert!(all.contains(*name), "{name} is no longer in the trait");
    }
    let wanted: BTreeSet<_> = all
        .iter()
        .filter(|name| !FEATURE_ONLY.contains(&name.as_str()))
        .cloned()
        .collect();
    assert_eq!(delegated, wanted);
}

#[test]
fn today_is_a_calendar_date() {
    let date = today();
    let parts: Vec<u32> = date.split('-').map(|p| p.parse().unwrap()).collect();
    assert!(parts[0] >= 2026 && (1..=12).contains(&parts[1]) && (1..=31).contains(&parts[2]));
}

#[test]
fn an_identity_is_one_plain_email_whatever_its_case() {
    let read = |text: &str| read_identity(text).ok();
    let one = read(r#"{"email":"Dev@Example.COM","orgId":"org-1","other":1}"#).unwrap();
    assert!(one == read(r#"{"orgId":"org-1","email":"dev@example.com"}"#).unwrap());
    assert!(one != read(r#"{"email":"dev@example.com","orgId":"org-2"}"#).unwrap());
    assert!(one != read(r#"{"email":"other@example.com","orgId":"org-1"}"#).unwrap());
    // A blank organization is none.
    assert!(
        read(r#"{"email":"dev@example.com","orgId":" "}"#).unwrap()
            == read(r#"{"email":"dev@example.com"}"#).unwrap()
    );
    for refused in [
        r#"{"email":"dev@example.com","email":"other@example.com"}"#,
        r#"{"email":"dev@example.com","orgId":"a","orgId":"b"}"#,
        r#"{"email":" dev@example.com"}"#,
        r#"{"email":"dev@example.com\n"}"#,
        r#"{"email":"dev example@example.com"}"#,
        r#"{"email":"dev"}"#,
        r#"{"email":"dev@"}"#,
        r#"{"email":"@example.com"}"#,
        r#"{"email":"dev@one@example.com"}"#,
        r#"{"email":""}"#,
        r#"{"email":null}"#,
        r#"{"orgId":"org-1"}"#,
        r#"["dev@example.com", null]"#,
        r#"{"email":"<dev@example.com>"}"#,
        r#"{"email":"Dev <dev@example.com>"}"#,
        r#"{"email":"\"dev\"@example.com"}"#,
        r#"{"email":"dev@example.com,other@example.com"}"#,
        r#"{"email":"dev@example.com>"}"#,
        r#"{"email":"dev@[192.0.2.1]"}"#,
        "not json",
    ] {
        assert!(read(refused).is_none(), "{refused}");
    }
}

/// A fake `claude` for [`a_claude_run_checks_the_sign_in_four_times`]. Each sign-in check
/// adds a line to `log`. The main account is signed in; an extra account is signed in once
/// its folder has `signed-in`, as whoever that file names.
fn fake_claude(dir: &Path, log: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let script = format!(
        r#"#!/bin/sh
case "$1 $2" in
"--version "*) echo "9.8.7 (Claude Code)" ;;
"auth status")
  echo status >> '{log}'
  case "$CLAUDE_CONFIG_DIR" in
  */accounts/*)
    if [ -f "$CLAUDE_CONFIG_DIR/signed-in" ]; then
      echo "{{\"loggedIn\": true, \"email\": \"$(cat "$CLAUDE_CONFIG_DIR/signed-in")\"}}"
    else
      echo '{{"loggedIn": false}}'; exit 1
    fi ;;
  *) echo '{{"loggedIn": true, "email": "main@example.test", "orgId": "org"}}' ;;
  esac ;;
*) exit 2 ;;
esac
"#,
        log = log.display()
    );
    let claude = bin.join("claude");
    std::fs::write(&claude, script).unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o700)).unwrap();
    let shell = dir.join("shell");
    let path = format!("{}:/usr/bin:/bin", bin.display());
    std::fs::write(
        &shell,
        format!("#!/bin/sh\nexport PATH='{path}'\nexec /bin/sh -c \"$4\"\n"),
    )
    .unwrap();
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o700)).unwrap();
}

/// A run against [`fake_claude`], where the developer signs in as `who`.
fn fake_run(dir: &Path, who: &'static str) -> Step<()> {
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let setup = Setup {
        root: dir.join("runs"),
        shell: dir.join("shell").to_str().unwrap().into(),
        // Not the real home, whose shared login would block extra accounts.
        env: vec![("HOME", home.into())],
        secrets: SecretBackendConfig::PlaintextFile {
            folder: dir.join("secrets"),
        },
        sign_in: Box::new(move |_, spec| {
            let folder = spec.env.child_var("CLAUDE_CONFIG_DIR".as_ref());
            let folder = folder.ok_or("no account folder")?;
            std::fs::write(Path::new(&folder).join("signed-in"), who).map_err(|_| "sign-in")
        }),
        prompt: Box::new(|_, _, _| Ok(())),
    };
    let mut kept = Kept::Nothing;
    separation("claude", &mut kept, setup)
}

#[test]
fn a_claude_run_checks_the_sign_in_four_times() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().canonicalize().unwrap();
    let log = dir.join("status-log");
    fake_claude(&dir, &log);
    assert_eq!(fake_run(&dir, "extra@example.test"), Ok(()));
    let checks = || std::fs::read_to_string(&log).unwrap().lines().count();
    assert_eq!(checks(), 4);
    // The folder is claimed, so the same `SEPARATION_DIR` can't be used again.
    assert_eq!(
        fake_run(&dir, "extra@example.test"),
        Err("an earlier run's folder exists")
    );
    assert_eq!(checks(), 4);

    // The same person in both accounts fails, after the same four checks.
    std::fs::remove_file(&log).unwrap();
    let other = dir.join("again");
    std::fs::create_dir(&other).unwrap();
    fake_claude(&other, &log);
    assert_eq!(
        fake_run(&other, "MAIN@example.test"),
        Err("identity comparison")
    );
    assert_eq!(checks(), 4);
}
