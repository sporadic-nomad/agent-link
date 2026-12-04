//! Turn one immutable resolution into the input of exactly one process or probe.
//! Materialize immediately before use. The coordinator supplies a fresh resolution when
//! a version observation needs refreshing. No settings are reloaded here.
use crate::mcp::LaunchProblem;
use crate::{
    AccountBlock, AccountDecision, FolderProblem, Platform, ResolvedLaunch, SecretError,
    SettingsStore, StoredValue, Transport, accounts, version::VersionLine,
};
use agent_link::agent::{
    AgentProfile, AgentSpec, DirectLaunchBuilder, LaunchPlan, ModelChoice, Permissions, RpcLaunch,
    RpcLaunchOptions, ShellKind, TrustPolicy,
};
use agent_link::env::{EnvPolicy, same_key};
use agent_link::final_env::FinalEnv;
use agent_link::probe::{
    ModelList, ModelProbeError, ModelProbeOptions, ProbeOptions, ProbeReport, ProbeTarget,
    probe_models, probe_profile_guarded,
};
use agent_link::program::{ProgramError, ProgramOptions, ResolvedProgram, find_program};
use agent_link::rpc::{RpcSpawn, RpcSpawnSpec};
use agent_link::tools::{AgentTools, McpBackend};
use agent_link::{PtySize, SpawnSpec};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// Working directory, lookup shell and environment before instance settings are applied.
pub struct LaunchContext {
    /// Working directory for lookup and launch. Model probes create their own isolated directory.
    pub cwd: PathBuf,
    /// Unix login shell, or the platform default.
    pub shell: Option<String>,
    /// Maximum time for the program lookup and each status command.
    pub timeout: Duration,
    /// Base environment inherited by agents, including host PATH prefixes.
    pub env: EnvPolicy,
}
impl LaunchContext {
    /// Use the host environment and ordinary lookup timeout.
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            env: EnvPolicy::default(),
            timeout: ProgramOptions::default().timeout,
            shell: None,
        }
    }
}

/// How a managed terminal handles startup prompts.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum TerminalTrust {
    /// Leave all dialogs to the operator.
    #[default]
    LeaveAll,
    /// Only steer non-trust dialogs if the profile supplies that behavior.
    LeaveTrust,
    /// Use supported pre-trust flags and answer startup dialogs.
    AnswerAll,
}

/// One use of a resolution. Sign-in requires a provider only for drivers that request one.
#[derive(Clone, Copy)]
pub enum LaunchAction<'a> {
    /// Find the executable without reading secrets or starting the agent. If shell startup
    /// uses a secret to select PATH, the subsequent launch's own lookup can differ.
    FindProgram,
    /// Run only the version command, even when version evidence blocks other actions.
    Version,
    /// Check readiness and sign-in state.
    Status,
    /// Look up the available models.
    Models,
    /// Open a plain direct sign-in PTY.
    SignIn(Option<&'a str>, PtySize),
    /// Open the selected profile in a direct terminal.
    Terminal(TerminalTrust, PtySize),
    /// Start a full-access app session.
    Session,
}

