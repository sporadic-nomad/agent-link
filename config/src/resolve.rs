//! Pure launch resolution. Runtime checks and secret reads happen after this boundary.
mod arguments;
mod keys;
mod layers;
mod preview;

use agent_link::agent::{AgentProfile, RpcLaunch, RpcLaunchOptions};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use crate::{
    AccountDecision, AgentInstanceConfig, AgentSettings, DriverDescriptor, DriverProblem,
    DriverSetting, FieldTarget, Host, InstanceId, McpServerId, ModelChoice, RoleId, StoredValue,
    Transport, TransportSupport,
};
pub(crate) use layers::is_launchable_model;
pub use layers::{LaunchOverrides, LaunchPatch, LaunchTarget};
pub use preview::{ArgvChip, ChipRemoval, LaunchPreview};

/// The command of an app session. Claude's sessions use the persistent adapter, not the
/// profile's own RPC launch. **Driver support, previews and launches must all use this**, so
/// that a preview shows the command that runs.
pub(crate) fn rpc_launch(
    profile: &dyn AgentProfile,
    options: &RpcLaunchOptions,
) -> agent_link::Result<RpcLaunch> {
    if profile.id() == "claude" {
        agent_link::claude::launch_with_options(options, false)
    } else {
        RpcLaunch::for_profile(profile, options)
    }
}

