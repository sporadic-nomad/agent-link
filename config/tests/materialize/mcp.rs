//! MCP attachments: only sessions and terminals get them, with secret values read last and
//! checked again, and their files last as long as the launch.
use super::launches::{Fixture, SIZE};
use super::*;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

const PRIVATE: &str = "private-value";

fn secret(f: &Fixture, id: &str, value: &str) -> StoredValue {
    let id = SecretId::new(id).unwrap();
    let values = &f.secrets.values;
    values.lock().unwrap().insert(id.clone(), value.into());
    StoredValue::Secret {
        reference: SecretRef {
            backend: SecretBackendKind::OsKeychain,
            id,
            store: None,
        },
    }
}

/// `files` runs a program with a secret variable, and `search` has a secret header.
fn with_servers(f: &mut Fixture) -> (McpServerId, McpServerId) {
    let files = McpServerId::new("files").unwrap();
    let search = McpServerId::new("search").unwrap();
    let token = secret(f, "s_00000000000000000000000000000001", PRIVATE);
    let header = secret(
        f,
        "s_00000000000000000000000000000002",
        "Bearer header-value",
    );
    let servers = [
        (
            files.clone(),
            "files",
            McpTransport::Stdio {
                executable: "/opt/tools/files".into(),
                args: vec!["--root".into(), "/data".into()],
                environment: vec![NamedValue::new("FILES_TOKEN", token)],
            },
        ),
        (
            search.clone(),
            "search",
            McpTransport::Http {
                url: "https://search.example/mcp".into(),
                headers: vec![NamedValue::new("Authorization", header)],
            },
        ),
    ];
    for (id, name, transport) in servers {
        let server = McpServerConfig {
            display_name: name.into(),
            enabled: true,
            transport,
        };
        f.settings.mcp_servers.insert(id, server);
    }
    (files, search)
}

fn make(
    f: &Fixture,
    id: &str,
    transport: Transport,
    action: LaunchAction<'_>,
) -> Result<MaterializedLaunch, MaterializeError> {
    let resolved = f.resolve(id, transport, "2.0.0");
    f.store.materialize(&resolved, action, &f.context)
}

fn session(f: &Fixture, id: &str) -> agent_link::rpc::RpcSpawn {
    match make(f, id, Transport::AppSession, LaunchAction::Session) {
        Ok(MaterializedLaunch::Session(spawn)) => spawn,
        other => panic!("{id}: {other:?}"),
    }
}

fn terminal(f: &Fixture, id: &str) -> Box<TerminalLaunch> {
    let action = LaunchAction::Terminal(TerminalTrust::AnswerAll, SIZE);
    match make(f, id, Transport::Terminal, action) {
        Ok(MaterializedLaunch::Terminal(terminal)) => terminal,
        other => panic!("{id}: {other:?}"),
    }
}

/// The file after `option`.
fn file_after(args: &[String], option: &str) -> PathBuf {
    let at = args.iter().position(|arg| arg == option);
    let at = at.unwrap_or_else(|| panic!("no {option} in {args:?}"));
    PathBuf::from(&args[at + 1])
}

#[test]
fn claude_and_pi_get_private_files_that_last_as_long_as_the_launch() {
    let mut f = Fixture::new();
    with_servers(&mut f);
    for (id, option) in [("claude", "--mcp-config"), ("pi", "--extension")] {
        let spawn = session(&f, id);
        let file = file_after(&spawn.spec.launch.args, option);
        let config = file.with_file_name("mcp.json");
        let text = fs::read_to_string(&config).unwrap();
        for expected in [PRIVATE, "header-value", "\"files\"", "\"search\""] {
            assert!(text.contains(expected), "{id}: {expected}");
        }
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&config).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{id}");
        // The values are in the file, never in the arguments.
        let args = spawn.spec.launch.args.join(" ");
        assert!(!args.contains(PRIVATE), "{id}");
        drop(spawn);
        assert!(!file.exists(), "{id}");

        let terminal = terminal(&f, id);
        let file = file_after(&terminal.plan.args, option);
        assert_eq!(terminal.spec_args(), terminal.plan.args);
        assert!(file.exists(), "{id}");
        drop(terminal);
        assert!(!file.exists(), "{id}");
    }
}

