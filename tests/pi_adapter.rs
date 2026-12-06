//! Pi's RPC mode over real pipes, against the shared fake agent's synthetic Pi peer, in
//! isolated homes. No Pi process runs.
mod common;
use agent_link::Error;
use agent_link::agent::profiles::PiProfile;
use agent_link::agent::{ModelChoice, RpcLaunch, RpcLaunchOptions};
use agent_link::pi::*;
use agent_link::portable::{CompletionStatus, EventKind, ItemState, Provider, ToolKind};
use agent_link::rpc::{RpcSpawnSpec, RpcTransportError};
use serde_json::json;
use std::time::{Duration, Instant};

fn deadline() -> Instant {
    common::deadline()
}

fn spec(args: &[&str], home: &std::path::Path) -> RpcSpawnSpec {
    let mut launch = RpcLaunch::new(common::fake_agent_path().to_str().unwrap(), &["--pi-peer"]);
    launch.args.extend(args.iter().map(|a| a.to_string()));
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

fn spawn_with(scene: &str, options: Options) -> (tempfile::TempDir, PiSession, Events) {
    let home = tempfile::tempdir().unwrap();
    let spec = spec(&[scene, "--mode", "rpc"], home.path());
    let (session, events) = PiSession::spawn(spec, options).unwrap();
    (home, session, events)
}

fn spawn(scene: &str) -> (tempfile::TempDir, PiSession, Events) {
    spawn_with(scene, Options::default())
}

fn next(events: &Events) -> Event {
    events.recv_until(deadline()).expect("an event")
}

fn settled(ticket: &Ticket) -> std::sync::Arc<Outcome> {
    ticket.wait_until(deadline()).expect("a settled ticket")
}

/// Asks for the state and reads its response event.
fn ready(session: &PiSession, events: &Events) {
    let ticket = session.get_state(deadline()).unwrap();
    assert!(matches!(&*settled(&ticket), Outcome::Response(_)));
    let event = next(events);
    assert_eq!(event.response.unwrap().command, Command::GetState);
}

fn args(home: &std::path::Path) -> Vec<String> {
    let text = std::fs::read_to_string(home.join("pi-args.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn a_prompt_is_accepted_then_runs_until_agent_settled() {
    for retention in [NativeEvents::Retain, NativeEvents::Omit] {
        let mut options = Options::default();
        options.native_events = retention;
        let (_home, session, events) = spawn_with("session", options);
        ready(&session, &events);
        let snapshot = session.snapshot();
        assert_eq!(snapshot.session_id.as_deref(), Some("fixture-session"));
        assert!(snapshot.session_file.is_some());
        let prompt = session.prompt("fixture prompt", deadline()).unwrap();
        assert_eq!(
            settled(&prompt).disposition(),
            Some(PromptDisposition::Started)
        );
        // The response comes first, and the run ends only at `agent_settled`.
        let response = next(&events);
        assert_eq!(response.response.as_ref().unwrap().id, prompt.id());
        assert_eq!(response.native.is_some(), retention == NativeEvents::Retain);
        let mut kinds = Vec::new();
        loop {
            let event = next(&events);
            assert_eq!(event.portable.context.provider, Provider::Pi);
            let session_id = event.portable.context.session_id.as_deref();
            assert_eq!(session_id, Some("fixture-session"));
            let end = matches!(event.portable.kind, EventKind::TurnCompleted { .. });
            kinds.push(event.portable.kind);
            if end {
                break;
            }
        }
        assert!(matches!(kinds[0], EventKind::TurnStarted));
        assert!(kinds.contains(&EventKind::Tool {
            tool: ToolKind::Command,
            state: ItemState::Completed
        }));
        let text: String = kinds
            .iter()
            .filter_map(|kind| match kind {
                EventKind::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "Looking first.Looking first.All done.All done.");
        assert!(
            *kinds.last().unwrap()
                == EventKind::TurnCompleted {
                    status: CompletionStatus::Completed
                }
        );
        let snapshot = session.snapshot();
        assert!(!snapshot.running);
        assert_eq!(snapshot.last_settled, Some(CompletionStatus::Completed));
        assert!(session.failure().is_none());
        session.close();
        assert_eq!(session.failure(), Some(Failure::Closed));
    }
}

#[test]
fn refused_and_handled_prompts_start_no_run() {
    for (scene, success) in [("refuse", false), ("handled", true)] {
        let (_home, session, events) = spawn(scene);
        let prompt = session.prompt("fixture prompt", deadline()).unwrap();
        let outcome = settled(&prompt);
        let response = next(&events).response.unwrap();
        assert_eq!(response.success, success);
        if success {
            assert_eq!(outcome.disposition(), Some(PromptDisposition::Handled));
        } else {
            assert!(
                matches!(&*outcome, Outcome::CommandError(record) if record["error"] == "fixture refusal")
            );
        }
        // Nothing else arrives, and the session goes on.
        assert!(
            events
                .recv_until(Instant::now() + Duration::from_millis(200))
                .is_none()
        );
        assert!(session.failure().is_none());
    }
}

#[test]
fn abort_is_answered_after_the_run_settles() {
    let (_home, session, events) = spawn("abort");
    let prompt = session.prompt("fixture prompt", deadline()).unwrap();
    settled(&prompt);
    next(&events);
    assert!(matches!(
        next(&events).portable.kind,
        EventKind::TurnStarted
    ));
    next(&events);
    assert!(session.snapshot().running);
    let abort = session.abort(deadline()).unwrap();
    let mut end = None;
    loop {
        let event = next(&events);
        if let EventKind::TurnCompleted { status } = event.portable.kind {
            end = Some(status);
        }
        if let Some(response) = event.response {
            assert_eq!(response.command, Command::Abort);
            assert!(end.is_some(), "the response follows agent_settled");
            break;
        }
    }
    assert_eq!(end, Some(CompletionStatus::Interrupted));
    assert!(matches!(&*settled(&abort), Outcome::Response(_)));
}

#[test]
fn dialogs_are_answered_once_and_cancelled_when_their_time_runs_out() {
    let mut options = Options::default();
    options.limits.dialog_timeout = Duration::from_millis(500);
    let (_home, session, events) = spawn_with("dialog", options);
    let prompt = session.prompt("fixture prompt", deadline()).unwrap();
    settled(&prompt);
    let dialog = loop {
        if let Some(dialog) = next(&events).dialog {
            break dialog;
        }
    };
    assert_eq!(dialog.kind(), DialogKind::Select);
    assert!(matches!(
        dialog.select("Not offered"),
        Err(PiError::InvalidAnswer)
    ));
    let reply = dialog.select("First").unwrap();
    assert!(matches!(&*settled(&reply), Outcome::Written));
    assert!(matches!(dialog.cancel(), Err(PiError::StaleDialog)));
    let received = next(&events);
    let record = &received.native.as_ref().unwrap()["record"];
    assert_eq!(
        *record,
        json!({"type":"extension_ui_response","id":"fixture-dialog-select","value":"First"})
    );
    // The editor dialog isn't answered: the adapter cancels it.
    let editor = next(&events).dialog.unwrap();
    assert_eq!(editor.kind(), DialogKind::Editor);
    let received = next(&events);
    let record = &received.native.as_ref().unwrap()["record"];
    assert_eq!(
        *record,
        json!({"type":"extension_ui_response","id":"fixture-dialog-editor","cancelled":true})
    );
    assert!(matches!(editor.answer("late"), Err(PiError::StaleDialog)));
    let status = loop {
        if let EventKind::TurnCompleted { status } = next(&events).portable.kind {
            break status;
        }
    };
    assert_eq!(status, CompletionStatus::Completed);
    let snapshot = session.snapshot();
    assert_eq!((snapshot.dialogs, snapshot.expired_dialogs), (0, 1));
    assert!(session.failure().is_none());
}

#[test]
fn eof_mid_run_ends_the_session_and_settles_what_is_left() {
    let (_home, session, events) = spawn("eof-mid-run");
    let prompt = session.prompt("fixture prompt", deadline()).unwrap();
    assert!(matches!(&*settled(&prompt), Outcome::Response(_)));
    next(&events);
    assert!(matches!(
        next(&events).portable.kind,
        EventKind::TurnStarted
    ));
    next(&events);
    assert!(events.recv_until(deadline()).is_none());
    assert_eq!(session.failure(), Some(Failure::Eof));
    assert!(matches!(
        session.get_state(deadline()),
        Err(PiError::Closed(Failure::Eof))
    ));
}

#[test]
fn a_parse_error_or_an_oversized_record_ends_the_session() {
    let (_home, session, _events) = spawn("parse-error");
    let ticket = session.get_state(deadline()).unwrap();
    assert!(matches!(
        &*settled(&ticket),
        Outcome::OutcomeUnknown {
            failure: Failure::Protocol,
            ..
        }
    ));
    assert_eq!(session.failure(), Some(Failure::Protocol));

    let mut options = Options::default();
    options.limits.max_frame_bytes = 1024;
    options.limits.control_bytes = 2048;
    let (_home, session, _events) = spawn_with("oversized", options);
    let ticket = session.get_state(deadline()).unwrap();
    let outcome = settled(&ticket);
    assert!(matches!(
        &*outcome,
        Outcome::OutcomeUnknown {
            failure: Failure::Transport(RpcTransportError::LineTooLong { .. }),
            ..
        }
    ));
    let large = "x".repeat(1024);
    assert!(matches!(
        session.prompt(&large, deadline()),
        Err(PiError::Transport(Error::InputTooLarge { .. }) | PiError::Closed(_))
    ));
}

#[test]
fn default_budgets_carry_a_large_prompt_and_its_text() {
    let (_home, session, events) = spawn("large");
    let text = "x".repeat(6 * 1024 * 1024);
    let prompt = session.prompt(&text, deadline()).unwrap();
    settled(&prompt);
    let replaced = loop {
        let event = next(&events);
        if let EventKind::Text { text, .. } = event.portable.kind {
            break text;
        }
    };
    assert_eq!(replaced.len(), text.len());
    assert!(session.failure().is_none());
}

#[test]
fn a_resumed_session_is_asked_for_exactly_and_checked() {
    let absolute = if cfg!(windows) {
        r"C:\sessions\fixture.jsonl"
    } else {
        "/sessions/fixture.jsonl"
    };
    for (resume, target) in [
        (Resume::id("fixture-resumed"), "fixture-resumed"),
        (Resume::file("fixture-session", absolute), absolute),
    ] {
        let home = tempfile::tempdir().unwrap();
        let spec = spec(&["session", "--mode", "rpc"], home.path());
        let (session, events) = PiSession::spawn_resumed(spec, Options::default(), resume).unwrap();
        assert!(matches!(
            session.prompt("too early", deadline()),
            Err(PiError::InvalidState)
        ));
        ready(&session, &events);
        let ticket = session.prompt("fixture prompt", deadline()).unwrap();
        settled(&ticket);
        assert_eq!(args(home.path()), ["--mode", "rpc", "--session", target]);
    }
    let home = tempfile::tempdir().unwrap();
    let spec = spec(&["wrong-session", "--mode", "rpc"], home.path());
    let resume = Resume::id("fixture-resumed");
    let (session, _events) = PiSession::spawn_resumed(spec, Options::default(), resume).unwrap();
    let ticket = session.get_state(deadline()).unwrap();
    // Pi answered; the session ended before the ticket settled.
    assert!(matches!(&*settled(&ticket), Outcome::Response(_)));
    assert_eq!(session.failure(), Some(Failure::SessionMismatch));
    assert!(session.snapshot().session_id.is_none());
}

#[test]
fn launch_options_never_continue_and_session_options_are_refused_before_spawning() {
    let options = RpcLaunchOptions::default()
        .with_model(ModelChoice::new("fixture/model").with_effort("high"))
        .with_extra_args(["--name", "fixture"]);
    for resume in [false, true] {
        let built = launch_with_options(&options.clone().with_resume(resume)).unwrap();
        assert_eq!(
            built.args,
            [
                "--mode",
                "rpc",
                "--model",
                "fixture/model",
                "--thinking",
                "high",
                "--name",
                "fixture"
            ]
        );
    }
    let probe = launch_with_options(&options.clone().with_probe(true)).unwrap();
    assert!(probe.args.contains(&"--no-session".to_owned()));
    assert!(matches!(
        launch_with_options(&RpcLaunchOptions::default().with_extra_args(["--session=s3cret"])),
        Err(Error::InvalidInput(message)) if !message.contains("s3cret")
    ));

    // The profile's own launch continues "the most recent session", which isn't exact.
    let home = tempfile::tempdir().unwrap();
    let continued = RpcLaunch::for_profile(
        &PiProfile::new(),
        &RpcLaunchOptions::default().with_resume(true),
    )
    .unwrap();
    assert!(continued.args.contains(&"--continue".to_owned()));
    let mut refused = vec![continued.clone()];
    for arg in ["--session-id=s3cret", "-r", "--fork"] {
        let mut launch = RpcLaunch::new(
            common::fake_agent_path().to_str().unwrap(),
            &["--pi-peer", "session"],
        );
        launch.args.push(arg.into());
        refused.push(launch);
    }
    for launch in refused {
        let spec = RpcSpawnSpec::new(launch, home.path());
        let Err(Error::InvalidInput(message)) = PiSession::spawn(spec, Options::default()) else {
            panic!("a session option must be refused");
        };
        assert!(!message.contains("s3cret"));
    }
    assert!(
        !home.path().join("pi-args.json").exists(),
        "nothing started"
    );
    let mut no_session = spec(&["session", "--mode", "rpc", "--no-session"], home.path());
    let resumed = PiSession::spawn_resumed(no_session.clone(), Options::default(), Resume::id("x"));
    assert!(matches!(resumed, Err(Error::InvalidInput(_))));
    no_session.launch.args.retain(|arg| arg != "--no-session");
    let mut options = Options::default();
    options.limits.control_capacity = 1;
    assert!(matches!(
        PiSession::spawn(no_session, options),
        Err(Error::InvalidInput(_))
    ));
    assert!(
        !home.path().join("pi-args.json").exists(),
        "nothing started"
    );
}

#[test]
fn dropped_events_or_session_end_cleanly() {
    let (_home, session, events) = spawn("session");
    drop(events);
    let ticket = session.get_state(deadline()).unwrap();
    // The response settles the ticket first; publishing it then fails the session.
    assert!(matches!(&*settled(&ticket), Outcome::Response(_)));
    let by = deadline();
    while session.failure().is_none() && Instant::now() < by {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(session.failure(), Some(Failure::ConsumerLagged));

    let (_home, session, events) = spawn("abort");
    let prompt = session.prompt("fixture prompt", deadline()).unwrap();
    settled(&prompt);
    drop(session);
    // Queued events stay readable, then the stream ends.
    while events.recv_until(deadline()).is_some() {}
}
