//! When a resumed session's ID is checked, through real pipes. The fake agent writes the
//! kind of each input it gets, so these tests also show what was never sent.

use agent_link::portable::{CompletionStatus, EventKind};

use super::*;

const ID: &str = "provider-session";

struct Resumed {
    session: ClaudeSession,
    events: Events,
    temp: tempfile::TempDir,
}

/// Starts the fake agent with one of its resume scenes, and waits until it's initialized.
fn resumed(
    scene: &str,
    start: impl FnOnce(RpcSpawnSpec) -> agent_link::Result<(ClaudeSession, Events)>,
) -> Resumed {
    let temp = tempfile::tempdir().unwrap();
    let program = common::fake_agent_path();
    let scene = format!("resume-{scene}");
    let launch = RpcLaunch::new(program.to_str().unwrap(), &["--claude-peer", &scene]);
    let (session, events) = start(isolated(launch, temp.path())).unwrap();
    // Initialization comes first, whatever the check.
    refuses_input(&session);
    let ready = session.initialize(deadline()).unwrap();
    assert!(matches!(
        &*ready.wait_until(deadline()).unwrap(),
        Outcome::Response(_)
    ));
    Resumed {
        session,
        events,
        temp,
    }
}

fn check_after_input(scene: &str) -> Resumed {
    resumed(scene, |spec| {
        let check = ResumeCheck::AfterFirstInput;
        ClaudeSession::spawn_resumed(spec, Options::default(), ID.into(), check)
    })
}

fn refuses_input(session: &ClaudeSession) {
    let sent = session.send("synthetic", None, deadline());
    assert!(matches!(sent, Err(Error::InvalidInput(_))));
    refuses_interrupts(session);
}

fn refuses_interrupts(session: &ClaudeSession) {
    let interrupted = session.interrupt(deadline());
    assert!(matches!(interrupted, Err(Error::InvalidInput(_))));
}

impl Resumed {
    /// What the agent has read so far.
    fn input(&self) -> Vec<String> {
        let input = std::fs::read_to_string(self.temp.path().join("claude-input")).unwrap();
        input.lines().map(str::to_owned).collect()
    }

    /// The subtype, or else the type, of each frame up to the result of a completed turn.
    fn turn(&self) -> Vec<String> {
        let mut frames = Vec::new();
        loop {
            let event = self.events.recv_until(deadline()).expect("a whole turn");
            let native = event.native.unwrap();
            let kind = native["subtype"].as_str().or(native["type"].as_str());
            frames.push(kind.unwrap().to_owned());
            if let EventKind::TurnCompleted { status } = event.portable.kind {
                assert_eq!(status, CompletionStatus::Completed);
                return frames;
            }
        }
    }

    /// Sends the only message, and waits for the session to fail. No turn may complete,
    /// the ID must stay unknown, and the message must count as possibly sent.
    fn fails_after_input(&self, by: Instant) -> Failure {
        let sent = self.session.send("synthetic", None, by).unwrap();
        while let Some(event) = self.events.recv_until(deadline()) {
            let kind = &event.portable.kind;
            assert!(!matches!(kind, EventKind::TurnCompleted { .. }));
            assert!(event.portable.context.session_id.is_none());
        }
        let snapshot = self.session.snapshot();
        assert!(snapshot.last_result.is_none());
        assert!(snapshot.session_id.is_none());
        let failure = snapshot.failure.expect("a closed session");
        match &*sent.wait_until(deadline()).unwrap() {
            Outcome::Written => {}
            Outcome::Failed {
                failure: reported,
                may_have_been_written,
            } => {
                assert_eq!(*reported, failure);
                assert!(*may_have_been_written);
            }
            Outcome::Response(_) => panic!("a message has no response"),
        }
        let again = self.session.send("synthetic", None, deadline());
        assert!(matches!(again, Err(Error::Closed)));
        let interrupted = self.session.interrupt(deadline());
        assert!(matches!(interrupted, Err(Error::Closed)));
        assert_eq!(self.input(), ["initialize", "user"]);
        failure
    }
}

#[test]
fn the_recorded_order_completes_a_resumed_turn() {
    let resumed = check_after_input("after-input");
    let session = &resumed.session;
    assert!(session.snapshot().session_id.is_none());
    refuses_interrupts(session);
    session.send("synthetic", None, deadline()).unwrap();
    assert_eq!(
        resumed.turn(),
        ["session_state_changed", "init", "assistant", "success"]
    );
    assert_eq!(session.snapshot().session_id.as_deref(), Some(ID));
    // Once the ID matches, everything works as usual.
    session.send("synthetic", None, deadline()).unwrap();
    resumed.turn();
    let interrupted = session.interrupt(deadline()).unwrap();
    assert!(matches!(
        &*interrupted.wait_until(deadline()).unwrap(),
        Outcome::Response(_)
    ));
    assert!(session.failure().is_none());
    assert_eq!(resumed.input(), ["initialize", "user", "user", "interrupt"]);
}

#[test]
fn an_id_that_arrives_before_any_input_is_checked_too() {
    let resumed = check_after_input("before-input");
    let hook = resumed.events.recv_until(deadline()).unwrap();
    assert_eq!(hook.portable.context.session_id.as_deref(), Some(ID));
    let interrupted = resumed.session.interrupt(deadline()).unwrap();
    assert!(matches!(
        &*interrupted.wait_until(deadline()).unwrap(),
        Outcome::Response(_)
    ));
    for _ in 0..2 {
        let session = &resumed.session;
        session.send("synthetic", None, deadline()).unwrap();
        resumed.turn();
    }

    let wrong = check_after_input("wrong-before-input");
    assert!(wrong.events.recv_until(deadline()).is_none());
    assert_eq!(wrong.session.failure(), Some(Failure::Protocol));
    assert!(wrong.session.snapshot().session_id.is_none());
    let sent = wrong.session.send("synthetic", None, deadline());
    assert!(matches!(sent, Err(Error::Closed)));
    assert_eq!(wrong.input(), ["initialize"]);
}