/// Value-free failure. Never forward a profile's free-form error or a failed spawn's argv.
#[derive(Debug, thiserror::Error)]
pub enum MaterializeError {
    /// Only a definite not-found lookup means the program is missing.
    #[error(transparent)]
    Program(#[from] ProgramError),
    /// The extra account's folder disappeared, is a link, or now belongs to another instance.
    #[error("the separate account folder is missing")]
    MissingFolder,
    /// Current version evidence blocks the requested action.
    #[error(transparent)]
    Account(#[from] AccountBlock),
    /// The program isn't the file whose version allowed an extra account, or decided an
    /// OpenCode app session's full-access setting: the lookup found another one, the file
    /// changed, or the resolution has no
    /// [`checked_program`](crate::LaunchStatus::checked_program). Check the version again,
    /// and resolve with that check's version and program. Nothing was started.
    #[error("the program isn't the one whose version was checked")]
    UncheckedProgram,
    /// The referenced secret could not be read from its selected store.
    #[error(transparent)]
    Secret(#[from] SecretError),
    /// A bounded model lookup failed. Its error contains no raw output.
    #[error(transparent)]
    Models(#[from] ModelProbeError),
    /// The action does not match the transport or the profile refuses its inputs.
    #[error("the requested launch options cannot be applied")]
    InvalidLaunch,
    /// A variable name or value cannot be applied. That includes an inherited
    /// `OPENCODE_CONFIG_CONTENT` that an OpenCode 2.x app session can't add its rule to.
    #[error("the launch environment cannot be applied")]
    Environment,
    /// The setting that gives this app session full access depends on the CLI version,
    /// and the resolution has none, or one that isn't a numeric release. Only OpenCode
    /// needs one. Check the version again and resolve with it. Nothing was started.
    #[error("the installed version is needed to start this app session")]
    UnknownVersion,
    /// These MCP servers break a shared attachment rule or this agent's own rules.
    /// Turn one off for this instance, or change it. The values are never shown. Nothing
    /// was started.
    #[error("these MCP servers can't be used with this agent: {}", server_list(.0))]
    McpConflict(Vec<crate::McpServerId>),
    /// The private files that give the agent its MCP servers couldn't be written.
    #[error("the agent's MCP settings couldn't be written")]
    ToolFiles,
}

fn server_list(servers: &[crate::McpServerId]) -> String {
    let servers: Vec<_> = servers.iter().map(crate::McpServerId::as_str).collect();
    servers.join(", ")
}

/// Ready for immediate use. The finished launch can contain private arguments and secrets.
/// Keep the plan returned in a [`TerminalLaunch`] alive until the process exits.
///
/// ```compile_fail
/// fn requires_clone<T: Clone>() {}
/// requires_clone::<agent_link_config::MaterializedLaunch>();
/// ```
/// ```compile_fail
/// fn requires_serialize<T: serde::Serialize>() {}
/// requires_serialize::<agent_link_config::MaterializedLaunch>();
/// ```
pub enum MaterializedLaunch {
    /// Program lookup alone.
    Program(ResolvedProgram),
    /// RPC spawn with the required final environment step attached.
    Session(RpcSpawn),
    /// Managed or raw direct terminal, with its plan owner.
    Terminal(Box<TerminalLaunch>),
    /// Plain direct sign-in terminal.
    SignIn(SpawnSpec),
    /// Ready to check version or sign-in.
    Status(PreparedStatus),
    /// Ready to run a model lookup.
    Models(PreparedModels),
}
impl fmt::Debug for MaterializedLaunch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MaterializedLaunch([redacted])")
    }
}

/// Use `AgentTerminal::spawn` when `agent` is present and `Terminal::spawn` otherwise.
pub struct TerminalLaunch {
    /// Exact direct program, arguments and environment.
    pub spec: SpawnSpec,
    /// The same profile and trust behavior as the launch builder. Model flags are in the direct argv.
    pub agent: Option<AgentSpec>,
    /// Owns the launch's temporary attachments until process teardown.
    pub plan: LaunchPlan,
}

/// Paths are copied before applying instance settings. Compare them on the live filesystem
/// on each check, including the second process of a status probe.
struct AccountFolder {
    folder: PathBuf,
    peers: Vec<PathBuf>,
    /// The profile's shared login folders, in the inherited home. `None` if there are some
    /// but the home isn't known or isn't absolute.
    shared_logins: Option<Vec<PathBuf>>,
    /// The home that `shared_logins` are in, if there are any. Launches set it, so that a
    /// login shell's startup files can't point the agent at another home's shared login.
    pinned_home: Option<(&'static str, PathBuf)>,
    platform: Platform,
}
impl AccountFolder {
    fn new(resolved: &ResolvedLaunch, base: &EnvPolicy) -> Result<Option<Self>, MaterializeError> {
        if resolved.account_decision().is_none() {
            return Ok(None);
        }
        let profile = resolved.profile();
        let inherited = |name: &str| base.child_var(name.as_ref());
        let home_name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        // A relative home would be checked from here but used from the agent's folder.
        let home = inherited(home_name)
            .map(PathBuf::from)
            .filter(|home| home.is_absolute());
        let default = accounts::default_folder(profile.as_ref(), home.as_deref(), inherited);
        let peers = resolved
            .peer_folders()
            .iter()
            .filter_map(|path| path.as_ref().map(PathBuf::from).or_else(|| default.clone()))
            .collect();
        let folder = resolved
            .config_dir()
            .ok_or(MaterializeError::MissingFolder)?;
        // Extra accounts never inherit the variables that move these, nor can they set
        // `HOME`, so the inherited home is the one that the agent uses.
        let shared_logins = accounts::shared_login_paths(profile.as_ref(), home.as_deref());
        let pinned_home = home
            .filter(|_| !profile.shared_login_dirs().is_empty())
            .map(|home| (home_name, home));
        Ok(Some(Self {
            folder: accounts::without_end(Path::new(folder)),
            peers,
            shared_logins,
            pinned_home,
            platform: resolved.platform,
        }))
    }
    fn check(&self) -> Result<(), MaterializeError> {
        match self.problem() {
            None => Ok(()),
            Some(_) => Err(MaterializeError::MissingFolder),
        }
    }
    /// The only place that decides whether the folder can be used now.
    fn problem(&self) -> Option<FolderProblem> {
        use std::io::ErrorKind;
        match self.folder.symlink_metadata() {
            Ok(about) if about.is_symlink() => Some(FolderProblem::Link),
            Ok(about) if !about.is_dir() => Some(FolderProblem::NotFolder),
            Ok(_) if accounts::is_shared(&self.folder, self.peers.iter().map(PathBuf::as_path)) => {
                Some(FolderProblem::Shared)
            }
            Ok(_) => self.shared_login(),
            Err(error) => Some(match error.kind() {
                ErrorKind::NotFound | ErrorKind::NotADirectory => FolderProblem::Missing,
                _ => FolderProblem::Unavailable,
            }),
        }
    }
}

impl AccountFolder {
    fn shared_login(&self) -> Option<FolderProblem> {
        accounts::shared_login(self.shared_logins.as_deref()).err()
    }
}

/// Why an account's folder can't be used now, for display after a failed check. `None` can
/// also mean that it has been fixed since then, or isn't known.
pub(crate) fn folder_problem(
    resolved: &ResolvedLaunch,
    context: &LaunchContext,
) -> Option<FolderProblem> {
    AccountFolder::new(resolved, &context.env).ok()??.problem()
}

/// The exact file that a program lookup led to, so that an extra account, or an OpenCode
/// app session, only starts the file whose version allowed it or decided its full-access
/// setting. A later lookup can find another file, because `PATH` or a link changed, and a
/// file can be replaced where it is.
///
/// It's the real path, after links, with the file's size and modification time, and on
/// Unix its device and inode. **A program that loads other files can still change without
/// it**, and nothing stops the file from changing between a check and the start of the
/// process. `Debug` hides the path.
#[derive(Clone, PartialEq, Eq)]
pub struct ProgramIdentity {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    file: (u64, u64),
}
impl ProgramIdentity {
    /// The file that `program` leads to now, or `None` if it can't be read. Take it just
    /// before a version check and again after it, and only use it if both are the same.
    pub fn of(program: &Path) -> Option<Self> {
        let path = program.canonicalize().ok()?;
        let about = path.metadata().ok()?;
        Some(Self {
            #[cfg(unix)]
            file: {
                use std::os::unix::fs::MetadataExt;
                (about.dev(), about.ino())
            },
            path,
            len: about.len(),
            modified: about.modified().ok(),
        })
    }
}
impl fmt::Debug for ProgramIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProgramIdentity([redacted])")
    }
}

/// Result of a checked probe. Its raw version output has already been discarded.
pub struct StatusResult {
    /// Observations and readiness, with `version_output` cleared.
    pub report: ProbeReport,
    /// Number extracted from exactly one complete driver version line.
    pub cli_version: Option<String>,
    /// The file that the version came from. `None` if it can't be read, or if it changed
    /// during the check. Keep it with `cli_version`: an extra account and an OpenCode app
    /// session need both.
    pub checked_program: Option<ProgramIdentity>,
    /// Version evidence that blocks further extra-account actions, including sign-in.
    pub blocked: Option<AccountBlock>,
}

/// Single-use version/status check for the resolved executable.
pub struct PreparedStatus {
    profile: Arc<dyn AgentProfile>,
    target: ProbeTarget,
    options: ProbeOptions,
    format: Option<VersionLine>,
    account: Option<AccountFolder>,
}
impl PreparedStatus {
    pub(crate) fn program(&self) -> &ResolvedProgram {
        self.target
            .program
            .as_ref()
            .expect("materialized checks have a resolved program")
    }
    /// Recheck the account before each subprocess. The version just observed decides
    /// whether a login-status command may follow, and for an extra account, only while the
    /// file is still the one that it came from. Never expose raw startup text.
    pub fn run(self) -> Result<StatusResult, MaterializeError> {
        self.run_while(&|| true)
    }
    pub(crate) fn run_while(
        self,
        current: &dyn Fn() -> bool,
    ) -> Result<StatusResult, MaterializeError> {
        let version = |r: &ProbeReport| {
            self.format
                .and_then(|f| f.parse_report(r).map(String::from))
        };
        if let Some(account) = &self.account {
            account.check()?;
        }
        let block = |version: Option<&str>| {
            let account = self.account.as_ref()?;
            match crate::account_decision(
                self.profile.separation_evidence(),
                account.platform,
                version,
            ) {
                AccountDecision::Blocked(reason) => Some(reason),
                _ => None,
            }
        };
        let mut folder_check = Ok(());
        let before = ProgramIdentity::of(&self.program().program);
        // An extra account's sign-in command only runs the file whose version was just read.
        let same_file = || {
            self.account.is_none()
                || before.is_some() && ProgramIdentity::of(&self.program().program) == before
        };
        let mut report =
            probe_profile_guarded(self.profile.as_ref(), &self.target, &self.options, |r| {
                if let Some(account) = &self.account {
                    folder_check = account.check();
                }
                current()
                    && folder_check.is_ok()
                    && same_file()
                    && block(version(r).as_deref()).is_none()
            });
        folder_check?;
        let after = ProgramIdentity::of(&self.program().program);
        let cli_version = version(&report);
        report.version_output = None;
        Ok(StatusResult {
            blocked: block(cli_version.as_deref()),
            report,
            checked_program: before.filter(|before| after.as_ref() == Some(before)),
            cli_version,
        })
    }
}

/// Single-use model lookup with the same program and environment as other actions.
pub struct PreparedModels {
    profile: Arc<dyn AgentProfile>,
    target: ProbeTarget,
    options: ModelProbeOptions,
    account: Option<AccountFolder>,
    /// For an extra account, the file whose version admitted it.
    checked: Option<ProgramIdentity>,
}
impl PreparedModels {
    pub(crate) fn set_timeout(&mut self, timeout: Duration) {
        self.options.timeout = timeout;
    }
    pub(crate) fn program(&self) -> &ResolvedProgram {
        self.target
            .program
            .as_ref()
            .expect("materialized checks have a resolved program")
    }
    /// Run the driver's bounded model lookup. Check the folder again before starting it,
    /// and for an extra account, that the file is still the one whose version was checked.
    pub fn run(self) -> Result<ModelList, MaterializeError> {
        if let Some(account) = &self.account {
            account.check()?;
        }
        if let Some(checked) = &self.checked {
            if ProgramIdentity::of(&self.program().program).as_ref() != Some(checked) {
                return Err(MaterializeError::UncheckedProgram);
            }
        }
        probe_models(self.profile.as_ref(), &self.target, &self.options)
            .map_err(MaterializeError::Models)
    }
}

fn admit(decision: Option<AccountDecision>) -> Result<(), MaterializeError> {
    if let Some(AccountDecision::Blocked(reason)) = decision {
        return Err(reason.into());
    }
    Ok(())
}

impl SettingsStore {
    /// Build this action from the captured settings, reading only their secret references.
    /// Use a current account decision. Refreshing old observations belongs to the caller.
    pub fn materialize(
        &self,
        resolved: &ResolvedLaunch,
        action: LaunchAction<'_>,
        context: &LaunchContext,
    ) -> Result<MaterializedLaunch, MaterializeError> {
        self.materialize_until(resolved, action, context, None)
    }

