//! Offline stable-v1 conformance over owned subprocess pipes, in isolated homes.
mod common;
use agent_link::acp::*;
use agent_link::agent::RpcLaunch;
use agent_link::portable::{CompletionStatus, EventKind};
use agent_link::rpc::RpcSpawnSpec;
use std::time::{Duration, Instant};
fn deadline() -> Instant {
    common::deadline()
}
/// `AcpEvent` has only public fields, so downstream code can build one and take it apart
/// without `..`. Fails to compile if a private field joins them.
#[allow(dead_code)]
fn acp_event_keeps_its_public_shape(event: AcpEvent) -> AcpEvent {
    let AcpEvent {
        portable,
        native,
        permission,
    } = event;
    AcpEvent {
        portable,
        native,
        permission,
    }
}
fn spawn(scene: &str) -> (tempfile::TempDir, AcpClient, AcpEvents) {
    let temp = tempfile::tempdir().unwrap();
    let launch = RpcLaunch::new(
        common::fake_agent_path().to_str().unwrap(),
        &["--acp-peer", scene],
    );
    let mut spec = RpcSpawnSpec::new(launch, temp.path());
    spec.shell = Some("/bin/sh".into());
    spec.env.inherit = false;
    spec.env
        .set("HOME", temp.path())
        .set("USERPROFILE", temp.path())
        .set("PATH", std::env::var_os("PATH").unwrap_or_default());
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        spec.env.set("SystemRoot", root);
    }
    let (app, events) = AcpClient::spawn(spec, AcpLimits::default()).unwrap();
    (temp, app, events)
}
fn result(ticket: RequestTicket) {
    assert!(matches!(
        &*ticket.wait_until(deadline()).expect("settled request"),
        RequestOutcome::Response(_)
    ));
}

