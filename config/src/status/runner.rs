//! Materialize each action at the worker boundary. Only fixed diagnostics and path
//! digests leave this module. T-018 owns version parsing and folder checks.
use super::*;
use agent_link::env::same_key;
use agent_link::probe::{ProbeOptions, ProbeTarget, RuntimeReadiness, probe_profile_guarded};
use agent_link::program::{ProgramError, ProgramOptions, find_program};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;

/// A lookup either produced a cacheable failure or discovered obsolete inputs.
#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
pub enum LookupFailure {
    /// Save this failure until another trigger.
    #[error(transparent)]
    Probe(#[from] ModelProbeError),
    /// Recheck the version and actual program before scheduling another lookup.
    #[error("the lookup inputs changed")]
    Changed,
}

/// Replaceable synchronous action boundary. The coordinator performs cache I/O and
/// admission. Implementations must respect the supplied deadline and never log output.
pub trait CheckRunner: Send + Sync {
    /// Check the version and, when permitted, the sign-in state.
    fn status(
        &self,
        launch: &ResolvedLaunch,
        version_only: bool,
        current: &dyn Fn() -> bool,
    ) -> Result<CheckEvidence, CheckFailure>;
    /// After status fails with [`MissingFolder`](CheckFailure::MissingFolder), say what's wrong
    /// with the folder. This is only shown. `None` means that it isn't known.
    fn folder_problem(&self, _launch: &ResolvedLaunch) -> Option<FolderProblem> {
        None
    }
    /// A new account's `--version` check of the driver's default program, for
    /// [`StatusCoordinator::new_account_version`]. That's the first of the registered
    /// [`DriverDescriptor::launchers`] found, which fall back to the driver's ID as launches
    /// do. Returns only the version number, or `None` if it can't be read. Default: `None`.
    fn new_account_version(&self, _driver_id: &str) -> Option<String> {
        None
    }
    /// Look up models for the same executable observed by status.
    fn models(
        &self,
        launch: &ResolvedLaunch,
        program_key: &str,
        budget: Duration,
        current: &dyn Fn() -> bool,
    ) -> Result<ModelList, LookupFailure>;
}

pub(super) struct ProductionRunner {
    pub store: SettingsStore,
    pub context: LaunchContext,
}

impl ProductionRunner {
    /// Identify the selected executable across shell sessions. Launch settings already
    /// encode configured environment and secret references without expanding them. The
    /// engine's own credentials, routing and config, such as OpenCode's
    /// `OPENCODE_CONFIG_CONTENT`, choose providers, and so the models, so their inherited
    /// values are in it too. Only this digest is saved.
    fn program_key(
        &self,
        launch: &ResolvedLaunch,
        found: &agent_link::program::ResolvedProgram,
    ) -> String {
        let mut hash = Sha256::new();
        let mut add = |value: &OsStr| {
            let bytes = value.as_encoded_bytes();
            hash.update((bytes.len() as u64).to_be_bytes());
            hash.update(bytes);
        };
        // v3 added inherited provider values, and v4 inherited `model_list_env` values.
        // Older rows never had them.
        add(OsStr::new("probe-program-v4"));
        let profile = launch.profile();
        let driver_inputs = crate::reconcile::digest((
            launch.launch_key(),
            profile.api_key_env(),
            profile.routing_env(),
            profile.login_storage_env(),
            profile.config_dir_env(),
            profile.no_update_env(),
            profile.excluded_model_env(launch.inherit_credentials(), None),
            profile.model_list_env(),
        ));
        add(OsStr::new(&driver_inputs));
        let backend = &self.store.host().config().secret_backend;
        match backend {
            SecretBackendConfig::OsKeychain { service } => {
                add(OsStr::new("keychain"));
                add(OsStr::new(service));
            }
            SecretBackendConfig::PlaintextFile { folder } => {
                add(OsStr::new("file"));
                add(folder.as_os_str());
            }
        }
        let program = found
            .program
            .canonicalize()
            .unwrap_or_else(|_| found.program.clone());
        add(program.as_os_str());
        // These base directories select an account even for a main instance with
        // no explicit folder. Session IDs and the discovery PATH do not.
        for name in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME", "XDG_DATA_HOME"]
            .into_iter()
            .chain(profile.config_dir_env())
        {
            if let Some(value) = self.context.env.child_var(OsStr::new(name)) {
                add(OsStr::new(name));
                add(&value);
            }
        }
        // The same names that `launch_env` lets a child inherit. A configured value always
        // replaces the inherited one, and the launch key already has it.
        let credentials = profile
            .api_key_env()
            .iter()
            .chain(profile.routing_env())
            .filter(|_| launch.inherit_credentials());
        let logins = profile
            .login_storage_env()
            .iter()
            .filter(|_| launch.account_decision().is_none());
        let model_list = profile.model_list_env().iter();
        for &name in credentials.chain(logins).chain(model_list) {
            let name = OsStr::new(name);
            let mut configured = launch.environment().keys();
            if configured.any(|key| same_key(key.as_ref(), name)) {
                continue;
            }
            if let Some(value) = self.context.env.child_var(name) {
                add(name);
                add(&value);
            }
        }
        // `StatusCoordinator::new` has already chosen the shell on Unix, so this is the
        // one that the probes run. Windows has no login shell.
        add(OsStr::new(self.context.shell.as_deref().unwrap_or("")));
        format!("{:x}", hash.finalize())
    }
}
impl CheckRunner for ProductionRunner {
    fn status(
        &self,
        launch: &ResolvedLaunch,
        version_only: bool,
        current: &dyn Fn() -> bool,
    ) -> Result<CheckEvidence, CheckFailure> {
        let action = if version_only {
            LaunchAction::Version
        } else {
            LaunchAction::Status
        };
        let ready = match self.store.materialize(launch, action, &self.context) {
            Ok(MaterializedLaunch::Status(ready)) => ready,
            Err(MaterializeError::Program(error)) => {
                let program = match error {
                    ProgramError::NotFound => ProgramState::Missing,
                    _ => ProgramState::LookupFailed,
                };
                return Ok(CheckEvidence {
                    program,
                    lookup_error: Some(match error {
                        ProgramError::InvalidInput(_) => {
                            ProgramError::InvalidInput("invalid program lookup input".into())
                        }
                        other => other,
                    }),
                    ..Default::default()
                });
            }
            Err(error) => return Err(failure(error)),
            _ => return Err(CheckFailure::Settings),
        };
        let key = self.program_key(launch, ready.program());
        if !current() {
            return Err(CheckFailure::Unavailable);
        }
        let executable = Some(ready.program().program.clone());
        let result = ready.run_while(current).map_err(failure)?;
        let report = result.report;
        let program = if report.observations.iter().any(|o| o.start_failed) {
            ProgramState::CannotStart
        } else {
            match report.readiness {
                RuntimeReadiness::Available => ProgramState::Available,
                RuntimeReadiness::Missing => ProgramState::Missing,
                _ => ProgramState::Unknown,
            }
        };
        Ok(CheckEvidence {
            program,
            program_key: Some(key),
            executable,
            lookup_error: None,
            cli_version: result.cli_version,
            checked_program: result.checked_program,
            blocked: result.blocked,
            signed_in: report.result.signed_in,
            method: report.sign_in_method,
        })
    }
    fn folder_problem(&self, launch: &ResolvedLaunch) -> Option<FolderProblem> {
        crate::materialize::folder_problem(launch, &self.context)
    }
    /// Always a new lookup and check of the driver's default program, never another
    /// instance's. Like a new account, it doesn't inherit the engine's keys, routing or
    /// login-storage variables, and never updates the agent. Blocks for up to roughly
    /// twice the context's timeout.
    fn new_account_version(&self, driver_id: &str) -> Option<String> {
        let drivers = self.store.host().drivers();
        let (driver, profile) = (drivers.get(driver_id)?, drivers.profile(driver_id)?);
        let mut env = self.context.env.clone();
        let not_inherited = profile
            .api_key_env()
            .iter()
            .chain(profile.routing_env())
            .chain(profile.login_storage_env())
            .copied()
            .chain(profile.excluded_model_env(false, None));
        for name in not_inherited {
            if !env.remove.iter().any(|it| same_key(it, name.as_ref())) {
                env.remove(name);
            }
        }
        for &(name, value) in profile.no_update_env() {
            if !env.sets(name.as_ref()) {
                env.set(name, value);
            }
        }
        let mut lookup = ProgramOptions::default();
        lookup.timeout = self.context.timeout;
        lookup.shell.clone_from(&self.context.shell);
        lookup.cwd = Some(self.context.cwd.clone());
        // The registered list, which falls back to the driver's ID as launches do.
        let launchers: Vec<_> = driver.launchers.iter().map(String::as_str).collect();
        let found = find_program(&launchers, &env, &lookup);

        let mut options = ProbeOptions::default();
        options.timeout = self.context.timeout;
        options.shell.clone_from(&self.context.shell);
        options.cwd = Some(self.context.cwd.clone());
        options.version_only = true;
        let target = ProbeTarget::new(found, env);
        let report = probe_profile_guarded(profile.as_ref(), &target, &options, |_| false);
        driver.cli_version(&report).map(String::from)
    }
    fn models(
        &self,
        launch: &ResolvedLaunch,
        key: &str,
        budget: Duration,
        current: &dyn Fn() -> bool,
    ) -> Result<ModelList, LookupFailure> {
        let start = Instant::now();
        let ready = self
            .store
            .materialize_until(
                launch,
                LaunchAction::Models,
                &self.context,
                Some(start + budget),
            )
            .map_err(|e| match e {
                MaterializeError::Program(ProgramError::NotFound) => {
                    ModelProbeError::ProgramMissing.into()
                }
                MaterializeError::Program(_) => ModelProbeError::ProgramLookupFailed.into(),
                MaterializeError::Models(e) => e.into(),
                MaterializeError::Environment => ModelProbeError::InvalidEnvironment.into(),
                // Another file than the one whose version admitted this account.
                MaterializeError::UncheckedProgram => LookupFailure::Changed,
                _ => ModelProbeError::StartFailed.into(),
            })?;
        let MaterializedLaunch::Models(mut ready) = ready else {
            return Err(ModelProbeError::InvalidCommand.into());
        };
        if !current() || self.program_key(launch, ready.program()) != key {
            return Err(LookupFailure::Changed);
        }
        ready.set_timeout(
            budget
                .checked_sub(start.elapsed())
                .filter(|t| !t.is_zero())
                .ok_or(ModelProbeError::TimedOut)?,
        );
        ready.run().map_err(|e| match e {
            MaterializeError::Models(e) => e.into(),
            MaterializeError::UncheckedProgram => LookupFailure::Changed,
            _ => ModelProbeError::StartFailed.into(),
        })
    }
}
fn failure(e: MaterializeError) -> CheckFailure {
    match e {
        MaterializeError::MissingFolder => CheckFailure::MissingFolder,
        MaterializeError::Account(reason) => CheckFailure::Account(reason),
        MaterializeError::Secret(reason) => CheckFailure::Secret(reason),
        _ => CheckFailure::Settings,
    }
}
