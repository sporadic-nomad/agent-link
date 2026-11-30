//! Offline pinned synthetic protocol tests through the shared Rust fake-agent.
mod common;
#[cfg(all(unix, feature = "probe-models"))]
#[path = "claude_adapter/models.rs"]
mod models;
#[path = "claude_adapter/resume.rs"]
mod resume;
use agent_link::Error;
use agent_link::agent::{ModelChoice, Permissions, RpcLaunch, RpcLaunchOptions};
use agent_link::claude::*;
use agent_link::portable::EventKind;
use agent_link::rpc::RpcSpawnSpec;
use std::time::Instant;
fn deadline() -> Instant {
    common::deadline()
}
fn isolated(launch: RpcLaunch, home: &std::path::Path) -> RpcSpawnSpec {
    let mut spec = RpcSpawnSpec::new(launch, home);
    spec.shell = Some("/bin/sh".into());
    spec.env.inherit = false;
    spec.env
        .set("HOME", home)
        .set("USERPROFILE", home)
        .set("PATH", std::env::var_os("PATH").unwrap_or_default());
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        spec.env.set("SystemRoot", root);
    }
    spec
}
fn spawn(scene: &str, native_events: NativeEvents) -> (tempfile::TempDir, ClaudeSession, Events) {
    let temp = tempfile::tempdir().unwrap();
    let launch = RpcLaunch::new(
        common::fake_agent_path().to_str().unwrap(),
        &["--claude-peer", scene],
    );
    let (session, events) = ClaudeSession::spawn_with_options(
        isolated(launch, temp.path()),
        Options {
            native_events,
            ..Options::default()
        },
        None,
    )
    .unwrap();
    assert!(matches!(
        &*session
            .initialize(deadline())
            .unwrap()
            .wait_until(deadline())
            .unwrap(),
        Outcome::Response(_)
    ));
    events.recv_until(deadline()).unwrap();
    (temp, session, events)
}
#[test]
fn persistent_real_pipes_keep_permission_channel_after_result() {
    for retention in [NativeEvents::Retain, NativeEvents::Omit] {
        let (_temp, session, events) = spawn("persistent", retention);
        for uuid in ["first", "second"] {
            let sent = session.send("synthetic", Some(uuid), deadline()).unwrap();
            let result = events.recv_until(deadline()).unwrap();
            assert!(matches!(
                result.portable.kind,
                EventKind::TurnCompleted { .. }
            ));
            assert_eq!(result.native.is_some(), retention == NativeEvents::Retain);
            assert_eq!(
                session.snapshot().last_result.unwrap()["user_message_uuids"][0],
                uuid
            );
            assert!(matches!(
                &*sent.wait_until(deadline()).unwrap(),
                Outcome::Written
            ));
            events.recv_until(deadline()).unwrap();
            let approval = events.recv_until(deadline()).unwrap().approval.unwrap();
            assert_eq!(approval.request_id(), "permission-exact");
            assert_eq!(approval.request()["request"]["tool_name"], "Read");
            let reply = approval.respond(None, Some("synthetic denial")).unwrap();
            events.recv_until(deadline()).unwrap();
            assert!(matches!(
                &*reply.wait_until(deadline()).unwrap(),
                Outcome::Written
            ));
            assert!(session.failure().is_none());
        }
        assert!(matches!(
            &*session
                .interrupt(deadline())
                .unwrap()
                .wait_until(deadline())
                .unwrap(),
            Outcome::Response(_)
        ));
        session.close();
        assert_eq!(session.failure(), Some(Failure::Closed));
    }
}
#[test]
fn result_then_late_eof_keeps_terminal_usage_after_consumer_stops() {
    for retention in [NativeEvents::Retain, NativeEvents::Omit] {
        let (_temp, session, events) = spawn("eof", retention);
        session.send("synthetic", Some("one"), deadline()).unwrap();
        let result = events.recv_until(deadline()).unwrap();
        assert!(matches!(
            result.portable.kind,
            EventKind::TurnCompleted { .. }
        ));
        assert!(events.recv_until(deadline()).is_none());
        assert_eq!(session.failure(), Some(Failure::Eof));
        assert_eq!(
            session.snapshot().last_result.unwrap()["usage"]["input_tokens"],
            17
        );
    }
}

