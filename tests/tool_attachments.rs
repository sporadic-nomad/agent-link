//! Consumer-owned tools attached to real offline children, without vendor configuration.
mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use agent_link::agent::{
    AgentProfile, AgentSpec, AgentTerminal, Dialog, DirectLaunchBuilder, LaunchPlan, ModelChoice,
    Permissions, ProfileRegistry, RpcLaunch, RpcLaunchOptions, ShellKind, TrustPolicy,
};
use agent_link::env::EnvPolicy;
use agent_link::rpc::{RpcChild, RpcEvent, RpcSpawnSpec};
use agent_link::tools::{AgentTools, CliTool, McpBackend, McpServer, ToolTransport};
use agent_link::{Error, PtySize, SpawnSpec};
use serde_json::Value;

fn tools() -> AgentTools {
    AgentTools::new()
        .with_cli(CliTool::new(
            common::fake_agent_path(),
            "Use `context` for application state.",
        ))
        .with_env("AGENT_LINK_TEST_TOOL_ENDPOINT", "synthetic-endpoint")
        .with_mcp(
            McpServer::http("app", "http://127.0.0.1:9123/mcp")
                .header("Authorization", "synthetic-token"),
        )
}

fn isolated(home: &Path) -> EnvPolicy {
    let mut env = EnvPolicy {
        inherit: false,
        ..EnvPolicy::default()
    };
    env.set("HOME", home)
        .set("USERPROFILE", home)
        .set("PATH", std::env::var_os("PATH").unwrap_or_default());
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        env.set("SystemRoot", root);
    }
    env
}

fn launch() -> RpcLaunch {
    tools()
        .configure_rpc(
            McpBackend::Claude,
            RpcLaunch::new(
                common::fake_agent_path().to_str().unwrap(),
                &["--tool-launch-peer"],
            ),
        )
        .unwrap()
}

fn config_path(launch: &RpcLaunch) -> PathBuf {
    let i = launch
        .args
        .iter()
        .position(|a| a == "--mcp-config")
        .unwrap();
    launch.args[i + 1].clone().into()
}

fn read_rpc(events: &crossbeam_channel::Receiver<RpcEvent>) -> Value {
    let deadline = common::deadline();
    match events.recv_deadline(deadline).expect("peer launch report") {
        RpcEvent::Line { line, .. } => serde_json::from_str(&line).unwrap(),
        event => panic!("unexpected peer event: {event:?}"),
    }
}

fn check_report(value: &Value) {
    assert_eq!(value["tool_peer"], true);
    assert_eq!(value["endpoint"], "synthetic-endpoint");
    assert_eq!(
        value["server"]["headers"]["Authorization"],
        "synthetic-token"
    );
    assert_eq!(
        Path::new(value["first_path"].as_str().unwrap()),
        common::fake_agent_path().parent().unwrap()
    );
}

#[test]
fn rpc_child_retains_configuration_and_does_not_edit_host_environment_or_home() {
    let home = tempfile::tempdir().unwrap();
    let original_path = std::env::var_os("PATH");
    let original_endpoint = std::env::var_os("AGENT_LINK_TEST_TOOL_ENDPOINT");
    let launch = launch();
    let path = config_path(&launch);
    let mut spec = RpcSpawnSpec::new(launch, home.path());
    spec.shell = Some("/bin/sh".into());
    spec.env = isolated(home.path());
    let (child, events) = RpcChild::spawn(spec).unwrap();
    check_report(&read_rpc(&events));
    child.send_line("inspect").unwrap();
    check_report(&read_rpc(&events));
    assert!(path.exists());
    drop(child);
    assert!(!path.parent().unwrap().exists());
    assert_eq!(std::env::var_os("PATH"), original_path);
    assert_eq!(
        std::env::var_os("AGENT_LINK_TEST_TOOL_ENDPOINT"),
        original_endpoint
    );
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
}

#[test]
fn refused_rpc_spawn_releases_temporary_configuration() {
    let home = tempfile::tempdir().unwrap();
    let launch = launch();
    let path = config_path(&launch);
    let spec = RpcSpawnSpec::new(launch, home.path().join("missing-directory"));
    assert!(matches!(RpcChild::spawn(spec), Err(Error::InvalidInput(_))));
    assert!(!path.parent().unwrap().exists());
}

#[derive(Default)]
struct ToolProfile {
    launches: AtomicUsize,
    mappings: AtomicUsize,
    backend_calls: AtomicUsize,
    extra_model_arg: Option<&'static str>,
}