trait Args {
    fn spec_args(&self) -> Vec<String>;
}
impl Args for TerminalLaunch {
    fn spec_args(&self) -> Vec<String> {
        match &self.spec.mode {
            agent_link::SpawnMode::Direct { args, .. } => args
                .iter()
                .map(|arg| arg.to_str().unwrap().to_owned())
                .collect(),
            _ => panic!("terminals are direct"),
        }
    }
}

#[test]
fn codex_and_opencode_get_their_own_forms() {
    let mut f = Fixture::new();
    with_servers(&mut f);
    // Codex gets overrides, and the values only in its environment.
    for args in [
        session(&f, "codex").spec.launch.args.clone(),
        terminal(&f, "codex").spec_args(),
    ] {
        let overrides: Vec<_> = args
            .iter()
            .filter(|a| a.starts_with("mcp_servers."))
            .collect();
        assert_eq!(overrides.len(), 2, "{args:?}");
        assert!(!args.join(" ").contains(PRIVATE));
    }
    let spawn = session(&f, "codex");
    let env: BTreeMap<_, _> = spawn.spec.launch.env.iter().cloned().collect();
    assert_eq!(env.get("FILES_TOKEN").map(String::as_str), Some(PRIVATE));
    // A terminal's child gets them in its own environment, with the header's under a
    // generated name.
    let env = terminal(&f, "codex").spec.env;
    let token = env.child_var("FILES_TOKEN".as_ref());
    assert_eq!(token.as_deref(), Some(PRIVATE.as_ref()));
    let header = env.set.iter().find(|(name, _)| {
        let name = name.to_str().unwrap();
        name.starts_with(agent_link::tools::RESERVED_ENV_PREFIX)
    });
    let header = header.map(|(_, value)| value.to_str().unwrap());
    assert_eq!(header, Some("Bearer header-value"));
    // OpenCode sends them with its sessions, and its terminals get none.
    let spawn = session(&f, "opencode");
    let tools = spawn.spec.launch.tools.as_ref().unwrap();
    let servers = tools.acp_servers().unwrap().as_array().unwrap().clone();
    let names: Vec<_> = servers
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["files", "search"]);
    let plain = terminal(&f, "opencode");
    assert!(plain.plan.tools.is_none());
    assert!(!plain.spec_args().join(" ").contains("mcp"));
}

#[test]
fn checks_sign_in_and_unsupported_agents_never_get_servers_or_read_their_secrets() {
    let mut f = Fixture::new();
    with_servers(&mut f);
    // Missing secrets would stop any launch that reads them.
    f.secrets.values.lock().unwrap().clear();
    for id in ["claude", "codex", "pi"] {
        for action in [
            LaunchAction::Version,
            LaunchAction::Status,
            LaunchAction::Models,
            LaunchAction::SignIn((id == "pi").then_some("vendor"), SIZE),
        ] {
            let made = make(&f, id, Transport::Terminal, action);
            assert!(made.is_ok(), "{id}: {made:?}");
        }
        let error = make(&f, id, Transport::AppSession, LaunchAction::Session).unwrap_err();
        assert!(
            matches!(error, MaterializeError::Secret(SecretError::Missing)),
            "{error:?}"
        );
    }
    for id in ["cursor", "antigravity", "robot"] {
        let terminal = terminal(&f, id);
        assert!(terminal.plan.tools.is_none(), "{id}");
    }
    assert!(session(&f, "robot").spec.launch.tools.is_none());
}

/// A Codex model lookup, run as a host runs it, starts with none of the servers: no
/// `mcp_servers` option, no header variable, and none of a server's names or values.
#[test]
fn a_codex_model_lookup_starts_without_the_servers() {
    let mut f = Fixture::new();
    with_servers(&mut f);
    for transport in [Transport::AppSession, Transport::Terminal] {
        let Ok(MaterializedLaunch::Models(lookup)) =
            make(&f, "codex", transport, LaunchAction::Models)
        else {
            panic!("{transport:?}: no model lookup");
        };
        // The recorder speaks no model protocol, so the lookup itself fails.
        let _ = lookup.run();
        let calls = f.capture();
        assert_eq!(calls.len(), 1, "{transport:?}");
        let call = &calls[0];
        let args = call.args().join(" ");
        assert!(!args.contains("mcp_servers"), "{args}");
        // No secret under any other argument either.
        for arg in call.args() {
            assert!(!arg.contains(PRIVATE) && !arg.contains("header-value"));
        }
        for (name, value) in call.env() {
            assert!(
                !name.starts_with(agent_link::tools::RESERVED_ENV_PREFIX),
                "{name}"
            );
            assert_ne!(name, "FILES_TOKEN");
            assert!(!value.contains(PRIVATE) && !value.contains("header-value"));
        }
    }
}

