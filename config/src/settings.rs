//! The whole settings document, as it's saved. `check.rs` has its rules, and `store.rs`
//! loads it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::check::{self, InvalidSettings};
use crate::driver::DriverRegistry;
use crate::host::{Host, RoleDefault};
use crate::id::{InstanceId, McpServerId, RoleId};
use crate::instance::{AgentInstanceConfig, NamedValue, SecretRef, StoredValue};
use crate::store;

/// The document version that this release reads and saves. Older ones are upgraded, and
/// newer ones are locked.
///
/// **Any change to the saved types needs a new version**, with a step to upgrade the one
/// before. So does any change to a rule of [`check`](AgentSettings::check), **stricter or
/// looser**. Its step can do nothing. Without a new version, an older release would treat
/// settings that follow a looser rule as damaged. A driver's own rules never need one.
pub const SCHEMA_VERSION: u32 = store::current_version(store::UPGRADES);

/// Every agent setting that the operator chose. The fields can be changed freely, but only
/// a document that passes [`check`](Self::check) can be saved.
///
/// `Debug` shows IDs, but hides everything that could be private.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSettings {
    /// Always [`SCHEMA_VERSION`] after loading.
    pub schema_version: u32,
    /// Only the roles that were assigned. Others use the host's defaults, so use
    /// [`instance_for`](Self::instance_for). Roles that the host doesn't have are kept.
    pub roles: BTreeMap<RoleId, InstanceId>,
    /// Every instance. After loading, this includes one for each registered driver. Ones
    /// for drivers that this version doesn't know are kept.
    pub instances: BTreeMap<InstanceId, AgentInstanceConfig>,
    /// The MCP servers. Their own rules and `agent-link`'s shared limits are checked here,
    /// without secret values. Resolving a launch only selects them. Each backend's own
    /// rules are shown in the snapshot without secret values, and checked with them when a
    /// session or terminal is materialized, so a conflict never stops another action.
    pub mcp_servers: BTreeMap<McpServerId, McpServerConfig>,
}

impl AgentSettings {
    /// The settings for a first start: each driver's built-in instance, and no assigned
    /// roles.
    pub fn new(drivers: &DriverRegistry) -> Self {
        let mut settings = Self {
            schema_version: SCHEMA_VERSION,
            roles: BTreeMap::new(),
            instances: BTreeMap::new(),
            mcp_servers: BTreeMap::new(),
        };
        settings.add_builtins(drivers);
        settings
    }

    /// Adds the built-in instance of each driver that doesn't have one, and returns their
    /// IDs.
    pub(crate) fn add_builtins(&mut self, drivers: &DriverRegistry) -> BTreeSet<InstanceId> {
        let mut added = BTreeSet::new();
        for driver in drivers.descriptors() {
            let id = InstanceId::new(&driver.id).expect("registration checks driver IDs");
            if !self.instances.contains_key(&id) {
                let instance = AgentInstanceConfig::new(&driver.id);
                self.instances.insert(id.clone(), instance);
                added.insert(id);
            }
        }
        added
    }

    /// Every secret that the document uses, including MCP servers' and unknown drivers'.
    pub(crate) fn secrets(&self) -> BTreeSet<&SecretRef> {
        let instances = self.instances.values();
        let variables = instances.clone().flat_map(|it| &it.environment);
        let servers = self.mcp_servers.values();
        let servers = servers.flat_map(|server| match &server.transport {
            McpTransport::Stdio { environment, .. } => environment,
            McpTransport::Http { headers, .. } => headers,
        });
        let named = variables.chain(servers).map(|entry| &entry.value);
        let fields = instances.flat_map(|it| it.driver_fields.values());
        let secrets = named.chain(fields).filter_map(|value| match value {
            StoredValue::Secret { reference } => Some(reference),
            StoredValue::Plain { .. } => None,
        });
        secrets.collect()
    }

    /// Checks the whole document, as every load, upgrade and save does. It doesn't look at
    /// any files or secrets.
    ///
    /// **It doesn't check the drivers' own rules**, because breaking one must not lock
    /// settings. Use the checks on [`AgentInstanceConfig`], such as
    /// [`check_field`](AgentInstanceConfig::check_field), when one setting changes. Before a
    /// launch, there must be no
    /// [`driver_problems`](AgentInstanceConfig::driver_problems), and app sessions also need
    /// [`check_app_sessions`](AgentInstanceConfig::check_app_sessions). When a variable is
    /// added or changed, also use [`check_name`](agent_link::final_env::check_name).
    ///
    /// MCP attachment rules apply when changing a server through
    /// [`SettingsStore::mutate`](crate::SettingsStore::mutate) and when starting a session
    /// or terminal. The document check accepts legacy MCP settings for repair.
    ///
    /// To save a change, use
    /// [`SettingsStore::json_to_save`](crate::SettingsStore::json_to_save) instead. It
    /// leaves out new drivers' unchanged instances, which can put this document over a limit.
    pub fn check(&self) -> Result<(), InvalidSettings> {
        check::to_json(self, &BTreeSet::new(), SCHEMA_VERSION).map(drop)
    }

    /// The instance that a role uses: the assigned one, or the host's default. A role that
    /// follows another one uses its current instance. `None` means that the host doesn't
    /// have this role.
    ///
    /// The instance can be disabled or unavailable, so check it before each launch, **and
    /// never use another one instead.**
    pub fn instance_for<'a>(&'a self, role: &RoleId, host: &'a Host) -> Option<&'a InstanceId> {
        let mut role = host.role(role)?;
        loop {
            match (self.roles.get(&role.id), &role.default) {
                (Some(assigned), _) => return Some(assigned),
                (None, RoleDefault::Instance(default)) => return Some(default),
                // `Host::new` checked that this ends, and that every role exists.
                (None, RoleDefault::FollowRole(follows)) => role = host.role(follows)?,
            }
        }
    }
}

/// An MCP server that agents can use. `Debug` hides everything that could be private.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerConfig {
    /// Its name, exactly as agents see it, so it follows `agent-link`'s rule for MCP server
    /// names. The ID is never shown to agents.
    pub display_name: String,
    /// Whether any agent can use it. Each instance can also turn it off for itself.
    pub enabled: bool,
    /// How agents connect to it.
    pub transport: McpTransport,
}

impl fmt::Debug for McpServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpServerConfig")
            .field("enabled", &self.enabled)
            .field("transport", &self.transport)
            .finish_non_exhaustive()
    }
}

/// How agents connect to an MCP server. `Debug` shows only which kind it is.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum McpTransport {
    /// The agent starts it.
    Stdio {
        /// Its program.
        executable: String,
        /// Its arguments, which can be blank.
        args: Vec<String>,
        /// Its variables, each with a different name.
        environment: Vec<NamedValue>,
    },
    /// The agent connects to its address.
    Http {
        /// Its address.
        url: String,
        /// Headers to send with each request.
        headers: Vec<NamedValue>,
    },
}

impl fmt::Debug for McpTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Stdio { .. } => "Stdio",
            Self::Http { .. } => "Http",
        })
    }
}
