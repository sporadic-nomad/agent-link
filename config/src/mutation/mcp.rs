//! What the MCP changes do to a copy of the settings. Like the others, each checks only what
//! it changes, and the whole document is checked afterwards.
//!
//! A server's own rules and `agent-link`'s shared limits refuse a save. One agent's own
//! rules never do: resolutions report those for each instance.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::apply::{Change, new_value};
use super::{
    ChangeProblem, McpTransportChange, McpValueChange, MissingItem, MutationError, ValueChange,
};
use crate::check::{
    InvalidSettings, SettingsPlace, SettingsProblem, check_server, check_text_json,
};
use crate::id::{InstanceId, McpServerId};
use crate::instance::NamedValue;
use crate::settings::{McpServerConfig, McpTransport};

type Result<T = (), E = MutationError> = std::result::Result<T, E>;

fn place(id: &McpServerId, field: &'static str) -> SettingsPlace {
    SettingsPlace::McpServer {
        id: id.clone(),
        field,
    }
}

fn invalid(id: &McpServerId, field: &'static str, problem: SettingsProblem) -> MutationError {
    let place = place(id, field);
    MutationError::Invalid(InvalidSettings { place, problem })
}

fn rejected(id: &McpServerId, field: &'static str, problem: ChangeProblem) -> MutationError {
    let place = place(id, field);
    MutationError::Rejected { place, problem }
}

/// A server's variables or headers, as a change sees them.
struct Values<'a> {
    id: &'a McpServerId,
    field: &'static str,
    /// The saved entries of the same kind, which changes can keep or rename.
    saved: &'a [NamedValue],
    /// Whether an HTTP server's scheme, host or port changes.
    new_origin: bool,
}

impl Change<'_> {
    pub(super) fn upsert_mcp_server(
        &mut self,
        server_id: Option<McpServerId>,
        display_name: String,
        enabled: bool,
        transport: McpTransportChange,
    ) -> Result {
        let old = match &server_id {
            Some(id) => {
                let old = self.settings.mcp_servers.get(id);
                Some(
                    old.ok_or(MutationError::NotFound(MissingItem::McpServer))?
                        .clone(),
                )
            }
            None => None,
        };
        let id = match server_id {
            Some(id) => id,
            None => self.new_server_id()?,
        };
        let old = old.map(|old| old.transport);
        let transport = match transport {
            McpTransportChange::Stdio {
                executable,
                args,
                environment,
            } => {
                let saved = match &old {
                    Some(McpTransport::Stdio { environment, .. }) => environment.as_slice(),
                    _ => &[],
                };
                let field = "environment";
                let values = Values {
                    id: &id,
                    field,
                    saved,
                    new_origin: false,
                };
                let environment = self.values(values, environment)?;
                McpTransport::Stdio {
                    executable,
                    args,
                    environment,
                }
            }
            McpTransportChange::Http { url, headers } => {
                let (saved, new_origin) = match &old {
                    Some(McpTransport::Http { url: old, headers }) => {
                        (headers.as_slice(), !crate::mcp::same_origin(old, &url))
                    }
                    _ => (&[][..], false),
                };
                let values = Values {
                    id: &id,
                    field: "headers",
                    saved,
                    new_origin,
                };
                let headers = self.values(values, headers)?;
                McpTransport::Http { url, headers }
            }
        };
        let server = McpServerConfig {
            display_name,
            enabled,
            transport,
        };
        check_server(&server).map_err(|(field, problem)| invalid(&id, field, problem))?;
        let is_new = old.is_none();
        // New secret values count, because they're known now. Kept ones are checked again
        // at each launch.
        let pending: BTreeMap<_, _> = self
            .writes
            .iter()
            .map(|write| (&write.reference.id, write.value.expose()))
            .collect();
        crate::mcp::check_edit(&self.settings, &id, &server, &pending)?;
        self.settings.mcp_servers.insert(id.clone(), server);
        if is_new {
            self.created_mcp_server = Some(id);
        }
        Ok(())
    }

    /// A random ID that no server has. Like an account's, it's never used again.
    fn new_server_id(&self) -> Result<McpServerId> {
        let bits = (self.account_ids)().ok_or(MutationError::RandomUnavailable)?;
        let id = crate::mcp::new_id(bits);
        if self.settings.mcp_servers.contains_key(&id) {
            return Err(MutationError::RandomUnavailable);
        }
        Ok(id)
    }

    /// The new entries, in their order. Secrets follow the same rules as an instance's
    /// variables, and new values are written before the save.
    fn values(
        &mut self,
        values: Values<'_>,
        changes: Vec<McpValueChange>,
    ) -> Result<Vec<NamedValue>> {
        let Values {
            id,
            field,
            saved,
            new_origin,
        } = values;
        let store = &self.host.config().secret_backend;
        let mut linked = BTreeSet::new();
        let mut entries = Vec::new();
        for change in changes {
            let McpValueChange {
                name,
                previous_name,
                secret,
                value,
            } = change;
            let keeps = matches!(value, ValueChange::Keep {});
            let link = previous_name.or_else(|| keeps.then(|| name.clone()));
            let old = match link {
                Some(link) => {
                    let found = saved.iter().position(|entry| entry.name == link);
                    let found = found.ok_or(MutationError::NotFound(MissingItem::McpValue))?;
                    if !linked.insert(found) {
                        return Err(rejected(id, field, ChangeProblem::RepeatedPreviousName));
                    }
                    Some(saved[found].value.clone())
                }
                None => None,
            };
            // Including a plain value that moves to the store: it was sent to the old one.
            if new_origin && secret && keeps {
                return Err(rejected(id, field, ChangeProblem::NewOrigin));
            }
            let check = |value: &Value| {
                check_text_json(value).map_err(|problem| invalid(id, field, problem))?;
                // A secret's value can't be checked when the document is.
                let text = value.as_str().unwrap_or_default();
                if field == "headers" && text.contains(['\r', '\n']) {
                    return Err(invalid(id, field, SettingsProblem::LineBreak));
                }
                Ok(())
            };
            let blank = || invalid(id, field, SettingsProblem::Blank);
            let (value, write) = new_value(old, value, secret, store, check, blank)?;
            let value =
                value.ok_or_else(|| rejected(id, field, ChangeProblem::SecretNeedsValue))?;
            entries.push(NamedValue::new(name, value));
            self.writes.extend(write);
        }
        Ok(entries)
    }

    /// Also turns it on again for every instance, even ones whose driver isn't known.
    pub(super) fn remove_mcp_server(&mut self, id: &McpServerId) -> Result {
        let removed = self.settings.mcp_servers.remove(id);
        removed.ok_or(MutationError::NotFound(MissingItem::McpServer))?;
        for instance in self.settings.instances.values_mut() {
            instance.disabled_mcp_servers.remove(id);
        }
        Ok(())
    }

    /// Any instance can have the setting, even if its agent has no MCP support.
    pub(super) fn set_mcp_enabled(
        &mut self,
        instance: &InstanceId,
        id: &McpServerId,
        enabled: bool,
    ) -> Result {
        let has_server = self.settings.mcp_servers.contains_key(id);
        let (_, instance) = self.instance(instance)?;
        if !has_server {
            return Err(MutationError::NotFound(MissingItem::McpServer));
        }
        if enabled {
            instance.disabled_mcp_servers.remove(id);
        } else {
            instance.disabled_mcp_servers.insert(id.clone());
        }
        Ok(())
    }
}
