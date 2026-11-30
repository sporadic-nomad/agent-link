//! Pure launch resolution. Runtime checks and secret reads happen after this boundary.
mod keys;
mod layers;
mod preview;

use agent_link::agent::{AgentProfile, ModelChoice};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use crate::{
    AccountDecision, AgentInstanceConfig, AgentSettings, DriverDescriptor, DriverProblem,
    DriverSetting, FieldTarget, Host, InstanceId, McpServerId, RoleId, StoredValue, Transport,
    TransportSupport,
};
pub use layers::{LaunchOverrides, LaunchPatch, LaunchTarget};
pub use preview::{ArgvChip, ChipRemoval, LaunchPreview};

/// Facts already known about one instance's configured program. An absent model entry
/// means unknown effort support. An empty entry means known to support none.
#[derive(Clone, Default)]
pub struct LaunchStatus {
    /// Known program availability. The caller supplies only current results.
    pub installed: Option<bool>,
    /// Parsed CLI version, never a command's raw output.
    pub cli_version: Option<String>,
    /// Saved model-to-effort data specific to this instance.
    pub model_efforts: BTreeMap<String, Vec<String>>,
}

/// The complete, value-free record a host may persist before a launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LaunchRecord {
    /// Permanent selected instance.
    pub instance_id: InstanceId,
    /// Its registered driver.
    pub driver_id: String,
    /// Last known CLI version.
    pub cli_version: Option<String>,
    /// Selected model, or the agent's default.
    pub model: Option<String>,
    /// Selected effort, or the agent's default.
    pub effort: Option<String>,
    /// Names configured by the operator or their driver fields, including a chosen config folder.
    pub env_keys: Vec<String>,
    /// Effective MCP server IDs.
    pub mcp_server_ids: Vec<McpServerId>,
}

/// Only a matching binding may receive an existing conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConversationBinding {
    /// Instance the conversation started with.
    pub instance_id: InstanceId,
    /// Driver that owns the session.
    pub driver_id: String,
    /// Digest of the folder, credential inheritance and configured routing settings.
    pub account_key: String,
}

/// Why the user argument line can't be applied. Diagnostics contain no argument values.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ArgumentProblem {
    /// The line could not be separated into complete words.
    #[error("unfinished quote in extra arguments")]
    Quoting,
    /// The requested transport, or every available transport on a save, refuses extra words.
    #[error("this transport does not support extra arguments")]
    Unsupported,
    /// App-owned option, from its registered descriptor.
    #[error("extra arguments cannot use the managed option {0}")]
    Reserved(String),
    /// A named profile conflict. Free-form errors from host profiles are never forwarded.
    #[error("extra arguments conflict with the profile: {0}")]
    Conflict(String),
}

pub(crate) fn extra_args(
    driver: &DriverDescriptor,
    profile: &dyn AgentProfile,
    text: Option<&str>,
    requested: Option<Transport>,
) -> Result<Vec<String>, ArgumentProblem> {
    let words =
        shell_words::split(text.unwrap_or_default()).map_err(|_| ArgumentProblem::Quoting)?;
    if words.is_empty() {
        return Ok(words);
    }
    for field in &driver.fields {
        if let FieldTarget::Argument { option } = &field.target {
            if words
                .iter()
                .any(|word| word.split('=').next() == Some(option))
            {
                return Err(ArgumentProblem::Reserved(option.clone()));
            }
        }
    }
    profile.check_user_args(&words).map_err(|error| {
        let detail = match error {
            agent_link::Error::ManagedArgument(name) => {
                return ArgumentProblem::Reserved(name.into());
            }
            agent_link::Error::InvalidInput(message) if driver.builtin => message,
            _ => "the registered agent refuses these arguments".into(),
        };
        ArgumentProblem::Conflict(detail)
    })?;
    let mut available = driver
        .transports
        .iter()
        .filter(|(transport, support)| {
            support.extra_args && requested.is_none_or(|t| t == **transport)
        })
        .peekable();
    if available.peek().is_none() {
        return Err(ArgumentProblem::Unsupported);
    }
    // RPC and terminals with trailing operands must still be able to append options.
    // On a save there is no chosen transport, so at least one must accept the line.
    if words.iter().any(|word| word == "--")
        && !available.any(|(transport, _)| {
            if *transport != Transport::Terminal {
                return false;
            }
            let plan = profile.launch(
                &Default::default(),
                &Default::default(),
                std::path::Path::new("."),
                agent_link::agent::ShellKind::native(),
            );
            profile.options_end(&plan.args) >= plan.args.len()
        })
    {
        return Err(ArgumentProblem::Reserved("--".into()));
    }
    Ok(words)
}

