//! Pure comparison used by both conversation retirement and background checks.
use crate::{AgentInstanceConfig, AgentSettings, DriverRegistry, InstanceId};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

/// Instance IDs affected by a settings save. Removed and disabled instances retire launches
/// but cannot be checked. Role reassignment affects selection on the host's next launch.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct InstanceChanges {
    /// Display name, color or offered custom models changed without affecting a launch.
    pub presentation: BTreeSet<InstanceId>,
    /// Retire cached launches made with the old inputs.
    pub launches: BTreeSet<InstanceId>,
    /// Recheck these enabled instances and consider refreshing their model lists.
    pub checks: BTreeSet<InstanceId>,
}

pub(crate) fn digest(value: impl Serialize) -> String {
    let bytes = serde_json::to_vec(&value).expect("fingerprint components have string map keys");
    format!("{:x}", Sha256::digest(bytes))
}

/// This projection is also part of the durable cache key. Keep secret references opaque.
pub(crate) fn input_key(
    settings: &AgentSettings,
    id: &InstanceId,
    drivers: &DriverRegistry,
) -> Option<String> {
    let instance = settings.instances.get(id)?;
    let AgentInstanceConfig {
        display_name: _,
        accent_color: _,
        custom_models: _,
        driver_id,
        enabled,
        program,
        config_dir,
        model_choice,
        extra_args,
        inherit_credentials,
        environment,
        driver_fields,
        disabled_mcp_servers,
    } = instance;
    let supports_mcp = instance
        .driver(drivers)
        .is_some_and(|d| d.transports.values().any(|t| t.mcp));
    let servers: Vec<_> = settings
        .mcp_servers
        .iter()
        .filter(|(id, s)| supports_mcp && s.enabled && !disabled_mcp_servers.contains(id))
        // Agents see the name, so renaming one changes their launches.
        .map(|(id, s)| (id, &s.display_name, &s.transport))
        .collect();
    Some(digest((
        "instance-v1",
        id,
        driver_id,
        enabled,
        program,
        config_dir,
        model_choice,
        extra_args,
        inherit_credentials,
        environment,
        driver_fields,
        servers,
    )))
}

/// Only extra accounts consult peer folders. Adding another reference to the same
/// folder leaves the set of paths to check unchanged.
fn peer_folders<'a>(settings: &'a AgentSettings, id: &InstanceId) -> BTreeSet<&'a Option<String>> {
    let Some(instance) = settings.instances.get(id) else {
        return BTreeSet::new();
    };
    settings
        .instances
        .iter()
        .filter(|(other, it)| {
            id.as_str() != instance.driver_id && *other != id && it.driver_id == instance.driver_id
        })
        .map(|(_, it)| &it.config_dir)
        .collect()
}

/// Compare saved inputs, including peer folder changes that affect an extra account.
pub fn reconcile(old: &AgentSettings, new: &AgentSettings) -> InstanceChanges {
    reconcile_with_drivers(old, new, &DriverRegistry::builtin())
}

/// Compare settings with the host's registered transport capabilities.
pub fn reconcile_with_drivers(
    old: &AgentSettings,
    new: &AgentSettings,
    drivers: &DriverRegistry,
) -> InstanceChanges {
    let mut changes = InstanceChanges::default();
    let ids: BTreeSet<_> = old.instances.keys().chain(new.instances.keys()).collect();
    for id in ids {
        if input_key(old, id, drivers) != input_key(new, id, drivers) {
            changes.launches.insert(id.clone());
            if new.instances.get(id).is_some_and(|it| it.enabled) {
                changes.checks.insert(id.clone());
            }
        } else {
            if new.instances.get(id).is_some_and(|it| it.enabled)
                && peer_folders(old, id) != peer_folders(new, id)
            {
                changes.checks.insert(id.clone());
            }
            if let (Some(a), Some(b)) = (old.instances.get(id), new.instances.get(id)) {
                if a.display_name != b.display_name
                    || a.accent_color != b.accent_color
                    || a.custom_models != b.custom_models
                {
                    changes.presentation.insert(id.clone());
                }
            }
        }
    }
    changes
}
