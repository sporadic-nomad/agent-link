//! The JSON that a settings UI reads. **Every type here is separate from the saved and
//! internal types**, so a change to those can't change the contract by accident.
//!
//! - Fields are always present, and `null` means that there's no value, unless a type says
//!   otherwise.
//! - The enums aren't `#[non_exhaustive]`, because `tests/contract/coverage.rs` must match
//!   every variant. **A new variant, field or name changes the contract**, so update
//!   the examples and every UI that uses them in the same change.
//! - Tagged variants without fields are written as `Name {}`, because Serde ignores a unit
//!   variant's unknown fields.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::id::{InstanceId, McpServerId, RoleId};
use crate::instance::{ModelChoice, SecretBackendKind};

/// `Debug` for types that can hold private text. It shows only the type's name.
macro_rules! private_debug {
    ($($name:ident),+ $(,)?) => {
        $(impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct(stringify!($name)).finish_non_exhaustive()
            }
        })+
    };
}

private_debug!(
    ReadySnapshot,
    InstanceSnapshot,
    ValueSnapshot,
    NamedValueSnapshot,
    PreviewSnapshot,
    ChipSnapshot,
    ModelsSnapshot,
    ModelSnapshot,
    McpServerSnapshot,
    McpTransportSnapshot,
);

/// Puts snapshots in order. **The settings revision can't do that**, because checks and
/// model results don't change it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotVersion {
    /// Random for each [`SnapshotPublisher`](crate::SnapshotPublisher). Versions with
    /// different epochs can't be compared.
    pub epoch: String,
    /// Increases each time the snapshot changes. Different snapshots never have the same one.
    pub seq: u64,
}

/// All that a settings UI shows. In JSON, only locked settings have a `lock` that isn't
/// `null`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AgentSettingsSnapshot {
    /// Settings that can be used and changed.
    Ready(Box<ReadySnapshot>),
    /// Settings that can't be used. None of them are here.
    Locked(LockedSnapshot),
}

impl AgentSettingsSnapshot {
    /// Its place in the order.
    pub fn version(&self) -> &SnapshotVersion {
        match self {
            Self::Ready(ready) => &ready.version,
            Self::Locked(locked) => &locked.version,
        }
    }

    pub(super) fn version_mut(&mut self) -> &mut SnapshotVersion {
        match self {
            Self::Ready(ready) => &mut ready.version,
            Self::Locked(locked) => &mut locked.version,
        }
    }
}

/// Settings that can be used. `Debug` hides them.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadySnapshot {
    /// Its place in the order.
    pub version: SnapshotVersion,
    /// The settings revision, which is only for `expected_revision` in a change.
    pub revision: u64,
    /// Always `null`.
    pub lock: (),
    /// The host's roles, in its order.
    pub roles: Vec<RoleSnapshot>,
    /// Every registered driver, in order.
    pub drivers: Vec<DriverSnapshot>,
    /// Every instance, including ones whose driver isn't registered, in ID order.
    pub instances: Vec<InstanceSnapshot>,
    /// The MCP servers.
    pub mcp_servers: McpServersSnapshot,
    /// The secret store that the host chose.
    pub secret_backend: SecretBackendSnapshot,
    /// Whether any instance's status check or model lookup is queued or running.
    pub checking: bool,
}

/// Locked settings. It never has the document's schema version or anything from it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockedSnapshot {
    /// Its place in the order.
    pub version: SnapshotVersion,
    /// The settings revision.
    pub revision: u64,
    /// Why the settings are locked.
    pub lock: SnapshotLock,
}

/// Why settings are locked. They're never replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotLock {
    /// They aren't JSON.
    InvalidJson,
    /// They aren't valid.
    Invalid,
    /// A newer release saved them.
    NewerSchema,
}

// Roles

/// One of the host's roles.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleSnapshot {
    /// Its ID.
    pub id: RoleId,
    /// Its name for people.
    pub label: String,
    /// A short explanation, which can be empty.
    pub description: String,
    /// What it uses until it's assigned.
    pub default: RoleDefaultSnapshot,
    /// Its own choice. `null` means that it uses its default.
    pub assigned_instance_id: Option<InstanceId>,
    /// What its default currently leads to, even if it has its own choice.
    pub default_instance_id: InstanceId,
    /// What it uses now.
    pub instance_id: InstanceId,
    /// Whether that instance's driver can run app sessions. It can still have a problem.
    pub can_run_app_sessions: bool,
    /// Why it can't use that instance. **Another instance is never used instead.**
    pub problem: Option<RoleProblem>,
}

