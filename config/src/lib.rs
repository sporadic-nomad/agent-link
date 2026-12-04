//! Agent settings for applications built on [`agent_link`].
//!
//! For now, this crate describes agents, checks the host's configuration, and loads and
//! changes the saved settings. It stores versioned secrets and resolves launches without starting a process.
//!
//! - [`DriverRegistry`] describes each agent: what it supports on each [`Transport`], how to
//!   sign in, whether extra accounts are possible, and its own form fields
//!   ([`FieldDescriptor`]). Most of this comes from its
//!   [`AgentProfile`](agent_link::agent::AgentProfile), and a [`Driver`] adds the rest. A
//!   UI can build the whole form from a [`DriverDescriptor`], without knowing the agent.
//! - [`Host`] checks an application's [roles](RoleDescriptor), accounts folder and secret
//!   store before anything uses them. **The application chooses all of these.** This crate
//!   has no roles of its own.
//! - [`SettingsStore`] loads [`AgentSettings`] from the host's [`SettingsRepository`],
//!   which several engines can share. It saves the defaults on a first start, and upgrades
//!   settings from older releases. **Settings that are damaged, or from a newer release, are
//!   [locked](LockedSettings) and never replaced.** Every load, upgrade and save follows the
//!   same [rules](AgentSettings::check). A driver's own rules, such as which values its
//!   fields accept, never lock settings. They're for changes and launches, and
//!   [`driver_problems`](AgentInstanceConfig::driver_problems) names each setting that
//!   breaks one.
//! - [`SettingsStore::mutate`] makes one [change](SettingsMutation) and saves it, unless
//!   another engine has changed the settings since the user saw them. **A change checks
//!   only what it changes**, so saved problems can be fixed one at a time.
//!   It creates the folder of each new
//!   account just before the save, and keeps it even if the save fails.
//! - Secret changes reserve a fresh ID, write through the serialized [`SecretStore`]
//!   worker, then commit the reference and journal together. Call
//!   [`SettingsStore::start_secret_recovery`] at host startup to reclaim crash leftovers.
//!   The optional `keychain` feature enables macOS Keychain. Plaintext requires an
//!   explicitly configured directory.
//! - [`resolve`] applies saved and one-time choices to one selected instance. The result
//!   carries a [`ConversationBinding`], a launch fingerprint, a record and a redacted
//!   preview.
//! - [`SettingsStore::materialize`] uses that resolution immediately before a launch.
//!   It checks the account, reads its versioned secrets and finds the exact executable and
//!   PATH. [`MaterializedLaunch`] owns the inputs for the selected action.
//! - [`StatusCoordinator`] checks enabled instances on explicit triggers and shares three
//!   workers between status and model actions. The repository caches successes and typed
//!   lookup failures. [`reconcile`] identifies which settings changes affect launches.
//! - [`SnapshotPublisher`] gives a settings UI everything it shows, as one versioned
//!   [`AgentSettingsSnapshot`]. [`StatusCoordinator::observe`] reads its settings and checks
//!   together. They never have the value of a known secret, and locked ones have no
//!   settings. **A plain value in a field that this version doesn't know is shown, so
//!   never log a snapshot.** That's a deliberate decision for v1.
//!   [`MutationResponse`] and [`AgentSettingsError`] are the other responses.
//! - [`account_decision`] decides which CLI versions allow extra accounts. **Use it for
//!   every later action too**, because a new version can have a known problem. It never
//!   blocks main accounts, finding the program or checking its version.
//!
//! This crate's errors never repeat labels, paths, values or invalid IDs, and `Debug` output
//! hides saved values. **Serde's errors can repeat values, even secrets** that are in the
//! wrong place. If you read any of these types yourself, never log or return its errors. A
//! load doesn't, and neither does [`MutationRequest::from_json`].
//!
//! ```
//! use agent_link_config::{
//!     DriverRegistry, Host, HostConfig, InstanceId, RoleDefault, RoleDescriptor, RoleId,
//!     SecretBackendConfig, Transport,
//! };
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let writer = RoleId::new("writer")?;
//! let claude = InstanceId::new("claude")?;
//! let roles = vec![
//!     RoleDescriptor::new(writer.clone(), "Writer", RoleDefault::Instance(claude)),
//!     // Uses the same agent as the writer until it's assigned one.
//!     RoleDescriptor::new(
//!         RoleId::new("reviewer")?,
//!         "Reviewer",
//!         RoleDefault::FollowRole(writer),
//!     ),
//! ];
//! let data = std::env::temp_dir().join("example-app");
//! let secrets = SecretBackendConfig::OsKeychain {
//!     service: "example-app".into(),
//! };
//! let config = HostConfig::new(roles, data.join("accounts"), secrets);
//! let host = Host::new(config, DriverRegistry::builtin())?;
//!
//! let cursor = host.drivers().get("cursor").expect("a built-in driver");
//! assert!(cursor.untested && cursor.transport(Transport::AppSession).is_none());
//! # Ok(())
//! # }
//! ```

