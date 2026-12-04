//! MCP servers as `agent-link` sees them. Saves check the limits that every backend shares,
//! resolutions check the selected backend's own rules, and launches check both again with
//! the secret values. Every rule comes from `agent-link`'s pure checks, never a copy.
//!
//! Agents see a server's `display_name`, never its ID. IDs are random and never reused.

use std::collections::{BTreeMap, BTreeSet};

use agent_link::agent::AgentProfile;
use agent_link::tools::{AgentTools, McpBackend, McpServer, ToolPart, ToolRule, ToolTransport};

use crate::check::{InvalidSettings, SettingsPlace, SettingsProblem};
use crate::id::{McpServerId, SecretId};
use crate::instance::{AgentInstanceConfig, NamedValue, SecretRef, StoredValue};
use crate::settings::{AgentSettings, McpServerConfig, McpTransport};
use crate::{SecretError, Transport};

/// The servers that one launch attaches, and how. Secret values are still references.
#[derive(Clone)]
pub(crate) struct McpLaunch {
    pub backend: McpBackend,
    /// In ID order, which is also the order of the record's IDs.
    pub servers: Vec<(McpServerId, McpServerConfig)>,
}

/// The tool transport that a launch uses.
pub(crate) fn tool_transport(transport: Transport) -> ToolTransport {
    match transport {
        Transport::AppSession => ToolTransport::Rpc,
        Transport::Terminal => ToolTransport::Pty,
    }
}

/// The profile's MCP mapping for this transport, if it has one.
pub(crate) fn backend(profile: &dyn AgentProfile, transport: Transport) -> Option<McpBackend> {
    profile.mcp_backend(tool_transport(transport))
}

/// A new server's ID, from 64 random bits. Like an account's, it's never used again.
pub(crate) fn new_id(bits: u64) -> McpServerId {
    McpServerId::new(format!("mcp_{bits:016x}")).expect("a valid ID")
}

/// Whether two addresses have the same scheme, host and port, after parsing them, so that
/// `https://Example.com:443` is the same as `https://example.com`. Anything that can't be
/// parsed is a different origin.
pub(crate) fn same_origin(old: &str, new: &str) -> bool {
    match (url::Url::parse(old), url::Url::parse(new)) {
        (Ok(old), Ok(new)) => old.origin().is_tuple() && old.origin() == new.origin(),
        _ => false,
    }
}

/// What a secret's value is when building tools: `Some` uses that text, and `None` leaves
/// the entry out.
type SecretText<'a, E> = &'a mut dyn FnMut(&SecretRef) -> Result<Option<String>, E>;

/// Builds `agent-link`'s tools, with each server's name as agents see it.
fn tools<'a, E>(
    servers: impl IntoIterator<Item = &'a McpServerConfig>,
    secret: SecretText<'_, E>,
) -> Result<AgentTools, E> {
    let mut tools = AgentTools::new();
    for server in servers {
        let name = server.display_name.as_str();
        let mut values = |entries: &[NamedValue]| -> Result<Vec<_>, E> {
            let mut known = Vec::new();
            for entry in entries {
                let text = match &entry.value {
                    // The document's rules make it text.
                    StoredValue::Plain { value } => value.as_str().map(String::from),
                    StoredValue::Secret { reference } => secret(reference)?,
                };
                known.extend(text.map(|text| (entry.name.clone(), text)));
            }
            Ok(known)
        };
        let built = match &server.transport {
            McpTransport::Stdio {
                executable,
                args,
                environment,
            } => {
                let built = McpServer::stdio(name, executable);
                let built = args.iter().fold(built, |built, arg| built.arg(arg));
                let pairs = values(environment)?.into_iter();
                pairs.fold(built, |built, (key, value)| built.env(key, value))
            }
            McpTransport::Http { url, headers } => {
                let pairs = values(headers)?.into_iter();
                let built = McpServer::http(name, url);
                pairs.fold(built, |built, (key, value)| built.header(key, value))
            }
        };
        tools = tools.with_mcp(built);
    }
    Ok(tools)
}

/// Checks every server in the document against the limits that every backend shares, as
/// one group, so that any instance can attach any of them. A secret's value is empty,
/// unless `pending` has it because this change sets it. **Only a launch knows the others.**
pub(crate) fn check_shared(
    settings: &AgentSettings,
    pending: &BTreeMap<&SecretId, &str>,
) -> Result<(), InvalidSettings> {
    let mut secret = |reference: &SecretRef| {
        let known = pending.get(&reference.id).copied().unwrap_or_default();
        Ok::<_, ()>(Some(known.to_owned()))
    };
    let tools = tools(settings.mcp_servers.values(), &mut secret).expect("never fails");
    let Err(problem) = tools.check() else {
        return Ok(());
    };
    let ids: Vec<_> = settings.mcp_servers.keys().collect();
    let server = problem.server.and_then(|index| ids.get(index));
    let (field, why) = settings_problem(problem.part, problem.rule);
    // Too many servers is about the whole document, as its own rule is.
    let whole = (problem.part, problem.rule) == (ToolPart::Tools, ToolRule::TooMany);
    let place = match server {
        Some(&id) if !whole => SettingsPlace::McpServer {
            id: id.clone(),
            field,
        },
        _ => SettingsPlace::Document,
    };
    Err(InvalidSettings {
        place,
        problem: why,
    })
}

