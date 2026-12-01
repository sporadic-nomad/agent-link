//! Changes to the saved settings: their JSON, what they can return, and how they're saved.
//! `mutation/apply.rs` has what each one does.

mod apply;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use crate::accounts::{self, AccountBlock, FolderProblem};
use crate::check::{InvalidSettings, SettingsPlace};
use crate::driver::DriverRegistry;
use crate::driver_check::DriverProblem;
use crate::id::{InstanceId, McpServerId, RoleId};
use crate::repository::{CommitOutcome, RepositoryError, SettingsCommit};
use crate::secret_worker::Ticket;
use crate::settings::AgentSettings;
use crate::store::{LoadError, LoadedSettings, LockedSettings, SettingsStore};
use crate::{CleanupScope, SecretRef};
use apply::{Change, SecretWrite, own_folder};
use std::sync::Arc;

/// A change, and the revision that it's based on. It can hold a secret, so it can't be
/// copied or saved, and `Debug` shows only which change it is.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MutationRequest {
    /// The revision that the user saw. If it isn't the current one, nothing changes.
    pub expected_revision: u64,
    /// What to change.
    #[serde(deserialize_with = "object")]
    pub mutation: SettingsMutation,
}

impl MutationRequest {
    /// Reads a request, which must have exactly the right form. **Always use this instead of
    /// Serde**, which also accepts some other forms, and whose errors can repeat secrets.
    /// This one's error is always [`InvalidRequest`](MutationError::InvalidRequest).
    pub fn from_json(request: Value) -> Result<Self, MutationError> {
        object(request).map_err(|_| MutationError::InvalidRequest)
    }
}

/// Reads an object with Serde. On its own, Serde also accepts a list of the fields. Inside
/// a tagged object, it even accepts a number as another tag.
fn object<'de, D: Deserializer<'de>, T: DeserializeOwned>(deserializer: D) -> Result<T, D::Error> {
    let object = Map::<String, Value>::deserialize(deserializer)?;
    T::deserialize(Value::Object(object)).map_err(D::Error::custom)
}

/// Like [`object`], for each item in a list.
fn objects<'de, D: Deserializer<'de>, T: DeserializeOwned>(
    deserializer: D,
) -> Result<Vec<T>, D::Error> {
    let items = Vec::<Value>::deserialize(deserializer)?.into_iter();
    items
        .map(|item| object(item).map_err(D::Error::custom))
        .collect()
}

/// A request to check instances again. Like a [`MutationRequest`], it's only read.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefreshRequest {
    /// The instance to check. Without one, it's every enabled instance.
    pub instance_id: Option<InstanceId>,
    /// Whether to look up models again too. **It's `true` if it's missing or `null`**,
    /// because a manual refresh always requests a new lookup.
    #[serde(default = "yes", deserialize_with = "or_yes")]
    pub refresh_models: bool,
}

impl RefreshRequest {
    /// Reads a request, which must have exactly the right form. The error never repeats any
    /// of it, and is always [`InvalidRequest`](MutationError::InvalidRequest).
    pub fn from_json(request: Value) -> Result<Self, MutationError> {
        object(request).map_err(|_| MutationError::InvalidRequest)
    }
}

fn yes() -> bool {
    true
}

fn or_yes<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    Ok(Option::deserialize(deserializer)?.unwrap_or_else(yes))
}