impl AgentProfile for ToolProfile {
    fn id(&self) -> &str {
        "tool-peer"
    }
    fn dialog(&self, _: &str) -> Option<Dialog> {
        None
    }
    fn input_ready(&self, _: &str) -> bool {
        false
    }
    fn mcp_backend(&self, _: ToolTransport) -> Option<McpBackend> {
        self.backend_calls.fetch_add(1, Ordering::Relaxed);
        Some(McpBackend::Claude)
    }
    fn launch(
        &self,
        permissions: &Permissions,
        _: &TrustPolicy,
        _: &Path,
        _: ShellKind,
    ) -> LaunchPlan {
        self.launches.fetch_add(1, Ordering::Relaxed);
        let mut plan = LaunchPlan::new(common::fake_agent_path().to_str().unwrap());
        plan.args.push("--tool-launch-peer".into());
        plan.with_permissions(permissions, &["--synthetic-permission-flag"], &[])
    }
    fn model_args(
        &self,
        choice: &ModelChoice,
        base_args: &[String],
    ) -> agent_link::Result<Vec<String>> {
        self.mappings.fetch_add(1, Ordering::Relaxed);
        assert_eq!(
            base_args,
            ["--tool-launch-peer", "--synthetic-permission-flag"]
        );
        let mut args = vec!["--model".into(), choice.model.clone()];
        if let Some(effort) = &choice.effort {
            args.extend(["--effort".into(), effort.clone()]);
        }
        if let Some(extra) = self.extra_model_arg {
            args.push(extra.into());
        }
        Ok(args)
    }
}

#[test]
fn malformed_mcp_urls_are_refused_before_pty_spawn() {
    let home = tempfile::tempdir().unwrap();
    for url in [
        "http://:",
        "http://localhost:not-a-port/mcp",
        "http://[gg::1]/mcp",
        "http://::1/mcp",
    ] {
        let tools = AgentTools::new().with_mcp(McpServer::http("app", url));
        let mut spec = SpawnSpec::direct(
            common::fake_agent_path(),
            ["--tool-launch-peer"],
            home.path(),
            PtySize { rows: 24, cols: 80 },
        );
        spec.env = isolated(home.path());
        let mut agent = AgentSpec::new(Arc::new(ToolProfile::default()));
        agent.trace = Some(false);
        let result = {
            let _guard = common::spawn_lock();
            AgentTerminal::spawn_with_tools(spec, agent, &tools)
        };
        match result {
            Err(Error::InvalidInput(message)) => assert!(message.starts_with("MCP URL")),
            Err(other) => panic!("expected a URL validation error, got {other:?}"),
            Ok((terminal, _events)) => {
                drop(terminal);
                panic!("invalid MCP URL {url:?} started a child");
            }
        }
    }
}

fn read_pty_report(cwd: &Path) -> Value {
    let path = cwd.join("tool-report.json");
    common::wait_until("PTY tool peer report", || path.exists());
    let report = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    serde_json::from_slice(&report).unwrap()
}

#[test]
fn direct_pty_retains_attachment_without_overwriting_explicit_arguments() {
    let home = tempfile::tempdir().unwrap();
    let mut spec = SpawnSpec::direct(
        common::fake_agent_path(),
        ["--tool-launch-peer"],
        home.path(),
        PtySize {
            rows: 24,
            cols: 120,
        },
    );
    spec.env = isolated(home.path());
    spec.env.set("AGENT_LINK_TEST_TOOL_REPORT", "1");
    let mut agent = AgentSpec::new(Arc::new(ToolProfile::default()));
    agent.trace = Some(false);
    let (terminal, _events) = {
        let _guard = common::spawn_lock();
        AgentTerminal::spawn_with_tools(spec, agent, &tools()).unwrap()
    };
    let report = read_pty_report(home.path());
    check_report(&report);
    assert!(
        !report["args"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a == "--synthetic-permission-flag")
    );
    let path = PathBuf::from(report["config_path"].as_str().unwrap());
    let inspect = if cfg!(windows) {
        b"inspect\r"
    } else {
        b"inspect\n"
    };
    terminal.terminal().write(inspect).unwrap();
    check_report(&read_pty_report(home.path()));
    assert!(path.exists());
    drop(terminal);
    assert!(!path.parent().unwrap().exists());
}