#![warn(missing_docs)]

/// Runs the README's example as a doc test.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

mod accounts;
mod check;
mod driver;
mod driver_check;
mod field;
mod host;
mod id;
mod instance;
mod materialize;
mod mcp;
mod mutation;
mod opencode;
mod reconcile;
mod repository;
mod resolve;
mod secret_worker;
mod secrets;
mod settings;
mod snapshot;
mod status;
mod store;
mod version;

pub use accounts::{AccountAction, AccountBlock, AccountDecision, FolderProblem, account_decision};
pub use check::{
    InvalidSettings, MAX_DOCUMENT_BYTES, MAX_ENVIRONMENT, MAX_INSTANCES, MAX_MCP_SERVERS,
    MAX_VALUE_BYTES, MAX_VALUE_DEPTH, SettingsPlace, SettingsProblem,
};

pub use driver::{
    Driver, DriverDescriptor, DriverError, DriverRegistry, Platform, SignInSupport, Transport,
    TransportSupport,
};
pub use driver_check::{DriverProblem, DriverSetting};
pub use field::{
    FieldControl, FieldDescriptor, FieldProblem, FieldTarget, SelectOption, TextFormat,
    VisibilityRule,
};
pub use host::{Host, HostConfig, HostError, RoleDefault, RoleDescriptor, SecretBackendConfig};
pub use id::{InstanceId, InvalidId, MAX_DRIVER_ID, McpServerId, RoleId, SecretId, SecretStoreId};
pub use instance::{
    AgentInstanceConfig, ModelChoice, NamedValue, SecretBackendKind, SecretRef, StoredValue,
};
pub use materialize::{
    LaunchAction, LaunchContext, MaterializeError, MaterializedLaunch, PreparedModels,
    PreparedStatus, ProgramIdentity, StatusResult, TerminalLaunch, TerminalTrust,
};
pub use mutation::{
    ChangeProblem, McpTransportChange, McpValueChange, MissingItem, MutationContext, MutationError,
    MutationOutcome, MutationRequest, RefreshRequest, SettingsMutation, ValueChange,
};
pub use repository::{
    CleanupClaim, CleanupScope, CommitOutcome, RepositoryError, ReserveError, SettingsCommit,
    SettingsRepository, StoredSettings,
};
pub use resolve::{
    ArgumentProblem, ArgvChip, ChipRemoval, ConversationBinding, LaunchOverrides, LaunchPatch,
    LaunchPreview, LaunchRecord, LaunchStatus, LaunchTarget, ResolveError, ResolvedLaunch,
    instance_binding, resolve, resolve_pinned,
};
pub use settings::{AgentSettings, McpServerConfig, McpTransport, SCHEMA_VERSION};
pub use snapshot::*;
pub use store::{
    LoadError, LoadedSettings, LockReason, LockedSettings, SettingsStore, UpgradeStep,
};

pub use secret_worker::{SecretClock, SystemSecretClock};
pub use secrets::{SecretDeletion, SecretError, SecretStore, SecretValue};

pub use reconcile::{InstanceChanges, reconcile, reconcile_with_drivers};
pub use status::*;