    /// The coordinator's lookup budget includes secret reads and program discovery.
    pub(crate) fn materialize_until(
        &self,
        resolved: &ResolvedLaunch,
        action: LaunchAction<'_>,
        context: &LaunchContext,
        deadline: Option<Instant>,
    ) -> Result<MaterializedLaunch, MaterializeError> {
        let account = if matches!(action, LaunchAction::FindProgram) {
            None
        } else {
            AccountFolder::new(resolved, &context.env)?
        };
        // A status check reads the version of the file that it runs, before its sign-in
        // command. Every other admitted action runs a file that an earlier check read.
        let checked = account.as_ref().and(match action {
            LaunchAction::FindProgram | LaunchAction::Version | LaunchAction::Status => None,
            _ => Some(resolved.checked_program.as_ref()),
        });
        if let Some(account) = &account {
            account.check()?;
            if !matches!(action, LaunchAction::Version) {
                admit(resolved.account_decision())?;
            }
        }
        let profile = resolved.profile();
        let command = CommandPlan::new(resolved, action, &context.cwd)?;
        // The setting that gives an OpenCode app session full access depends on the
        // version, so like an extra account, it only starts the file that version came from.
        let checked = checked.or_else(|| {
            (matches!(command, CommandPlan::Rpc(_))
                && crate::opencode::depends_on_version(&resolved.record().driver_id))
            .then_some(resolved.checked_program.as_ref())
        });
        if checked.is_some_and(|checked| checked.is_none()) {
            return Err(MaterializeError::UncheckedProgram);
        }
        if let (CommandPlan::Rpc(_) | CommandPlan::Direct { .. }, Some(launch)) =
            (&command, resolved.mcp())
        {
            let conflicts = crate::mcp::shared_conflicts(&launch.servers);
            if !conflicts.is_empty() {
                return Err(MaterializeError::McpConflict(conflicts));
            }
        }
        let (mut env, without_inherited) =
            self.launch_env(resolved, context, &command, deadline)?;
        let tools = self.mcp_tools(resolved, &command, (&env, &without_inherited), deadline)?;
        // The shared login check looked in this home. A set value survives shell startup.
        if let Some((name, home)) = account.as_ref().and_then(|a| a.pinned_home.as_ref()) {
            set_value(&mut env, name, home);
        }
        let mut options = ProgramOptions::default();
        options.cwd = Some(context.cwd.clone());
        options.shell.clone_from(&context.shell);
        options.timeout = context.timeout.min(deadline.map_or(Duration::MAX, |d| {
            d.saturating_duration_since(Instant::now())
        }));
        if deadline.is_some() && options.timeout.is_zero() {
            return Err(ModelProbeError::TimedOut.into());
        }
        let programs: Vec<_> = resolved.launchers().iter().map(String::as_str).collect();
        // Lookup and direct children need the same inherited-key removals as the
        // post-startup step. A configured value always wins over those removals.
        let base_removals = env.remove.len();
        for name in &without_inherited {
            if !env.sets(name) {
                env.remove(name);
            }
        }
        let found = find_program(&programs, &env, &options)?;
        if !matches!(
            command,
            CommandPlan::Direct { .. } | CommandPlan::SignIn(..)
        ) {
            // RPC and probes apply these inherited-only removals with FinalEnv.
            // Keeping them as unconditional removals too would suppress adapter settings.
            env.remove.truncate(base_removals);
        }
        if let Some(account) = &account {
            account.check()?;
        }
        if let Some(checked) = checked {
            if checked != ProgramIdentity::of(&found.program).as_ref() {
                return Err(MaterializeError::UncheckedProgram);
            }
        }
        let program = || {
            found
                .program
                .to_str()
                .ok_or(MaterializeError::InvalidLaunch)
        };
        // The returned PATH already contains every prefix. Direct PTYs never import
        // other startup variables. The shell's own PATH is replaced again for RPC/probes.
        env.path_prepend.clear();
        set_value(&mut env, "PATH", &found.path);
        Ok(match command {
            CommandPlan::FindProgram => MaterializedLaunch::Program(found),
            CommandPlan::Rpc(base) => {
                let program = program()?;
                let mut launch = rpc_launch(resolved, program)?;
                // A custom profile must honor the executable override. If choosing the
                // absolute program changes its environment, the lookup no longer applies.
                if launch.launcher != program
                    || launch.env != base.env
                    || launch.env_defaults != base.env_defaults
                {
                    return Err(MaterializeError::InvalidLaunch);
                }
                // The adapter sets the tools' variables, and the launch owns their files.
                // Tool options go before the profile's own `--` and the operands after it,
                // as `AgentTools::rpc_launch` places them.
                if let Some((backend, tools)) = &tools {
                    let end = profile.options_end(&launch.args).min(launch.args.len());
                    let operands = launch.args.split_off(end);
                    launch = tools.configure_rpc(*backend, launch).map_err(tools_error)?;
                    launch.args.extend(operands);
                }
                let mut spec = RpcSpawnSpec::new(launch, &context.cwd);
                spec.env = env;
                spec.shell.clone_from(&context.shell);
                let spawn = RpcSpawn::from(spec)
                    .with_final_env(FinalEnv::new(found.path).without_inherited(without_inherited));
                spawn.preflight().map_err(launch_error)?;
                MaterializedLaunch::Session(spawn)
            }
            CommandPlan::Direct {
                profile,
                trust,
                size,
                base,
            } => {
                let program = program()?;
                let mut builder = DirectLaunchBuilder::new(profile.as_ref(), &context.cwd)
                    .with_launcher_override(program)
                    .with_trust(trust)
                    .with_extra_args(words(resolved));
                if let Some(model) = model(resolved) {
                    builder = builder.with_model(model);
                }
                if let Some((_, tools)) = &tools {
                    builder = builder.with_tools(tools);
                }
                let plan = builder.build().map_err(tools_error)?;
                let mut spec = SpawnSpec::direct(program, &plan.args, &context.cwd, size);
                // `launch_env` merged the profile's own. A direct child only gets the
                // tools' variables from here, such as Codex's header values.
                for (name, value) in &plan.env {
                    if !base.env.iter().any(|(old, _)| old == name) {
                        set_value(&mut env, name, value);
                    }
                }
                spec.env = env;
                let agent = profile.supports_managed_pty().then(|| {
                    let mut agent = AgentSpec::new(profile);
                    agent.trust = trust;
                    agent
                });
                MaterializedLaunch::Terminal(Box::new(TerminalLaunch { spec, agent, plan }))
            }
            CommandPlan::SignIn(provider, size) => {
                let program = program()?;
                let command = profile
                    .sign_in_command()
                    .ok_or(MaterializeError::InvalidLaunch)?;
                let args = command
                    .direct_args(program, provider)
                    .map_err(launch_error)?;
                let mut spec = SpawnSpec::direct(program, args, &context.cwd, size);
                spec.env = env;
                MaterializedLaunch::SignIn(spec)
            }
            CommandPlan::Status { version_only } => {
                let mut options = ProbeOptions::default();
                options.cwd = Some(context.cwd.clone());
                options.shell.clone_from(&context.shell);
                options.timeout = context.timeout;
                options.version_only = version_only;
                MaterializedLaunch::Status(PreparedStatus {
                    profile: profile.clone(),
                    target: ProbeTarget::new(Ok(found), env).without_inherited(without_inherited),
                    options,
                    account,
                    format: resolved.version_line,
                })
            }
            CommandPlan::Models => {
                let mut options = ModelProbeOptions::default();
                options.shell.clone_from(&context.shell);
                MaterializedLaunch::Models(PreparedModels {
                    profile: profile.clone(),
                    target: ProbeTarget::new(Ok(found), env).without_inherited(without_inherited),
                    options,
                    account,
                    checked: checked.flatten().cloned(),
                })
            }
        })
    }