/// The saved field and document problem for one of `agent-link`'s.
fn settings_problem(part: ToolPart, rule: ToolRule) -> (&'static str, SettingsProblem) {
    use SettingsProblem as P;
    let field = match part {
        ToolPart::Name => "display_name",
        ToolPart::Executable => "executable",
        ToolPart::Url => "url",
        ToolPart::Args => "args",
        ToolPart::Environment => "environment",
        ToolPart::Headers => "headers",
        _ => "transport",
    };
    let problem = match (part, rule) {
        (_, ToolRule::TooLarge) => return ("transport", P::TooLarge),
        (_, ToolRule::TooMany) => P::TooMany,
        (_, ToolRule::Nul) => P::Nul,
        (_, ToolRule::Duplicate) => P::Duplicate,
        (_, ToolRule::Reserved) => P::Reserved,
        (_, ToolRule::ControlCharacter) => P::ControlCharacter,
        (ToolPart::Name, _) => P::InvalidServerName,
        (ToolPart::Executable, _) => P::InvalidProgram,
        (ToolPart::Url, _) => P::InvalidUrl,
        (ToolPart::Environment | ToolPart::Headers, ToolRule::Invalid) => P::InvalidName,
        _ => P::McpLimit,
    };
    (field, problem)
}

/// The servers that an instance's launch on `transport` attaches: an exact subset, or
/// every one that's on for it. Checks the backend's own rules without secret values, so
/// only values that are saved in the document can conflict here.
pub(crate) fn select(
    settings: &AgentSettings,
    instance: &AgentInstanceConfig,
    backend: Option<McpBackend>,
    requested: Option<&[McpServerId]>,
) -> Result<Option<McpLaunch>, crate::ResolveError> {
    use crate::ResolveError as E;
    let Some(backend) = backend else {
        if requested.is_some_and(|ids| !ids.is_empty()) {
            return Err(E::UnsupportedMcp);
        }
        return Ok(None);
    };
    let ids: BTreeSet<&McpServerId> = match requested {
        Some(ids) => {
            for id in ids {
                if !settings.mcp_servers.contains_key(id) {
                    return Err(E::MissingMcpServer(id.clone()));
                }
                if !is_on(settings, instance, id) {
                    return Err(E::DisabledMcpServer(id.clone()));
                }
            }
            ids.iter().collect()
        }
        None => enabled(settings, instance).collect(),
    };
    if ids.is_empty() {
        return Ok(None);
    }
    let servers: Vec<_> = ids
        .into_iter()
        .map(|id| (id.clone(), settings.mcp_servers[id].clone()))
        .collect();
    conflicts(&servers, backend).map_err(E::McpConflict)?;
    Ok(Some(McpLaunch { backend, servers }))
}

fn is_on(settings: &AgentSettings, instance: &AgentInstanceConfig, id: &McpServerId) -> bool {
    let server = settings.mcp_servers.get(id);
    server.is_some_and(|server| server.enabled) && !instance.disabled_mcp_servers.contains(id)
}

/// Every server that's on for the instance.
pub(crate) fn enabled<'a>(
    settings: &'a AgentSettings,
    instance: &'a AgentInstanceConfig,
) -> impl Iterator<Item = &'a McpServerId> {
    let ids = settings.mcp_servers.keys();
    ids.filter(|id| is_on(settings, instance, id))
}

/// The backend's own rules, with secret entries left out because their values aren't
/// known. Returns the servers that conflict.
pub(crate) fn conflicts(
    servers: &[(McpServerId, McpServerConfig)],
    backend: McpBackend,
) -> Result<(), Vec<McpServerId>> {
    let mut omit = |_: &SecretRef| Ok::<_, ()>(None);
    let configs = servers.iter().map(|(_, server)| server);
    let tools = tools(configs, &mut omit).expect("never fails");
    match tools.check_backend(Some(backend)) {
        Ok(()) => Ok(()),
        Err(conflict) => Err(named(servers, &conflict.servers)),
    }
}

/// The IDs at these positions, in ID order.
fn named(servers: &[(McpServerId, McpServerConfig)], positions: &[usize]) -> Vec<McpServerId> {
    let ids = positions.iter().filter_map(|&at| servers.get(at));
    let ids: BTreeSet<_> = ids.map(|(id, _)| id.clone()).collect();
    if ids.is_empty() {
        servers.iter().map(|(id, _)| id.clone()).collect()
    } else {
        ids.into_iter().collect()
    }
}

/// Why a launch can't attach its servers, once their secret values are known.
pub(crate) enum LaunchProblem {
    Secret(SecretError),
    /// These servers break a shared limit or the backend's own rules.
    Conflict(Vec<McpServerId>),
}

/// The tools for one launch, with every secret value, checked again as a whole. **Never
/// show or log them.**
pub(crate) fn launch_tools(
    launch: &McpLaunch,
    mut read: impl FnMut(&SecretRef) -> Result<String, SecretError>,
) -> Result<AgentTools, LaunchProblem> {
    let mut secret = |reference: &SecretRef| match read(reference) {
        Ok(text) if text.is_empty() => Err(SecretError::Missing),
        Ok(text) => Ok(Some(text)),
        Err(error) => Err(error),
    };
    let configs = launch.servers.iter().map(|(_, server)| server);
    let tools = tools(configs, &mut secret).map_err(LaunchProblem::Secret)?;
    if let Err(problem) = tools.check() {
        let at: Vec<_> = problem.server.into_iter().collect();
        return Err(LaunchProblem::Conflict(named(&launch.servers, &at)));
    }
    if let Err(conflict) = tools.check_backend(Some(launch.backend)) {
        let ids = named(&launch.servers, &conflict.servers);
        return Err(LaunchProblem::Conflict(ids));
    }
    Ok(tools)
}
