//! Pure comparison used by both conversation retirement and background checks.
use crate::{AgentInstanceConfig, AgentSettings, InstanceId};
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
/// Extra-account checks consult the folders of disabled peers and the default account.
pub(crate) fn input_key(settings: &AgentSettings, id: &InstanceId) -> Option<String> {
    let instance = settings.instances.get(id)?;
    let peers: Vec<_> = if id.as_str() != instance.driver_id {
        settings
            .instances
            .iter()
            .filter(|(other, it)| *other != id && it.driver_id == instance.driver_id)
            .map(|(_, it)| &it.config_dir)
            .collect()
    } else {
        Vec::new()
    };
    let AgentInstanceConfig {
        display_name: _,
        accent_color: _,
        custom_models: _,
        driver_id,
        enabled,
        program,
        config_dir,
        model,
        model_options,
        extra_args,
        inherit_credentials,
        environment,
        driver_fields,
        disabled_mcp_servers,
    } = instance;
    let servers: Vec<_> = settings
        .mcp_servers
        .iter()
        .filter(|(id, _)| !disabled_mcp_servers.contains(id))
        .collect();
    Some(digest((
        "instance-v1",
        id,
        driver_id,
        enabled,
        program,
        config_dir,
        model,
        model_options,
        extra_args,
        inherit_credentials,
        environment,
        driver_fields,
        disabled_mcp_servers,
        peers,
        servers,
    )))
}

/// Compare saved inputs, including peer folder changes that affect an extra account.
pub fn reconcile(old: &AgentSettings, new: &AgentSettings) -> InstanceChanges {
    let mut changes = InstanceChanges::default();
    let ids: BTreeSet<_> = old.instances.keys().chain(new.instances.keys()).collect();
    for id in ids {
        if input_key(old, id) != input_key(new, id) {
            changes.launches.insert(id.clone());
            if new.instances.get(id).is_some_and(|it| it.enabled) {
                changes.checks.insert(id.clone());
            }
        } else if old.instances.get(id) != new.instances.get(id) {
            changes.presentation.insert(id.clone());
        }
    }
    changes
}