#[cfg(feature = "approvals")]
#[test]
fn approval_callbacks_delegation_panic_invalid_input_and_stale_clones_use_real_pipes() {
    use agent_link::approvals::{
        ClaudeDecision, Executor, Limits, Outcome as CallbackOutcome, Reply,
    };
    let executor = Executor::new(Limits::default()).unwrap();
    let (_temp, session, events) = spawn("persistent", NativeEvents::Omit);
    for mode in ["delegate", "panic", "invalid", "deny"] {
        session.send("synthetic", Some(mode), deadline()).unwrap();
        let approval = loop {
            if let Some(approval) = events.recv_until(deadline()).unwrap().approval {
                break approval;
            }
        };
        let clone = approval.clone();
        let ticket = executor
            .claude(approval, deadline(), move |request| {
                assert_eq!(request.id, "permission-exact");
                assert_eq!(request.native["request"]["tool_name"], "Read");
                match mode {
                    "delegate" => ClaudeDecision::Delegate,
                    "panic" => panic!("synthetic callback failure"),
                    "invalid" => ClaudeDecision::Allow(serde_json::json!([])),
                    _ => ClaudeDecision::Deny("fixture denial".into()),
                }
            })
            .unwrap();
        let outcome = ticket.wait_until(deadline()).unwrap();
        let written = match &*outcome {
            CallbackOutcome::Delegated => {
                assert_eq!(mode, "delegate");
                clone
                    .respond(None, Some("host denial after delegation"))
                    .unwrap()
                    .wait_until(deadline())
                    .unwrap()
            }
            CallbackOutcome::Replied(Reply::Claude(Ok(write))) => {
                write.wait_until(deadline()).unwrap()
            }
            _ => panic!("callback did not settle with native reply/delegation"),
        };
        assert!(matches!(&*written, Outcome::Written));
        assert!(clone.respond(None, Some("duplicate")).is_err());
        events.recv_until(deadline()).unwrap();
    }
    session.close();
}

#[test]
fn default_budgets_deliver_large_text_and_permission_envelopes() {
    for retention in [NativeEvents::Retain, NativeEvents::Omit] {
        let (_temp, session, events) = spawn("large", retention);
        let payload = "x".repeat(6 * 1024 * 1024);
        let sent = session.send(&payload, Some("large"), deadline()).unwrap();
        let event = events.recv_until(deadline()).unwrap();
        assert!(
            matches!(event.portable.kind, EventKind::Text { ref text, .. } if text == &payload)
        );
        assert_eq!(event.native.is_some(), retention == NativeEvents::Retain);
        let approval = events.recv_until(deadline()).unwrap().approval.unwrap();
        assert_eq!(approval.request()["request"]["input"]["file_path"], payload);
        let reply = approval
            .respond(Some(&serde_json::json!({"file_path": payload})), None)
            .unwrap();
        events.recv_until(deadline()).unwrap();
        assert!(matches!(
            &*sent.wait_until(deadline()).unwrap(),
            Outcome::Written
        ));
        assert!(matches!(
            &*reply.wait_until(deadline()).unwrap(),
            Outcome::Written
        ));
        assert!(session.failure().is_none());
        session.close();
    }
}

#[test]
fn launch_options_change_nothing_until_set_and_never_add_a_resume_argument() {
    let custom = Permissions::Custom {
        args: vec!["--permission-mode".into(), "plan".into()],
        env: vec![("MINE".into(), "1".into())],
    };
    for permissions in [Permissions::Unattended, Permissions::AgentDefault, custom] {
        for stdio_approvals in [false, true] {
            let expected = launch(&permissions, stdio_approvals);
            let options = RpcLaunchOptions::default().with_permissions(permissions.clone());
            for (resume, probe) in [(false, false), (true, false), (false, true), (true, true)] {
                let options = options.clone().with_resume(resume).with_probe(probe);
                let built = launch_with_options(&options, stdio_approvals).unwrap();
                assert_eq!(built, expected, "resume={resume} probe={probe}");
            }
        }
    }
    assert_eq!(
        launch(&Permissions::Unattended, true).args.join(" "),
        "--output-format stream-json --input-format stream-json --verbose \
         --permission-mode bypassPermissions --permission-prompt-tool stdio"
    );
}

#[test]
fn launch_options_refuse_what_claude_cannot_apply_or_could_hide() {
    let options = RpcLaunchOptions::default();
    let effort = ModelChoice::new("opus").with_effort("minimal");
    assert!(matches!(
        launch_with_options(&options.clone().with_model(effort), false),
        Err(Error::Unsupported(_))
    ));
    let without_model = ModelChoice::new("").with_effort("high");
    let repeated = Permissions::Custom {
        args: vec!["--model=s3cret".into()],
        env: Vec::new(),
    };
    // `--tools` takes bare words until the next option.
    let several_values = Permissions::Custom {
        args: vec!["--tools".into(), "Read".into()],
        env: Vec::new(),
    };
    let extended = options
        .clone()
        .with_permissions(several_values)
        .with_extra_args(["s3cret"]);
    for stdio_approvals in [false, true] {
        assert!(matches!(
            launch_with_options(&extended, stdio_approvals),
            Err(Error::InvalidInput(message))
                if message.contains("first extra argument") && !message.contains("s3cret")
        ));
    }
    // `ClaudeSession::spawn` adds `--resume=ID` last, where `--` would make it a prompt.
    let marker = Permissions::Custom {
        args: vec!["--".into(), "s3cret".into()],
        env: Vec::new(),
    };
    let model = ModelChoice::new("opus");
    for (options, conflict) in [
        (options.clone().with_model(without_model), "model"),
        (
            options.clone().with_launcher_override("./s3cret"),
            "program",
        ),
        (
            options.clone().with_extra_args(["--resume=s3cret"]),
            "--resume",
        ),
        (
            options.clone().with_extra_args(["--model", "s3cret"]),
            "--model",
        ),
        (options.clone().with_extra_args(["--", "s3cret"]), "--"),
        (options.clone().with_permissions(marker), "--"),
        (
            options.with_permissions(repeated).with_model(model),
            "--model",
        ),
    ] {
        let error = match launch_with_options(&options, true) {
            Err(Error::InvalidInput(message)) => message,
            other => panic!("{conflict}: {other:?}"),
        };
        assert!(error.contains(conflict), "{conflict}: {error}");
        assert!(!error.contains("s3cret"), "{error}");
    }
}

