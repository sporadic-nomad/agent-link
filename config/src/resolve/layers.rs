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
    /// Resetting uses the selected instance's model.
    pub model: Option<Option<String>>,
    /// Resetting uses the selected instance's effort.
    pub effort: Option<Option<String>>,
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
    /// A premerged `once` patch carried its effort from before its final model choice.
    /// Ordered, unmerged layers already retain this information and use `false`.
    pub effort_inherited: bool,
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

/// A preview can only offer removal for a value coming from the instance itself.
pub(super) struct Choices {
    pub model: Option<ModelChoice>,
    pub instance_model: bool,
    pub instance_effort: bool,
}

/// Tracks the model an effort was chosen for. An effort deliberately set again with
/// (or after) a new model is explicit even if its text equals the previous effort.
pub(super) fn choices(
    instance: &AgentInstanceConfig,
    layers: &[(&LaunchPatch, bool)],
    status: &LaunchStatus,
    driver: &DriverDescriptor,
    support: &TransportSupport,
    effort_inherited: bool,
) -> Result<Choices, ResolveError> {
    let base_model = instance.model.as_ref();
    let base_effort = instance.model_options.get(crate::check::EFFORT);
    let mut model = base_model;
    let mut effort = base_effort;
    let mut servers = None;
    let mut instance_model = true;
    let mut instance_effort = true;
    for &(layer, once) in layers {
        let mut effort_model = model;
        if let Some(value) = layer.model.as_ref().filter(|v| once || v.is_some()) {
            model = value.as_ref().or(base_model);
            instance_model = value.is_none();
        }
        if let Some(value) = layer.effort.as_ref().filter(|v| once || v.is_some()) {
            effort = value.as_ref().or(base_effort);
            instance_effort = value.is_none();
            effort_model = if value.is_some() { model } else { base_model };
        }
        // Restoring both instance defaults restores their configured pairing. An
        // explicit choice of that same model still needs evidence to carry an effort.
        if instance_model && instance_effort {
            effort = base_effort;
            effort_model = base_model;
        }
        if let Some(previous) = effort {
            let known = model.and_then(|m| status.model_efforts.get(m));
            if (effort_model != model || (once && effort_inherited && !instance_effort))
                && !(support.efforts.contains(previous)
                    && known.is_some_and(|v| v.contains(previous)))
            {
                effort = None;
            }
        }
        if let Some(value) = layer.mcp_servers.as_ref().filter(|v| once || v.is_some()) {
            servers = value.as_ref();
        }
    }
    // Attachment support is off on every transport until the MCP admission checks exist.
    if servers.is_some_and(|ids| !ids.is_empty()) {
        return Err(ResolveError::UnsupportedMcp);
    }
    // Instance defaults may also serve a different transport. An explicit overlay
    // still has to work on the transport the caller actually requested.
    if instance_model && !support.model && driver.offers_model() {
        model = None;
    }
    if instance_effort
        && effort.is_some_and(|e| !support.efforts.contains(e) && driver.offers_effort(e))
    {
        effort = None;
    }
    let known = model.and_then(|m| status.model_efforts.get(m));
    if let Some(e) = effort {
        if model.is_none() || !support.efforts.contains(e) || known.is_some_and(|v| !v.contains(e))
        {
            return Err(ResolveError::UnsupportedEffort);
        }
    }
    if let Some(model) = model {
        if !support.model
            || crate::check::check_value(model).is_err()
            || model.trim().is_empty()
            || model.starts_with('-')
            || model.chars().any(char::is_control)
        {
            return Err(ResolveError::UnsupportedModel);
        }
    }
    let choice = model.map(|model| {
        let mut choice = ModelChoice::new(model);
        choice.effort = effort.cloned();
        choice
    });
    Ok(Choices {
        model: choice,
        instance_model,
        instance_effort,
    })
}
