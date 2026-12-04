//! MCP servers as `agent-link` sees them. Saves check the limits that every backend shares.
//! Snapshots show each instance's conflicts with its backend's own rules, without secret
//! values. Sessions and terminals check both again with the values, so a conflict never
//! stops a status check, a model lookup or a sign-in. Every rule comes from `agent-link`'s
//! pure checks, never a copy.
//!
//! Agents see a server's `display_name`, never its ID. IDs are random and never reused.

use std::collections::{BTreeMap, BTreeSet};

use agent_link::agent::AgentProfile;
use agent_link::env::same_key;
use agent_link::tools::{
    AgentTools, MAX_CONFIGURATION_BYTES, McpBackend, McpServer, ToolPart, ToolRule, ToolTransport,
};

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

/// The profile's MCP mapping for this transport, if it has one. ACP sends servers in its
/// session requests, which a terminal never makes, so a terminal never has that one.
pub(crate) fn backend(profile: &dyn AgentProfile, transport: Transport) -> Option<McpBackend> {
    let backend = profile.mcp_backend(tool_transport(transport));
    backend.filter(|&backend| transport == Transport::AppSession || backend != McpBackend::Acp)
}

/// Whether the launch itself decides this variable, whatever the instance's settings: the
/// profile refuses it, or it's `PATH`, the home folder, the config folder, a login, a key,
/// a route, or one that every launch sets.
pub(crate) fn managed_by_launch(profile: &dyn AgentProfile, name: &str) -> bool {
    let lists = [
        crate::field::HOME_ENV,
        profile.login_storage_env(),
        profile.api_key_env(),
        profile.routing_env(),
        profile.managed_launch_env(),
    ];
    let names = lists.into_iter().flatten().copied().chain(["PATH"]);
    let mut names = names.chain(profile.config_dir_env());
    names.any(|managed| same_key(managed.as_ref(), name.as_ref()))
        || profile.check_user_env(name).is_err()
}