#[test]
fn launch_options_and_a_resume_id_reach_the_real_child_in_order() {
    const EXTRA: &str = r#"it's "quoted" $HOME \ text"#;
    let temp = tempfile::tempdir().unwrap();
    let options = RpcLaunchOptions::default()
        .with_launcher_override(common::fake_agent_path().to_str().unwrap())
        .with_model(ModelChoice::new("claude opus [1m]").with_effort("high"))
        .with_extra_args(["--append-system-prompt", EXTRA]);
    let mut launch = launch_with_options(&options, true).unwrap();
    // The fake agent chooses its peer from its first two words.
    let scene = ["--claude-peer", "report-launch"].map(String::from);
    launch.args.splice(0..0, scene);
    let (session, events) = ClaudeSession::spawn(
        isolated(launch, temp.path()),
        Limits::default(),
        Some("provider-session".into()),
    )
    .unwrap();
    assert!(matches!(
        &*session
            .initialize(deadline())
            .unwrap()
            .wait_until(deadline())
            .unwrap(),
        Outcome::Response(_)
    ));
    events.recv_until(deadline()).unwrap();
    // Sending is refused until Claude reports the expected session ID.
    session.send("synthetic", Some("one"), deadline()).unwrap();
    assert!(matches!(
        events.recv_until(deadline()).unwrap().portable.kind,
        EventKind::TurnCompleted { .. }
    ));
    let report = std::fs::read(temp.path().join("claude-launch.json")).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&report).unwrap();
    assert_eq!(
        report["args"],
        serde_json::json!([
            "--output-format",
            "stream-json",
            "--input-format",
            "stream-json",
            "--verbose",
            "--permission-mode",
            "bypassPermissions",
            "--permission-prompt-tool",
            "stdio",
            "--model",
            "claude opus [1m]",
            "--effort",
            "high",
            "--append-system-prompt",
            EXTRA,
            "--resume=provider-session"
        ])
    );
    assert_eq!(report["reads_session_state"], "1");
    session.close();
}

/// The adapter adds its resume argument before the step is built, so the agent gets both.
/// Old inputs still work.
#[cfg(unix)]
#[test]
fn the_final_environment_step_keeps_the_resume_argument() {
    use agent_link::final_env::FinalEnv;
    use agent_link::rpc::RpcSpawn;
    use common::startup::{Home, SYSTEM_PATH, login_shells};

    for shell in login_shells() {
        let home = Home::new();
        home.startup(&shell, &shell.export("CLAUDE_CONFIG_DIR", "/startup"));
        let mut launch = home.agent(&[]);
        launch.args = vec!["--claude-peer".into(), "persistent".into()];
        let spec = || {
            let mut spec = RpcSpawnSpec::new(launch.clone(), home.dir());
            spec.shell = Some(shell.path.clone());
            spec.env = home.env();
            spec.env.set("CLAUDE_CONFIG_DIR", "/accounts/one");
            spec
        };
        let resume = || Some("exact id".to_owned());
        let (old, _events) = ClaudeSession::spawn(spec(), Limits::default(), resume()).unwrap();
        let before = home.report();
        old.close();
        assert_eq!(before.var("CLAUDE_CONFIG_DIR"), Some("/startup"));

        let spawn = || RpcSpawn::from(spec()).with_final_env(FinalEnv::new(SYSTEM_PATH));
        let (new, _events) = ClaudeSession::spawn(spawn(), Limits::default(), resume()).unwrap();
        let after = home.report();
        new.close();
        assert_eq!(after.var("CLAUDE_CONFIG_DIR"), Some("/accounts/one"));
        assert_eq!(after.var("PATH"), Some(SYSTEM_PATH));
        assert_eq!(after.args, before.args, "{}", shell.name);
        let args = ["--claude-peer", "persistent", "--resume=exact id"];
        assert_eq!(after.args[1..], args, "{}", shell.name);

        let options = Options::default();
        let (session, _events) = ClaudeSession::spawn_with_options(spawn(), options, None).unwrap();
        assert_eq!(home.report().args[1..], args[..2]);
        let ready = session.initialize(deadline()).unwrap();
        assert!(matches!(
            &*ready.wait_until(deadline()).unwrap(),
            Outcome::Response(_)
        ));
        session.close();
    }
}
