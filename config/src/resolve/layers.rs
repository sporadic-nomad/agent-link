//! Merge saved selections before looking up an instance or consulting its model facts.
use super::*;

/// A role follows its current assignment. An explicit instance stays pinned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchTarget {
    /// Resolve through the host's role defaults and saved assignments.
    Role(RoleId),
    /// Use exactly this instance.
    Instance(InstanceId),
}

/// One host-supplied layer. Outer `None` means missing, `Some(None)` means null.
/// Only the one-time layer interprets null as a reset.
#[derive(Clone, Default)]
pub struct LaunchPatch {
    /// Resetting the selection returns to the request's original target.
    pub instance_id: Option<Option<InstanceId>>,
    /// Always replaces both the model and its effort. Resetting uses the selected
    /// instance's own choice.
    pub model_choice: Option<Option<ModelChoice>>,
    /// An exact subset. An empty subset disables every server.
    pub mcp_servers: Option<Option<Vec<McpServerId>>>,
}

/// Application-neutral launch changes in increasing order of precedence.
#[derive(Default, Clone, Copy)]
pub struct LaunchOverrides<'a> {
    /// Earlier saved layers first. A null saved field inherits.
    pub saved: &'a [LaunchPatch],
    /// Optional final changes for this invocation.
    pub once: Option<&'a LaunchPatch>,
}

/// A selection change discards even invalid earlier overrides. Only the surviving
/// layers should be checked against the selected instance's profile and status.
pub(super) fn select<'a>(
    base: LaunchTarget,
    changes: LaunchOverrides<'a>,
) -> (LaunchTarget, Vec<(&'a LaunchPatch, bool)>) {
    let mut target = base.clone();
    let mut retained = Vec::new();
    for (layer, once) in changes
        .saved
        .iter()
        .map(|l| (l, false))
        .chain(changes.once.map(|l| (l, true)))
    {
        let selection = match &layer.instance_id {
            Some(Some(id)) => Some(LaunchTarget::Instance(id.clone())),
            Some(None) if once => Some(base.clone()),
            _ => None,
        };
        if let Some(new) = selection.filter(|new| new != &target) {
            target = new;
            retained.clear();
        }
        retained.push((layer, once));
    }
    (target, retained)
}

/// The model, effort and MCP subset for one launch.
pub(super) struct Choices {
    pub model: Option<agent_link::agent::ModelChoice>,
    /// It's the instance's own, so a preview can offer to remove it.
    pub is_instance: bool,
    /// The last layer's exact subset. `None` means every server that's on for the instance.
    pub servers: Option<Vec<McpServerId>>,
}

/// The last choice wins as a whole, so an effort is only ever used with the model that it
/// was chosen with.
pub(super) fn choices(
    instance: &AgentInstanceConfig,
    layers: &[(&LaunchPatch, bool)],
    status: &LaunchStatus,
    driver: &DriverDescriptor,
    support: &TransportSupport,
) -> Result<Choices, ResolveError> {
    let mut chosen = None;
    let mut servers = None;
    for &(layer, once) in layers {
        if let Some(value) = layer.model_choice.as_ref().filter(|v| once || v.is_some()) {
            chosen = value.as_ref();
        }
        if let Some(value) = layer.mcp_servers.as_ref().filter(|v| once || v.is_some()) {
            servers = value.as_ref();
        }
    }
    let servers = servers.cloned();
    let is_instance = chosen.is_none();
    let mut choice = chosen.or(instance.model_choice.as_ref()).cloned();
    if let Some(ModelChoice { model, effort }) = &mut choice {
        let offered = |e: &String| support.efforts.contains(e);
        // An instance's own choice may also serve a different transport. A layer's choice
        // still has to work as a whole on the transport the caller actually requested.
        if is_instance {
            effort.take_if(|e| !offered(e) && driver.offers_effort(e));
        }
        let known = status.model_efforts.get(model);
        if let Some(e) = effort {
            if !offered(e) || known.is_some_and(|v| !v.contains(e)) {
                return Err(ResolveError::UnsupportedEffort);
            }
        }
    }
    // After the effort's check, so one that no transport accepts still stops the launch.
    if is_instance && !support.model && driver.offers_model() {
        choice = None;
    }
    if let Some(ModelChoice { model, .. }) = &choice {
        if !support.model || !is_launchable_model(model) {
            return Err(ResolveError::UnsupportedModel);
        }
    }
    Ok(Choices {
        model: choice.map(Into::into),
        is_instance,
        servers,
    })
}

/// Whether a launch can pass this model name. Changes that save a model check it too, so
/// that a saved choice can't stop every launch of its instance.
pub(crate) fn is_launchable_model(model: &str) -> bool {
    crate::check::check_value(model).is_ok()
        && !model.trim().is_empty()
        && !model.starts_with('-')
        && !model.chars().any(char::is_control)
}
