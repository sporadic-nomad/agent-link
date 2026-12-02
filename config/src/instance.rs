//! One configured agent, as it's saved. `check.rs` has the rules for it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::driver::{DriverDescriptor, DriverRegistry};
use crate::id::{McpServerId, SecretId, SecretStoreId, is_id};

/// A driver's built-in instance or an extra account, with the operator's choices.
///
/// Optional text is missing or has text in it, and is never blank. Every field is always
/// saved, so a document without one is refused. `Debug` hides everything that could be
/// private.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentInstanceConfig {
    /// Its driver's ID, which this version may not know. See [`driver`](Self::driver).
    pub driver_id: String,
    /// The operator's name for it, which doesn't have to be unique.
    pub display_name: Option<String>,
    /// Its color, as `#` and six hex digits.
    pub accent_color: Option<String>,
    /// Whether it can be used.
    pub enabled: bool,
    /// One executable name or absolute path. It can't have arguments, so a name can't have
    /// spaces. A path can, because launches use it as it is.
    pub program: Option<String>,
    /// The config folder, as an absolute path. Launches use exactly this text. Extra
    /// accounts need one, and no two instances of a driver can have the same one.
    pub config_dir: Option<String>,
    /// The model and its effort. `None` uses the agent's own default for both.
    pub model_choice: Option<ModelChoice>,
    /// More models to offer, each listed once.
    pub custom_models: Vec<String>,
    /// More arguments, as one line. Launches split it and check each one.
    pub extra_args: Option<String>,
    /// Whether the agent gets API keys from the app's own environment. `None` means yes for
    /// a built-in instance, and no for an extra account.
    pub inherit_credentials: Option<bool>,
    /// Variables to set, each with a different name. Values are text or secrets.
    pub environment: Vec<NamedValue>,
    /// Values for the driver's own [fields](DriverDescriptor::fields), by key. Ones that
    /// this version doesn't know are kept.
    pub driver_fields: BTreeMap<String, StoredValue>,
    /// The MCP servers that are turned off for this instance.
    pub disabled_mcp_servers: BTreeSet<McpServerId>,
}

impl AgentInstanceConfig {
    /// An instance that's turned on, with nothing else chosen.
    pub fn new(driver_id: impl Into<String>) -> Self {
        Self {
            driver_id: driver_id.into(),
            display_name: None,
            accent_color: None,
            enabled: true,
            program: None,
            config_dir: None,
            model_choice: None,
            custom_models: Vec::new(),
            extra_args: None,
            inherit_credentials: None,
            environment: Vec::new(),
            driver_fields: BTreeMap::new(),
            disabled_mcp_servers: BTreeSet::new(),
        }
    }

    /// Its driver. **Without one, the instance is unavailable**: keep its settings, and
    /// never change or launch it. An extra account can still be removed.
    pub fn driver<'a>(&self, drivers: &'a DriverRegistry) -> Option<&'a DriverDescriptor> {
        drivers.get(&self.driver_id)
    }
}

impl fmt::Debug for AgentInstanceConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentInstanceConfig")
            .field("driver_id", &shown(&self.driver_id, is_id(&self.driver_id)))
            .field("enabled", &self.enabled)
            .field("inherit_credentials", &self.inherit_credentials)
            .finish_non_exhaustive()
    }
}

/// What `Debug` shows for a name that may not have been checked yet. Someone could have put
/// a value there, such as by pasting `NAME=value`.
fn shown(text: &str, is_valid: bool) -> &str {
    if is_valid { text } else { "(not valid)" }
}

/// A model and its effort, which are **always chosen, saved and replaced together.** An
/// effort is never used with a model that it wasn't chosen with.
///
/// In JSON, it's an object with exactly these two fields, so a missing effort isn't the
/// same as `null`. Launches use agent-link's
/// [type of the same name](agent_link::agent::ModelChoice).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Map<String, Value>")]
pub struct ModelChoice {
    /// The model.
    pub model: String,
    /// Its effort. `None` is the model's own default.
    pub effort: Option<String>,
}

/// Reads an object, because on its own, Serde also accepts a list, and a missing effort.
impl TryFrom<Map<String, Value>> for ModelChoice {
    type Error = &'static str;

    fn try_from(mut fields: Map<String, Value>) -> Result<Self, Self::Error> {
        let effort = match fields.remove("effort") {
            Some(Value::Null) => None,
            Some(Value::String(effort)) => Some(effort),
            _ => return Err("a model choice needs its effort, or null"),
        };
        match fields.remove("model") {
            Some(Value::String(model)) if fields.is_empty() => Ok(Self { model, effort }),
            _ => Err("a model choice needs its model, and nothing else"),
        }
    }
}

impl From<ModelChoice> for agent_link::agent::ModelChoice {
    fn from(choice: ModelChoice) -> Self {
        let mut launch = Self::new(choice.model);
        launch.effort = choice.effort;
        launch
    }
}

/// A variable or header. `Debug` hides its value. It shows its name only if that has just
/// ASCII letters, digits, `_` and `-`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamedValue {
    /// Its name.
    pub name: String,
    /// Its value, which must be text or a secret.
    pub value: StoredValue,
}

impl NamedValue {
    /// A variable or header with this value.
    pub fn new(name: impl Into<String>, value: StoredValue) -> Self {
        Self {
            name: name.into(),
            value,
        }
    }
}

impl fmt::Debug for NamedValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut name = self.name.bytes();
        let is_valid = name.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
        f.debug_struct("NamedValue")
            .field("name", &shown(&self.name, is_valid))
            .field("value", &self.value)
            .finish()
    }
}

/// A value, or where its secret is kept. **A secret entry has no place for its value.**
///
/// `Debug` hides plain values.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum StoredValue {
    /// The value itself. An unknown driver's field can have any JSON. Numbers are kept as
    /// 64-bit integers or floats.
    Plain {
        /// The value.
        value: Value,
    },
    /// A value in a secret store.
    Secret {
        /// Where it is.
        reference: SecretRef,
    },
}

impl StoredValue {
    /// A value that isn't a secret.
    pub fn plain(value: impl Into<Value>) -> Self {
        let value = value.into();
        Self::Plain { value }
    }
}

impl fmt::Debug for StoredValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Plain { .. } => f.write_str("Plain"),
            Self::Secret { reference } => f.debug_tuple("Secret").field(reference).finish(),
        }
    }
}

/// Where a secret is. Changing its value creates a new reference, so saved settings never
/// point to a value that they weren't saved with.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretRef {
    /// Its ID in that store.
    pub id: SecretId,
    /// The kind of store that has it, even if the host now uses another one.
    pub backend: SecretBackendKind,
    /// Which store of that kind has it ([`SecretBackendConfig::store_id`]). Only a store
    /// that [`holds`](crate::SecretBackendConfig::holds) it can read or delete it. Secrets
    /// saved before schema version 3 have none, so any store of their kind can, but their
    /// cleanup only finishes in a store that had them.
    ///
    /// [`SecretBackendConfig::store_id`]: crate::SecretBackendConfig::store_id
    pub store: Option<SecretStoreId>,
}

/// A kind of secret store. [`SecretBackendConfig`](crate::SecretBackendConfig) also says
/// which service or folder the host uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretBackendKind {
    /// The operating system's keychain.
    OsKeychain,
    /// Unencrypted files that only this user can read.
    PlaintextFile,
}
