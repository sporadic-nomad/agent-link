//! MCP servers as `agent-link` sees them. MCP edits check the limits every backend shares.
//! Snapshots show each instance's conflicts with shared and backend rules, without secret
//! values. Sessions and terminals check both again with the values, so a conflict never
//! stops a status check, a model lookup or a sign-in. Server validation uses
//! `agent-link`'s pure checks.
//!
//! Agents see a server's `display_name`, never its ID. IDs are random and never reused.

use std::collections::{BTreeMap, BTreeSet};

use agent_link::agent::AgentProfile;
use agent_link::env::same_key;
use agent_link::tools::{
    AgentTools, MAX_CONFIGURATION_BYTES, MAX_TOOLS, McpBackend, McpServer, ToolPart, ToolRule,
    ToolTransport,
};

use crate::check::{InvalidSettings, MAX_VALUE_BYTES, SettingsPlace, SettingsProblem};
use crate::driver::DriverRegistry;
use crate::id::{InstanceId, McpServerId, SecretId};
use crate::instance::{AgentInstanceConfig, NamedValue, SecretRef, StoredValue};
use crate::settings::{AgentSettings, McpServerConfig, McpTransport};
use crate::{SecretError, Transport};

/// The servers that one launch attaches, and how. Secret values are still references.
#[derive(Clone)]
pub(crate) struct McpLaunch {
    pub backend: McpBackend,
    /// In ID order, which is also the order of the record's IDs.
    pub servers: Vec<(McpServerId, McpServerConfig)>,
    /// The variables that the servers forward into the agent's own process and that the
    /// instance decides itself ([`reserved_by_instance`]). Each one is a conflict.
    pub reserved: BTreeSet<String>,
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
        // A login shell manages these, so a launch refuses them.
        || agent_link::final_env::check_name(name).is_err()
}