/// Local admission failures. Only the requested instance is examined.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ResolveError {
    /// No such role in this host.
    #[error("unknown role {0}")]
    MissingRole(RoleId),
    /// No such saved instance.
    #[error("missing instance {0}")]
    MissingInstance(InstanceId),
    /// Saved instance's driver isn't registered.
    #[error("the instance's driver is unavailable")]
    Unavailable,
    /// The selected instance is turned off.
    #[error("the selected instance is disabled")]
    Disabled,
    /// A current status check found no program.
    #[error("the instance's program is missing")]
    MissingProgram,
    /// Every saved setting that violates a driver rule.
    #[error("{}",problem_list(.0))]
    DriverSettings(Vec<(DriverSetting, DriverProblem)>),
    /// The host can't apply a shell-maintained name.
    #[error("a shell can't keep the {0} variable")]
    ShellVariable(String),
    /// The requested launch needs app-session support.
    #[error(transparent)]
    AppSession(#[from] DriverProblem),
    /// The driver has no such transport.
    #[error("this driver does not support the requested transport")]
    UnsupportedTransport,
    /// The model can't be selected on this transport.
    #[error("this model choice is unsupported")]
    UnsupportedModel,
    /// No model, an unsupported effort, or contrary saved model information.
    #[error("this effort is unsupported for the selected model or transport")]
    UnsupportedEffort,
    /// A nonempty MCP subset was requested on a transport without support.
    #[error("MCP servers cannot be selected on this transport")]
    UnsupportedMcp,
    /// Malformed or conflicting extra arguments.
    #[error(transparent)]
    Arguments(#[from] ArgumentProblem),
    /// One registered field cannot be applied to this launch.
    #[error("this launch cannot apply the {0} field")]
    Field(String),
    /// The profile refused the resolved settings for this transport.
    #[error("the profile refuses the selected launch options")]
    ProfileChoice,
}

fn problem_list(problems: &[(DriverSetting, DriverProblem)]) -> String {
    problems
        .iter()
        .map(|(setting, why)| format!("{setting}: {why}"))
        .collect::<Vec<_>>()
        .join(", ")
}

struct ResolvedInputs {
    transport: Transport,
    launchers: Vec<String>,
    config_dir: Option<String>,
    inherit_credentials: bool,
    extra_args: Vec<String>,
    field_args: Vec<String>,
    environment: BTreeMap<String, StoredValue>,
}

/// An immutable launch specification. Secret entries are still references. The full
/// specification cannot be serialized, and its debug view includes only the selected ID.
/// Inspect the preview for display and the record for persistence.
pub struct ResolvedLaunch {
    profile: Arc<dyn AgentProfile>,
    inputs: ResolvedInputs,
    record: LaunchRecord,
    preview: LaunchPreview,
    binding: ConversationBinding,
    launch_key: String,
    account_decision: Option<AccountDecision>,
    peer_folders: Vec<Option<String>>,
}
impl fmt::Debug for ResolvedLaunch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedLaunch")
            .field("instance_id", &self.record.instance_id)
            .finish_non_exhaustive()
    }
}
impl ResolvedLaunch {
    /// The selected profile, also used to build the actual process.
    pub fn profile(&self) -> &Arc<dyn AgentProfile> {
        &self.profile
    }
    /// Transport these choices were checked for.
    pub fn transport(&self) -> Transport {
        self.inputs.transport
    }
    /// Candidate program names, or the operator's single exact override.
    pub fn launchers(&self) -> &[String] {
        &self.inputs.launchers
    }
    /// Exact saved folder text. Never normalize it for use in a launch.
    pub fn config_dir(&self) -> Option<&str> {
        self.inputs.config_dir.as_deref()
    }
    /// Effective credential inheritance after applying the account default.
    pub fn inherit_credentials(&self) -> bool {
        self.inputs.inherit_credentials
    }
    /// User words, for process construction only. Never log or display them.
    pub fn extra_args(&self) -> &[String] {
        &self.inputs.extra_args
    }
    /// Arguments from registered, non-secret driver fields. Place these before the user words.
    pub fn field_args(&self) -> &[String] {
        &self.inputs.field_args
    }
    /// Configured variables and driver field variables, before expanding secret references.
    /// The config folder is supplied separately and must use the profile's config variable.
    pub fn environment(&self) -> &BTreeMap<String, StoredValue> {
        &self.inputs.environment
    }
    /// Safe subset for a saved launch attempt.
    pub fn record(&self) -> &LaunchRecord {
        &self.record
    }
    /// Command and chips for display only.
    pub fn preview(&self) -> &LaunchPreview {
        &self.preview
    }
    /// Stable identity for continuing a conversation.
    pub fn binding(&self) -> &ConversationBinding {
        &self.binding
    }
    /// Fingerprint of effective launch settings, excluding appearance, peers and status.
    pub fn launch_key(&self) -> &str {
        &self.launch_key
    }
    /// None for main accounts. Untested is a warning; consult
    /// [`AccountDecision::allows`] before every action, including after a version refresh.
    pub fn account_decision(&self) -> Option<AccountDecision> {
        self.account_decision
    }
    /// Only for an extra account: exact folders of every other instance of the same
    /// driver (even disabled ones). None means compare with the built-in default at
    /// materialization, in the environment of that launch. Never display these paths.
    pub fn peer_folders(&self) -> &[Option<String>] {
        &self.peer_folders
    }
}