#[cfg(feature = "tools")]
#[test]
fn prepared_tools_reach_the_native_child_session_request() {
    use agent_link::tools::{AgentTools, McpBackend, McpServer};
    let home = tempfile::tempdir().unwrap();
    let launch = AgentTools::new()
        .with_mcp(
            McpServer::stdio("my_app", common::fake_agent_path())
                .arg("context")
                .env("APP_ENDPOINT", "synthetic-endpoint"),
        )
        .with_mcp(
            McpServer::http("my_http", "http://127.0.0.1:9123/mcp")
                .header("Authorization", "synthetic-token"),
        )
        .configure_rpc(
            McpBackend::Acp,
            RpcLaunch::new(
                common::fake_agent_path().to_str().unwrap(),
                &["--acp-peer", "tools"],
            ),
        )
        .unwrap();
    let expected = launch
        .tools
        .as_ref()
        .unwrap()
        .acp_servers()
        .unwrap()
        .clone();
    let mut spec = RpcSpawnSpec::new(launch, home.path());
    spec.shell = Some("/bin/sh".into());
    spec.env.inherit = false;
    spec.env
        .set("HOME", home.path())
        .set("USERPROFILE", home.path())
        .set("PATH", std::env::var_os("PATH").unwrap_or_default());
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        spec.env.set("SystemRoot", root);
    }
    let (app, events) = AcpClient::spawn(spec, AcpLimits::default()).unwrap();
    result(app.initialize("fixture", "1", deadline()).unwrap());
    let ticket = app
        .session_new(home.path().to_str().unwrap(), deadline())
        .unwrap();
    let outcome = ticket.wait_until(deadline()).expect("session response");
    match &*outcome {
        RequestOutcome::Response(value) => assert_eq!(value["receivedMcp"], expected),
        other => panic!("unexpected session result: {other:?}"),
    }
    drop(events);
    app.close();
}
fn ready(scene: &str) -> (tempfile::TempDir, AcpClient, AcpEvents) {
    let (temp, app, events) = spawn(scene);
    result(app.initialize("fixture", "1", deadline()).unwrap());
    result(
        app.session_new(temp.path().to_str().unwrap(), deadline())
            .unwrap(),
    );
    (temp, app, events)
}
#[test]
fn strict_load_routes_history_before_response_and_prompt_preserves_late_events() {
    let (temp, app, events) = spawn("normal");
    result(app.initialize("fixture", "1", deadline()).unwrap());
    result(
        app.session_load("s", temp.path().to_str().unwrap(), deadline())
            .unwrap(),
    );
    result(app.prompt("hello", deadline()).unwrap());
    let mut history = false;
    let mut late = false;
    let mut terminal = false;
    while !late {
        let event = events.recv_until(deadline()).expect("ordered observations");
        match &event.portable.kind {
            EventKind::Text { text, .. } if text == "history" => history = true,
            EventKind::Text { text, .. } if text == "late" => {
                assert!(terminal);
                late = true;
            }
            EventKind::TurnCompleted {
                status: CompletionStatus::Completed,
            } => terminal = true,
            _ => {}
        }
    }
    assert!(history && terminal);
    assert!(!app.snapshot().prompting);
    app.close();
}
/// Unoffered choices must never reach the peer, which stops if it gets one.
#[test]
fn modes_and_config_options_change_only_to_offered_values() {
    let (_temp, app, events) = ready("controls");
    let mode = || app.snapshot().modes.unwrap()["currentModeId"].clone();
    let value = |category| {
        let snapshot = app.snapshot();
        snapshot.config_option(category).unwrap()["currentValue"].clone()
    };
    assert_eq!((mode(), value("model")), ("ask".into(), "small".into()));
    assert!(matches!(
        app.session_set_mode("yolo", deadline()),
        Err(AcpError::NotOffered)
    ));
    assert!(matches!(
        app.session_set_config_option("llm", "huge", deadline()),
        Err(AcpError::NotOffered)
    ));

    let snapshot = app.snapshot();
    let model = snapshot.config_option("model").unwrap()["id"].clone();
    let model = model.as_str().unwrap();
    result(
        app.session_set_config_option(model, "large", deadline())
            .unwrap(),
    );
    assert_eq!(value("model"), "large");
    // The old snapshot doesn't change.
    assert_eq!(
        snapshot.config_option("model").unwrap()["currentValue"],
        "small"
    );

    let refused = app
        .session_set_config_option("effort", "high", deadline())
        .unwrap();
    assert!(matches!(
        &*refused.wait_until(deadline()).expect("native refusal"),
        RequestOutcome::RemoteError(_)
    ));
    assert_eq!(value("thought_level"), "low");

    result(app.session_set_mode("code", deadline()).unwrap());
    loop {
        let event = events.recv_until(deadline()).expect("mode update");
        let native = event.native.unwrap();
        if native["params"]["update"]["sessionUpdate"] == "current_mode_update" {
            break;
        }
    }
    assert_eq!(mode(), "ask");
    result(app.prompt("hello", deadline()).unwrap());
    assert_eq!(app.failure(), None);
    app.close();
}
#[test]
fn permissions_are_explicit_and_cancellation_awaits_prompt_result() {
    for scene in ["permission", "cancel"] {
        let (_temp, app, events) = ready(scene);
        let prompt = app.prompt("hello", deadline()).unwrap();
        let p = loop {
            if let Some(p) = events
                .recv_until(deadline())
                .expect("permission")
                .permission
            {
                break p;
            }
        };
        if scene == "cancel" {
            let _write = app.cancel(deadline()).unwrap();
            assert!(p.select("yes").is_err());
        } else {
            assert!(p.select("unoffered").is_err());
            let _write = p.select("no").unwrap();
            assert!(p.select("yes").is_err());
        }
        result(prompt);
        assert!(!app.snapshot().prompting);
        app.close();
    }
}
/// The shapes that T-004 recorded for OpenCode 2.4.2: a made-up ID is rejected, a resume
/// replays nothing, a subagent's updates and requests have the main session's ID and a
/// mark, and options come as `allow_once`, `allow_always`, `reject_once`.
#[test]
fn recorded_opencode_sessions_restore_exactly_and_keep_subagent_marks() {
    let (temp, app, events) = spawn("opencode-2.4.2");
    let cwd = temp.path().to_str().unwrap();
    result(app.initialize("fixture", "1", deadline()).unwrap());
    let refused = app.session_resume("made-up", cwd, deadline()).unwrap();
    let refused = refused.wait_until(deadline()).unwrap();
    assert!(matches!(&*refused, RequestOutcome::RemoteError(_)));
    assert_eq!(app.snapshot().session_id, None);
    result(app.session_resume("s", cwd, deadline()).unwrap());
    assert_eq!(app.snapshot().session_id.as_deref(), Some("s"));

    let prompt = app.prompt("hello", deadline()).unwrap();
    let mut texts = Vec::new();
    let mut completed = false;
    while !completed {
        let event = events.recv_until(deadline()).expect("ordered observations");
        let session = event.portable.context.session_id.clone();
        let mark = |native: &serde_json::Value| native["opencode/child-session"]["parentID"] == "s";
        match &event.portable.kind {
            EventKind::Text { text, .. } => {
                assert_eq!(session.as_deref(), Some("s"));
                let native = event.native.unwrap();
                texts.push((text.clone(), mark(&native["params"]["update"]["_meta"])));
            }
            EventKind::ApprovalRequested => {
                assert_eq!(session.as_deref(), Some("s"));
                let permission = event.permission.unwrap();
                let request = permission.request();
                assert!(mark(&request["toolCall"]["_meta"]));
                let kinds = request["options"].as_array().unwrap().iter();
                let kinds: Vec<_> = kinds.map(|option| option["kind"].clone()).collect();
                assert_eq!(kinds, ["allow_once", "allow_always", "reject_once"]);
                // The peer checks that it got the broadest one.
                let _write = permission.select("o2").unwrap();
            }
            EventKind::TurnCompleted { status } => {
                assert_eq!(*status, CompletionStatus::Completed);
                assert!(event.portable.context.request_id.is_some());
                completed = true;
            }
            _ => {}
        }
    }
    assert_eq!(texts, [("child".into(), true), ("done".into(), false)]);
    result(prompt);
    app.close();
}
#[test]
fn eof_and_deadline_keep_execution_unknown_and_events_do_not_own_tickets() {
    for scene in ["eof", "silent"] {
        let (_temp, app, events) = ready(scene);
        drop(events);
        let prompt = app
            .prompt("hello", Instant::now() + Duration::from_millis(200))
            .unwrap();
        assert!(matches!(
            &*prompt.wait_until(deadline()).expect("finite settlement"),
            RequestOutcome::OutcomeUnknown { .. }
        ));
        assert!(matches!(
            app.failure(),
            Some(Failure::Eof | Failure::DeadlineExceeded)
        ));
        app.close();
    }
}
#[test]
fn incompatible_protocol_is_terminal() {
    let (_temp, app, _events) = spawn("version");
    let init = app.initialize("fixture", "1", deadline()).unwrap();
    assert!(matches!(
        &*init.wait_until(deadline()).unwrap(),
        RequestOutcome::OutcomeUnknown {
            failure: Failure::Protocol,
            ..
        }
    ));
    assert_eq!(app.failure(), Some(Failure::Protocol));
}