#[cfg(unix)]
#[test]
fn shell_pty_applies_tools_to_the_normal_profile_launch() {
    let home = tempfile::tempdir().unwrap();
    for model in [
        None,
        Some(ModelChoice::new("tool peer [1m]").with_effort("high")),
    ] {
        let mut spec = common::sh_spec(home.path());
        spec.env.set("AGENT_LINK_TEST_TOOL_REPORT", "1");
        let selected = model.is_some();
        let profile = Arc::new(ToolProfile::default());
        let agent = AgentSpec {
            model,
            trace: Some(false),
            ..AgentSpec::new(profile.clone())
        };
        let (terminal, _events) = {
            let _guard = common::spawn_lock();
            AgentTerminal::spawn_with_tools(spec, agent, &tools()).unwrap()
        };
        terminal.launch().unwrap();
        let report = read_pty_report(home.path());
        check_report(&report);
        let program = common::fake_agent_path();
        let mut expected = vec![
            program.to_str().unwrap(),
            "--tool-launch-peer",
            "--synthetic-permission-flag",
        ];
        if selected {
            expected.extend(["--model", "tool peer [1m]", "--effort", "high"]);
        }
        let path = Path::new(report["config_path"].as_str().unwrap());
        expected.extend(["--mcp-config", path.to_str().unwrap()]);
        assert_eq!(report["args"], serde_json::json!(expected));
        assert_eq!(profile.launches.load(Ordering::Relaxed), 1);
        assert_eq!(
            profile.mappings.load(Ordering::Relaxed),
            usize::from(selected)
        );
        terminal.terminal().write(b"inspect\n").unwrap();
        check_report(&read_pty_report(home.path()));
        assert!(path.exists());
        drop(terminal);
        assert!(!path.parent().unwrap().exists());
    }
}

fn tool_model_error(spec: SpawnSpec, profile: &Arc<ToolProfile>, model: &str) -> Error {
    let agent = AgentSpec {
        model: Some(ModelChoice::new(model)),
        ..AgentSpec::new(profile.clone())
    };
    let _guard = common::spawn_lock();
    AgentTerminal::spawn_with_tools(spec, agent, &tools()).unwrap_err()
}

#[test]
fn invalid_model_requests_and_input_limits_precede_tool_preparation() {
    let home = tempfile::tempdir().unwrap();
    let spec = SpawnSpec::shell(home.path(), PtySize { rows: 24, cols: 80 });
    let profile = Arc::new(ToolProfile::default());
    assert!(matches!(
        tool_model_error(spec.clone(), &profile, "bad\nmodel"),
        Error::InvalidInput(_)
    ));
    let direct = SpawnSpec::direct(
        common::fake_agent_path(),
        ["--tool-launch-peer"],
        home.path(),
        spec.size,
    );
    assert!(matches!(
        tool_model_error(direct, &profile, "chosen"),
        Error::InvalidInput(_)
    ));
    let mut invalid = spec.clone();
    invalid.input_limits.max_pending_chunks = 0;
    assert!(matches!(
        tool_model_error(invalid, &profile, "chosen"),
        Error::InvalidInput(_)
    ));
    assert_eq!(profile.backend_calls.load(Ordering::Relaxed), 0);

    let unquotable = Arc::new(ToolProfile {
        extra_model_arg: Some("bad\nword"),
        ..ToolProfile::default()
    });
    assert!(matches!(
        tool_model_error(spec, &unquotable, "chosen"),
        Error::InvalidInput(_)
    ));
    assert_eq!(unquotable.backend_calls.load(Ordering::Relaxed), 0);
}

#[test]
fn selected_launch_checks_write_size_before_and_after_tools_extend_the_argv() {
    let home = tempfile::tempdir().unwrap();
    let mut spec = SpawnSpec::shell(home.path(), PtySize { rows: 24, cols: 80 });
    let profile = Arc::new(ToolProfile::default());
    let shell = ShellKind::native();
    let program = shell
        .quote(common::fake_agent_path().to_str().unwrap())
        .unwrap();
    let model = shell.quote("two words").unwrap();
    let before_tools = format!(
        "{}{program} --tool-launch-peer --synthetic-permission-flag --model {model}{}",
        shell.clear_line().unwrap_or_default(),
        shell.line_terminator(),
    )
    .len();
    spec.input_limits.max_write_bytes = before_tools - 1;
    let error = tool_model_error(spec.clone(), &profile, "two words");
    assert!(
        matches!(
            error,
            Error::InputTooLarge { size, limit } if size == before_tools && limit == before_tools - 1
        ),
        "{error}"
    );
    assert_eq!(profile.backend_calls.load(Ordering::Relaxed), 0);
    spec.input_limits.max_write_bytes = before_tools;
    let error = tool_model_error(spec, &profile, "two words");
    assert!(
        matches!(
            error,
            Error::InputTooLarge { size, limit } if size > before_tools && limit == before_tools
        ),
        "{error}"
    );
    assert_eq!(profile.backend_calls.load(Ordering::Relaxed), 1);
}

#[test]
fn tool_conflict_checks_see_the_model_hooks_arguments() {
    let home = tempfile::tempdir().unwrap();
    let spec = SpawnSpec::shell(home.path(), PtySize { rows: 24, cols: 80 });
    let profile = Arc::new(ToolProfile {
        extra_model_arg: Some("--mcp-config=from-profile"),
        ..ToolProfile::default()
    });
    let error = tool_model_error(spec, &profile, "chosen");
    assert!(
        matches!(
            &error,
            Error::InvalidInput(message) if message.contains("already configures Claude MCP")
        ),
        "{error}"
    );
}