/// What a role uses until it's assigned.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum RoleDefaultSnapshot {
    /// The same instance as another role.
    FollowRole {
        /// The other role.
        role_id: RoleId,
    },
    /// A built-in instance.
    Instance {
        /// The instance.
        instance_id: InstanceId,
    },
}

/// Why a role can't use its instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoleProblem {
    /// It doesn't exist.
    MissingInstance,
    /// This version doesn't know its driver.
    Unavailable,
    /// It's turned off.
    Disabled,
    /// Its driver can't run app sessions.
    NoAppSessions,
}

// Drivers

/// What one agent supports, and its form.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DriverSnapshot {
    /// Its ID, which is also its built-in instance's.
    pub id: String,
    /// Its name for people.
    pub display_name: String,
    /// Its home page.
    pub homepage: Option<String>,
    /// The programs to look for, in order, unless the operator chooses one.
    pub launchers: Vec<String>,
    /// The variable that moves its config folder. Without one, the folder can't be chosen.
    pub config_dir_env: Option<String>,
    /// What each available transport supports. A missing one isn't available.
    pub transports: BTreeMap<TransportKind, TransportSnapshot>,
    /// How to sign in.
    pub sign_in: SignInKind,
    /// Whether another account can be created. **Offer it unless this is
    /// [`Blocked`](AccountSnapshot::Blocked).** The version is checked again first. It's
    /// only blocked when no version could allow accounts, and otherwise
    /// [`Unknown`](AccountSnapshot::Unknown), because no check in a snapshot runs with a new
    /// account's variables.
    pub new_accounts: AccountSnapshot,
    /// Whether the agent hasn't been tested, so the UI should say so.
    pub untested: bool,
    /// Its own settings, in the order to show them.
    pub fields: Vec<FieldSnapshot>,
}

/// How the host runs an agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportKind {
    /// Over stdio.
    AppSession,
    /// In a terminal.
    Terminal,
}

/// What one transport can apply. **Offer nothing else there**, even if the agent lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransportSnapshot {
    /// Whether the model can be chosen.
    pub model: bool,
    /// The efforts that can be chosen with a model. The model may support fewer.
    pub efforts: Vec<String>,
    /// Whether extra arguments can be added.
    pub extra_args: bool,
    /// Whether MCP servers can be attached.
    pub mcp: bool,
}

/// How an operator signs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignInKind {
    /// There's no known command.
    None,
    /// A complete command.
    Command,
    /// A command that needs the name of a provider.
    NeedsProvider,
}

/// One setting that only some drivers have.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldSnapshot {
    /// Its ID in the driver's fields.
    pub key: String,
    /// Its name for people.
    pub label: String,
    /// A short explanation.
    pub description: Option<String>,
    /// How it's edited.
    pub control: FieldControlSnapshot,
    /// Where its value goes.
    pub target: FieldTargetSnapshot,
    /// What the agent does while it's blank. This is only shown.
    pub default: Option<Value>,
    /// When to show it. `null` means always. **Always show a field that has a value.**
    pub visible_when: Option<VisibilitySnapshot>,
    /// Whether its value is a secret.
    pub secret: bool,
    /// Whether a change to it needs a new conversation.
    pub routing: bool,
    /// Other variables that change the same setting, so they can't be set.
    pub reserved_env: Vec<String>,
    /// The launches that use it.
    pub transports: BTreeSet<TransportKind>,
}

/// How a field is edited.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum FieldControlSnapshot {
    /// Text.
    Text {
        /// What it accepts.
        format: TextFormatSnapshot,
        /// An example to show while it's blank.
        placeholder: Option<String>,
    },
    /// Hidden text. It's always a secret.
    Password {},
    /// One of these choices.
    Select {
        /// The choices, in order.
        options: Vec<SelectOptionSnapshot>,
    },
    /// On or off.
    Switch {},
}

/// What a text field accepts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum TextFormatSnapshot {
    /// Any text that isn't blank.
    Any {},
    /// A whole number, as text in plain digits.
    Integer {
        /// The lowest number.
        min: u64,
        /// The highest number.
        max: u64,
    },
}

/// One choice.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectOptionSnapshot {
    /// The value to save.
    pub value: String,
    /// Its name for people.
    pub label: String,
}

/// Where a field's value goes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum FieldTargetSnapshot {
    /// An argument.
    Argument {
        /// The option, with its dashes.
        option: String,
    },
    /// A variable.
    Environment {
        /// Its name.
        name: String,
    },
}

