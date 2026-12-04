//! Model lookups (feature `probe-models`): what one instance's agent says it can use,
//! **without sending it a prompt or starting a conversation**. See [`probe_models`].

mod parse;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fmt;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::ProbeTarget;
use super::run::{capture_target, with_no_update_env};
use crate::agent::launch::is_model_name;
use crate::agent::profiles::CodexProfile;
use crate::agent::{AgentProfile, Permissions, RpcLaunch, RpcLaunchOptions, Timing};
use crate::claude::{self, ClaudeSession};
use crate::codex::{self, CodexAppServer, CodexError, CodexOptions, ModelPage, RequestOutcome};
use crate::env::{EnvPolicy, same_key};
use crate::error::Error;
use crate::program::{ProgramError, ResolvedProgram};
use crate::rpc::{RpcSpawn, RpcSpawnSpec, RpcTransportError};
use crate::screen::catch_panic;

/// The most that an agent can print to stdout, all together. Nothing over it is parsed. A
/// list command's stderr is cut off there too, and nothing reads it.
const STREAM_LIMIT: usize = 1024 * 1024;
/// How long to wait for a closed session's process to be cleaned up.
const CLEANUP_WAIT: Duration = Duration::from_secs(5);
/// The most different models in a list.
const MAX_MODELS: usize = 1000;
/// Codex's pages. The size is only a request, so both limits are needed.
const MAX_PAGES: usize = 20;
const PAGE_SIZE: u32 = 100;

/// How to look up models. Start from `ModelProbeOptions::default()`.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ModelProbeOptions {
    /// One deadline for the whole lookup, up to one day. The default is 30 seconds.
    pub timeout: Duration,
    /// The Unix login shell. `None` uses [`login_shell`](crate::shell::login_shell). Use
    /// the same one as the program lookup. Ignored on Windows.
    pub shell: Option<String>,
}

impl Default for ModelProbeOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            shell: None,
        }
    }
}

/// Where a list comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum ModelSource {
    /// The agent listed them. There's always at least one.
    Cli,
    /// This agent has no model lookup, and nothing was started. The list is empty: use the
    /// agent's default model, or let the operator enter one.
    Fallback,
}

/// One model. Anything that the agent doesn't report is left out, and nothing is guessed.
///
/// The text comes from the agent's list. `Debug` hides it, because the models can show
/// which plan and providers an account has.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct ModelInfo {
    /// For [`ModelChoice::model`](crate::agent::ModelChoice::model), which accepts every
    /// one from a lookup. For OpenCode and Pi, it's `provider/model`.
    pub id: String,
    /// Its name for people.
    #[cfg_attr(feature = "serde", serde(default))]
    pub label: Option<String>,
    /// The efforts that it supports, in the agent's order. Empty means that the agent says
    /// it has none. `None` means that the agent doesn't say.
    #[cfg_attr(feature = "serde", serde(default))]
    pub efforts: Option<Vec<String>>,
    /// The effort it uses if none is chosen.
    #[cfg_attr(feature = "serde", serde(default))]
    pub default_effort: Option<String>,
    /// The agent marks it as its default model. `false` can also mean that the agent
    /// doesn't say.
    #[cfg_attr(feature = "serde", serde(default))]
    pub is_default: bool,
}

impl ModelInfo {
    /// With nothing else reported.
    fn new(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            label: None,
            efforts: None,
            default_effort: None,
            is_default: false,
        }
    }
}

impl fmt::Debug for ModelInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ModelInfo(<redacted>)")
    }
}

/// The result of [`probe_models`]. `Debug` hides the models, and how many there are.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct ModelList {
    /// Whether the agent listed them.
    pub source: ModelSource,
    /// In the agent's order. Each ID is there once: the first one is kept.
    pub models: Vec<ModelInfo>,
}

impl fmt::Debug for ModelList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelList")
            .field("source", &self.source)
            .field("models", &"<redacted>")
            .finish()
    }
}