#[test]
fn a_direct_launch_combines_every_choice_and_its_plan_owns_the_tools() {
    let home = tempfile::tempdir().unwrap();
    let profile = Arc::new(ToolProfile::default());
    let program = common::fake_agent_path();
    let program = program.to_str().unwrap();
    let plan = DirectLaunchBuilder::new(profile.as_ref(), home.path())
        .with_launcher_override(program)
        .with_model(ModelChoice::new("tool peer [1m]").with_effort("high"))
        .with_extra_args(["--extra", "two words"])
        .with_tools(&tools())
        .build()
        .unwrap();
    let config = plan.args.last().unwrap().clone();
    let expected = [
        "--tool-launch-peer",
        "--synthetic-permission-flag",
        "--model",
        "tool peer [1m]",
        "--effort",
        "high",
        "--extra",
        "two words",
        "--mcp-config",
        &config,
    ];
    assert_eq!(plan.program, program);
    assert_eq!(plan.args, expected);
    assert_eq!(profile.launches.load(Ordering::Relaxed), 1);
    assert_eq!(profile.mappings.load(Ordering::Relaxed), 1);

    let mut spec = SpawnSpec::direct(
        &plan.program,
        &plan.args,
        home.path(),
        PtySize {
            rows: 24,
            cols: 120,
        },
    );
    spec.env = isolated(home.path());
    spec.env.set("AGENT_LINK_TEST_TOOL_REPORT", "1");
    plan.merge_env_into(&mut spec.env);
    let mut agent = AgentSpec::new(profile);
    agent.trace = Some(false);
    let (terminal, _events) = {
        let _guard = common::spawn_lock();
        AgentTerminal::spawn(spec, agent).unwrap()
    };
    let report = read_pty_report(home.path());
    check_report(&report);
    assert_eq!(
        report["args"].as_array().unwrap()[1..],
        expected.map(Value::from)
    );
    drop(terminal);
    let folder = Path::new(&config).parent().unwrap();
    assert!(folder.exists(), "the plan still owns the tool files");
    drop(plan);
    assert!(!folder.exists());
}

/// The options before its own `--`, then an operand.
struct OperandProfile;

impl AgentProfile for OperandProfile {
    fn id(&self) -> &str {
        "operand-peer"
    }
    fn dialog(&self, _: &str) -> Option<Dialog> {
        None
    }
    fn input_ready(&self, _: &str) -> bool {
        false
    }
    fn mcp_backend(&self, _: ToolTransport) -> Option<McpBackend> {
        Some(McpBackend::Claude)
    }
    fn launch(&self, _: &Permissions, _: &TrustPolicy, _: &Path, _: ShellKind) -> LaunchPlan {
        let mut plan = LaunchPlan::new("operand-peer");
        plan.args = ["--full-access", "--", "operand"].map(String::from).into();
        plan
    }
}

#[test]
fn direct_tool_options_stay_before_a_marker_and_refuse_an_extra_one() {
    let home = tempfile::tempdir().unwrap();
    let tools = tools();
    let direct = |profile| DirectLaunchBuilder::new(profile, home.path());
    let plan = direct(&OperandProfile)
        .with_extra_args(["--extra"])
        .with_tools(&tools)
        .build()
        .unwrap();
    let config = &plan.args[3];
    assert_eq!(
        plan.args,
        [
            "--full-access",
            "--extra",
            "--mcp-config",
            config,
            "--",
            "operand"
        ]
    );

    let claude = ProfileRegistry::builtin().get("claude").unwrap();
    let extra = ["--", "first message"];
    let refused = direct(claude.as_ref())
        .with_extra_args(extra)
        .with_tools(&tools)
        .build();
    assert!(
        matches!(&refused, Err(Error::InvalidInput(message)) if message.contains("end-of-options")),
        "{refused:?}"
    );
    // Command-line tools add no options, so nothing can be hidden.
    let cli_only = AgentTools::new().with_cli(CliTool::new(common::fake_agent_path(), "help"));
    let plan = direct(claude.as_ref())
        .with_extra_args(extra)
        .with_tools(&cli_only)
        .build()
        .unwrap();
    assert_eq!(plan.args[2..], extra);
    assert!(plan.tools.is_some());
}