/// Shows a field only while another one has one of these values.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VisibilitySnapshot {
    /// The other field's key.
    pub field: String,
    /// The values that show this one.
    pub values: Vec<Value>,
}

// Accounts

/// What's known about using, or creating, an extra account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum AccountSnapshot {
    /// There's no finished check to decide with, or an existing account's program is
    /// missing. A new account always has this unless it's blocked. The version is checked
    /// before anything needs it.
    Unknown {},
    /// This version was tested.
    Tested {},
    /// This version wasn't tested, but an earlier one was. **Show a warning.**
    Untested {},
    /// It can't be used. Only its version can be checked, unless its folder is the reason.
    Blocked {
        /// Why.
        reason: AccountBlockReason,
        /// Fixed text that explains it.
        message: String,
    },
}

/// Why an extra account can't be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountBlockReason {
    /// Accounts haven't been shown to stay separate on this platform.
    NoEvidence,
    /// The installed version can't be read. This can be temporary.
    UnreadableVersion,
    /// The installed version is older than the first one that passed.
    TooOld,
    /// Accounts can share a login in the installed version.
    KnownProblem,
    /// Its folder doesn't exist.
    FolderMissing,
    /// Its folder is a link.
    FolderLink,
    /// Another instance of this agent uses the same folder.
    FolderShared,
    /// A login folder that every account of this agent reads exists, such as Claude's
    /// Anthropic profiles, so accounts could share a login.
    SharedLogin,
    /// Its folder can't be used for another reason, or the reason isn't known.
    FolderUnavailable,
}

// Instances

/// One row: an instance's settings, and what's known about it now. `Debug` hides them.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceSnapshot {
    /// Its ID, which never changes.
    pub id: InstanceId,
    /// Its driver's ID, which may not be in the drivers.
    pub driver_id: String,
    /// The name to show: its own, its driver's, or its driver's ID.
    pub label: String,
    /// The operator's name for it.
    pub display_name: Option<String>,
    /// Its color.
    pub accent_color: Option<String>,
    /// Whether it's on.
    pub enabled: bool,
    /// Whether it has any setting of its own, except for being on or off.
    pub customized: bool,
    /// Its program. `null` means the driver's launchers.
    pub program: Option<String>,
    /// Its config folder, as it's saved.
    pub config_dir: Option<String>,
    /// Its model and effort. `null` means the agent's default for both.
    pub model_choice: Option<ModelChoice>,
    /// More models to offer.
    pub custom_models: Vec<String>,
    /// Its extra arguments, **only for their editor**. They can be private.
    pub extra_args: Option<String>,
    /// Whether it gets the app's API keys. `null` means the default.
    pub inherit_credentials: Option<bool>,
    /// Whether it gets them now.
    pub inherits_credentials: bool,
    /// Its variables, in order. **Plain values are only for their editor.**
    pub environment: Vec<NamedValueSnapshot>,
    /// The fields that have a value, and every secret one that the driver has. **Ones that
    /// this version doesn't know are shown too, and a plain value there could be a
    /// secret**, so never log them. They can't be edited. Showing them is a deliberate
    /// decision for v1.
    pub driver_fields: BTreeMap<String, ValueSnapshot>,
    /// The MCP servers that are off for it.
    pub disabled_mcp_servers: BTreeSet<McpServerId>,
    /// Its main state. A new check keeps the last one until it finishes.
    pub state: InstanceState,
    /// Whether a status check is queued or running.
    pub checking: bool,
    /// Whether its program was found. `null` means that it isn't known.
    pub installed: Option<bool>,
    /// Whether it's signed in. `null` means that it isn't known.
    pub signed_in: Option<bool>,
    /// How it's signed in, if that's known. **Never an email, organization or plan.**
    pub sign_in_method: Option<SignInMethodSnapshot>,
    /// Only the number of its CLI's version.
    pub cli_version: Option<String>,
    /// The program that was found, as a path to show.
    pub executable: Option<String>,
    /// Only for an extra account: whether it can be used.
    pub account: Option<AccountSnapshot>,
    /// Saved settings that break the driver's rules. It can't launch until they're fixed.
    pub driver_problems: Vec<DriverProblemSnapshot>,
    /// Other problems. A blocked account's reason is in `account` instead.
    pub errors: Vec<InstanceErrorSnapshot>,
    /// What a launch would run on each available transport.
    pub previews: BTreeMap<TransportKind, PreviewSnapshot>,
    /// The result of its model lookup.
    pub models: ModelsSnapshot,
}