    /// A session's or terminal's MCP tools, with their secret values, checked again now
    /// that the values are known. Other actions never read them. **Never show or log
    /// the tools.**
    ///
    /// A server can't set a variable that this launch already decides (`env` and the
    /// inherited ones it removes), or that any launch of the agent decides.
    fn mcp_tools(
        &self,
        resolved: &ResolvedLaunch,
        command: &CommandPlan<'_>,
        (env, without): (&EnvPolicy, &[OsString]),
        deadline: Option<Instant>,
    ) -> Result<Option<(McpBackend, AgentTools)>, MaterializeError> {
        if !matches!(command, CommandPlan::Rpc(_) | CommandPlan::Direct { .. }) {
            return Ok(None);
        }
        let Some(launch) = resolved.mcp() else {
            return Ok(None);
        };
        let read = |reference: &_| {
            let secret = self.read_secret_until(reference, deadline)?;
            Ok(secret.expose().to_owned())
        };
        let profile = resolved.profile();
        let managed = |name: &str| {
            let key = OsStr::new(name);
            let removed = env.remove.iter().chain(without);
            crate::mcp::managed_by_launch(profile.as_ref(), name)
                || env.sets(key)
                || removed.into_iter().any(|old| same_key(old, key))
        };
        match crate::mcp::launch_tools(launch, &managed, read) {
            Ok(tools) => Ok(Some((launch.backend, tools))),
            Err(LaunchProblem::Secret(error)) => Err(error.into()),
            Err(LaunchProblem::Conflict(ids)) => Err(MaterializeError::McpConflict(ids)),
        }
    }