/// Why a lookup gave no list. **It never includes any output, paths or names.**
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum ModelProbeError {
    /// The target's program lookup returned [`ProgramError::NotFound`]. Nothing was started.
    #[error("the program was not found")]
    ProgramMissing,
    /// The target's program lookup failed in another way, so the program might not be
    /// missing. [`ProbeTarget::program`] has the error. Nothing was started.
    #[error("the program lookup failed")]
    ProgramLookupFailed,
    /// A variable name can't be used. This is a problem with the settings, not the program.
    /// Nothing was started.
    #[error("an environment variable name can't be used")]
    InvalidEnvironment,
    /// The program's path can't be used, for example because it isn't absolute or, with a
    /// login shell, isn't UTF-8. Nothing was started.
    #[error("the program's path can't be used")]
    InvalidCommand,
    /// The private folder couldn't be created. On Unix, that includes when there's no safe
    /// place for it, as [`probe_models`] describes. Nothing was started.
    #[error("the private folder could not be created")]
    FolderUnavailable,
    /// The process couldn't be started, or its output couldn't be read. With a login shell,
    /// this is about the shell: if only the program can't start, it's
    /// [`Failed`](Self::Failed).
    #[error("the lookup could not be started")]
    StartFailed,
    /// The lookup didn't finish before its deadline.
    #[error("the lookup did not finish in time")]
    TimedOut,
    /// The agent ended before it answered, or a list command failed.
    #[error("the agent ended without a list")]
    Failed,
    /// Claude or Codex answered with an error.
    #[error("the agent refused the lookup")]
    Refused,
    /// The agent has no models. It says so or, for OpenCode, prints nothing. The account
    /// may not be signed in.
    #[error("the agent has no models")]
    NoModels,
    /// The output isn't UTF-8 or doesn't fit the agent's known format.
    #[error("the agent's answer could not be read")]
    Unreadable,
    /// The agent printed more than 1 MiB.
    #[error("the agent printed more than 1 MiB")]
    OutputTooLarge,
    /// There are more than 1,000 different models.
    #[error("there are more than 1,000 models")]
    TooManyModels,
    /// Codex's list has more than 20 pages.
    #[error("there are more than 20 pages")]
    TooManyPages,
    /// Codex gave the same cursor more than once, so its pages would never end.
    #[error("the pages repeat")]
    RepeatedCursor,
    /// A profile method panicked. Nothing was started.
    #[error("the profile panicked")]
    ProfilePanicked,
}

type Result<T, E = ModelProbeError> = std::result::Result<T, E>;