/// Both constructors accept old and new inputs.
#[cfg(unix)]
#[test]
fn the_final_environment_step_reaches_the_agent() {
    use agent_link::final_env::FinalEnv;
    use agent_link::rpc::RpcSpawn;
    use common::startup::{Home, SYSTEM_PATH, login_shells};

    for shell in login_shells() {
        let home = Home::new();
        home.startup(&shell, &shell.export("OPENCODE_PERMISSION", "ask"));
        let mut launch = home.agent(&[]);
        launch.args = vec!["--acp-peer".into(), "normal".into()];
        launch.env_defaults = vec![("OPENCODE_PERMISSION".into(), "allow".into())];
        let spec = || {
            let mut spec = RpcSpawnSpec::new(launch.clone(), home.dir());
            spec.shell = Some(shell.path.clone());
            spec.env = home.env();
            spec
        };
        let spawn = || RpcSpawn::from(spec()).with_final_env(FinalEnv::new(SYSTEM_PATH));
        let (old, _events) = AcpClient::spawn(spec(), AcpLimits::default()).unwrap();
        assert_eq!(home.report().var("OPENCODE_PERMISSION"), Some("ask"));
        old.close();
        let (new, _events) = AcpClient::spawn(spawn(), AcpLimits::default()).unwrap();
        assert_eq!(home.report().var("OPENCODE_PERMISSION"), Some("allow"));
        new.close();
        let options = AcpOptions::default();
        let (app, _events) = AcpClient::spawn_with_options(spawn(), options).unwrap();
        let report = home.report();
        assert_eq!(report.var("OPENCODE_PERMISSION"), Some("allow"));
        assert_eq!(report.args[1..], ["--acp-peer", "normal"]);
        result(app.initialize("test", "1", deadline()).unwrap());
        app.close();
    }
}