#[test]
fn rpc_tool_options_stay_before_the_launchs_own_marker() {
    let options = RpcLaunchOptions::default()
        .with_permissions(Permissions::Custom {
            args: ["--mine", "--", "operand"].map(String::from).into(),
            env: Vec::new(),
        })
        .with_extra_args(["--add-dir", "/extra"]);
    let claude = ProfileRegistry::builtin().get("claude").unwrap();
    let launch = tools().rpc_launch(claude.as_ref(), &options).unwrap();
    let config = config_path(&launch);
    assert_eq!(
        launch.args[8..],
        [
            "--mine",
            "--add-dir",
            "/extra",
            "--mcp-config",
            config.to_str().unwrap(),
            "--",
            "operand"
        ]
    );
    // A raw launch has no profile to say where its options end, so it's still refused.
    let raw = RpcLaunch::new("claude", &["--mine", "--", "operand"]);
    assert!(matches!(
        tools().configure_rpc(McpBackend::Claude, raw),
        Err(Error::InvalidInput(message)) if message.contains("end-of-options")
    ));
}

fn custom_permissions(args: &[&str]) -> Permissions {
    Permissions::Custom {
        args: args.iter().map(|arg| arg.to_string()).collect(),
        env: Vec::new(),
    }
}

/// Without a model or extra arguments, the session option stays after the launch's own
/// `--`, as it always has. Tool options must not make that launch work without it.
#[test]
fn rpc_tools_never_turn_a_session_option_into_an_operand() {
    let registry = ProfileRegistry::builtin();
    let own = ["--mine", "--", "operand"];
    let options = RpcLaunchOptions::default().with_permissions(custom_permissions(&own));
    let resumed = options.clone().with_resume(true);
    let probe = options.clone().with_probe(true);
    for (id, options) in [("claude", &resumed), ("pi", &resumed), ("pi", &probe)] {
        let profile = registry.get(id).unwrap();
        let refused = tools().rpc_launch(profile.as_ref(), options);
        assert!(
            matches!(&refused, Err(Error::InvalidInput(message)) if message.contains("end-of-options")),
            "{id} {options:?}: {refused:?}"
        );
        // Command-line tools add no options, so the launch stays exactly as it was.
        let cli_only = AgentTools::new().with_cli(CliTool::new(common::fake_agent_path(), "help"));
        let launch = cli_only.rpc_launch(profile.as_ref(), options).unwrap();
        let without_tools = RpcLaunch::for_profile(profile.as_ref(), options).unwrap();
        assert_eq!(launch.args, without_tools.args, "{id}");
    }

    // Otherwise every option, including the session's, goes before the marker.
    let claude = registry.get("claude").unwrap();
    let with_extra = resumed.clone().with_extra_args(["--add-dir", "/extra"]);
    let launch = tools().rpc_launch(claude.as_ref(), &with_extra).unwrap();
    let config = config_path(&launch);
    let config = config.to_str().unwrap();
    assert_eq!(
        launch.args[8..],
        [
            "--mine",
            "--continue",
            "--add-dir",
            "/extra",
            "--mcp-config",
            config,
            "--",
            "operand"
        ]
    );
    let launch = tools().rpc_launch(claude.as_ref(), &options).unwrap();
    let config = config_path(&launch);
    let config = config.to_str().unwrap();
    assert_eq!(
        launch.args[8..],
        ["--mine", "--mcp-config", config, "--", "operand"]
    );

    // ACP servers are sent in a request, so a resumed launch doesn't change.
    let opencode = registry.get("opencode").unwrap();
    let launch = tools().rpc_launch(opencode.as_ref(), &resumed).unwrap();
    assert_eq!(launch.args, ["acp", "--mine", "--", "operand"]);
}

/// The tool checks can't tell that this `--` is a value, so they refuse it.
#[test]
fn tool_options_are_refused_after_a_value_of_two_dashes() {
    let home = tempfile::tempdir().unwrap();
    let claude = ProfileRegistry::builtin().get("claude").unwrap();
    let permissions = custom_permissions(&["--append-system-prompt", "--"]);
    let options = RpcLaunchOptions::default().with_permissions(permissions.clone());
    let tools = tools();
    let rpc = tools.rpc_launch(claude.as_ref(), &options).map(|_| ());
    let direct = DirectLaunchBuilder::new(claude.as_ref(), home.path())
        .with_permissions(permissions)
        .with_tools(&tools)
        .build()
        .map(|_| ());
    for refused in [rpc, direct] {
        assert!(
            matches!(&refused, Err(Error::InvalidInput(message)) if message.contains("end-of-options")),
            "{refused:?}"
        );
    }
}