#[test]
fn an_empty_subset_attaches_nothing() {
    let mut f = Fixture::new();
    with_servers(&mut f);
    let id = InstanceId::new("claude").unwrap();
    let status = BTreeMap::from([(
        id.clone(),
        LaunchStatus {
            cli_version: Some("2.0.0".into()),
            ..Default::default()
        },
    )]);
    let none = LaunchPatch {
        mcp_servers: Some(Some(vec![])),
        ..Default::default()
    };
    let changes = LaunchOverrides {
        saved: &[],
        once: Some(&none),
    };
    let host = f.store.host();
    let target = LaunchTarget::Instance(id);
    let resolved = resolve(
        host,
        &f.settings,
        target,
        Transport::AppSession,
        changes,
        &status,
    );
    let resolved = resolved.unwrap();
    assert!(resolved.record().mcp_server_ids.is_empty());
    let Ok(MaterializedLaunch::Session(spawn)) =
        f.store
            .materialize(&resolved, LaunchAction::Session, &f.context)
    else {
        panic!()
    };
    assert!(spawn.spec.launch.tools.is_none());
    assert!(!spawn.spec.launch.args.contains(&"--mcp-config".to_owned()));
}

#[test]
fn launches_check_secret_values_again_without_showing_them() {
    let mut f = Fixture::new();
    let (files, search) = with_servers(&mut f);
    // Claude and Pi would expand it, so only Codex and OpenCode can use it.
    secret(
        &f,
        "s_00000000000000000000000000000001",
        &format!("${{{PRIVATE}}}"),
    );
    for id in ["claude", "pi"] {
        let error = make(&f, id, Transport::AppSession, LaunchAction::Session).unwrap_err();
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains(PRIVATE), "{shown}");
        match error {
            MaterializeError::McpConflict(ids) => assert_eq!(ids, std::slice::from_ref(&files)),
            error => panic!("{id}: {error:?}"),
        }
        assert!(!f.root.path().join("capture").exists());
    }
    session(&f, "codex");
    // Together, the secret values go over the shared size.
    secret(
        &f,
        "s_00000000000000000000000000000001",
        &"x".repeat(40 * 1024),
    );
    secret(
        &f,
        "s_00000000000000000000000000000002",
        &"y".repeat(30 * 1024),
    );
    let error = make(&f, "codex", Transport::AppSession, LaunchAction::Session).unwrap_err();
    let MaterializeError::McpConflict(ids) = error else {
        panic!("{error:?}")
    };
    assert!(ids == [search.clone()] || ids == [files.clone()], "{ids:?}");
    // An empty value is missing, as for an instance's variable.
    secret(&f, "s_00000000000000000000000000000001", "");
    let error = make(&f, "codex", Transport::AppSession, LaunchAction::Session).unwrap_err();
    assert!(
        matches!(error, MaterializeError::Secret(SecretError::Missing)),
        "{error:?}"
    );
    // A header can't have a line break, even in a secret.
    secret(&f, "s_00000000000000000000000000000001", "short");
    secret(&f, "s_00000000000000000000000000000002", "one\ntwo");
    let error = make(&f, "codex", Transport::AppSession, LaunchAction::Session).unwrap_err();
    assert!(matches!(&error, MaterializeError::McpConflict(ids) if *ids == [search.clone()]));
}