/// Asks one instance's agent which models it offers. **It never sends a prompt, starts a
/// conversation or signs in.** It uses the same program, login shell and
/// [final environment](crate::final_env) as the instance's RPC launches, and never searches
/// for a program.
///
/// | Profile ID | Lookup |
/// |---|---|
/// | `claude` | A stream-json session with `--safe-mode`: the response to `initialize` |
/// | `codex` | `app-server`: `initialize`, then every page of `model/list`. No thread |
/// | `opencode` | `models --standalone`, with `OPENCODE_CONFIG_PROJECT_DISABLE=1` |
/// | `pi` | `--list-models --no-extensions` |
/// | `antigravity` | `models` |
/// | Any other, such as `cursor` | Nothing is started, and the result is [`ModelSource::Fallback`] |
///
/// - **Folder:** each lookup runs in a new, private, empty folder, which is removed at the
///   end. **Agents can also read settings, and run code, from the folders above it.** On
///   Unix, it's only created where this user or root owns all of those, and nobody else
///   can write to them. That's in the temp folder or, if others can write to it, in
///   `XDG_RUNTIME_DIR`. Otherwise, the error is [`ModelProbeError::FolderUnavailable`].
///   Access control lists aren't checked. **If the temp folder is inside a project, agents
///   can still use that project's settings,** except as below. A startup file can still
///   change to another folder.
/// - **Isolation:** only options that have been shown to work are used: `--safe-mode` turns
///   off Claude's hooks and MCP servers, `--no-extensions` turns off Pi's extensions, and
///   `--standalone` keeps OpenCode from starting its shared background service.
///   `OPENCODE_CONFIG_PROJECT_DISABLE` keeps OpenCode from running plugins in the folders
///   above, and it's set whatever the target says.
///   **Anything else that a user or administrator has set up can still run.** Models that
///   come only from Pi's extensions can be missing. Claude and Codex use their own
///   permission settings, because a lookup doesn't need full access.
/// - **Environment:** as for [`probe_profile_detailed`](super::probe_profile_detailed),
///   including [`no_update_env`](AgentProfile::no_update_env). Claude also gets the
///   variables of [`claude::launch`].
/// - **Result:** a list from an agent has 1 to 1,000 different models. Output that can't be
///   read, or that goes over a limit, is always an error. It's never an empty list, and
///   what was read before the problem is dropped.
///   **If a startup file prints to stdout, the lookup fails** with
///   [`ModelProbeError::Unreadable`]. Native adapter sessions fail then too. A line that
///   happens to fit the list's format can still be read as a model.
/// - **Limits:** each stream is limited to 1 MiB before anything is parsed. For Claude and
///   Codex, that covers all of stdout together. Codex can have up to 20 pages. Stderr is
///   never read for a list.
/// - **Privacy:** only the fields of [`ModelInfo`] are kept. Errors, `Debug` and logs never
///   include any output. Logs, prefixed `[probe-models]`, have the profile's ID, the result
///   and the time taken, as well as the usual RPC messages.
///
/// This blocks until the lookup finishes or reaches its deadline, with additional time
/// for teardown. On Unix, teardown signals the owned process group even after the direct
/// child exits. Descendants that move to another process group or session can survive.
/// A captured list command gives its output pipes only a short grace period to close
/// after the direct child exits. If another process was relaying output, complete rows
/// can be missing. A partial final row makes the lookup fail.
///
/// On Windows, teardown attempts a best-effort process-tree kill and skips it when the
/// direct child's exit is already confirmed. Descendants can outlive the lookup.
/// Captured list commands wait up to the deadline for both output pipes to close.
/// The Claude and Codex lookups use [RPC child teardown](crate::rpc::RpcChild).
///
/// # Errors
///
/// See [`ModelProbeError`]. If the target's program lookup failed, so does this, unless the
/// agent has no model lookup.
///
/// ```no_run
/// use agent_link::agent::ProfileRegistry;
/// use agent_link::env::EnvPolicy;
/// use agent_link::probe::{ModelProbeOptions, ProbeTarget, probe_models};
/// use agent_link::program::{ProgramOptions, find_program};
///
/// let profile = ProfileRegistry::builtin().get("codex").expect("a built-in profile");
/// let env = EnvPolicy::default();
/// // Use the same shell for both. Call this on a worker thread, never on a UI thread.
/// let found = find_program(profile.launchers(), &env, &ProgramOptions::default());
/// let target = ProbeTarget::new(found, env);
/// match probe_models(&*profile, &target, &ModelProbeOptions::default()) {
///     Ok(list) => println!("{:?}: {}", list.source, list.models.len()),
///     Err(error) => println!("no list: {error}"),
/// }
/// ```
pub fn probe_models(
    profile: &dyn AgentProfile,
    target: &ProbeTarget,
    options: &ModelProbeOptions,
) -> Result<ModelList> {
    let begun = Instant::now();
    let from_profile = || {
        let env = with_no_update_env(&target.env, profile);
        (profile.id().to_owned(), env)
    };
    let Ok((id, env)) = catch_panic(from_profile) else {
        log::warn!("[probe-models] a profile panicked");
        return Err(ModelProbeError::ProfilePanicked);
    };
    let result = look_up(&id, target, env, options, begun);
    let took = begun.elapsed().as_millis();
    match &result {
        Ok(list) => log::info!("[probe-models] {id}: {:?} list in {took} ms", list.source),
        Err(error) => log::warn!("[probe-models] {id}: {error:?} after {took} ms"),
    }
    result
}

/// How to ask an agent.
enum Method {
    Claude,
    Codex,
    List(List),
}

/// A command that prints a list.
struct List {
    args: &'static [&'static str],
    /// Always set, even if the target sets or removes the same name.
    env: &'static [(&'static str, &'static str)],
    read: fn(&str) -> Result<ModelList>,
    /// It prints nothing if there are no models.
    is_silent_without_models: bool,
}

impl List {
    const fn new(args: &'static [&'static str], read: fn(&str) -> Result<ModelList>) -> Self {
        Self {
            args,
            env: &[],
            read,
            is_silent_without_models: false,
        }
    }
}

/// `None` if there's no model lookup. **Only add options that a live test has shown to
/// work.** See `docs/agent-launch-validation.md`.
fn method(id: &str) -> Option<Method> {
    Some(match id {
        "claude" => Method::Claude,
        "codex" => Method::Codex,
        "opencode" => Method::List(List {
            // Without this, it runs plugins from every folder above its own.
            env: &[("OPENCODE_CONFIG_PROJECT_DISABLE", "1")],
            is_silent_without_models: true,
            ..List::new(&["models", "--standalone"], parse::opencode)
        }),
        "pi" => Method::List(List::new(&["--list-models", "--no-extensions"], parse::pi)),
        "antigravity" => Method::List(List::new(&["models"], parse::antigravity)),
        _ => return None,
    })
}