/// Codex gets the URL as an argument, which `cmd.exe` would split at the `&` if `codex` is
/// a `.cmd` file.
#[test]
fn direct_tool_options_are_checked_on_windows_too() {
    let home = tempfile::tempdir().unwrap();
    let codex = ProfileRegistry::builtin().get("codex").unwrap();
    let url = "http://127.0.0.1:9123/mcp?a=1&b=2";
    let tools = AgentTools::new().with_mcp(McpServer::http("app", url));
    let built = DirectLaunchBuilder::new(codex.as_ref(), home.path())
        .with_tools(&tools)
        .build();
    if cfg!(windows) {
        assert!(
            matches!(&built, Err(Error::InvalidInput(message)) if message.contains("cmd.exe")),
            "{built:?}"
        );
    } else {
        assert!(built.unwrap().args.last().unwrap().contains(url));
    }
}

#[test]
fn rpc_tools_follow_every_override_and_use_the_checked_builder() {
    let options = RpcLaunchOptions::default()
        .with_launcher_override("renamed-claude")
        .with_model(ModelChoice::new("opus").with_effort("low"))
        .with_extra_args(["--add-dir", "/extra"]);
    let registry = ProfileRegistry::builtin();
    let claude = registry.get("claude").unwrap();
    let launch = tools().rpc_launch(claude.as_ref(), &options).unwrap();
    let config = config_path(&launch);
    assert_eq!(launch.launcher, "renamed-claude");
    assert_eq!(
        launch.args[8..],
        [
            "--permission-mode",
            "bypassPermissions",
            "--model",
            "opus",
            "--effort",
            "low",
            "--add-dir",
            "/extra",
            "--mcp-config",
            config.to_str().unwrap()
        ]
    );

    /// Ignores every override, as a profile written before them would.
    #[derive(Default)]
    struct OldHost(AtomicUsize);
    impl AgentProfile for OldHost {
        fn id(&self) -> &str {
            "old-host"
        }
        fn dialog(&self, _: &str) -> Option<Dialog> {
            None
        }
        fn input_ready(&self, _: &str) -> bool {
            false
        }
        fn mcp_backend(&self, _: ToolTransport) -> Option<McpBackend> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Some(McpBackend::Claude)
        }
        fn rpc_launch_with_options(&self, _: &RpcLaunchOptions) -> agent_link::Result<RpcLaunch> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(RpcLaunch::new("old-host", &["--rpc"]))
        }
    }
    let host = OldHost::default();
    assert!(matches!(
        tools().rpc_launch(&host, &options),
        Err(Error::Unsupported(_))
    ));
    assert_eq!(host.0.load(Ordering::Relaxed), 0, "refused before any call");
    let launch = tools().rpc_launch(&host, &RpcLaunchOptions::default());
    assert_eq!(launch.unwrap().args[0], "--rpc");
}

#[cfg(feature = "codex")]
#[test]
fn native_adapter_rejects_a_mismatched_mapping_before_spawn() {
    let home = tempfile::tempdir().unwrap();
    let launch = launch();
    let path = config_path(&launch);
    let spec = RpcSpawnSpec::new(launch, home.path());
    assert!(matches!(
        agent_link::codex::CodexAppServer::spawn(spec, agent_link::codex::CodexLimits::default()),
        Err(Error::Unsupported(_))
    ));
    assert!(!path.parent().unwrap().exists());
}

// Pure checks: the limits and rules that hosts can apply when settings are saved.

mod checks {
    use super::*;
    use agent_link::tools::{
        MAX_CONFIGURATION_BYTES, MAX_MCP_ARGS, MAX_MCP_NAME_BYTES, MAX_NAMED_VALUES, MAX_TOOLS,
        McpConflictKind, RESERVED_ENV_PREFIX, ToolPart, ToolRule,
    };

    const PRIVATE: &str = "private-value";

    fn program() -> PathBuf {
        common::fake_agent_path()
    }

    fn stdio(name: &str) -> McpServer {
        McpServer::stdio(name, program())
    }

    /// Set in the child process that [`in_own_temp`] starts.
    const OWN_TEMP: &str = "AGENT_LINK_TEST_OWN_TEMP";

    /// Whether this is the copy of `test` that runs with a temp folder of its own. Otherwise
    /// it runs that copy and checks that it passed. Other tests and processes create tool
    /// folders in the shared one at any time, so counting them there is never reliable.
    fn in_own_temp(test: &str) -> bool {
        if std::env::var_os(OWN_TEMP).is_some() {
            return true;
        }
        let temp = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--test-threads=1"])
            .env(OWN_TEMP, "1")
            .envs(["TMPDIR", "TMP", "TEMP"].map(|name| (name, temp.path())))
            .status()
            .unwrap();
        assert!(status.success(), "{test}: {status}");
        false
    }