fn add_stdio(
    f: &mut Fixture,
    name: &str,
    args: &[&str],
    environment: Vec<NamedValue>,
) -> McpServerId {
    let id = McpServerId::new(name).unwrap();
    let transport = McpTransport::Stdio {
        executable: "/opt/tools/files".into(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        environment,
    };
    let server = McpServerConfig {
        display_name: name.into(),
        enabled: true,
        transport,
    };
    f.settings.mcp_servers.insert(id.clone(), server);
    id
}

#[test]
fn a_shared_conflict_stops_launches_before_secret_reads() {
    let mut f = Fixture::new();
    let (files, _) = with_servers(&mut f);
    f.settings.mcp_servers.get_mut(&files).unwrap().display_name = PRIVATE.to_owned() + " tools";
    let reads = || f.secrets.reads.load(std::sync::atomic::Ordering::SeqCst);
    let before = reads();
    let terminal = LaunchAction::Terminal(TerminalTrust::AnswerAll, SIZE);
    for (transport, action) in [
        (Transport::AppSession, LaunchAction::Session),
        (Transport::Terminal, terminal),
    ] {
        let error = make(&f, "claude", transport, action).unwrap_err();
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains(PRIVATE), "{shown}");
        assert!(matches!(error, MaterializeError::McpConflict(ids) if ids == [files.clone()]));
        assert_eq!(reads(), before);
    }
    assert!(make(&f, "claude", Transport::Terminal, LaunchAction::Status).is_ok());
    assert_eq!(reads(), before);
    let claude = InstanceId::new("claude").unwrap();
    f.settings
        .instances
        .get_mut(&claude)
        .unwrap()
        .disabled_mcp_servers
        .insert(files);
    session(&f, "claude");
    assert_eq!(reads(), before + 1);
}

#[test]
fn a_conflict_stops_only_sessions_and_terminals() {
    let mut f = Fixture::new();
    // Claude would expand it.
    let template = add_stdio(&mut f, "template", &["${HOME}"], vec![]);
    for action in [
        LaunchAction::Version,
        LaunchAction::Status,
        LaunchAction::Models,
        LaunchAction::SignIn(None, SIZE),
    ] {
        assert!(make(&f, "claude", Transport::Terminal, action).is_ok());
    }
    let terminal = LaunchAction::Terminal(TerminalTrust::AnswerAll, SIZE);
    for (transport, action) in [
        (Transport::AppSession, LaunchAction::Session),
        (Transport::Terminal, terminal),
    ] {
        let error = make(&f, "claude", transport, action).unwrap_err();
        let MaterializeError::McpConflict(ids) = error else {
            panic!("{error:?}")
        };
        assert_eq!(ids, std::slice::from_ref(&template));
    }
    session(&f, "codex");
}

#[test]
fn a_codex_server_never_changes_what_the_launch_decides() {
    let mut f = Fixture::new();
    let home = NamedValue::new("CODEX_HOME", StoredValue::plain("/elsewhere"));
    let id = add_stdio(&mut f, "home", &[], vec![home]);
    let terminal = LaunchAction::Terminal(TerminalTrust::AnswerAll, SIZE);
    for (transport, action) in [
        (Transport::AppSession, LaunchAction::Session),
        (Transport::Terminal, terminal),
    ] {
        let error = make(&f, "codex", transport, action).unwrap_err();
        let MaterializeError::McpConflict(ids) = error else {
            panic!("{error:?}")
        };
        assert_eq!(ids, std::slice::from_ref(&id));
    }
    // Claude gives it only to the server.
    session(&f, "claude");
}

fn conflict_of(f: &Fixture, id: &str, transport: Transport) -> Vec<McpServerId> {
    let action = match transport {
        Transport::Terminal => LaunchAction::Terminal(TerminalTrust::AnswerAll, SIZE),
        _ => LaunchAction::Session,
    };
    match make(f, id, transport, action) {
        Err(MaterializeError::McpConflict(ids)) => ids,
        other => panic!("{id}: {other:?}"),
    }
}