/// Facts already known about one instance's configured program. An absent model entry
/// means unknown effort support. An empty entry means known to support none.
#[derive(Clone, Default)]
pub struct LaunchStatus {
    /// Known program availability. The caller supplies only current results.
    pub installed: Option<bool>,
    /// Parsed CLI version, never a command's raw output.
    pub cli_version: Option<String>,
    /// The file that `cli_version` came from, from the same check
    /// ([`CheckEvidence::checked_program`](crate::CheckEvidence::checked_program)). **An extra
    /// account needs it** for every action except finding its program and checking its
    /// version or status, and **an OpenCode app session needs it**, because the version
    /// decides its full-access setting. A launch whose lookup finds any other file fails
    /// with [`UncheckedProgram`](crate::MaterializeError::UncheckedProgram).
    pub checked_program: Option<crate::ProgramIdentity>,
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

use arguments::extra_args;
pub(crate) use arguments::{check_extra_args_edit, check_field_edit};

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
    /// Replaying the original changes selected an explicit instance other than the pinned one.
    #[error("the instance selected by the launch changes differs from the pinned instance")]
    PinnedInstanceMismatch,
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
    /// An unsupported effort, or contrary saved model information.
    #[error("this effort is unsupported for the selected model or transport")]
    UnsupportedEffort,
    /// A nonempty MCP subset was requested on a transport without support.
    #[error("MCP servers cannot be selected on this transport")]
    UnsupportedMcp,
    /// A node's MCP subset names a server that doesn't exist, such as a removed one.
    #[error("the MCP server {0} doesn't exist")]
    MissingMcpServer(McpServerId),
    /// A node's MCP subset names a server that's off, or off for this instance.
    #[error("the MCP server {0} is turned off for this agent")]
    DisabledMcpServer(McpServerId),
    /// These servers break the selected agent's own rules, together or alone. Turn one
    /// off for this instance, or change it. Other agents can still use them.
    #[error("these MCP servers can't be used with this agent: {}", server_list(.0))]
    McpConflict(Vec<McpServerId>),
    /// Malformed or conflicting extra arguments.
    #[error(transparent)]
    Arguments(#[from] ArgumentProblem),
    /// One registered field cannot be applied to this launch.
    #[error("this launch cannot apply the {0} field")]
    Field(String),
    /// The profile refused the active argument fields together. Only field keys are reported.
    #[error("this launch cannot combine the configured fields {}", .0.join(", "))]
    FieldCombination(Vec<String>),
    /// The profile refused the resolved settings for this transport.
    #[error("the profile refuses the selected launch options")]
    ProfileChoice,
}

fn server_list(servers: &[McpServerId]) -> String {
    let servers: Vec<_> = servers.iter().map(McpServerId::as_str).collect();
    servers.join(", ")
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
    /// The servers to attach. `None` attaches nothing.
    mcp: Option<crate::mcp::McpLaunch>,
}

/// An immutable launch specification. Secret entries are still references. The full
/// specification cannot be serialized, and its debug view includes only the selected ID.
/// Inspect the preview for display and the record for persistence.
pub struct ResolvedLaunch {
    pub(crate) version_line: Option<crate::version::VersionLine>,
    pub(crate) platform: crate::Platform,
    /// The file whose version decided `account_decision`, or an OpenCode app session's
    /// full-access setting. Other launches don't use it.
    pub(crate) checked_program: Option<crate::ProgramIdentity>,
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
    /// The servers that a session or terminal attaches, with secrets still as references.
    pub(crate) fn mcp(&self) -> Option<&crate::mcp::McpLaunch> {
        self.inputs.mcp.as_ref()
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
    /// It's only for the file in
    /// [`LaunchStatus::checked_program`], which materialization compares.
    pub fn account_decision(&self) -> Option<AccountDecision> {
        self.account_decision
    }
    /// The file whose version decided [`account_decision`](Self::account_decision), or an
    /// OpenCode app session's full-access setting, from
    /// [`LaunchStatus::checked_program`]. `None` without a readable version. A
    /// [`CheckRunner`](crate::CheckRunner) of its own must only start this file for an
    /// extra account's model lookup.
    pub fn checked_program(&self) -> Option<&crate::ProgramIdentity> {
        self.checked_program.as_ref()
    }
    /// Only for an extra account: exact folders of every other instance of the same
    /// driver (even disabled ones). None means compare with the built-in default at
    /// materialization, in the environment of that launch. Never display these paths.
    pub fn peer_folders(&self) -> &[Option<String>] {
        &self.peer_folders
    }
}

/// Resolve a role or explicit instance against loaded, structurally checked settings.
/// For a conversation follow-up, use [`resolve_pinned`].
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
    resolve_for(host, settings, target, None, transport, changes, status)
}

/// Resolve a follow-up against its bound instance with the original target and changes.
/// The role's current assignment is never consulted. A surviving explicit selection
/// must match the pin. Compare the returned binding to the original before resuming.
pub fn resolve_pinned(
    host: &Host,
    settings: &AgentSettings,
    original_target: LaunchTarget,
    pinned: &InstanceId,
    transport: Transport,
    changes: LaunchOverrides<'_>,
    status: &BTreeMap<InstanceId, LaunchStatus>,
) -> Result<ResolvedLaunch, ResolveError> {
    resolve_for(
        host,
        settings,
        original_target,
        Some(pinned),
        transport,
        changes,
        status,
    )
}

/// The binding that this instance's launches have now. It only fails if the instance is
/// missing, turned off, or its driver isn't registered. **Every setting that isn't part of
/// the binding is ignored,** even one that no launch could use. So before starting a launch
/// that was resolved earlier, use this to check that it's still for the same account.
pub fn instance_binding(
    host: &Host,
    settings: &AgentSettings,
    id: &InstanceId,
) -> Result<ConversationBinding, ResolveError> {
    let usable = usable(host, settings, id)?;
    let profile = usable.profile.as_ref();
    Ok(binding(usable.instance, id, usable.driver, profile))
}

struct Usable<'a> {
    instance: &'a AgentInstanceConfig,
    driver: &'a DriverDescriptor,
    profile: &'a Arc<dyn AgentProfile>,
}

fn usable<'a>(
    host: &'a Host,
    settings: &'a AgentSettings,
    id: &InstanceId,
) -> Result<Usable<'a>, ResolveError> {
    let instance = settings
        .instances
        .get(id)
        .ok_or_else(|| ResolveError::MissingInstance(id.clone()))?;
    let drivers = host.drivers();
    let driver = instance.driver(drivers).ok_or(ResolveError::Unavailable)?;
    let profile = drivers.profile(&driver.id).expect("registered driver");
    if !instance.enabled {
        return Err(ResolveError::Disabled);
    }
    Ok(Usable {
        instance,
        driver,
        profile,
    })
}

/// By default, only built-in instances inherit credentials.
fn inherits(instance: &AgentInstanceConfig, id: &InstanceId) -> bool {
    let is_account = id.as_str() != instance.driver_id;
    instance.inherit_credentials.unwrap_or(!is_account)
}