/// One change to the settings. In JSON, `type` is its name in snake case. An optional
/// field can be missing or `null`, which clears the setting or uses its default, unless it
/// says something else.
///
/// Names, colors, programs, models and efforts are saved without the spaces around them.
/// Other text is saved exactly, except that a config folder's `~` is expanded.
///
/// It can hold a secret, so it can't be copied or saved. `Debug` shows only its
/// [`kind`](Self::kind).
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SettingsMutation {
    /// Chooses a role's instance. Without one, the role uses the host's default.
    AssignRole {
        /// One of the host's roles.
        role_id: RoleId,
        /// The instance. It must be on, and able to run app sessions.
        instance_id: Option<InstanceId>,
    },
    /// Turns an instance on or off. One that a role uses can't be turned off.
    SetInstanceEnabled {
        /// The instance.
        instance_id: InstanceId,
        /// Whether it's on.
        enabled: bool,
    },
    /// Creates an extra account and its folder. It's on, and no role uses it.
    CreateInstance {
        /// Its driver.
        driver_id: String,
        /// Its name.
        display_name: String,
        /// Its color.
        accent_color: Option<String>,
    },
    /// Removes an extra account that no role uses. **Its folder and login stay.** This is
    /// the only change that also works if this version doesn't know its driver.
    RemoveInstance {
        /// The account.
        instance_id: InstanceId,
    },
    /// Turns a built-in instance on and clears its settings. Roles still use it.
    ResetInstance {
        /// The instance.
        instance_id: InstanceId,
    },
    /// Sets the name.
    SetInstanceDisplayName {
        /// The instance.
        instance_id: InstanceId,
        /// Its name.
        value: Option<String>,
    },
    /// Sets the color.
    SetInstanceAccentColor {
        /// The instance.
        instance_id: InstanceId,
        /// Its color.
        value: Option<String>,
    },
    /// Sets the program.
    SetInstanceProgram {
        /// The instance.
        instance_id: InstanceId,
        /// Its program.
        value: Option<String>,
    },
    /// Sets the config folder. Without one, an extra account uses the folder that was
    /// created for it, and a built-in instance uses the agent's default.
    SetInstanceConfigDir {
        /// The instance.
        instance_id: InstanceId,
        /// An existing folder. A `~` at the start means the home folder.
        value: Option<String>,
    },
    /// Sets the extra arguments.
    SetInstanceExtraArgs {
        /// The instance.
        instance_id: InstanceId,
        /// Its arguments.
        value: Option<String>,
    },
    /// Sets whether the agent gets API keys from the app's environment.
    SetInstanceCredentialInheritance {
        /// The instance.
        instance_id: InstanceId,
        /// Whether it gets them. Without a value, only built-in instances do.
        value: Option<bool>,
    },
    /// Sets the model. A different one keeps only options that it's known to support.
    SetInstanceModel {
        /// The instance.
        instance_id: InstanceId,
        /// Its model. Without one, the options are cleared too.
        value: Option<String>,
    },
    /// Sets one of the model's options.
    SetInstanceModelOption {
        /// The instance.
        instance_id: InstanceId,
        /// For now, `effort` is the only one.
        option: String,
        /// Its value.
        value: Option<String>,
    },
    /// Adds a model to offer.
    AddCustomModel {
        /// The instance.
        instance_id: InstanceId,
        /// The model.
        model: String,
    },
    /// Removes a model from the ones to offer. The instance can still use it.
    RemoveCustomModel {
        /// The instance.
        instance_id: InstanceId,
        /// The model, exactly as it's saved.
        model: String,
    },
    /// Adds, changes or renames a variable.
    SetInstanceEnv {
        /// The instance.
        instance_id: InstanceId,
        /// Its current name. If there's no such variable, it's added.
        name: String,
        /// A new name for a variable that exists. Without one, the name stays the same.
        new_name: Option<String>,
        /// Whether its value is a secret.
        secret: bool,
        /// Its value, as text.
        #[serde(deserialize_with = "object")]
        value: ValueChange,
    },
    /// Removes a variable.
    RemoveInstanceEnv {
        /// The instance.
        instance_id: InstanceId,
        /// The variable's name.
        name: String,
    },
    /// Sets one of the driver's own fields. The driver decides whether it's a secret.
    SetInstanceDriverField {
        /// The instance.
        instance_id: InstanceId,
        /// The field's key.
        key: String,
        /// Its value.
        #[serde(deserialize_with = "object")]
        value: ValueChange,
    },
    /// Clears one of the driver's own fields.
    ClearInstanceDriverField {
        /// The instance.
        instance_id: InstanceId,
        /// The field's key.
        key: String,
    },
    /// Adds an MCP server, or replaces all of it, so any entry that's left out is removed.
    /// **MCP changes aren't available yet**, so this and the next two always fail with
    /// [`McpUnavailable`](MutationError::McpUnavailable).
    UpsertMcpServer {
        /// The server. If there isn't one with this ID, it's added.
        server_id: McpServerId,
        /// Its name.
        display_name: String,
        /// Whether any agent can use it.
        enabled: bool,
        /// How agents connect to it.
        #[serde(deserialize_with = "object")]
        transport: McpTransportChange,
    },
    /// Removes an MCP server.
    RemoveMcpServer {
        /// The server.
        server_id: McpServerId,
    },
    /// Turns an MCP server on or off for one instance.
    SetInstanceMcpEnabled {
        /// The instance.
        instance_id: InstanceId,
        /// The server.
        server_id: McpServerId,
        /// Whether the instance can use it.
        enabled: bool,
    },
}