    /// Temporary tool folders, which no check may create. Count them only in a test that
    /// runs [`in_own_temp`].
    fn tool_folders() -> usize {
        let entries = std::fs::read_dir(std::env::temp_dir()).unwrap();
        entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                let name = entry.file_name();
                name.to_string_lossy().starts_with("agent-link-tools-")
            })
            .count()
    }

    #[test]
    fn the_public_limits_are_the_ones_that_attachments_use() {
        assert_eq!(MAX_TOOLS, 64);
        assert_eq!(MAX_CONFIGURATION_BYTES, 64 * 1024);
        assert_eq!(MAX_MCP_NAME_BYTES, 64);
        assert_eq!(MAX_MCP_ARGS, 128);
        assert_eq!(MAX_NAMED_VALUES, 64);
        assert_eq!(RESERVED_ENV_PREFIX, "AGENT_LINK_MCP_");

        let name = |len: usize| "n".repeat(len);
        let args = |count: usize| (0..count).fold(stdio("app"), |s, i| s.arg(format!("{i}")));
        let env = |count: usize| (0..count).fold(stdio("app"), |s, i| s.env(format!("K{i}"), "v"));
        let headers = |count: usize| {
            let server = McpServer::http("app", "https://example.com/mcp");
            (0..count).fold(server, |s, i| s.header(format!("H{i}"), "v"))
        };
        // The size of everything but this one argument.
        let fixed = "app".len() + program().to_str().unwrap().len();
        let sized = |len: usize| stdio("app").arg("x".repeat(len - fixed));
        let cases = [
            (
                stdio(&name(MAX_MCP_NAME_BYTES)),
                stdio(&name(MAX_MCP_NAME_BYTES + 1)),
            ),
            (args(MAX_MCP_ARGS), args(MAX_MCP_ARGS + 1)),
            (env(MAX_NAMED_VALUES), env(MAX_NAMED_VALUES + 1)),
            (headers(MAX_NAMED_VALUES), headers(MAX_NAMED_VALUES + 1)),
            (
                sized(MAX_CONFIGURATION_BYTES),
                sized(MAX_CONFIGURATION_BYTES + 1),
            ),
        ];
        for (at_limit, over) in cases {
            assert_eq!(at_limit.check(), Ok(()));
            let refused = over.check().unwrap_err();
            let attached = AgentTools::new().with_mcp(over);
            assert_eq!(attached.check(), Err(refused));
            // Attachments refuse it with the same text.
            let Err(Error::InvalidInput(text)) = attached.configure_rpc(McpBackend::Codex, raw())
            else {
                panic!("attachments accept what the check refuses");
            };
            assert_eq!(text, refused.to_string());
            let tools = AgentTools::new().with_mcp(at_limit);
            assert!(tools.configure_rpc(McpBackend::Codex, raw()).is_ok());
        }
        let group = |count: usize| {
            (0..count).fold(AgentTools::new(), |tools, i| {
                tools.with_mcp(stdio(&format!("s{i}")))
            })
        };
        assert_eq!(group(MAX_TOOLS).check(), Ok(()));
        let too_many = group(MAX_TOOLS + 1).check().unwrap_err();
        assert_eq!(
            (too_many.part, too_many.rule),
            (ToolPart::Tools, ToolRule::TooMany)
        );
    }

    fn raw() -> RpcLaunch {
        RpcLaunch::new("synthetic-agent", &["--rpc"])
    }

    #[test]
    fn each_shared_problem_names_its_server_part_and_rule() {
        let at = |tools: AgentTools| {
            let problem = tools.check().unwrap_err();
            (problem.server, problem.part, problem.rule)
        };
        let one =
            |server: McpServer| at(AgentTools::new().with_mcp(stdio("first")).with_mcp(server));
        use ToolPart as P;
        use ToolRule as R;
        let http = |url: &str| McpServer::http("second", url);
        for (found, expected) in [
            (one(stdio("bad name")), (Some(1), P::Name, R::Invalid)),
            (one(stdio("")), (Some(1), P::Name, R::Invalid)),
            (one(stdio("first")), (Some(1), P::Name, R::Duplicate)),
            (
                one(McpServer::stdio("second", "relative")),
                (Some(1), P::Executable, R::Invalid),
            ),
            (
                one(http("https://user@example.com")),
                (Some(1), P::Url, R::Invalid),
            ),
            (
                one(http("ftp://example.com")),
                (Some(1), P::Url, R::Invalid),
            ),
            (
                one(http("https://example.com").arg("a")),
                (Some(1), P::Tools, R::WrongTransport),
            ),
            (
                one(stdio("second").header("H", "v")),
                (Some(1), P::Tools, R::WrongTransport),
            ),
            (one(stdio("second").arg("a\0")), (Some(1), P::Args, R::Nul)),
            (
                one(stdio("second").env("1BAD", "v")),
                (Some(1), P::Environment, R::Invalid),
            ),
            (
                one(stdio("second").env("K", "v").env("K", "w")),
                (Some(1), P::Environment, R::Duplicate),
            ),
            (
                one(stdio("second").env(format!("{RESERVED_ENV_PREFIX}X"), "v")),
                (Some(1), P::Environment, R::Reserved),
            ),
            (
                one(http("https://example.com").header("H", "a\nb")),
                (Some(1), P::Headers, R::ControlCharacter),
            ),
            (
                one(http("https://example.com").header("H:", "v")),
                (Some(1), P::Headers, R::Invalid),
            ),
            (
                at(AgentTools::new().with_env("A=B", "v")),
                (None, P::Environment, R::Invalid),
            ),
            (
                at(AgentTools::new().with_cli(CliTool::new(program(), " "))),
                (None, P::Cli, R::Blank),
            ),
        ] {
            assert_eq!(found, expected);
        }
        // A header value may have a tab.
        let tab = http("https://example.com").header("H", "a\tb");
        assert_eq!(tab.check(), Ok(()));
    }

    #[test]
    fn backend_conflicts_name_their_servers_and_create_no_files() {
        if !in_own_temp("checks::backend_conflicts_name_their_servers_and_create_no_files") {
            return;
        }
        let before = tool_folders();
        let template = stdio("template").env("TOKEN", "${HOME}");
        let dollar = McpServer::http("dollar", "https://example.com").header("H", "$HOME");
        let hyphen = stdio("one-two");
        let underscore = stdio("one_two");
        let first = stdio("first").env("SHARED", "1");
        let second = stdio("second").env("SHARED", "2");
        let same = stdio("same").env("SHARED", "1");
        let tools = |servers: &[&McpServer]| {
            let servers = servers.iter().map(|&s| s.clone());
            servers.fold(AgentTools::new(), AgentTools::with_mcp)
        };
        let conflict = |tools: AgentTools, backend| {
            let found = tools.check_backend(backend).unwrap_err();
            (found.kind, found.servers)
        };
        use McpBackend::{Acp, Claude, Codex, Pi};
        use McpConflictKind as K;
        let both = tools(&[&hyphen, &template]);
        assert_eq!(
            conflict(both.clone(), Some(Claude)),
            (K::Expansion, vec![1])
        );
        assert_eq!(conflict(both.clone(), Some(Pi)), (K::Expansion, vec![1]));
        assert_eq!(both.check_backend(Some(Codex)), Ok(()));
        assert_eq!(both.check_backend(Some(Acp)), Ok(()));
        let pi_only = tools(&[&dollar, &hyphen, &underscore]);
        assert_eq!(conflict(pi_only.clone(), Some(Pi)), (K::Expansion, vec![0]));
        assert_eq!(pi_only.check_backend(Some(Claude)), Ok(()));
        let names = tools(&[&hyphen, &first, &underscore]);
        assert_eq!(
            conflict(names.clone(), Some(Pi)),
            (K::NameCollision, vec![0, 2])
        );
        assert_eq!(names.check_backend(Some(Claude)), Ok(()));
        let shared = tools(&[&first, &same, &second]);
        assert_eq!(
            conflict(shared.clone(), Some(Codex)),
            (K::SharedEnvironment, vec![0, 2])
        );
        for backend in [Claude, Pi, Acp] {
            assert_eq!(shared.check_backend(Some(backend)), Ok(()));
        }
        assert_eq!(tools(&[&first, &same]).check_backend(Some(Codex)), Ok(()));
        assert_eq!(
            conflict(shared.clone(), None),
            (K::Unsupported, vec![0, 1, 2])
        );
        assert_eq!(AgentTools::new().check_backend(None), Ok(()));
        assert_eq!(tool_folders(), before);

        // Attachments refuse the same servers, with their usual errors.
        for (tools, backend) in [(both, Claude), (names, Pi), (shared, Codex)] {
            let attached = tools.configure_rpc(backend, raw());
            assert!(
                matches!(attached, Err(Error::InvalidInput(_))),
                "{backend:?}"
            );
        }
        assert_eq!(tool_folders(), before);
    }

    #[test]
    fn checks_never_show_values() {
        let private = McpServer::http("app", format!("https://example.com/{PRIVATE}"))
            .header("H", format!("{PRIVATE}\n"));
        let problem = private.check().unwrap_err();
        let conflict = AgentTools::new()
            .with_mcp(stdio("app").env("K", format!("${{{PRIVATE}}}")))
            .check_backend(Some(McpBackend::Claude))
            .unwrap_err();
        let shown = format!("{problem} {problem:?} {conflict} {conflict:?}");
        assert!(!shown.contains(PRIVATE), "{shown}");
    }
}