/// The variables that the backend sets in the agent's own process, with their server's
/// position. Only Codex does, for a stdio server's variables, so one that the launch
/// manages would change the agent itself, such as its config folder.
fn forwarded(
    servers: &[(McpServerId, McpServerConfig)],
    backend: McpBackend,
) -> impl Iterator<Item = (usize, &str)> {
    let servers = servers.iter().enumerate();
    let servers = servers.filter(move |_| backend == McpBackend::Codex);
    servers.flat_map(|(at, (_, server))| {
        match &server.transport {
            McpTransport::Stdio { environment, .. } => environment.as_slice(),
            McpTransport::Http { .. } => &[],
        }
        .iter()
        .map(move |entry| (at, entry.name.as_str()))
    })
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

/// What a secret's value is when building tools, given its server's position: `Some` uses
/// that text, and `None` leaves the entry out.
type SecretText<'a, E> = &'a mut dyn FnMut(usize, &SecretRef) -> Result<Option<String>, E>;

/// Builds `agent-link`'s tools, with each server's name as agents see it.
fn tools<'a, E>(
    servers: impl IntoIterator<Item = &'a McpServerConfig>,
    secret: SecretText<'_, E>,
) -> Result<AgentTools, E> {
    let mut tools = AgentTools::new();
    for (at, server) in servers.into_iter().enumerate() {
        let name = server.display_name.as_str();
        let mut values = |entries: &[NamedValue]| -> Result<Vec<_>, E> {
            let mut known = Vec::new();
            for entry in entries {
                let text = match &entry.value {
                    // The document's rules make it text.
                    StoredValue::Plain { value } => value.as_str().map(String::from),
                    StoredValue::Secret { reference } => secret(at, reference)?,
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
    let mut secret = |_, reference: &SecretRef| {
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
/// every one that's on for it. Their conflicts are checked by [`launch_tools`], so that
/// they never stop the instance's other actions.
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
    Ok(Some(McpLaunch { backend, servers }))
}

fn is_on(settings: &AgentSettings, instance: &AgentInstanceConfig, id: &McpServerId) -> bool {
    let server = settings.mcp_servers.get(id);
    server.is_some_and(|server| server.enabled) && !instance.disabled_mcp_servers.contains(id)
}

/// A server's variables or headers.
pub(crate) fn entries(server: &McpServerConfig) -> &[NamedValue] {
    match &server.transport {
        McpTransport::Stdio { environment, .. } => environment,
        McpTransport::Http { headers, .. } => headers,
    }
}

/// Every server that's on for the instance.
pub(crate) fn enabled<'a>(
    settings: &'a AgentSettings,
    instance: &'a AgentInstanceConfig,
) -> impl Iterator<Item = &'a McpServerId> {
    let ids = settings.mcp_servers.keys();
    ids.filter(|id| is_on(settings, instance, id))
}

/// Every server that breaks the backend's own rules, or forwards a variable that `managed`
/// says the launch decides. Secret entries are left out, because their values aren't
/// known.
pub(crate) fn conflicts(
    servers: &[(McpServerId, McpServerConfig)],
    backend: McpBackend,
    managed: &dyn Fn(&str) -> bool,
) -> Result<(), Vec<McpServerId>> {
    let mut found: BTreeSet<usize> = forwarded(servers, backend)
        .filter(|(_, name)| managed(name))
        .map(|(at, _)| at)
        .collect();
    // `agent-link` reports one conflict at a time, so leave its servers out and check the
    // rest again. Each round leaves out at least one, so this ends.
    let mut left: Vec<usize> = (0..servers.len())
        .filter(|at| !found.contains(at))
        .collect();
    loop {
        let mut omit = |_, _: &SecretRef| Ok::<_, ()>(None);
        let configs = left.iter().map(|&at| &servers[at].1);
        let tools = tools(configs, &mut omit).expect("never fails");
        let Err(conflict) = tools.check_backend(Some(backend)) else {
            break;
        };
        let mut positions: Vec<usize> = conflict
            .servers
            .iter()
            .filter_map(|&i| left.get(i).copied())
            .collect();
        if positions.is_empty() {
            positions.clone_from(&left);
        }
        found.extend(&positions);
        left.retain(|at| !positions.contains(at));
    }
    if found.is_empty() {
        return Ok(());
    }
    Err(found.into_iter().map(|at| servers[at].0.clone()).collect())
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

/// The tools for one launch, with every secret value, checked again as a whole. `managed`
/// says which variables the launch decides, which a server can't change. **Never show or
/// log the tools.**
pub(crate) fn launch_tools(
    launch: &McpLaunch,
    managed: &dyn Fn(&str) -> bool,
    mut read: impl FnMut(&SecretRef) -> Result<String, SecretError>,
) -> Result<AgentTools, LaunchProblem> {
    let id = |at: usize| launch.servers[at].0.clone();
    let names = forwarded(&launch.servers, launch.backend).filter(|(_, name)| managed(name));
    let collisions: BTreeSet<_> = names.map(|(at, _)| id(at)).collect();
    if !collisions.is_empty() {
        return Err(LaunchProblem::Conflict(collisions.into_iter().collect()));
    }
    // The values alone can't be over the shared size, so reading stops there.
    let mut size = 0usize;
    let mut secret = |at: usize, reference: &SecretRef| {
        let text = read(reference).map_err(LaunchProblem::Secret)?;
        if text.is_empty() {
            return Err(LaunchProblem::Secret(SecretError::Missing));
        }
        size = size.saturating_add(text.len());
        if size > MAX_CONFIGURATION_BYTES {
            return Err(LaunchProblem::Conflict(vec![id(at)]));
        }
        Ok(Some(text))
    };
    let configs = launch.servers.iter().map(|(_, server)| server);
    let tools = tools(configs, &mut secret)?;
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