#[test]
fn a_wrong_or_missing_id_fails_the_turn_and_closes_the_session() {
    for (scene, expected) in [
        ("wrong-after-input", Failure::Protocol),
        ("early-result", Failure::Protocol),
        ("end-of-stream", Failure::Eof),
    ] {
        let resumed = check_after_input(scene);
        assert_eq!(resumed.fails_after_input(deadline()), expected, "{scene}");
    }
}

#[test]
fn an_id_that_never_arrives_fails_at_the_first_messages_deadline() {
    let resumed = check_after_input("no-id");
    let session = &resumed.session;
    let by = Instant::now() + common::WAIT;
    let sent = session.send("synthetic", None, by).unwrap();
    // The message was sent and answered, but without an ID.
    let status = resumed.events.recv_until(by).expect("an answer in time");
    assert!(status.portable.context.session_id.is_none());
    let written = sent.wait_until(by).expect("a write in time");
    assert!(matches!(&*written, Outcome::Written));
    refuses_input(session);
    assert!(session.failure().is_none());

    assert!(resumed.events.recv_until(deadline()).is_none());
    assert!(Instant::now() >= by);
    assert_eq!(session.failure(), Some(Failure::Deadline));
    assert!(session.snapshot().session_id.is_none());
    let again = session.send("synthetic", None, deadline());
    assert!(matches!(again, Err(Error::Closed)));
    assert_eq!(resumed.input(), ["initialize", "user"]);
}

/// Every way to start a strict session refuses input in the recorded order, so no message
/// or interrupt is sent. It still works if the ID arrives first.
#[test]
fn strict_resume_is_the_default_and_sends_nothing_before_the_id() {
    type Start = fn(RpcSpawnSpec) -> agent_link::Result<(ClaudeSession, Events)>;
    let starts: [Start; 4] = [
        |spec| ClaudeSession::spawn(spec, Limits::default(), Some(ID.into())),
        |spec| ClaudeSession::spawn_with_options(spec, Options::default(), Some(ID.into())),
        |spec| {
            let check = ResumeCheck::default();
            ClaudeSession::spawn_resumed(spec, Options::default(), ID.into(), check)
        },
        |spec| {
            let check = ResumeCheck::BeforeInput;
            ClaudeSession::spawn_resumed(spec, Options::default(), ID.into(), check)
        },
    ];
    assert_eq!(ResumeCheck::default(), ResumeCheck::BeforeInput);
    for start in starts {
        let strict = resumed("after-input", start);
        refuses_input(&strict.session);
        assert!(strict.session.failure().is_none());
        assert_eq!(strict.input(), ["initialize"]);

        let strict = resumed("before-input", start);
        strict.events.recv_until(deadline()).unwrap();
        let session = &strict.session;
        session.send("synthetic", None, deadline()).unwrap();
        strict.turn();
        assert_eq!(strict.input(), ["initialize", "user"]);
    }
}

#[test]
fn both_checks_add_the_id_last_and_refuse_conflicting_arguments() {
    let temp = tempfile::tempdir().unwrap();
    let program = common::fake_agent_path();
    let spawn = |args: &[&str], id: &str, check| {
        let launch = RpcLaunch::new(program.to_str().unwrap(), args);
        let spec = isolated(launch, temp.path());
        ClaudeSession::spawn_resumed(spec, Options::default(), id.into(), check)
    };
    for check in [ResumeCheck::BeforeInput, ResumeCheck::AfterFirstInput] {
        for flag in [
            "--resume",
            "--resume=other",
            "-r",
            "--continue",
            "-c",
            "--session-id=other",
            "--fork-session",
            "--resume-session-at=other",
        ] {
            let refused = spawn(&["--claude-peer", "report-launch", flag], ID, check);
            assert!(matches!(refused, Err(Error::InvalidInput(_))), "{flag}");
        }
        let refused = spawn(&["--claude-peer", "report-launch"], "", check);
        assert!(matches!(refused, Err(Error::InvalidInput(_))));
        // A caller-built launch never passes through `launch_with_options`. After `--`, the
        // resume argument would be a prompt for another session, which the first message
        // could reach before the wrong ID arrives.
        for args in [
            &["--claude-peer", "report-launch", "--"][..],
            &["--claude-peer", "report-launch", "--", "s3cret"],
        ] {
            let refused = spawn(args, ID, check);
            let Err(Error::InvalidInput(message)) = refused else {
                panic!("{args:?}: {:?}", refused.map(drop))
            };
            assert!(
                message.contains("--") && !message.contains("s3cret"),
                "{message}"
            );
        }
        assert!(!temp.path().join("claude-launch.json").exists());
    }
    for check in [ResumeCheck::BeforeInput, ResumeCheck::AfterFirstInput] {
        let args = ["--claude-peer", "report-launch", "--verbose"];
        let (session, _events) = spawn(&args, ID, check).unwrap();
        let ready = session.initialize(deadline()).unwrap();
        ready.wait_until(deadline()).unwrap();
        let path = temp.path().join("claude-launch.json");
        let report: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let expected = serde_json::json!(["--verbose", "--resume=provider-session"]);
        assert_eq!(report["args"], expected);
        std::fs::remove_file(path).unwrap();
    }
}