fn look_up(
    id: &str,
    target: &ProbeTarget,
    env: EnvPolicy,
    options: &ModelProbeOptions,
    begun: Instant,
) -> Result<ModelList> {
    let Some(method) = method(id) else {
        return Ok(ModelList {
            source: ModelSource::Fallback,
            models: Vec::new(),
        });
    };
    let found = target.program.as_ref().map_err(|error| match error {
        ProgramError::NotFound => ModelProbeError::ProgramMissing,
        _ => ModelProbeError::ProgramLookupFailed,
    })?;
    let lookup = Lookup {
        id,
        target,
        found,
        env,
        shell: options.shell.as_deref(),
        deadline: begun + options.timeout.min(Timing::MAX_WAIT),
    };
    lookup.time_left()?;
    // It's removed when this returns, after the agent's process has ended.
    let folder = private_folder()?;
    match method {
        Method::Claude => lookup.claude(folder.path()),
        Method::Codex => lookup.codex(folder.path()),
        Method::List(list) => lookup.list(folder.path(), &list),
    }
}

/// In the temp folder or, on Unix, in `XDG_RUNTIME_DIR` if others can change the temp
/// folder, as with Linux's usual `/tmp`. **Never in the home folder:** agents would read
/// its settings as a project's.
fn private_folder() -> Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("agent-link-models-");
    #[cfg(unix)]
    let base = {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        // SAFETY: only reads this process's own user ID.
        let user = unsafe { libc::geteuid() };
        let bases = std::iter::once(std::env::temp_dir()).chain(runtime);
        find_base(bases, user).ok_or(ModelProbeError::FolderUnavailable)?
    };
    #[cfg(not(unix))]
    let base = std::env::temp_dir();
    builder
        .tempdir_in(base)
        .map_err(|_| ModelProbeError::FolderUnavailable)
}

/// The first of `bases` that nobody except `user` and root can change, without symlinks.
/// Agents look for settings in the folders above theirs, and can run code from them. So
/// the same goes for every folder above it, and a sticky bit isn't enough, because it
/// doesn't stop anyone from adding files. **Only the owner and permission bits are
/// checked, not access control lists.**
#[cfg(unix)]
fn find_base(bases: impl Iterator<Item = PathBuf>, user: u32) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;

    let is_safe = |folder: &Path| {
        std::fs::symlink_metadata(folder).is_ok_and(|folder| {
            let others_can_write = folder.mode() & 0o022 != 0;
            folder.is_dir() && [0, user].contains(&folder.uid()) && !others_can_write
        })
    };
    bases
        .filter(|base| base.is_absolute())
        .filter_map(|base| base.canonicalize().ok())
        .find(|base| base.ancestors().all(is_safe))
}

/// One lookup. Every way of asking uses the same program, environment, shell and deadline.
struct Lookup<'a> {
    id: &'a str,
    target: &'a ProbeTarget,
    found: &'a ResolvedProgram,
    /// The target's, with updates turned off.
    env: EnvPolicy,
    shell: Option<&'a str>,
    deadline: Instant,
}