impl SettingsMutation {
    /// Its `type` in JSON, which is safe to log.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::AssignRole { .. } => "assign_role",
            Self::SetInstanceEnabled { .. } => "set_instance_enabled",
            Self::CreateInstance { .. } => "create_instance",
            Self::RemoveInstance { .. } => "remove_instance",
            Self::ResetInstance { .. } => "reset_instance",
            Self::SetInstanceDisplayName { .. } => "set_instance_display_name",
            Self::SetInstanceAccentColor { .. } => "set_instance_accent_color",
            Self::SetInstanceProgram { .. } => "set_instance_program",
            Self::SetInstanceConfigDir { .. } => "set_instance_config_dir",
            Self::SetInstanceExtraArgs { .. } => "set_instance_extra_args",
            Self::SetInstanceCredentialInheritance { .. } => "set_instance_credential_inheritance",
            Self::SetInstanceModel { .. } => "set_instance_model",
            Self::SetInstanceModelOption { .. } => "set_instance_model_option",
            Self::AddCustomModel { .. } => "add_custom_model",
            Self::RemoveCustomModel { .. } => "remove_custom_model",
            Self::SetInstanceEnv { .. } => "set_instance_env",
            Self::RemoveInstanceEnv { .. } => "remove_instance_env",
            Self::SetInstanceDriverField { .. } => "set_instance_driver_field",
            Self::ClearInstanceDriverField { .. } => "clear_instance_driver_field",
            Self::UpsertMcpServer { .. } => "upsert_mcp_server",
            Self::RemoveMcpServer { .. } => "remove_mcp_server",
            Self::SetInstanceMcpEnabled { .. } => "set_instance_mcp_enabled",
        }
    }
}

impl fmt::Debug for SettingsMutation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SettingsMutation")
            .field(&self.kind())
            .finish()
    }
}

/// What to do with a value that can be a secret, as `{ "op": "keep" }` or
/// `{ "op": "set", "value": ... }`. `Debug` hides the value.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ValueChange {
    /// Keep the saved value, which must exist. **It can make a plain value secret, but
    /// never the other way.**
    // Not a unit variant, because Serde ignores that one's unknown fields. A new value
    // there would be lost.
    Keep {},
    /// Use a new value.
    Set {
        /// The value.
        value: Value,
    },
}

impl fmt::Debug for ValueChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Keep {} => "Keep",
            Self::Set { .. } => "Set",
        })
    }
}

/// How agents connect to a changed MCP server. `Debug` shows only which kind it is.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum McpTransportChange {
    /// The agent starts it.
    Stdio {
        /// Its program.
        executable: String,
        /// Its arguments.
        args: Vec<String>,
        /// All of its variables.
        #[serde(deserialize_with = "objects")]
        environment: Vec<McpValueChange>,
    },
    /// The agent connects to its address.
    Http {
        /// Its address.
        url: String,
        /// All of its headers.
        #[serde(deserialize_with = "objects")]
        headers: Vec<McpValueChange>,
    },
}

impl fmt::Debug for McpTransportChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Stdio { .. } => "Stdio",
            Self::Http { .. } => "Http",
        })
    }
}