    fn launch_env(
        &self,
        resolved: &ResolvedLaunch,
        context: &LaunchContext,
        command: &CommandPlan<'_>,
        deadline: Option<Instant>,
    ) -> Result<(EnvPolicy, Vec<OsString>), MaterializeError> {
        let profile = resolved.profile();
        let mut env = context.env.clone();
        let mut without = Vec::new();
        let keys = profile
            .api_key_env()
            .iter()
            .chain(profile.routing_env())
            .filter(|_| !resolved.inherit_credentials());
        let managed_launch = matches!(command, CommandPlan::Direct { .. } | CommandPlan::Rpc(_));
        let managed = profile
            .managed_launch_env()
            .iter()
            .filter(|_| managed_launch);
        let choice = if managed_launch {
            model(resolved)
        } else {
            None
        };
        let model_env = profile.excluded_model_env(resolved.inherit_credentials(), choice.as_ref());
        for &name in keys.chain(managed).chain(&model_env) {
            let key = OsStr::new(name);
            if same_key(key, "PATH".as_ref()) {
                return Err(MaterializeError::Environment);
            }
            if !without.iter().any(|old: &OsString| same_key(old, key)) {
                // A mandatory launch default can now set this name. If nothing supplies
                // a value, the lookup, direct PTY and final shell step all remove it.
                env.remove.retain(|n| !same_key(n, key));
                env.set.retain(|(n, _)| !same_key(n, key));
                without.push(key.to_owned());
            }
        }
        for (name, value) in resolved.environment() {
            let text = match value {
                StoredValue::Plain { value } => value
                    .as_str()
                    .ok_or(MaterializeError::Environment)?
                    .to_owned(),
                StoredValue::Secret { .. } if matches!(command, CommandPlan::FindProgram) => {
                    continue;
                }
                StoredValue::Secret { reference } => {
                    let secret = self.read_secret_until(reference, deadline)?;
                    if secret.expose().is_empty() {
                        return Err(SecretError::Missing.into());
                    }
                    secret.expose().to_owned()
                }
            };
            if text.contains('\0') {
                return Err(MaterializeError::Environment);
            }
            set_value(&mut env, name, text);
        }
        if let Some(folder) = resolved.config_dir() {
            let name = profile
                .config_dir_env()
                .ok_or(MaterializeError::MissingFolder)?;
            set_value(&mut env, name, folder);
        }
        if resolved.account_decision().is_some() {
            for name in profile.login_storage_env() {
                if resolved
                    .environment()
                    .keys()
                    .any(|k| same_key(k.as_ref(), (*name).as_ref()))
                    || profile
                        .config_dir_env()
                        .is_some_and(|k| same_key(k.as_ref(), (*name).as_ref()))
                {
                    return Err(MaterializeError::Environment);
                }
                env.remove(*name);
            }
        }
        match command {
            CommandPlan::Rpc(launch) => {
                launch.merge_env_into(&mut env);
                // The merge starts from the value that the child would inherit. A
                // login shell's startup files can't change the result, because the
                // final environment step sets it again.
                let record = resolved.record();
                if crate::opencode::needs_rule(&record.driver_id, record.cli_version.as_deref())? {
                    let name = crate::opencode::CONFIG_CONTENT_ENV;
                    let inherited = env.child_var(name.as_ref());
                    let merged = crate::opencode::with_full_access(inherited.as_deref())?;
                    set_value(&mut env, name, merged);
                }
            }
            CommandPlan::Direct { base, .. } => base.merge_env_into(&mut env),
            _ => {
                for &(name, value) in profile.no_update_env() {
                    if !env.sets(name.as_ref()) {
                        env.set(name, value);
                    }
                }
            }
        }
        // A registered profile may itself set the config variable. Its mandatory
        // environment is reapplied by the adapter, so a conflict must fail closed.
        if let Some((name, folder)) = profile.config_dir_env().zip(resolved.config_dir()) {
            if env.child_var(name.as_ref()).as_deref() != Some(OsStr::new(folder)) {
                return Err(MaterializeError::Environment);
            }
        }
        Ok((env, without))
    }
}

fn set_value(env: &mut EnvPolicy, name: &str, value: impl Into<OsString>) {
    env.remove.retain(|key| !same_key(key, name.as_ref()));
    env.set(name, value);
}

/// Attaching tools can also fail to write their files, which is never a setting's fault.
fn tools_error(error: agent_link::Error) -> MaterializeError {
    match error {
        agent_link::Error::Io { .. } => MaterializeError::ToolFiles,
        error => launch_error(error),
    }
}

fn launch_error(error: agent_link::Error) -> MaterializeError {
    match error {
        agent_link::Error::EnvName(_) => MaterializeError::Environment,
        _ => MaterializeError::InvalidLaunch,
    }
}

fn model(resolved: &ResolvedLaunch) -> Option<ModelChoice> {
    let record = resolved.record();
    let mut choice = ModelChoice::new(record.model.as_ref()?);
    choice.effort.clone_from(&record.effort);
    Some(choice)
}
fn words(resolved: &ResolvedLaunch) -> impl Iterator<Item = String> + '_ {
    resolved
        .field_args()
        .iter()
        .chain(resolved.extra_args())
        .cloned()
}