impl Lookup<'_> {
    fn time_left(&self) -> Result<Duration> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ModelProbeError::TimedOut);
        }
        Ok(left)
    }

    /// Runs a list command, and reads its stdout.
    fn list(&self, folder: &Path, list: &List) -> Result<ModelList> {
        let mut env = self.env.clone();
        for (name, value) in list.env {
            env.remove
                .retain(|other| !same_key(other, OsStr::new(name)));
            env.set(name, value);
        }
        #[cfg(unix)]
        let shell = Some(
            self.shell
                .map_or_else(crate::shell::login_shell, str::to_owned),
        );
        #[cfg(not(unix))]
        let shell: Option<String> = None;
        let mut command = self
            .target
            .final_env(self.found)
            .command(
                shell.as_deref(),
                &self.found.program,
                list.args.iter().copied(),
                &env,
            )
            .map_err(start_error)?;
        command.stdin(Stdio::null()).current_dir(folder);
        let captured = capture_target(command, self.time_left()?, STREAM_LIMIT)
            .map_err(|_| ModelProbeError::StartFailed)?
            .ok_or(ModelProbeError::TimedOut)?;
        if captured.code != Some(0) {
            return Err(ModelProbeError::Failed);
        }
        if captured.stdout.truncated {
            return Err(ModelProbeError::OutputTooLarge);
        }
        // If the output was cut short, the rows could be what's missing.
        let is_silent = captured.stdout.bytes.is_empty() && !captured.cut_short;
        if list.is_silent_without_models && is_silent {
            return Err(ModelProbeError::NoModels);
        }
        let text = String::from_utf8(captured.stdout.bytes);
        (list.read)(&text.map_err(|_| ModelProbeError::Unreadable)?)
    }

    /// A launch's program, with the CLI's own permissions.
    fn launch_options(&self) -> Result<RpcLaunchOptions> {
        let program = self.found.program.to_str();
        Ok(RpcLaunchOptions::default()
            .with_permissions(Permissions::AgentDefault)
            .with_launcher_override(program.ok_or(ModelProbeError::InvalidCommand)?))
    }

    fn spawn(&self, launch: RpcLaunch, folder: &Path) -> RpcSpawn {
        let mut spec = RpcSpawnSpec::new(launch, folder);
        spec.env = self.env.clone();
        spec.shell = self.shell.map(str::to_owned);
        spec.log_tag = "probe-models".into();
        spec.log_key = self.id.to_owned();
        RpcSpawn::from(spec)
            .with_final_env(self.target.final_env(self.found))
            .with_max_stdout_bytes(STREAM_LIMIT)
    }

    /// Why a request was refused before it was sent: usually the process has just ended.
    fn refused(&self, failure: Option<ModelProbeError>) -> ModelProbeError {
        let late = self.time_left().err();
        failure.or(late).unwrap_or(ModelProbeError::Failed)
    }

    fn claude(&self, folder: &Path) -> Result<ModelList> {
        let mut launch =
            claude::launch_with_options(&self.launch_options()?, false).map_err(start_error)?;
        launch.args.push("--safe-mode".into());
        let mut options = claude::Options {
            native_events: claude::NativeEvents::Omit,
            ..claude::Options::default()
        };
        options.limits.frame_bytes = STREAM_LIMIT;
        // Nothing reads the events, but they have to be kept. Each one takes up some of
        // stdout, so there can't be more than this.
        options.limits.events = STREAM_LIMIT;
        let (session, _events) =
            ClaudeSession::spawn_with_options(self.spawn(launch, folder), options, None)
                .map_err(start_error)?;
        let result = self.ask_claude(&session);
        session.close();
        wait_for(|| session.has_finished());
        parse::claude(&result?)
    }

    fn ask_claude(&self, session: &ClaudeSession) -> Result<Value> {
        let failed = |failure| match failure {
            claude::Failure::Closed | claude::Failure::Eof => ModelProbeError::Failed,
            claude::Failure::Protocol => ModelProbeError::Unreadable,
            claude::Failure::Deadline => ModelProbeError::TimedOut,
            claude::Failure::Overload => ModelProbeError::OutputTooLarge,
            claude::Failure::Transport => session
                .transport_error()
                .map_or(ModelProbeError::Failed, |error| transport_error(&error)),
        };
        let ticket = session
            .initialize(self.deadline)
            .map_err(|_| self.refused(session.failure().map(failed)))?;
        match ticket.wait_until(self.deadline).as_deref() {
            Some(claude::Outcome::Response(response)) => Ok(response.clone()),
            Some(claude::Outcome::Failed { failure, .. }) => Err(failed(*failure)),
            // Only a message is ever just written.
            Some(claude::Outcome::Written) => Err(ModelProbeError::Unreadable),
            None => Err(ModelProbeError::TimedOut),
        }
    }

    fn codex(&self, folder: &Path) -> Result<ModelList> {
        let launch =
            RpcLaunch::for_profile(&CodexProfile, &self.launch_options()?).map_err(start_error)?;
        let mut options = CodexOptions {
            native_events: codex::NativeEvents::Omit,
            ..CodexOptions::default()
        };
        options.limits.max_frame_bytes = STREAM_LIMIT;
        // As for Claude.
        options.limits.events = STREAM_LIMIT;
        let (app, _events) =
            CodexAppServer::spawn_with_options(self.spawn(launch, folder), options)
                .map_err(start_error)?;
        let result = self.ask_codex(&app);
        app.close();
        wait_for(|| app.cleanup_status().is_some());
        result
    }

    fn ask_codex(&self, app: &CodexAppServer) -> Result<ModelList> {
        let answer = |ticket: Result<codex::RequestTicket, CodexError>| {
            let ticket =
                ticket.map_err(|_| self.refused(app.failure().as_ref().map(codex_failure)))?;
            match ticket.wait_until(self.deadline).as_deref() {
                Some(RequestOutcome::Response(result)) => Ok(Arc::clone(result)),
                Some(RequestOutcome::RemoteError(_)) => Err(ModelProbeError::Refused),
                Some(
                    RequestOutcome::NotSent(failure)
                    | RequestOutcome::OutcomeUnknown { failure, .. },
                ) => Err(codex_failure(failure)),
                None => Err(ModelProbeError::TimedOut),
            }
        };
        let version = env!("CARGO_PKG_VERSION");
        answer(app.initialize("agent-link", version, self.deadline))?;
        codex_list(|cursor| {
            let page = answer(app.model_list(cursor, PAGE_SIZE, self.deadline))?;
            ModelPage::read(&page).ok_or(ModelProbeError::Unreadable)
        })
    }
}