/// An instance's main state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceState {
    /// It's on, but has no current result yet.
    Checking,
    /// It works, as far as is known.
    Ready,
    /// It can be used, but something needs attention or isn't known.
    Warning,
    /// Something stops it from being used.
    Error,
    /// It's turned off.
    Disabled,
    /// Its program wasn't found.
    Missing,
    /// This version doesn't know its driver. It can't change or launch. An extra account
    /// can still be removed.
    Unavailable,
}

/// A fixed way to sign in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SignInMethodSnapshot {
    /// A claude.ai account.
    #[serde(rename = "claude_ai")]
    ClaudeAi,
    /// A ChatGPT account.
    #[serde(rename = "chatgpt")]
    ChatGpt,
}

/// A value, or only whether there's a secret. **A secret has no place for its value or its
/// ID.** `Debug` hides both.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ValueSnapshot {
    /// A value that isn't a secret.
    Plain {
        /// The value.
        value: Value,
    },
    /// A secret.
    Secret {
        /// Whether one is saved. It may still be missing from its store, which is an error
        /// on the instance.
        has_value: bool,
    },
}

/// A variable or header.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamedValueSnapshot {
    /// Its name.
    pub name: String,
    /// Its value.
    pub value: ValueSnapshot,
}

/// A saved setting that breaks one of the driver's rules. It never has the value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DriverProblemSnapshot {
    /// The setting.
    pub setting: ProblemSetting,
    /// The rule.
    pub code: DriverProblemCode,
    /// Fixed text that explains it.
    pub message: String,
}

/// The setting that has a problem.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProblemSetting {
    /// The config folder.
    ConfigDir {},
    /// A variable.
    Environment {
        /// Its name.
        name: String,
    },
    /// One of the driver's fields.
    DriverField {
        /// Its key.
        key: String,
    },
}

/// A driver's rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverProblemCode {
    /// The app manages this variable.
    ManagedVariable,
    /// The config folder can't be chosen.
    NoConfigDir,
    /// The field can't have this value.
    NotAccepted,
    /// The field must be a secret, but it was saved as a plain value.
    PlainSecret,
    /// The field can't be a secret.
    NotSecret,
}

/// A problem with an instance. The text is fixed and never has a value or path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceErrorSnapshot {
    /// What's wrong.
    pub code: InstanceErrorCode,
    /// Text that explains it.
    pub message: String,
    /// The MCP servers that conflict. It's empty for every other code.
    pub mcp_server_ids: Vec<McpServerId>,
}

/// What's wrong with an instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceErrorCode {
    /// A check can't use its settings.
    SettingsInvalid,
    /// The secret store isn't available.
    SecretUnavailable,
    /// A saved secret isn't in its store.
    SecretMissing,
    /// A saved secret is in a different store.
    SecretWrongStore,
    /// Its program wasn't found.
    ProgramMissing,
    /// Its program can't start.
    ProgramCannotStart,
    /// It isn't known if its program exists.
    ProgramLookupFailed,
    /// Its program's version check didn't work.
    VersionCheckFailed,
    /// It needs to be signed in, or to have a key, before it can launch.
    SignedOut,
    /// The check itself failed.
    CheckFailed,
    /// Some of its MCP servers break its agent's own rules, together or alone. It names
    /// them, and the instance can't launch until one is turned off for it or changed.
    McpConflict,
}

// Previews

/// What a launch would run, for display only. **It never has the operator's extra arguments
/// or any variable's value.**
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum PreviewSnapshot {
    /// The launch can be built.
    Ready {
        /// The chosen program, or the first launcher.
        program: String,
        /// The arguments that the app adds.
        args: Vec<String>,
        /// The names of the variables that are set.
        env_keys: Vec<String>,
        /// The choices that can be removed.
        chips: Vec<ChipSnapshot>,
    },
    /// These settings can't be used on this transport.
    Error {
        /// Why.
        code: PreviewErrorCode,
        /// Text that explains it, without any values.
        message: String,
    },
}

/// Why a launch can't be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewErrorCode {
    /// Some settings break the driver's rules. The instance lists them.
    DriverSettings,
    /// A shell can't keep one of its variables.
    ShellVariable,
    /// The model can't be chosen.
    UnsupportedModel,
    /// The effort can't be chosen.
    UnsupportedEffort,
    /// The extra arguments can't be used.
    ExtraArguments,
    /// A driver's field, or several together, can't be used.
    DriverField,
    /// The agent refuses these settings together.
    Profile,
    /// It can't launch here for another reason.
    Unavailable,
}