/// Resolve a role or pinned instance against loaded, structurally checked settings.
/// Supply saved changes in application order and current facts keyed by instance.
/// Missing facts start no lookup. This function reads no files, environment or secrets,
/// and starts no processes. Registered profiles must keep their launch mappings pure.
///
/// Blocked extra accounts still yield a specification so a version check can recover.
/// The caller must enforce its account decision for the action it intends to perform.
pub fn resolve(
    host: &Host,
    settings: &AgentSettings,
    target: LaunchTarget,
    transport: Transport,
    changes: LaunchOverrides<'_>,
    status: &BTreeMap<InstanceId, LaunchStatus>,
) -> Result<ResolvedLaunch, ResolveError> {
    let needs_app = matches!(target, LaunchTarget::Role(_))
        || !changes.saved.is_empty()
        || changes.once.is_some()
        || transport == Transport::AppSession;
    let (selected, layers) = layers::select(target, changes);
    let id = match &selected {
        LaunchTarget::Instance(id) => id,
        LaunchTarget::Role(role) => settings
            .instance_for(role, host)
            .ok_or_else(|| ResolveError::MissingRole(role.clone()))?,
    };
    let drivers = host.drivers();
    let instance = settings
        .instances
        .get(id)
        .ok_or_else(|| ResolveError::MissingInstance(id.clone()))?;
    let driver = instance.driver(drivers).ok_or(ResolveError::Unavailable)?;
    let profile = drivers.profile(&driver.id).expect("registered driver");
    if !instance.enabled {
        return Err(ResolveError::Disabled);
    }
    let problems = instance.driver_problems(id, drivers);
    if !problems.is_empty() {
        return Err(ResolveError::DriverSettings(problems));
    }
    if needs_app {
        instance.check_app_sessions(drivers)?;
    }
    let support = driver
        .transport(transport)
        .ok_or(ResolveError::UnsupportedTransport)?;
    let unknown = LaunchStatus::default();
    let status = status.get(id).unwrap_or(&unknown);
    if status.installed == Some(false) {
        return Err(ResolveError::MissingProgram);
    }
    let choices = layers::choices(instance, &layers, status, support)?;
    let args = extra_args(
        driver,
        profile.as_ref(),
        instance.extra_args.as_deref(),
        Some(transport),
    )?;
    let version = status
        .cli_version
        .as_deref()
        .filter(|v| crate::accounts::is_version(v));
    let account_decision = instance.account_decision(id, drivers, version);
    let mut inputs = ResolvedInputs {
        transport,
        launchers: instance
            .program
            .as_ref()
            .map(|s| vec![s.clone()])
            .unwrap_or_else(|| driver.launchers.clone()),
        config_dir: instance.config_dir.clone(),
        inherit_credentials: instance
            .inherit_credentials
            .unwrap_or(account_decision.is_none()),
        extra_args: args,
        field_args: vec![],
        environment: BTreeMap::new(),
    };
    for var in &instance.environment {
        agent_link::final_env::check_name(&var.name)
            .map_err(|_| ResolveError::ShellVariable(var.name.clone()))?;
        inputs
            .environment
            .insert(var.name.clone(), var.value.clone());
    }
    apply_fields(&mut inputs, instance, driver, profile.as_ref())?;
    let mut env_keys: BTreeSet<_> = inputs.environment.keys().cloned().collect();
    if instance.config_dir.is_some() {
        env_keys.extend(driver.config_dir_env.clone());
    }
    let record = LaunchRecord {
        instance_id: id.clone(),
        driver_id: driver.id.clone(),
        cli_version: version.map(String::from),
        model: choices.model.as_ref().map(|c| c.model.clone()),
        effort: choices.model.as_ref().and_then(|c| c.effort.clone()),
        env_keys: env_keys.into_iter().collect(),
        mcp_server_ids: vec![],
    };
    let preview = preview::preview(profile.as_ref(), &inputs, choices, &record)?;
    let binding = ConversationBinding {
        instance_id: id.clone(),
        driver_id: driver.id.clone(),
        account_key: keys::account(
            instance,
            driver,
            profile.as_ref(),
            inputs.inherit_credentials,
        ),
    };
    let launch_key = keys::launch(&binding, &record, &inputs);
    let peer_folders = if account_decision.is_some() {
        settings
            .instances
            .iter()
            .filter(|(other, i)| *other != id && i.driver_id == driver.id)
            .map(|(_, i)| i.config_dir.clone())
            .collect()
    } else {
        Vec::new()
    };
    Ok(ResolvedLaunch {
        profile: profile.clone(),
        inputs,
        record,
        preview,
        binding,
        launch_key,
        account_decision,
        peer_folders,
    })
}