fn start_error(error: Error) -> ModelProbeError {
    match error {
        Error::EnvName(_) => ModelProbeError::InvalidEnvironment,
        Error::InvalidInput(_) => ModelProbeError::InvalidCommand,
        _ => ModelProbeError::StartFailed,
    }
}

fn codex_failure(failure: &codex::Failure) -> ModelProbeError {
    match failure {
        codex::Failure::Protocol => ModelProbeError::Unreadable,
        codex::Failure::DeadlineExceeded => ModelProbeError::TimedOut,
        codex::Failure::ConsumerLagged | codex::Failure::Overloaded => {
            ModelProbeError::OutputTooLarge
        }
        codex::Failure::Transport(error) => transport_error(error),
        codex::Failure::Closed
        | codex::Failure::Eof
        | codex::Failure::WriteFailed
        | codex::Failure::ApprovalExpired => ModelProbeError::Failed,
    }
}

fn transport_error(error: &RpcTransportError) -> ModelProbeError {
    match error {
        RpcTransportError::LineTooLong { .. } => ModelProbeError::OutputTooLarge,
        RpcTransportError::InvalidUtf8 => ModelProbeError::Unreadable,
        RpcTransportError::WriteDeadlineExceeded => ModelProbeError::TimedOut,
        RpcTransportError::Io { .. } => ModelProbeError::Failed,
    }
}

/// Closing a session doesn't wait for its process to end. The folder is removed after that,
/// so that nothing can still be using it.
fn wait_for(is_finished: impl Fn() -> bool) {
    let deadline = Instant::now() + CLEANUP_WAIT;
    while !is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Reads every page. `fetch` gets each page's cursor, which is `None` for the first one.
fn codex_list(mut fetch: impl FnMut(Option<&str>) -> Result<ModelPage>) -> Result<ModelList> {
    let mut list = Models::default();
    let mut cursors = HashSet::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let page = fetch(cursor.as_deref())?;
        for model in page.models {
            list.add(ModelInfo {
                label: model.display_name,
                efforts: model.efforts,
                default_effort: model.default_effort,
                is_default: model.is_default,
                ..ModelInfo::new(&model.model)
            })?;
        }
        let Some(next) = page.next_cursor else {
            return list.finish();
        };
        if !cursors.insert(next.clone()) {
            return Err(ModelProbeError::RepeatedCursor);
        }
        cursor = Some(next);
    }
    Err(ModelProbeError::TooManyPages)
}

/// A list from an agent, while it's being read.
#[derive(Default)]
struct Models {
    list: Vec<ModelInfo>,
    ids: HashSet<String>,
}

impl Models {
    /// Skips an ID that's already there. Refuses names that a launch would refuse, control
    /// characters such as escape codes, and any model over the limit.
    fn add(&mut self, mut model: ModelInfo) -> Result<()> {
        model.label = model.label.filter(|label| !label.trim().is_empty());
        let mut label = model.label.iter().flat_map(|label| label.chars());
        let efforts = model.efforts.iter().flatten().chain(&model.default_effort);
        let mut names = std::iter::once(&model.id).chain(efforts);
        if label.any(char::is_control) || !names.all(|name| is_model_name(name)) {
            return Err(ModelProbeError::Unreadable);
        }
        if self.ids.contains(&model.id) {
            return Ok(());
        }
        if self.list.len() == MAX_MODELS {
            return Err(ModelProbeError::TooManyModels);
        }
        self.ids.insert(model.id.clone());
        self.list.push(model);
        Ok(())
    }

    fn finish(self) -> Result<ModelList> {
        if self.list.is_empty() {
            return Err(ModelProbeError::NoModels);
        }
        Ok(ModelList {
            source: ModelSource::Cli,
            models: self.list,
        })
    }
}