/// A choice shown next to the arguments.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChipSnapshot {
    /// The text to show.
    pub text: String,
    /// What removing it does.
    pub tooltip: String,
    /// **The whole change that removes it.** Send it as it is, and never read `text`.
    pub remove: ChipRemovalSnapshot,
}

/// Exactly a [`SettingsMutation`](crate::SettingsMutation) in JSON. This one can't hold a
/// secret, so it can be written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ChipRemovalSnapshot {
    /// Clears the choice, or only its effort. Either way, it's a whole choice.
    SetInstanceModelChoice {
        /// The instance.
        instance_id: InstanceId,
        /// `null`, or the same model with no effort.
        value: Option<ModelChoice>,
    },
}

// Models

/// The result of a model lookup. `Debug` hides it, because models can show what plan an
/// account has.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelsSnapshot {
    /// Whether there's a current result. Custom models can always be used too.
    pub status: ModelsStatus,
    /// Whether a lookup is queued or running.
    pub checking: bool,
    /// The agent's models, in its order. The entry that only means its default model
    /// ([`default_model_alias`](agent_link::agent::AgentProfile::default_model_alias)) is
    /// left out, because it repeats `null`, unless the instance already uses it.
    pub models: Vec<ModelSnapshot>,
    /// Why there's no list, or why a newer one couldn't be saved or read.
    pub error: Option<ModelErrorSnapshot>,
}

/// What's known about an instance's models.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelsStatus {
    /// There's no current result.
    Unknown,
    /// The agent listed them.
    Listed,
    /// This agent has no lookup.
    NotSupported,
    /// The lookup failed. It isn't tried again on its own.
    Failed,
}

/// One model.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSnapshot {
    /// The value to save.
    pub id: String,
    /// Its name for people.
    pub label: Option<String>,
    /// The efforts that it supports. `null` means that the agent doesn't say, and an empty
    /// list means none. **Offer only those that the transport also has.**
    pub efforts: Option<Vec<String>>,
    /// What it uses if no effort is chosen.
    pub default_effort: Option<String>,
    /// Whether the agent says that it's the default. `false` can mean that it doesn't say.
    pub is_default: bool,
}

/// Why there's no model list. The text is fixed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelErrorSnapshot {
    /// What went wrong.
    pub code: ModelErrorCode,
    /// Text that explains it, and how to fix it if that's known.
    pub message: String,
}

/// What went wrong with a model lookup. The last two are about this app, and the rest are
/// [`ModelProbeError`](agent_link::probe::ModelProbeError).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(missing_docs, reason = "`ModelProbeError` documents the same names")]
pub enum ModelErrorCode {
    ProgramMissing,
    ProgramLookupFailed,
    InvalidEnvironment,
    InvalidCommand,
    FolderUnavailable,
    StartFailed,
    TimedOut,
    Failed,
    Refused,
    NoModels,
    Unreadable,
    OutputTooLarge,
    TooManyModels,
    TooManyPages,
    RepeatedCursor,
    ProfilePanicked,
    /// The saved result can't be read or replaced.
    CacheUnavailable,
    /// The worker that ran the lookup failed.
    WorkerFailed,
}

// MCP and secrets

/// The saved MCP servers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServersSnapshot {
    /// Whether they can be changed or used. **While this is `false`, offer no MCP
    /// controls.** This release always sets it.
    pub available: bool,
    /// The servers, in ID order.
    pub servers: Vec<McpServerSnapshot>,
}

/// One MCP server. `Debug` hides it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerSnapshot {
    /// Its ID, which never changes.
    pub id: McpServerId,
    /// Its name.
    pub display_name: String,
    /// Whether any agent can use it.
    pub enabled: bool,
    /// How agents connect to it.
    pub transport: McpTransportSnapshot,
}

/// How agents connect to an MCP server. `Debug` hides it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum McpTransportSnapshot {
    /// The agent starts it.
    Stdio {
        /// Its program.
        executable: String,
        /// Its arguments.
        args: Vec<String>,
        /// Its variables.
        environment: Vec<NamedValueSnapshot>,
    },
    /// The agent connects to its address.
    Http {
        /// Its address.
        url: String,
        /// Its headers.
        headers: Vec<NamedValueSnapshot>,
    },
}

/// The secret store that the host chose. No other is ever used instead.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretBackendSnapshot {
    /// Which store it is. Plain files need a visible warning.
    pub kind: SecretBackendKind,
    /// Whether this build has it. Without it, saving a secret fails. It says nothing about
    /// whether the store works right now.
    pub available: bool,
}