/// A variable or header of a changed MCP server. `Debug` hides it all.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpValueChange {
    /// Its name.
    pub name: String,
    /// The saved entry that this one replaces, if its name is different. Then
    /// [`Keep`](ValueChange::Keep) keeps that entry's value.
    pub previous_name: Option<String>,
    /// Whether its value is a secret.
    pub secret: bool,
    /// Its value, as text.
    #[serde(deserialize_with = "object")]
    pub value: ValueChange,
}

impl fmt::Debug for McpValueChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpValueChange").finish_non_exhaustive()
    }
}

/// What a change may need to know that isn't in the settings. **The host finds it out
/// first**, because a change never starts a process or reads the app's environment.
/// `Debug` hides it all.
#[derive(Clone, PartialEq, Eq)]
pub struct MutationContext {
    pub(crate) home: Option<PathBuf>,
    /// By driver ID, where it's known.
    pub(crate) default_config_dirs: BTreeMap<String, PathBuf>,
    pub(crate) cli_version: Option<String>,
    pub(crate) model_efforts: BTreeMap<String, Vec<String>>,
}

impl MutationContext {
    /// Sets the user's home folder, and finds the config folder that each driver uses if
    /// none is chosen. That's the one in the driver's variable, or its profile's
    /// [default](agent_link::agent::AgentProfile::default_config_dir).
    ///
    /// `home` must be an absolute path in UTF-8. Without it, no config folder can be
    /// chosen. `env` reads the environment that agents inherit, such as with
    /// [`std::env::var_os`]. **A login shell's startup files can still set another folder,
    /// which can't be known here.**
    pub fn new(
        drivers: &DriverRegistry,
        home: Option<PathBuf>,
        env: impl Fn(&str) -> Option<OsString>,
    ) -> Self {
        let home = home.filter(|home| home.is_absolute() && home.to_str().is_some());
        let folders = drivers.profiles().filter_map(|(driver, profile)| {
            let folder = accounts::default_folder(profile.as_ref(), home.as_deref(), &env)?;
            Some((driver.id.clone(), folder))
        });
        Self {
            default_config_dirs: folders.collect(),
            home,
            cli_version: None,
            model_efforts: BTreeMap::new(),
        }
    }

    /// For a new account: the installed version of **the driver's default program**, such
    /// as `1.2.3`. The account uses that one, even if another instance uses a different
    /// program. Without a version, no account can be created.
    #[must_use]
    pub fn with_cli_version(mut self, version: impl Into<String>) -> Self {
        self.cli_version = Some(version.into());
        self
    }

    /// For a model or its options: each model in **this instance's** saved list, with the
    /// efforts that the agent says it supports. Leave out models if it doesn't say. An
    /// empty list means that it supports none.
    #[must_use]
    pub fn with_model_efforts<M, E>(mut self, models: impl IntoIterator<Item = (M, E)>) -> Self
    where
        M: Into<String>,
        E: IntoIterator,
        E::Item: Into<String>,
    {
        let models = models.into_iter().map(|(model, efforts)| {
            let efforts = efforts.into_iter().map(Into::into).collect();
            (model.into(), efforts)
        });
        self.model_efforts = models.collect();
        self
    }
}

impl fmt::Debug for MutationContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MutationContext").finish_non_exhaustive()
    }
}

/// A saved change. `Debug` hides the kept folders' paths.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct MutationOutcome {
    /// The revision that these settings have.
    pub revision: u64,
    /// The new settings. If the save's result wasn't known at first, they can include
    /// another engine's later changes.
    pub settings: AgentSettings,
    /// The new account.
    pub created_instance: Option<InstanceId>,
    /// A removed account's folders, which can still have its logins. **Show them to the
    /// user, but never log them.** The first is the one it used.
    pub kept_folders: Vec<String>,
}

impl fmt::Debug for MutationOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MutationOutcome")
            .field("revision", &self.revision)
            .field("settings", &self.settings)
            .field("created_instance", &self.created_instance)
            .finish_non_exhaustive()
    }
}

