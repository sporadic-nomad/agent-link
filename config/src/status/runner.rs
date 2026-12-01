//! Materialize each action at the worker boundary. Only fixed diagnostics and path
//! digests leave this module. T-018 owns version parsing and folder checks.
use super::*;
use agent_link::probe::RuntimeReadiness;
use agent_link::program::ProgramError;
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
    /// The process environment may contain non-Unicode data. Hash length-prefixed native
    /// bytes, including the base policy, before the materializer reads configured secrets.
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
        add(OsStr::new("probe-program-v1"));
        let profile = launch.profile();
        let driver_inputs = crate::reconcile::digest((
            launch.launch_key(),
            profile.api_key_env(),
            profile.routing_env(),
            profile.login_storage_env(),
            profile.config_dir_env(),
            profile.no_update_env(),
            profile.excluded_model_env(launch.inherit_credentials(), None),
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
        add(found.program.as_os_str());
        add(&found.path);
        add(self.context.cwd.as_os_str());
        add(OsStr::new(self.context.shell.as_deref().unwrap_or("")));
        let env = &self.context.env;
        // Keep category and pair boundaries distinct, including empty values.
        if env.inherit {
            add(OsStr::new("inherit"));
            for (name, value) in std::env::vars_os().collect::<BTreeMap<_, _>>() {
                add(OsStr::new("base"));
                add(&name);
                add(&value);
            }
        }
        for (name, value) in &env.set {
            add(OsStr::new("set"));
            add(name);
            add(value);
        }
        for name in &env.remove {
            add(OsStr::new("remove"));
            add(name);
        }
        for path in &env.path_prepend {
            add(OsStr::new("prefix"));
            add(path.as_os_str());
        }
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
            blocked: result.blocked,
            signed_in: report.result.signed_in,
            method: report.sign_in_method,
        })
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
                    ModelProbeError::ProgramMissing
                }
                MaterializeError::Program(_) => ModelProbeError::ProgramLookupFailed,
                MaterializeError::Models(e) => e,
                MaterializeError::Environment => ModelProbeError::InvalidEnvironment,
                _ => ModelProbeError::StartFailed,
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
        ready
            .run()
            .map_err(|e| match e {
                MaterializeError::Models(e) => e,
                _ => ModelProbeError::StartFailed,
            })
            .map_err(Into::into)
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