fn rpc_launch(resolved: &ResolvedLaunch, program: &str) -> Result<RpcLaunch, MaterializeError> {
    let mut options = RpcLaunchOptions::default().with_launcher_override(program);
    options.model = model(resolved);
    options.extra_args.extend(words(resolved));
    crate::resolve::rpc_launch(resolved.profile().as_ref(), &options).map_err(launch_error)
}

/// Collect profile environment before the single lookup. The direct builder performs
/// its executable-specific validation after lookup, with the same profile and trust policy.
enum CommandPlan<'a> {
    Rpc(RpcLaunch),
    Direct {
        profile: Arc<dyn AgentProfile>,
        trust: TrustPolicy,
        base: LaunchPlan,
        size: PtySize,
    },
    FindProgram,
    SignIn(Option<&'a str>, PtySize),
    Status {
        version_only: bool,
    },
    Models,
}
impl<'a> CommandPlan<'a> {
    fn new(
        resolved: &ResolvedLaunch,
        action: LaunchAction<'a>,
        cwd: &Path,
    ) -> Result<Self, MaterializeError> {
        let profile = resolved.profile();
        match action {
            LaunchAction::Session if resolved.transport() == Transport::AppSession => {
                // Before any secret is read or program is looked up.
                let record = resolved.record();
                crate::opencode::needs_rule(&record.driver_id, record.cli_version.as_deref())?;
                Ok(Self::Rpc(rpc_launch(resolved, &resolved.launchers()[0])?))
            }
            LaunchAction::Terminal(choice, size) if resolved.transport() == Transport::Terminal => {
                let (profile, trust) = match choice {
                    TerminalTrust::AnswerAll => (profile.clone(), TrustPolicy::unattended()),
                    TerminalTrust::LeaveTrust => match profile.leaving_trust_to_user() {
                        Some(copy) => (
                            copy,
                            TrustPolicy {
                                steer_dialogs: true,
                                ..TrustPolicy::default()
                            },
                        ),
                        None => (profile.clone(), TrustPolicy::default()),
                    },
                    TerminalTrust::LeaveAll => (profile.clone(), TrustPolicy::default()),
                };
                let base =
                    profile.launch(&Permissions::Unattended, &trust, cwd, ShellKind::native());
                Ok(Self::Direct {
                    profile,
                    trust,
                    base,
                    size,
                })
            }
            LaunchAction::Session | LaunchAction::Terminal(..) => {
                Err(MaterializeError::InvalidLaunch)
            }
            LaunchAction::FindProgram => Ok(Self::FindProgram),
            LaunchAction::Models => Ok(Self::Models),
            LaunchAction::SignIn(provider, size) => Ok(Self::SignIn(provider, size)),
            LaunchAction::Status | LaunchAction::Version => Ok(Self::Status {
                version_only: matches!(action, LaunchAction::Version),
            }),
        }
    }
}