/// Whether the instance decides this variable itself: it's one of the instance's own, or
/// its driver's fields, config folder or account reserve it, even while a field is blank.
/// Snapshots and resolutions both use this.
pub(crate) fn reserved_by_instance(
    instance: &AgentInstanceConfig,
    id: &InstanceId,
    name: &str,
    drivers: &DriverRegistry,
) -> bool {
    let mut own = instance.environment.iter();
    instance.check_variable(id, name, drivers).is_err()
        || own.any(|entry| same_key(entry.name.as_ref(), name.as_ref()))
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

/// Checks one replacement, including the new secret values. An existing over-budget
/// document can be repaired in stages, provided the replacement doesn't increase its
/// known size. Unchanged servers may still have conflicts that prevent attachment.
pub(crate) fn check_edit(
    settings: &AgentSettings,
    id: &McpServerId,
    server: &McpServerConfig,
    pending: &BTreeMap<&SecretId, &str>,
) -> Result<(), InvalidSettings> {
    let invalid = |field, problem| InvalidSettings {
        place: SettingsPlace::McpServer {
            id: id.clone(),
            field,
        },
        problem,
    };
    let mut secret = |_, reference: &SecretRef| {
        let known = pending.get(&reference.id).copied().unwrap_or_default();
        Ok::<_, ()>(Some(known.to_owned()))
    };
    let tool = tools([server], &mut secret).expect("never fails");
    tool.check().map_err(|error| {
        let (field, problem) = settings_problem(error.part, error.rule);
        invalid(field, problem)
    })?;
    if settings
        .mcp_servers
        .iter()
        .any(|(other_id, other)| other_id != id && other.display_name == server.display_name)
    {
        return Err(invalid("display_name", SettingsProblem::Duplicate));
    }
    let before: usize = settings.mcp_servers.values().map(known_bytes).sum();
    let replaced = settings.mcp_servers.get(id).map_or(0, known_bytes);
    let new_secrets: usize = pending.values().map(|value| value.len()).sum();
    let after = before - replaced + known_bytes(server) + new_secrets;
    if after > MAX_CONFIGURATION_BYTES && after > before {
        return Err(invalid("transport", SettingsProblem::TooLarge));
    }
    Ok(())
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
    reserves: &dyn Fn(&str) -> bool,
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
    let reserved = forwarded(&servers, backend).filter(|(_, name)| reserves(name));
    let reserved = reserved.map(|(_, name)| name.to_owned()).collect();
    Ok(Some(McpLaunch {
        backend,
        servers,
        reserved,
    }))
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

/// Shared problems known without reading secrets. Exact duplicate names conflict if
/// selected together. An over-budget selection can be repaired by reducing any server's
/// contribution, so it names the entire selection.
pub(crate) fn shared_conflicts(servers: &[(McpServerId, McpServerConfig)]) -> Vec<McpServerId> {
    let bytes: usize = servers.iter().map(|(_, server)| known_bytes(server)).sum();
    if bytes > MAX_CONFIGURATION_BYTES || servers.len() > MAX_TOOLS {
        return servers.iter().map(|(id, _)| id.clone()).collect();
    }
    let mut empty = |_, _: &SecretRef| Ok::<_, ()>(Some(String::new()));
    let configs = servers.iter().map(|(_, server)| server);
    if tools(configs, &mut empty)
        .expect("never fails")
        .check()
        .is_ok()
    {
        return Vec::new();
    }
    let mut names = BTreeMap::new();
    let mut found = BTreeSet::new();
    for (id, server) in servers {
        let name = &server.display_name;
        if let Some(other) = names.insert(name, id) {
            found.extend([other, id]);
        }
        let tool = tools([server], &mut empty).expect("never fails");
        if tool.check().is_err() {
            found.insert(id);
        }
    }
    found.into_iter().cloned().collect()
}

/// Every server that breaks shared or backend rules, or forwards a variable that
/// `managed` says the launch decides. Secret values are unknown.
pub(crate) fn conflicts(
    servers: &[(McpServerId, McpServerConfig)],
    backend: McpBackend,
    managed: &dyn Fn(&str) -> bool,
) -> Result<(), Vec<McpServerId>> {
    let shared = shared_conflicts(servers);
    if !shared.is_empty() && shared.len() == servers.len() {
        return Err(shared);
    }
    let mut found: BTreeSet<usize> = forwarded(servers, backend)
        .filter(|(_, name)| managed(name))
        .map(|(at, _)| at)
        .collect();
    let mut omit = |_, _: &SecretRef| Ok::<_, ()>(None);
    found.extend(backend_conflicts(servers.len(), backend, |at| {
        let configs = at.iter().map(|&at| &servers[at].1);
        tools(configs, &mut omit).expect("never fails")
    }));
    let mut ids: BTreeSet<_> = found.into_iter().map(|at| servers[at].0.clone()).collect();
    ids.extend(shared);
    if ids.is_empty() {
        return Ok(());
    }
    Err(ids.into_iter().collect())
}

/// The positions of every server that breaks the backend's own rules, alone or with any
/// other one. `build` makes the tools of the servers at the given positions.
///
/// `agent-link` reports only the first conflict, and each of its rules is about one
/// server or two. So once all of them together fail, each server and each pair is
/// checked alone. A server that breaks a rule alone can hide its conflict with another,
/// which shows once it's fixed.
fn backend_conflicts(
    count: usize,
    backend: McpBackend,
    mut build: impl FnMut(&[usize]) -> AgentTools,
) -> BTreeSet<usize> {
    let mut found = BTreeSet::new();
    let all: Vec<usize> = (0..count).collect();
    if build(&all).check_backend(Some(backend)).is_ok() {
        return found;
    }
    for at in 0..count {
        if build(&[at]).check_backend(Some(backend)).is_err() {
            found.insert(at);
        }
    }
    for first in 0..count {
        for second in first + 1..count {
            let pair = [first, second];
            if let Err(conflict) = build(&pair).check_backend(Some(backend)) {
                found.extend(conflict.servers.iter().filter_map(|&i| pair.get(i)));
            }
        }
    }
    // Never reached with `agent-link`'s rules, but a failed check must name a server.
    if found.is_empty() {
        found.extend(all);
    }
    found
}

/// What `agent-link` counts towards [`MAX_CONFIGURATION_BYTES`] for this server, apart
/// from its secret values: its name, program or address, arguments, and each entry's
/// name and plain value.
fn known_bytes(server: &McpServerConfig) -> usize {
    let own = match &server.transport {
        McpTransport::Stdio {
            executable, args, ..
        } => executable.len() + args.iter().map(String::len).sum::<usize>(),
        McpTransport::Http { url, .. } => url.len(),
    };
    let entries = entries(server).iter().map(|entry| {
        let value = match &entry.value {
            StoredValue::Plain { value } => value.as_str().map_or(0, str::len),
            StoredValue::Secret { .. } => 0,
        };
        entry.name.len() + value
    });
    server.display_name.len() + own + entries.sum::<usize>()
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
    let names = forwarded(&launch.servers, launch.backend);
    let names = names.filter(|(_, name)| launch.reserved.contains(*name) || managed(name));
    let collisions: BTreeSet<_> = names.map(|(at, _)| id(at)).collect();
    if !collisions.is_empty() {
        return Err(LaunchProblem::Conflict(collisions.into_iter().collect()));
    }
    // The values can't take the total over the shared size, so reading stops there. A
    // backend can also hold a value larger than a save allows.
    let known: usize = launch.servers.iter().map(|(_, s)| known_bytes(s)).sum();
    let mut left = MAX_CONFIGURATION_BYTES.saturating_sub(known);
    let mut values = BTreeMap::new();
    let configs = launch.servers.iter().map(|(_, server)| server);
    let attached = tools(configs, &mut |at: usize, reference: &SecretRef| {
        let text = read(reference).map_err(LaunchProblem::Secret)?;
        if text.is_empty() {
            return Err(LaunchProblem::Secret(SecretError::Missing));
        }
        if text.len() > MAX_VALUE_BYTES || text.len() > left {
            return Err(LaunchProblem::Conflict(vec![id(at)]));
        }
        left -= text.len();
        values.insert(reference.id.clone(), text.clone());
        Ok(Some(text))
    })?;
    if let Err(problem) = attached.check() {
        let at: Vec<_> = problem.server.into_iter().collect();
        return Err(LaunchProblem::Conflict(named(&launch.servers, &at)));
    }
    // The same rules as a snapshot's, with the values that were just read.
    let mut known = |_, reference: &SecretRef| Ok::<_, ()>(values.get(&reference.id).cloned());
    let found = backend_conflicts(launch.servers.len(), launch.backend, |at| {
        let configs = at.iter().map(|&at| &launch.servers[at].1);
        tools(configs, &mut known).expect("never fails")
    });
    if !found.is_empty() {
        let found: Vec<_> = found.into_iter().collect();
        return Err(LaunchProblem::Conflict(named(&launch.servers, &found)));
    }
    Ok(attached)
}