#[test]
fn reading_stops_once_the_values_are_too_large() {
    let mut f = Fixture::new();
    let (files, _) = with_servers(&mut f);
    let reads = || f.secrets.reads.load(std::sync::atomic::Ordering::SeqCst);
    let before = reads();
    session(&f, "codex");
    let each = reads() - before;
    // `files` comes first, so `search`'s header is never read.
    let budget = agent_link::tools::MAX_CONFIGURATION_BYTES;
    let token = "s_00000000000000000000000000000001";
    let large = "x".repeat(budget + 1);
    secret(&f, token, &large);
    let before = reads();
    assert_eq!(
        conflict_of(&f, "codex", Transport::AppSession),
        std::slice::from_ref(&files)
    );
    assert_eq!(reads() - before, each - 1);
    // The servers' other text counts too: here, a small value is enough.
    let server = f.settings.mcp_servers.get_mut(&files).unwrap();
    let McpTransport::Stdio { args, .. } = &mut server.transport else {
        unreachable!()
    };
    *args = vec!["a".repeat(30_000), "b".repeat(30_000)];
    secret(&f, token, &"x".repeat(8 * 1024));
    let before = reads();
    assert_eq!(
        conflict_of(&f, "codex", Transport::AppSession),
        std::slice::from_ref(&files)
    );
    assert_eq!(reads() - before, each - 1);
    // And no value is over what a save allows, even within the total.
    let server = f.settings.mcp_servers.get_mut(&files).unwrap();
    let McpTransport::Stdio { args, .. } = &mut server.transport else {
        unreachable!()
    };
    args.clear();
    secret(&f, token, &"x".repeat(MAX_VALUE_BYTES + 1));
    assert_eq!(
        conflict_of(&f, "codex", Transport::AppSession),
        std::slice::from_ref(&files)
    );
    secret(&f, token, &"x".repeat(MAX_VALUE_BYTES));
    session(&f, "codex");
}

#[test]
fn a_launch_names_every_codex_server_that_shares_a_variable() {
    let mut f = Fixture::new();
    // Only the launch knows the secret values, so the snapshot can't see this.
    let one = add_stdio(
        &mut f,
        "one",
        &[],
        vec![NamedValue::new("SHARED", StoredValue::plain("1"))],
    );
    let two = secret(&f, "s_00000000000000000000000000000003", "2");
    let two = add_stdio(&mut f, "two", &[], vec![NamedValue::new("SHARED", two)]);
    let three = secret(&f, "s_00000000000000000000000000000004", "3");
    let three = add_stdio(&mut f, "three", &[], vec![NamedValue::new("SHARED", three)]);
    let mut all = vec![one, two, three];
    all.sort();
    // A server without a conflict isn't named.
    let other = NamedValue::new("OTHER", StoredValue::plain("1"));
    add_stdio(&mut f, "other", &[], vec![other]);
    for transport in [Transport::AppSession, Transport::Terminal] {
        assert_eq!(conflict_of(&f, "codex", transport), all);
    }
    // A login shell manages `UID`.
    f.settings.mcp_servers.clear();
    let uid = NamedValue::new("UID", StoredValue::plain("0"));
    let uid = add_stdio(&mut f, "uid", &[], vec![uid]);
    assert_eq!(conflict_of(&f, "codex", Transport::AppSession), [uid]);
}

/// `robot` with Codex's MCP form, a field that sets `ROBOT_TOKEN`, and RPC operands.
fn codex_robot() -> Fixture {
    Fixture::with_robot(|robot| {
        let robot = TestProfile {
            mcp: Some(agent_link::tools::McpBackend::Codex),
            rpc_operands: &["task"],
            ..robot
        };
        let target = FieldTarget::environment("ROBOT_TOKEN");
        let token = FieldDescriptor::password("token", "Token", target);
        robot.driver().with_field(token)
    })
}

#[test]
fn a_codex_server_never_sets_a_variable_that_a_blank_field_reserves() {
    let mut f = codex_robot();
    let token = NamedValue::new("ROBOT_TOKEN", StoredValue::plain("server"));
    let id = add_stdio(&mut f, "token", &[], vec![token]);
    for transport in [Transport::AppSession, Transport::Terminal] {
        assert_eq!(
            conflict_of(&f, "robot", transport),
            std::slice::from_ref(&id)
        );
    }
}

#[test]
fn a_profiles_operands_stay_after_the_tool_options() {
    let mut f = codex_robot();
    add_stdio(&mut f, "files", &[], vec![]);
    let args = session(&f, "robot").spec.launch.args.clone();
    let end = args.iter().position(|arg| arg == "--").unwrap();
    assert_eq!(args[end..], ["--", "task"]);
    assert!(
        args[..end]
            .iter()
            .any(|arg| arg.starts_with("mcp_servers.")),
        "{args:?}"
    );
}