/// Why a change failed. It holds only valid IDs, and never a value or path. **Unless it's
/// [`UnknownResult`](Self::UnknownResult), the change wasn't saved, and never will be.**
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum MutationError {
    /// The request doesn't have the right form.
    #[error("the request isn't valid")]
    InvalidRequest,
    /// MCP servers can't be changed yet.
    #[error("MCP servers can't be changed yet")]
    McpUnavailable,
    /// The change is for something that doesn't exist.
    #[error("{0} doesn't exist")]
    NotFound(MissingItem),
    /// The change isn't allowed.
    #[error("{place}: {problem}")]
    Rejected {
        /// The setting being changed.
        place: SettingsPlace,
        /// Why.
        problem: ChangeProblem,
    },
    /// The new document wouldn't be valid.
    #[error(transparent)]
    Invalid(#[from] InvalidSettings),
    /// The settings have another revision. Load them again before changing anything.
    #[error("the settings have changed, and are now revision {current_revision}")]
    Conflict {
        /// Their revision now, or 0 if there's no row.
        current_revision: u64,
    },
    /// The settings are locked.
    #[error("the agent settings are locked")]
    Locked(LockedSettings),
    /// The secret backend is unavailable, busy or timed out.
    #[error("the secret store isn't available")]
    SecretStoreUnavailable,
    /// The driver's extra accounts aren't allowed.
    #[error(transparent)]
    AccountBlocked(AccountBlock),
    /// A new account's folder can't be created.
    #[error(transparent)]
    AccountFolder(FolderProblem),
    /// The system has no random numbers for a new account's ID.
    #[error("random numbers aren't available")]
    RandomUnavailable,
    /// The settings can't be loaded.
    #[error(transparent)]
    Load(#[from] LoadError),
    /// The save failed, or the revision can't be read after a conflict.
    #[error(transparent)]
    Repository(RepositoryError),
    /// Nobody knows if the change was saved, or still will be. **Never send it again.** Load
    /// the settings first, and let the user decide.
    #[error("it isn't known whether the change was saved")]
    UnknownResult,
}

/// Something that a change is for, but that doesn't exist.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum MissingItem {
    /// The host doesn't have this role, even if it's saved.
    #[error("the role")]
    Role,
    /// There's no such instance.
    #[error("the instance")]
    Instance,
    /// No such driver is registered.
    #[error("the agent")]
    Driver,
    /// The instance doesn't have this variable.
    #[error("the variable")]
    Variable,
    /// The driver doesn't have this field, or it has no value to keep.
    #[error("the field or its value")]
    Field,
    /// The instance doesn't have this custom model.
    #[error("the custom model")]
    CustomModel,
}

/// Why a change isn't allowed. It holds only valid IDs.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ChangeProblem {
    /// User arguments could not be split or conflict with a managed option.
    #[error(transparent)]
    Arguments(#[from] crate::ArgumentProblem),
    /// This version doesn't know the instance's driver. Its settings are kept, but they
    /// can't change, and roles can't use it. An extra account can still be removed.
    #[error("this version doesn't know its agent")]
    Unavailable,
    /// A role can't use an instance that's off.
    #[error("its instance is turned off")]
    Disabled,
    /// These roles use the instance, directly, by default or by following another role.
    /// They're in the host's order. Each one needs another choice first.
    #[error("it's used by these roles: {}", list(.0))]
    InUse(Vec<RoleId>),
    /// A built-in instance can't be removed.
    #[error("a built-in instance can only be reset")]
    BuiltIn,
    /// An extra account can't be reset.
    #[error("an extra account can only be removed")]
    ExtraAccount,
    /// A shell can't keep this variable.
    #[error("a shell can't keep this variable")]
    ShellVariable,
    /// No launch can choose this agent's model.
    #[error("this agent's model can't be chosen")]
    NoModelChoice,
    /// No launch can use this effort, or the model is known not to support it.
    #[error("this effort isn't supported")]
    UnsupportedEffort,
    /// A secret can't become plain unless there's a new value.
    #[error("a secret can't become a plain value without a new one")]
    SecretNeedsValue,
    /// The change breaks one of the driver's own rules.
    #[error(transparent)]
    Driver(#[from] DriverProblem),
    /// The config folder can't be used.
    #[error(transparent)]
    Folder(#[from] FolderProblem),
}

fn list(roles: &[RoleId]) -> String {
    let roles: Vec<_> = roles.iter().map(RoleId::as_str).collect();
    roles.join(", ")
}

/// What's known about a save, after reading the row again if its result was unknown.
enum Saved {
    Yes {
        revision: u64,
        /// The settings now, if another engine has changed them since.
        newer: Option<AgentSettings>,
    },
    /// It wasn't saved, and never will be.
    No(MutationError),
    Unknown,
}

impl SettingsStore {
    /// Makes one change and saves it once, if the settings still have the expected
    /// revision. This reads the settings first, as [`load`](Self::load) does, and checks the
    /// whole new document. Repository calls and folder checks can block. Secret writes wait
    /// up to 30 seconds. A timeout ends this save even if the backend later succeeds.
    ///
    /// - **Only what's being changed must follow the drivers' rules.** Other saved problems
    ///   never stop a change.
    /// - **A new account's folder is created just before the save.** Its path can't already
    ///   exist. **After that, it's always kept, even if the save fails**, because another
    ///   engine may have chosen it for an instance. So an empty folder can be left over.
    /// - **A save is never sent again.** If its result is unknown, the row is read once
    ///   more, which can show whether it was saved. See [`CommitOutcome::Unknown`].
    pub fn mutate(
        &self,
        request: MutationRequest,
        context: &MutationContext,
    ) -> Result<MutationOutcome, MutationError> {
        let (revision, before, added) = match self.load()? {
            LoadedSettings::Locked(locked) => return Err(MutationError::Locked(locked)),
            LoadedSettings::Ready {
                revision,
                settings,
                added,
            } => (revision, settings, added),
        };
        if revision != request.expected_revision {
            let current_revision = revision;
            return Err(MutationError::Conflict { current_revision });
        }

        let mut change = Change {
            host: self.host(),
            context,
            account_ids: self.account_ids,
            settings: before.clone(),
            write: None,
            created_instance: None,
            kept_folders: Vec::new(),
        };
        change.apply(request.mutation)?;
        let Change {
            write,
            settings,
            created_instance,
            kept_folders,
            ..
        } = change;
        let json = self.json_to_save(&settings, &added)?;
        let after = settings.secrets();
        let retired: Vec<_> = before
            .secrets()
            .difference(&after)
            .map(|r| (**r).clone())
            .collect();
        let introduced: Vec<_> = write.iter().map(|w| w.reference.clone()).collect();
        // Keep one admission through cleanup. A timed-out call may still own its write
        // guard on the worker, so deletion is always queued behind it.
        let ticket = if let Some(write) = write {
            if !self.worker.supported {
                return Err(MutationError::SecretStoreUnavailable);
            }
            let ticket = self
                .worker
                .admit()
                .map_err(|_| MutationError::SecretStoreUnavailable)?;
            self.write_reserved(write, &ticket)?;
            Some(ticket)
        } else {
            None
        };

        let account = created_instance.as_ref();
        if let Some(id) = account {
            let root = &self.host().config().accounts_root;
            let folder = own_folder(self.host(), id);
            accounts::create(root, Path::new(&folder)).map_err(MutationError::AccountFolder)?;
        }
        let saved = self.save(
            SettingsCommit::new(revision, &json),
            account,
            &introduced,
            &retired,
        );
        if let Some(ticket) = ticket {
            let mut scopes = Vec::new();
            if !matches!(saved, Saved::Yes { .. }) && !introduced.is_empty() {
                scopes.push(CleanupScope::Reservations(introduced));
            }
            if !matches!(saved, Saved::No(_)) && !retired.is_empty() {
                scopes.push(CleanupScope::Retired(retired));
            }
            if !scopes.is_empty() {
                self.schedule_cleanup(ticket, scopes);
            }
        } else if !matches!(saved, Saved::No(_)) && !retired.is_empty() {
            self.schedule_retired(retired);
        }
        if matches!(saved, Saved::Yes { .. }) {
            self.schedule_recovery(false);
        }
        match saved {
            Saved::Yes { revision, newer } => Ok(MutationOutcome {
                revision,
                settings: newer.unwrap_or(settings),
                created_instance,
                kept_folders,
            }),
            // Even now, another engine may use the new folder, so it stays.
            Saved::No(error) => Err(error),
            Saved::Unknown => Err(MutationError::UnknownResult),
        }
    }

    fn write_reserved(
        &self,
        write: SecretWrite,
        ticket: &Arc<Ticket>,
    ) -> Result<(), MutationError> {
        let reference = write.reference;
        let guard = match self
            .repository
            .reserve_secret(&reference, self.worker.clock.now())
        {
            Ok(guard) => guard,
            Err(crate::ReserveError::Failed(error)) => {
                return Err(MutationError::Repository(error));
            }
            Err(crate::ReserveError::Unknown) => {
                self.schedule_cleanup(
                    ticket.clone(),
                    vec![CleanupScope::Reservations(vec![reference])],
                );
                return Err(MutationError::Repository(RepositoryError::Unavailable));
            }
        };
        let id = reference.id.clone();
        let result = self.worker.call(ticket.clone(), move |backend| {
            let _guard = guard;
            backend.put(&id, &write.value)
        });
        if result.is_err() {
            self.schedule_cleanup(
                ticket.clone(),
                vec![CleanupScope::Reservations(vec![reference])],
            );
            return Err(MutationError::SecretStoreUnavailable);
        }
        Ok(())
    }

    /// The repository must atomically change the document and its journal.
    fn save(
        &self,
        commit: SettingsCommit<'_>,
        account: Option<&InstanceId>,
        introduced: &[SecretRef],
        retired: &[SecretRef],
    ) -> Saved {
        let revision = commit.expected_revision.saturating_add(1);
        let result = if introduced.is_empty() && retired.is_empty() {
            self.repository.commit(commit)
        } else {
            self.repository.commit_secrets(commit, introduced, retired)
        };
        match result {
            Ok(CommitOutcome::Saved) => Saved::Yes {
                revision,
                newer: None,
            },
            Ok(CommitOutcome::Conflict) => Saved::No(match self.repository.revision() {
                Ok(current) => MutationError::Conflict {
                    current_revision: current.unwrap_or(0),
                },
                Err(error) => MutationError::Repository(error),
            }),
            Ok(CommitOutcome::Unknown) => self.find_out(revision, commit.json, account, introduced),
            Err(error) => Saved::No(MutationError::Repository(error)),
        }
    }

    /// Reads the row once, to find out if a save worked. `revision` is the one that it would
    /// have. The docs on [`CommitOutcome::Unknown`] say what each result proves.
    fn find_out(
        &self,
        revision: u64,
        json: &str,
        account: Option<&InstanceId>,
        introduced: &[SecretRef],
    ) -> Saved {
        let Ok(Some(row)) = self.repository.load() else {
            return Saved::Unknown;
        };
        if row.revision == revision {
            return if row.json == json {
                let newer = None;
                Saved::Yes { revision, newer }
            } else {
                let current_revision = revision;
                Saved::No(MutationError::Conflict { current_revision })
            };
        }
        // A later document can prove this save succeeded by retaining one of its fresh IDs.
        let newer = self.settings_in(&row).filter(|settings| {
            row.revision > revision
                && (account.is_some_and(|account| settings.instances.contains_key(account))
                    || introduced.iter().any(|r| settings.secrets().contains(r)))
        });
        match newer {
            Some(newer) => Saved::Yes {
                revision: row.revision,
                newer: Some(newer),
            },
            None => Saved::Unknown,
        }
    }
}