/// Unknown saved fields are preserved by storage and never applied. Validate the actual
/// option/value pair: registration only tried a sample with this profile.
fn apply_fields(
    inputs: &mut ResolvedInputs,
    instance: &AgentInstanceConfig,
    driver: &DriverDescriptor,
    profile: &dyn AgentProfile,
) -> Result<(), ResolveError> {
    for field in &driver.fields {
        let Some(value) = instance.driver_fields.get(&field.key) else {
            continue;
        };
        if matches!(value,StoredValue::Plain{value} if value.as_bool()==Some(false)) {
            continue;
        }
        let refused = || ResolveError::Field(field.key.clone());
        if !field.transports.contains(&inputs.transport) {
            return Err(refused());
        }
        match &field.target {
            FieldTarget::Environment { name } => {
                let value = match value {
                    StoredValue::Plain { value } if value.as_bool() == Some(true) => {
                        StoredValue::plain("1")
                    }
                    value => value.clone(),
                };
                inputs.environment.insert(name.clone(), value);
            }
            FieldTarget::Argument { option } => {
                let StoredValue::Plain { value } = value else {
                    return Err(refused());
                };
                let start = inputs.field_args.len();
                inputs.field_args.push(option.clone());
                if let Some(text) = value.as_str() {
                    inputs.field_args.push(text.into());
                }
                profile
                    .check_user_args(&inputs.field_args[start..])
                    .map_err(|_| refused())?;
            }
        }
    }
    Ok(())
}