fn binding(
    instance: &AgentInstanceConfig,
    id: &InstanceId,
    driver: &DriverDescriptor,
    profile: &dyn AgentProfile,
) -> ConversationBinding {
    let inherit = inherits(instance, id);
    ConversationBinding {
        instance_id: id.clone(),
        driver_id: driver.id.clone(),
        account_key: keys::account(instance, driver, profile, inherit),
    }
}

fn resolve_for(
    host: &Host,
    settings: &AgentSettings,
    target: LaunchTarget,
    pinned: Option<&InstanceId>,
    transport: Transport,
    changes: LaunchOverrides<'_>,
    status: &BTreeMap<InstanceId, LaunchStatus>,
) -> Result<ResolvedLaunch, ResolveError> {
    let needs_app = matches!(target, LaunchTarget::Role(_))
        || !changes.saved.is_empty()
        || changes.once.is_some()
        || transport == Transport::AppSession;
    let (selected, layers) = layers::select(target, changes);
    let id = match (&selected, pinned) {
        (LaunchTarget::Instance(id), Some(pin)) if id != pin => {
            return Err(ResolveError::PinnedInstanceMismatch);
        }
        (LaunchTarget::Instance(id), _) => id,
        (LaunchTarget::Role(_), Some(pin)) => pin,
        (LaunchTarget::Role(role), None) => settings
            .instance_for(role, host)
            .ok_or_else(|| ResolveError::MissingRole(role.clone()))?,
    };
    let drivers = host.drivers();
    let Usable {
        instance,
        driver,
        profile,
    } = usable(host, settings, id)?;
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
    let choices = layers::choices(instance, &layers, status, driver, support)?;
    let backend = crate::mcp::backend(profile.as_ref(), transport).filter(|_| support.mcp);
    let requested = choices.servers.as_deref();
    let mcp = crate::mcp::select(settings, instance, backend, requested)?;
    let field_args = arguments::field_args(driver, profile.as_ref(), instance, transport)?;
    let args = extra_args(
        driver,
        profile.as_ref(),
        instance.extra_args.as_deref(),
        Some(transport),
    )?;
    arguments::check_combined(driver, profile.as_ref(), &field_args, &args)?;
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
        inherit_credentials: inherits(instance, id),
        extra_args: args,
        field_args,
        environment: BTreeMap::new(),
        mcp,
    };
    for var in &instance.environment {
        agent_link::final_env::check_name(&var.name)
            .map_err(|_| ResolveError::ShellVariable(var.name.clone()))?;
        inputs
            .environment
            .insert(var.name.clone(), var.value.clone());
    }
    apply_field_environment(&mut inputs, instance, driver);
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
        mcp_server_ids: inputs
            .mcp
            .iter()
            .flat_map(|mcp| &mcp.servers)
            .map(|(id, _)| id.clone())
            .collect(),
    };
    let preview = preview::preview(profile.as_ref(), &inputs, choices, &record)?;
    let binding = binding(instance, id, driver, profile.as_ref());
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
        version_line: driver.version_line,
        platform: drivers.platform(),
        // Without a readable version, nothing is admitted, so the file can't matter.
        checked_program: version.and(status.checked_program.clone()),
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

/// An off switch has the same launch and routing identity as an unset switch.
pub(crate) fn active_field<'a>(
    instance: &'a AgentInstanceConfig,
    key: &str,
) -> Option<&'a StoredValue> {
    instance
        .driver_fields
        .get(key)
        .filter(|v| !matches!(v, StoredValue::Plain { value } if value.as_bool() == Some(false)))
}

/// Add the environment fields registered for this transport. Secret entries stay references.
fn apply_field_environment(
    inputs: &mut ResolvedInputs,
    instance: &AgentInstanceConfig,
    driver: &DriverDescriptor,
) {
    for field in &driver.fields {
        let FieldTarget::Environment { name } = &field.target else {
            continue;
        };
        if !field.transports.contains(&inputs.transport) {
            continue;
        }
        if let Some(value) = active_field(instance, &field.key) {
            let value = match value {
                StoredValue::Plain { value } if value.as_bool() == Some(true) => {
                    StoredValue::plain("1")
                }
                value => value.clone(),
            };
            inputs.environment.insert(name.clone(), value);
        }
    }
}
