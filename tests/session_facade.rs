//! The session facade over owned stdio, against the fake agent's session peer
//! (`tests/support/fake_agent/session_peer.rs`) in isolated homes. Each generic test runs
//! one body against all four protocols, through the built-in profiles' own launches;
//! the reply text tests also run Claude with partial messages. Approvals run against the
//! three protocols that have them; Pi's dialogs, which are never approvals, have tests of
//! their own.
mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use agent_link::acp::AcpLimits;
use agent_link::agent::{ProfileRegistry, RpcLaunchOptions, RpcProtocol};
use agent_link::codex::CodexLimits;
use agent_link::portable::{CompletionStatus, EventKind, TextUpdate};
use agent_link::rpc::RpcSpawnSpec;
use agent_link::session::{
    ApprovalPolicy, Decision, DialogKind, NativeDialog, NativeSession, REPLY_ITEMS, ReplyItem,
    ReplyOutcome, Scope, Session, SessionError, SessionEvent, SessionEvents, SessionFailure,
    SessionInfo, SessionSpec, TurnEnd, profile_launch,
};

const PROTOCOLS: [RpcProtocol; 4] = [
    RpcProtocol::CodexAppServer,
    RpcProtocol::Acp,
    RpcProtocol::ClaudeStreamJson,
    RpcProtocol::PiRpc,
];

/// The protocols with approvals: Pi has none.
const APPROVING: [RpcProtocol; 3] = [
    RpcProtocol::CodexAppServer,
    RpcProtocol::Acp,
    RpcProtocol::ClaudeStreamJson,
];

/// How each protocol sends reply text: Claude with and without partial messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// Deltas, then snapshots of the same item.
    Codex,
    /// Deltas without an item ID.
    Acp,
    /// Each content block whole.
    Claude,
    /// Each content block's deltas, then the block whole.
    ClaudePartial,
    /// Each text block's deltas, then its whole text, with the adapter's item IDs.
    Pi,
}

const SHAPES: [Shape; 5] = [
    Shape::Codex,
    Shape::Acp,
    Shape::Claude,
    Shape::ClaudePartial,
    Shape::Pi,
];

impl Shape {
    fn protocol(self) -> RpcProtocol {
        match self {
            Self::Codex => RpcProtocol::CodexAppServer,
            Self::Acp => RpcProtocol::Acp,
            Self::Claude | Self::ClaudePartial => RpcProtocol::ClaudeStreamJson,
            Self::Pi => RpcProtocol::PiRpc,
        }
    }

    /// The text updates that the peer sends for this shape.
    fn updates(self) -> Vec<TextUpdate> {
        match self {
            Self::Codex | Self::ClaudePartial | Self::Pi => {
                vec![TextUpdate::Delta, TextUpdate::Replace]
            }
            Self::Acp => vec![TextUpdate::Delta],
            Self::Claude => vec![TextUpdate::Replace],
        }
    }

    /// Whether this shape can send a snapshot that its deltas didn't lead up to.
    fn rewrites(self) -> bool {
        matches!(self, Self::Codex | Self::ClaudePartial | Self::Pi)
    }
}

fn deadline() -> Instant {
    common::deadline()
}

/// The built-in profile that speaks `protocol`, and its known native session.
fn profile_id(protocol: RpcProtocol) -> (&'static str, &'static str) {
    match protocol {
        RpcProtocol::CodexAppServer => ("codex", "t"),
        RpcProtocol::Acp => ("opencode", "s"),
        RpcProtocol::ClaudeStreamJson => ("claude", "provider-session"),
        RpcProtocol::PiRpc => ("pi", "pi-session"),
        _ => unreachable!(),
    }
}

/// A session started from the profile's own launch, with the fake agent as its program.
struct Peer {
    dir: tempfile::TempDir,
    session: Session,
    events: std::cell::RefCell<SessionEvents>,
}

fn spec(protocol: RpcProtocol, scene: &str, dir: &Path) -> SessionSpec {
    spec_with(protocol, scene, dir, &[])
}

/// [`spec`] with `extra` arguments on the profile's launch.
fn spec_with(protocol: RpcProtocol, scene: &str, dir: &Path, extra: &[&str]) -> SessionSpec {
    let profile = ProfileRegistry::builtin()
        .get(profile_id(protocol).0)
        .unwrap();
    let options = RpcLaunchOptions::default()
        .with_launcher_override(common::fake_agent_path().to_str().unwrap());
    let (mut launch, declared) = profile_launch(profile.as_ref(), &options).unwrap();
    assert_eq!(declared, protocol);
    launch.args.extend(extra.iter().map(|arg| arg.to_string()));
    let mut spec = RpcSpawnSpec::new(launch, dir);
    spec.shell = Some("/bin/sh".into());
    spec.env.inherit = false;
    spec.env
        .set("HOME", dir)
        .set("USERPROFILE", dir)
        .set("PATH", std::env::var_os("PATH").unwrap_or_default())
        .set("AGENT_LINK_TEST_SESSION", scene);
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        spec.env.set("SystemRoot", root);
    }
    SessionSpec::from_spawn(spec, protocol)
}

fn start_with(
    protocol: RpcProtocol,
    scene: &str,
    configure: impl FnOnce(SessionSpec) -> SessionSpec,
) -> Peer {
    let dir = tempfile::tempdir().unwrap();
    let (session, events) = Session::spawn(configure(spec(protocol, scene, dir.path()))).unwrap();
    assert_eq!(session.protocol(), protocol);
    Peer {
        dir,
        session,
        events: events.into(),
    }
}

fn start(protocol: RpcProtocol, scene: &str) -> Peer {
    start_with(protocol, scene, |spec| spec)
}

/// A ready session that sends reply text in `shape`, configured by `configure`.
fn start_shape(shape: Shape, configure: impl FnOnce(SessionSpec) -> SessionSpec) -> Peer {
    let dir = tempfile::tempdir().unwrap();
    let extra: &[&str] = match shape {
        // The facade's own Claude launch doesn't ask for partial messages.
        Shape::ClaudePartial => &["--include-partial-messages"],
        _ => &[],
    };
    let spec = spec_with(shape.protocol(), "session", dir.path(), extra);
    let (session, events) = Session::spawn(configure(spec)).unwrap();
    let peer = Peer {
        dir,
        session,
        events: events.into(),
    };
    ready(&peer);
    peer
}

/// Reply text as a host renders it: each item's text, in order, with rewrites applied.
#[derive(Debug, Default)]
struct Rendered {
    /// Every `ReplyText::text`, appended as it came: what a host that ignores items and
    /// rewrites shows.
    appended: String,
    items: Vec<(ReplyItem, String)>,
    /// Each reply's text and whether it was a rewrite, in order.
    replies: Vec<(String, bool)>,
    /// The text updates that `portable` carried for root, live events.
    updates: Vec<TextUpdate>,
}

impl Rendered {
    fn add(&mut self, event: &SessionEvent) {
        if let EventKind::Text { update, .. } = &event.portable.kind {
            if event.scope == Scope::Root && !event.replayed && !self.updates.contains(update) {
                self.updates.push(*update);
            }
        }
        let Some(reply) = event.reply() else {
            return;
        };
        // Never for another thread or replayed history.
        assert_eq!((event.scope, event.replayed), (Scope::Root, false));
        assert!(!reply.text.is_empty() || reply.rewrite);
        self.appended.push_str(reply.text);
        self.replies.push((reply.text.into(), reply.rewrite));
        match self.items.last_mut() {
            Some((item, text)) if *item == reply.item => {
                if reply.rewrite {
                    text.clear();
                }
                text.push_str(reply.text);
            }
            _ => {
                // An item never comes back after another one started.
                assert!(self.items.iter().all(|(item, _)| *item != reply.item));
                self.items.push((reply.item, reply.text.into()));
            }
        }
    }

    fn texts(&self) -> Vec<&str> {
        self.items.iter().map(|(_, text)| text.as_str()).collect()
    }
}

fn ready(peer: &Peer) -> SessionInfo {
    let outcome = peer.session.ready().wait_until(deadline());
    outcome.expect("handshake settled").expect("session ready")
}

impl Peer {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The name of every input the peer has read so far.
    fn inputs(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.path("session-input")).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    fn next(&self) -> SessionEvent {
        self.events
            .borrow_mut()
            .recv_until(deadline())
            .expect("an event")
    }

    /// Reads one turn's events through its end, answering approvals with `answer`: its
    /// reply text and its end.
    fn turn_end(&self, mut answer: impl FnMut(&SessionEvent)) -> (Rendered, TurnEnd) {
        let mut rendered = Rendered::default();
        loop {
            let event = self.next();
            assert!(!event.replayed);
            rendered.add(&event);
            answer(&event);
            if let Some(end) = event.turn_end {
                return (rendered, end);
            }
        }
    }

    /// [`turn_end`](Self::turn_end)'s appended reply text, its status and whether the
    /// turn was refused.
    fn turn(&self, answer: impl FnMut(&SessionEvent)) -> (String, Ended) {
        let (
            rendered,
            TurnEnd {
                status, rejected, ..
            },
        ) = self.turn_end(answer);
        (rendered.appended, (status, rejected))
    }

    fn send_turn(&self, text: &str) -> (String, Ended) {
        self.session.send(text, deadline()).unwrap();
        self.turn(|_| {})
    }

    /// The rest of a turn that was already sent.
    fn send_turn_end(&self) -> (String, Ended) {
        self.turn(|_| {})
    }

    /// Reads until the stream ends; returns whether any event ended a turn.
    fn drain(&self) -> bool {
        let mut ended = false;
        while let Some(event) = self.events.borrow_mut().recv_until(deadline()) {
            ended |= event.turn_end.is_some();
        }
        ended
    }

    /// Waits until the peer has started and written its PID.
    fn pid(&self) -> i32 {
        let mut pid = None;
        common::wait_until("the peer's PID", || {
            pid = std::fs::read_to_string(self.path("peer.pid"))
                .ok()
                .and_then(|pid| pid.parse::<i32>().ok());
            pid.is_some()
        });
        pid.unwrap()
    }

    /// Waits for the peer process to be gone. Use only once it has started.
    fn torn_down(&self) {
        gone(self.pid());
    }
}

fn gone(pid: i32) {
    #[cfg(unix)]
    // SAFETY: signal 0 only checks that the process exists.
    common::wait_until("the peer's exit", || unsafe { libc::kill(pid, 0) } != 0);
    #[cfg(not(unix))]
    let _ = pid;
}

/// A [`TurnEnd`]'s status and whether the turn was refused.
type Ended = (CompletionStatus, bool);

fn completed() -> Ended {
    (CompletionStatus::Completed, false)
}

fn end(status: CompletionStatus, rejected: bool) -> Ended {
    (status, rejected)
}

#[test]
fn every_protocol_streams_text_and_ends_each_turn_exactly_once() {
    for protocol in PROTOCOLS {
        let peer = start(protocol, "session");
        let info = ready(&peer);
        assert_eq!(info.protocol, protocol);
        let (_, known) = profile_id(protocol);
        // A new Claude session reports its ID with its first turn.
        let reported = (protocol != RpcProtocol::ClaudeStreamJson).then_some(known);
        assert_eq!(info.session_id.as_deref(), reported, "{protocol:?}");
        assert!(matches!(
            (protocol, peer.session.native()),
            (RpcProtocol::CodexAppServer, NativeSession::Codex(_))
                | (RpcProtocol::Acp, NativeSession::Acp(_))
                | (RpcProtocol::ClaudeStreamJson, NativeSession::Claude(_))
                | (RpcProtocol::PiRpc, NativeSession::Pi(_))
        ));

        // An expired deadline is refused, unsent, on every protocol.
        assert!(matches!(
            peer.session.send("hello", Instant::now()),
            Err(SessionError::Transport(agent_link::Error::InvalidInput(_)))
        ));
        peer.session.send("hello", deadline()).unwrap();
        // No queueing: the turn hasn't ended, so another send is refused, unsent.
        assert!(matches!(
            peer.session.send("hello", deadline()),
            Err(SessionError::Busy)
        ));
        let (rendered, end) = peer.turn_end(|event| assert_eq!(event.scope, Scope::Root));
        assert_eq!(rendered.texts(), ["hi"], "{protocol:?}");
        assert!(!end.interrupt_requested);
        let text = rendered.appended;
        let end = (end.status, end.rejected);
        assert_eq!((text.as_str(), end), ("hi", completed()), "{protocol:?}");
        // Codex ends this turn before its `turn/start` response: that response ends it.
        let (text, end) = peer.send_turn("quick");
        assert_eq!((text.as_str(), end), ("hi", completed()), "{protocol:?}");
        assert_eq!(
            peer.inputs()
                .iter()
                .filter(|name| {
                    ["turn/start", "session/prompt", "user", "prompt"].contains(&name.as_str())
                })
                .count(),
            2,
            "{protocol:?}: exactly the two sends"
        );
        assert_eq!(peer.session.session_id().as_deref(), Some(known));
        assert_eq!(peer.session.failure(), None);
        peer.session.close();
        assert_eq!(peer.session.failure(), Some(SessionFailure::Closed));
        assert!(
            !peer.drain(),
            "{protocol:?}: no turn after the last one ended"
        );
        assert!(matches!(
            peer.session.send("hello", deadline()),
            Err(SessionError::Closed(SessionFailure::Closed))
        ));
        peer.torn_down();
    }
}

#[test]
fn sends_before_readiness_are_refused_and_close_settles_the_handshake() {
    for protocol in PROTOCOLS {
        // The peer never answers `initialize`.
        let peer = start(protocol, "hang");
        assert!(matches!(
            peer.session.send("hello", deadline()),
            Err(SessionError::NotReady)
        ));
        assert!(matches!(
            peer.session.interrupt(deadline()),
            Err(SessionError::NotReady)
        ));
        assert!(peer.session.ready().outcome().is_none());
        assert_eq!(peer.session.session_id(), None);
        let pid = peer.pid();
        peer.session.close();
        assert_eq!(
            peer.session.ready().wait_until(deadline()),
            Some(Err(SessionFailure::Closed))
        );
        assert_eq!(peer.session.failure(), Some(SessionFailure::Closed));
        peer.drain();
        gone(pid);
        assert!(
            !peer
                .inputs()
                .iter()
                .any(|name| name.contains("session") || name.contains("thread"))
        );
    }
}

#[test]
fn the_startup_timeout_fails_readiness_and_tears_down() {
    for protocol in PROTOCOLS {
        let peer = start_with(protocol, "hang", |spec| {
            spec.with_startup_timeout(Duration::from_millis(300))
        });
        assert_eq!(
            peer.session.ready().wait_until(deadline()),
            Some(Err(SessionFailure::DeadlineExceeded)),
            "{protocol:?}"
        );
        assert_eq!(
            peer.session.failure(),
            Some(SessionFailure::DeadlineExceeded)
        );
        peer.torn_down();
    }
}

#[test]
fn resume_restores_exactly_the_given_session_and_never_starts_another() {
    for protocol in PROTOCOLS {
        let (_, known) = profile_id(protocol);
        let peer = start_with(protocol, "session", |spec| spec.with_resume(known));
        assert_eq!(ready(&peer).session_id.as_deref(), Some(known));
        assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
        let inputs = peer.inputs();
        match protocol {
            RpcProtocol::CodexAppServer => {
                assert!(inputs.contains(&"thread/resume".into()));
                assert!(!inputs.contains(&"thread/start".into()));
            }
            RpcProtocol::Acp => {
                // Resume is preferred: it doesn't replay.
                assert!(inputs.contains(&"session/resume".into()));
                assert!(
                    !inputs
                        .iter()
                        .any(|i| i == "session/new" || i == "session/load")
                );
            }
            RpcProtocol::ClaudeStreamJson => {
                let args = std::fs::read_to_string(peer.path("peer-args")).unwrap();
                assert!(args.lines().any(|arg| arg == "--resume=provider-session"));
            }
            _ => {
                // The exact ID, last, and `get_state` confirmed it.
                let args = std::fs::read_to_string(peer.path("peer-args")).unwrap();
                assert!(args.ends_with("\n--session\npi-session"), "{args}");
                assert!(!args.lines().any(|arg| arg == "--continue"));
                assert_eq!(peer.inputs()[..2], ["get_state", "prompt"]);
            }
        }
        assert_eq!(peer.session.session_id().as_deref(), Some(known));
        peer.session.close();
        peer.drain();
        peer.torn_down();

        // An unknown session fails readiness; nothing else starts.
        let peer = start_with(protocol, "session", |spec| spec.with_resume("missing"));
        let outcome = peer.session.ready().wait_until(deadline()).unwrap();
        match protocol {
            // Both exit for a session that they don't have.
            RpcProtocol::ClaudeStreamJson | RpcProtocol::PiRpc => assert!(outcome.is_err()),
            _ => assert_eq!(outcome, Err(SessionFailure::Rejected), "{protocol:?}"),
        }
        assert!(matches!(
            peer.session.send("hello", deadline()),
            Err(SessionError::Closed(_))
        ));
        let inputs = peer.inputs();
        assert!(
            !inputs.iter().any(|i| [
                "thread/start",
                "session/new",
                "session/load",
                "user",
                "prompt"
            ]
            .contains(&i.as_str())),
            "{protocol:?}: {inputs:?}"
        );
        peer.torn_down();
    }
}

#[test]
fn interrupt_ends_only_an_active_turn() {
    for protocol in PROTOCOLS {
        let peer = start(protocol, "session");
        ready(&peer);
        assert!(matches!(
            peer.session.interrupt(deadline()),
            Err(SessionError::NoActiveTurn)
        ));
        peer.session.send("wait", deadline()).unwrap();
        let (rendered, end) = peer.turn_end(|event| {
            if matches!(&event.portable.kind, EventKind::Text { text, .. } if text == "working") {
                peer.session.interrupt(deadline()).unwrap();
            }
        });
        assert_eq!(rendered.appended, "working");
        // Claude reports an interrupted turn as an error result; every protocol says
        // that the host asked for it.
        let status = match protocol {
            RpcProtocol::ClaudeStreamJson => CompletionStatus::Failed,
            _ => CompletionStatus::Interrupted,
        };
        assert_eq!(
            (end.status, end.rejected, end.interrupt_requested),
            (status, false, true),
            "{protocol:?}"
        );
        // The next turn starts without it.
        peer.session.send("hello", deadline()).unwrap();
        let (rendered, end) = peer.turn_end(|_| {});
        assert_eq!(rendered.appended, "hi");
        assert_eq!(
            (end.status, end.interrupt_requested),
            (CompletionStatus::Completed, false)
        );
    }
}

#[test]
fn a_codex_interrupt_cannot_target_the_successor_of_an_unread_turn_end() {
    let peer = start(RpcProtocol::CodexAppServer, "session");
    ready(&peer);
    peer.session.send("successor", deadline()).unwrap();
    let NativeSession::Codex(app) = peer.session.native() else {
        unreachable!()
    };
    common::wait_until("the successor on the root thread", || {
        app.snapshot().active_turn.as_deref() == Some("other")
    });
    // Before reading even the start response, and again after receiving turn/started.
    assert!(matches!(
        peer.session.interrupt(deadline()),
        Err(SessionError::NoActiveTurn)
    ));
    while peer.next().portable.native_method != "turn/started" {}
    assert!(matches!(
        peer.session.interrupt(deadline()),
        Err(SessionError::NoActiveTurn)
    ));
    let (_, end) = peer.turn_end(|_| {});
    assert_eq!((end.status, end.rejected), completed());
    assert!(!end.interrupt_requested);
}

#[test]
fn a_codex_turn_already_active_on_resume_can_be_interrupted() {
    let peer = start_with(RpcProtocol::CodexAppServer, "active", |spec| {
        spec.with_resume("t")
    });
    ready(&peer);
    peer.session.interrupt(deadline()).unwrap();
    let event = peer.next();
    assert!(matches!(
        event.portable.kind,
        EventKind::TurnCompleted {
            status: CompletionStatus::Interrupted
        }
    ));
    assert_eq!(event.portable.context.turn_id.as_deref(), Some("resumed"));
    assert!(event.turn_end.is_none());
    assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
}

#[test]
fn approvals_allow_and_deny_one_request_without_widening() {
    for protocol in APPROVING {
        let peer = start(protocol, "session");
        ready(&peer);
        for (decision, word) in [(Decision::Allow, "allowed"), (Decision::Deny, "denied")] {
            peer.session.send("approve", deadline()).unwrap();
            let mut token = None;
            let (text, end) = peer.turn(|event| {
                let Some(approval) = &event.approval else {
                    return;
                };
                assert!(event.auto_answer.is_none());
                assert!(approval.request().is_object());
                // Five minutes by default on every protocol, Claude's too.
                let expiry = approval
                    .deadline()
                    .saturating_duration_since(Instant::now());
                assert!(
                    expiry > Duration::from_secs(240),
                    "{protocol:?}: {expiry:?}"
                );
                assert!(
                    expiry <= Duration::from_secs(300),
                    "{protocol:?}: {expiry:?}"
                );
                assert!(approval.offers(Decision::Allow) && approval.offers(Decision::Deny));
                let reply = approval.answer(decision).unwrap();
                assert_eq!(reply.wait_until(deadline()), Some(ReplyOutcome::Written));
                token = Some(approval.clone());
            });
            assert_eq!((text.as_str(), end), (word, completed()), "{protocol:?}");
            // Single use: every clone is stale once a reply was admitted.
            assert!(matches!(
                token.expect("an approval").allow(),
                Err(SessionError::StaleApproval)
            ));
        }
        if protocol == RpcProtocol::ClaudeStreamJson {
            // The profile's launch routes Claude's approvals over stdio.
            let args = std::fs::read_to_string(peer.path("peer-args")).unwrap();
            assert!(args.contains("--permission-prompt-tool\nstdio"));
        }
    }
}

#[test]
fn an_unoffered_decision_is_refused_without_using_the_token() {
    for protocol in APPROVING {
        let peer = start(protocol, "session");
        ready(&peer);
        peer.session.send("narrow", deadline()).unwrap();
        let (text, end) = peer.turn(|event| {
            let Some(approval) = &event.approval else {
                return;
            };
            // Only a session-wide or persistent allow is offered: never chosen.
            assert!(!approval.offers(Decision::Allow));
            assert!(matches!(
                approval.allow(),
                Err(SessionError::DecisionNotOffered)
            ));
            // Codex's `cancel` and ACP's native cancelled outcome deny.
            let reply = approval.deny().unwrap();
            assert_eq!(reply.wait_until(deadline()), Some(ReplyOutcome::Written));
        });
        assert_eq!(
            (text.as_str(), end),
            ("denied", completed()),
            "{protocol:?}"
        );

        // An automatic allow falls back to a deny.
        let peer = start_with(protocol, "session", |spec| {
            spec.with_approvals(ApprovalPolicy::AutoAllow)
        });
        ready(&peer);
        peer.session.send("narrow", deadline()).unwrap();
        let (text, _) = peer.turn(|event| {
            if let Some(answer) = &event.auto_answer {
                assert_eq!(answer.decision, Decision::Deny);
                assert!(answer.reply.is_ok());
            }
        });
        assert_eq!(text, "denied", "{protocol:?}");
    }
}

#[test]
fn automatic_policies_answer_once_and_still_deliver_the_request() {
    for protocol in APPROVING {
        for (policy, decision, word) in [
            (ApprovalPolicy::AutoDeny, Decision::Deny, "denied"),
            (ApprovalPolicy::AutoAllow, Decision::Allow, "allowed"),
        ] {
            let peer = start_with(protocol, "session", |spec| spec.with_approvals(policy));
            ready(&peer);
            peer.session.send("approve", deadline()).unwrap();
            let mut seen = 0;
            let (text, end) = peer.turn(|event| {
                let Some(answer) = &event.auto_answer else {
                    return;
                };
                seen += 1;
                assert!(event.approval.is_some());
                assert_eq!(answer.decision, decision);
                let reply = answer.reply.as_ref().unwrap();
                assert_eq!(reply.wait_until(deadline()), Some(ReplyOutcome::Written));
            });
            assert_eq!(
                (seen, text.as_str(), end),
                (1, word, completed()),
                "{protocol:?}"
            );
        }
    }
}

#[test]
fn a_refused_turn_still_ends_and_admits_the_next_send() {
    for protocol in PROTOCOLS {
        let peer = start(protocol, "session");
        ready(&peer);
        let (_, end) = peer.send_turn("reject");
        // Claude has no refusal; its error result ends the turn. Pi's refusal doesn't
        // show that nothing happened: its extensions' input handlers run before it.
        let rejected = matches!(protocol, RpcProtocol::CodexAppServer | RpcProtocol::Acp);
        assert_eq!(
            end,
            self::end(CompletionStatus::Failed, rejected),
            "{protocol:?}"
        );
        assert_eq!(peer.session.failure(), None);
        assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
    }
}

#[test]
fn eof_mid_turn_closes_the_stream_with_a_failure() {
    for protocol in PROTOCOLS {
        let peer = start(protocol, "session");
        ready(&peer);
        peer.session.send("exit", deadline()).unwrap();
        assert!(!peer.drain(), "{protocol:?}: no turn end");
        assert_eq!(
            peer.session.failure(),
            Some(SessionFailure::Eof),
            "{protocol:?}"
        );
        assert!(matches!(
            peer.session.send("hello", deadline()),
            Err(SessionError::Closed(SessionFailure::Eof))
        ));
        peer.torn_down();
    }
}

#[test]
fn close_during_a_turn_ends_the_stream_and_tears_down() {
    for protocol in PROTOCOLS {
        let peer = start(protocol, "session");
        ready(&peer);
        peer.session.send("hang", deadline()).unwrap();
        peer.session.close();
        assert!(!peer.drain());
        assert_eq!(peer.session.failure(), Some(SessionFailure::Closed));
        peer.torn_down();
        // Readiness stays what it was.
        assert!(matches!(peer.session.ready().outcome(), Some(Ok(_))));
    }
}

#[test]
fn full_or_dropped_receivers_end_the_session_and_never_delay_teardown() {
    // Claude's adapter reports unread events as overload.
    let lagged = |protocol| match protocol {
        RpcProtocol::ClaudeStreamJson => SessionFailure::Overloaded,
        _ => SessionFailure::ConsumerLagged,
    };
    for protocol in PROTOCOLS {
        let peer = start(protocol, "session");
        ready(&peer);
        // Nobody reads: the event budget fills and ends the connection.
        peer.session.send("flood", deadline()).unwrap();
        common::wait_until("a full receiver to end the session", || {
            peer.session.failure().is_some()
        });
        assert_eq!(
            peer.session.failure(),
            Some(lagged(protocol)),
            "{protocol:?}"
        );
        peer.torn_down();

        let peer = start(protocol, "session");
        ready(&peer);
        let pid = peer.pid();
        let Peer {
            dir: _dir,
            session,
            events,
        } = peer;
        drop(events);
        session.send("hello", deadline()).unwrap();
        common::wait_until("a dropped receiver to end the session", || {
            session.failure().is_some()
        });
        assert_eq!(session.failure(), Some(lagged(protocol)), "{protocol:?}");
        gone(pid);
    }
}

#[test]
fn codex_subagent_events_are_other_scope_and_never_end_the_root_turn() {
    let peer = start(RpcProtocol::CodexAppServer, "session");
    ready(&peer);
    peer.session.send("subagent", deadline()).unwrap();
    let mut other = Vec::new();
    let mut child = String::new();
    let (text, end) = peer.turn(|event| {
        if event.scope == Scope::Other {
            assert!(event.turn_end.is_none());
            assert!(event.reply().is_none());
            assert_eq!(event.portable.context.session_id.as_deref(), Some("child"));
            other.push(event.portable.native_method.clone());
            if let EventKind::Text { text, .. } = &event.portable.kind {
                child.push_str(text);
            }
        }
    });
    // The child's text and its completed turn, which reuses the root turn's ID, stay in
    // `portable`; its item, which reuses the root's item ID too, isn't the root's reply.
    assert_eq!((text.as_str(), end), ("root", completed()));
    assert_eq!(child, "childchild", "the child's delta and its snapshot");
    assert!(other.contains(&"turn/completed".into()), "{other:?}");
    assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
}

#[test]
fn acp_resume_is_preferred_then_load_replays_history_and_neither_falls_back() {
    // Only load: the history arrives as replayed updates before readiness.
    let peer = start_with(RpcProtocol::Acp, "load", |spec| spec.with_resume("s"));
    assert_eq!(ready(&peer).session_id.as_deref(), Some("s"));
    let mut history = String::new();
    loop {
        let event = peer.next();
        let method = event.portable.native_method.as_str();
        // Only updates before the load response are history; `initialize`'s isn't.
        assert_eq!(event.replayed, method == "session/update", "{method}");
        if method == "session/load" {
            break;
        }
        // History is no reply: it stays in `portable`.
        assert!(event.reply().is_none());
        if let EventKind::Text { text, .. } = &event.portable.kind {
            history.push_str(text);
        }
    }
    assert_eq!(history, "history 1history 2");
    // `turn` checks that nothing after the load response is marked as replayed, and that
    // the reply holds no history.
    assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
    let inputs = peer.inputs();
    assert!(inputs.contains(&"session/load".into()));
    assert!(
        !inputs
            .iter()
            .any(|i| i == "session/new" || i == "session/resume")
    );

    // Neither restore: the handshake fails after `initialize`, and nothing else is sent.
    let peer = start_with(RpcProtocol::Acp, "norestore", |spec| spec.with_resume("s"));
    assert_eq!(
        peer.session.ready().wait_until(deadline()),
        Some(Err(SessionFailure::ResumeUnsupported))
    );
    assert_eq!(
        peer.session.failure(),
        Some(SessionFailure::ResumeUnsupported)
    );
    peer.torn_down();
    assert_eq!(peer.inputs(), ["initialize"]);
}

#[test]
fn profiles_without_a_protocol_are_refused_before_anything_starts() {
    let dir = tempfile::tempdir().unwrap();
    let profile = ProfileRegistry::builtin().get("cursor").unwrap();
    let spec = SessionSpec::from_profile(profile, dir.path());
    assert_eq!(spec.protocol(), None);
    assert!(matches!(
        Session::spawn(spec),
        Err(SessionError::Unsupported)
    ));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// The reply text contract: appending `reply().text` from every event gives each reply
/// item's text exactly once, whatever shape the protocol sends it in, and each item is a
/// block of its own. `blocks` is one Claude message with two text blocks; the others play
/// it as `story`.
#[test]
fn every_shape_delivers_each_reply_items_text_exactly_once() {
    for shape in SHAPES {
        let peer = start_shape(shape, |spec| spec);
        let mut items = Vec::new();
        for (text, expected) in [
            ("hello", vec!["hi"]),
            ("story", vec!["Hello", "World"]),
            ("blocks", vec!["Hello", "World"]),
        ] {
            peer.session.send(text, deadline()).unwrap();
            let (rendered, end) = peer.turn_end(|_| {});
            assert_eq!(end.status, CompletionStatus::Completed, "{shape:?}");
            assert_eq!(rendered.texts(), expected, "{shape:?}: {text}");
            assert_eq!(rendered.appended, expected.concat(), "{shape:?}: {text}");
            assert!(rendered.replies.iter().all(|(_, rewrite)| !rewrite));
            // The peer sent the protocol's own shape, which `portable` keeps.
            let updates = shape.updates();
            assert!(
                rendered.updates.len() == updates.len()
                    && updates
                        .iter()
                        .all(|update| rendered.updates.contains(update)),
                "{shape:?}: {text}: {:?}",
                rendered.updates
            );
            items.extend(rendered.items.iter().map(|(item, _)| *item));
        }
        // Items are never reused, across turns either.
        let mut distinct = items.clone();
        distinct.sort();
        distinct.dedup();
        assert_eq!(distinct.len(), items.len(), "{shape:?}");
        assert_eq!(peer.session.failure(), None);
    }
}

#[test]
fn a_snapshot_that_its_deltas_do_not_lead_up_to_is_a_rewrite() {
    for shape in SHAPES {
        let peer = start_shape(shape, |spec| spec);
        peer.session.send("rewrite", deadline()).unwrap();
        let (rendered, _) = peer.turn_end(|_| {});
        // Rendered with the rewrite applied, the item says only `final`.
        assert_eq!(rendered.texts(), ["final"], "{shape:?}");
        let expected: &[(&str, bool)] = if shape.rewrites() {
            // The whole new text, flagged, so a host that appends anyway loses nothing.
            &[("draft", false), ("final", true)]
        } else {
            &[("final", false)]
        };
        let replies: Vec<(&str, bool)> = rendered
            .replies
            .iter()
            .map(|(text, rewrite)| (text.as_str(), *rewrite))
            .collect();
        assert_eq!(replies, expected, "{shape:?}");
        // The rewrite settled the item: the next turn starts afresh.
        assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
    }
}

/// One more reply item than the facade tracks. Items it stopped tracking were complete,
/// so every text still arrives once; only a later snapshot of a dropped item (Codex's
/// `0 ` again) is reported as a new item's whole text.
#[test]
fn past_the_item_cap_only_a_dropped_items_later_snapshot_repeats() {
    assert_eq!(REPLY_ITEMS + 1, 65, "the peer's `many` sends 65 items");
    let expected: Vec<String> = (0..=REPLY_ITEMS).map(|i| format!("{i} ")).collect();
    for shape in SHAPES {
        // Room for the burst of events, which this test reads as they come.
        let peer = start_shape(shape, |spec| {
            let mut codex = CodexLimits::default();
            codex.events = 1024;
            let mut acp = AcpLimits::default();
            acp.events = 1024;
            let claude = agent_link::claude::Limits {
                events: 1024,
                ..Default::default()
            };
            let mut pi = agent_link::pi::Limits::default();
            pi.events = 1024;
            spec.with_codex_limits(codex)
                .with_acp_limits(acp)
                .with_claude_limits(claude)
                .with_pi_limits(pi)
        });
        peer.session.send("many", deadline()).unwrap();
        let (rendered, end) = peer.turn_end(|_| {});
        assert_eq!(end.status, CompletionStatus::Completed, "{shape:?}");
        let mut expected = expected.clone();
        if shape == Shape::Codex {
            expected.push("0 ".into());
        }
        assert_eq!(rendered.texts(), expected, "{shape:?}");
        assert!(rendered.replies.iter().all(|(_, rewrite)| !rewrite));
    }
}

/// `send`'s deadline bounds only the acknowledgement, the same on every protocol: a turn
/// that outlives it, here waiting on an approval (Pi's dialog), still ends normally. ACP's
/// whole turn had to fit in it before.
#[test]
fn a_turn_outlives_the_send_deadline_on_every_protocol() {
    for protocol in PROTOCOLS {
        let peer = start(protocol, "session");
        ready(&peer);
        // Long enough for the peer's acknowledgement, short enough to wait out.
        let acknowledged = Instant::now() + Duration::from_secs(1);
        peer.session.send("approve", acknowledged).unwrap();
        let (text, end) = peer.turn(|event| {
            if event.approval.is_none() && event.dialog.is_none() {
                return;
            }
            // Answer only once the deadline has passed.
            while let Some(left) = acknowledged.checked_duration_since(Instant::now()) {
                std::thread::sleep(left + Duration::from_millis(50));
            }
            match (&event.approval, &event.dialog) {
                (Some(approval), _) => drop(approval.allow().unwrap()),
                (_, Some(dialog)) => drop(dialog.confirm(true).unwrap()),
                _ => unreachable!(),
            }
        });
        assert_eq!(
            (text.as_str(), end),
            ("allowed", completed()),
            "{protocol:?}"
        );
        assert_eq!(peer.session.failure(), None, "{protocol:?}");
    }
}

/// The turn timeout ends an ACP turn whose `session/prompt` response never comes, and
/// bounds no Codex, Claude or Pi turn. All four turns start before ACP's ends, so the
/// others' timeouts have passed by then too.
#[test]
fn the_turn_timeout_bounds_an_acp_turn_only() {
    let timeout = Duration::from_millis(500);
    let peers: Vec<Peer> = PROTOCOLS
        .into_iter()
        .map(|protocol| start_with(protocol, "session", |spec| spec.with_turn_timeout(timeout)))
        .collect();
    let [codex, acp, claude, pi] = &peers[..] else {
        unreachable!()
    };
    for peer in [codex, claude, pi, acp] {
        ready(peer);
        peer.session.send("hang", deadline()).unwrap();
    }
    assert_eq!(acp.session.protocol(), RpcProtocol::Acp);
    common::wait_until("the ACP turn's timeout", || acp.session.failure().is_some());
    assert_eq!(
        acp.session.failure(),
        Some(SessionFailure::DeadlineExceeded)
    );
    assert!(!acp.drain(), "a timed-out turn never ends");
    for peer in [codex, claude, pi] {
        let protocol = peer.session.protocol();
        assert_eq!(peer.session.failure(), None, "{protocol:?}");
        assert!(matches!(
            peer.session.send("hello", deadline()),
            Err(SessionError::Busy)
        ));
    }
}

/// Pi's extension dialogs arrive as dialogs, never as approvals, and take only their own
/// kind's answer. A wrong answer keeps the token; an admitted one uses up every clone.
#[test]
fn pi_dialogs_take_typed_answers_and_are_never_approvals() {
    let peer = start(RpcProtocol::PiRpc, "session");
    ready(&peer);
    peer.session.send("dialog", deadline()).unwrap();
    let mut kinds = Vec::new();
    let mut used = Vec::new();
    let (text, end) = peer.turn(|event| {
        let Some(dialog) = &event.dialog else {
            return;
        };
        assert!(event.approval.is_none() && event.auto_answer.is_none());
        assert!(event.auto_cancel.is_none(), "Surface leaves it to the host");
        assert!(matches!(dialog.native(), NativeDialog::Pi(_)));
        assert_eq!(dialog.request()["type"], "extension_ui_request");
        kinds.push(dialog.kind());
        let reply = match dialog.kind() {
            DialogKind::Select => {
                assert_eq!(dialog.title(), Some("Pick one"));
                assert_eq!(dialog.options(), ["First", "Second"]);
                // Pi's own 60 s timeout is shorter than the adapter's 5 minutes.
                let left = dialog.deadline().saturating_duration_since(Instant::now());
                assert!(left <= Duration::from_secs(60), "{left:?}");
                assert!(matches!(
                    dialog.select("Third"),
                    Err(SessionError::DecisionNotOffered)
                ));
                assert!(matches!(
                    dialog.confirm(true),
                    Err(SessionError::DecisionNotOffered)
                ));
                dialog.select("Second")
            }
            DialogKind::Confirm => {
                assert!(dialog.options().is_empty());
                let left = dialog.deadline().saturating_duration_since(Instant::now());
                assert!(left > Duration::from_secs(240), "{left:?}");
                assert!(matches!(
                    dialog.answer("yes"),
                    Err(SessionError::DecisionNotOffered)
                ));
                dialog.confirm(false)
            }
            DialogKind::Input => dialog.answer("Ada"),
            DialogKind::Editor => dialog.cancel(),
            kind => panic!("unexpected dialog kind {kind:?}"),
        };
        let reply = reply.unwrap();
        assert_eq!(reply.wait_until(deadline()), Some(ReplyOutcome::Written));
        used.push(dialog.clone());
    });
    assert_eq!(
        kinds,
        [
            DialogKind::Select,
            DialogKind::Confirm,
            DialogKind::Input,
            DialogKind::Editor
        ]
    );
    assert_eq!(
        (text.as_str(), end),
        ("Second false Ada cancelled", completed())
    );
    // Single use: every clone is stale once an answer was admitted.
    for dialog in used {
        assert!(matches!(dialog.cancel(), Err(SessionError::StaleApproval)));
    }
    assert_eq!(peer.session.failure(), None);
    assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
}

/// Unlike an approval, an unanswered dialog doesn't end the session: the adapter cancels
/// it at its deadline, the run goes on, and the token is stale.
#[test]
fn an_unanswered_pi_dialog_is_cancelled_at_its_deadline_and_the_session_goes_on() {
    let peer = start_with(RpcProtocol::PiRpc, "session", |spec| {
        let mut limits = agent_link::pi::Limits::default();
        limits.dialog_timeout = Duration::from_millis(300);
        spec.with_pi_limits(limits)
    });
    ready(&peer);
    peer.session.send("approve", deadline()).unwrap();
    let mut token = None;
    let (text, end) = peer.turn(|event| {
        if let Some(dialog) = &event.dialog {
            token = Some(dialog.clone());
        }
    });
    assert_eq!((text.as_str(), end), ("cancelled", completed()));
    assert_eq!(peer.session.failure(), None);
    assert!(matches!(
        token.expect("a dialog").confirm(true),
        Err(SessionError::StaleApproval)
    ));
    assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
}

/// An extension can ask before Pi answers the prompt, and Pi answers only once the dialog
/// is resolved, so `send`'s deadline bounds the dialog too. Answered in time, the turn goes
/// on. Still open when that deadline passes, the session ends, although the dialog's own
/// deadline is minutes later, and its token is stale.
#[test]
fn a_pi_dialog_before_the_prompts_response_is_bounded_by_the_send_deadline() {
    let peer = start(RpcProtocol::PiRpc, "session");
    ready(&peer);
    peer.session.send("ask", deadline()).unwrap();
    let (text, end) = peer.turn(|event| {
        if let Some(dialog) = &event.dialog {
            drop(dialog.confirm(true).unwrap());
        }
    });
    assert_eq!((text.as_str(), end), ("allowed", completed()));

    // Long enough to write the prompt, short enough to wait out.
    let acknowledged = Instant::now() + Duration::from_secs(1);
    peer.session.send("ask", acknowledged).unwrap();
    let dialog = loop {
        let event = peer.next();
        assert!(event.turn_end.is_none());
        if let Some(dialog) = event.dialog {
            break dialog;
        }
    };
    let left = dialog.deadline().saturating_duration_since(acknowledged);
    assert!(left > Duration::from_secs(240), "{left:?}");
    common::wait_until("the prompt's deadline", || peer.session.failure().is_some());
    assert_eq!(
        peer.session.failure(),
        Some(SessionFailure::DeadlineExceeded)
    );
    assert!(matches!(
        dialog.confirm(true),
        Err(SessionError::StaleApproval)
    ));
    assert!(!peer.drain(), "the turn never ends");
}

/// No policy ever confirms, selects or types in a dialog: both automatic policies cancel
/// each one as it's received, and report the cancellation in `auto_cancel`.
#[test]
fn automatic_policies_cancel_pi_dialogs_and_never_answer_them() {
    for policy in [ApprovalPolicy::AutoDeny, ApprovalPolicy::AutoAllow] {
        let peer = start_with(RpcProtocol::PiRpc, "session", |spec| {
            spec.with_approvals(policy)
        });
        ready(&peer);
        for (prompt, expected) in [
            ("approve", "cancelled"),
            ("dialog", "cancelled cancelled cancelled cancelled"),
        ] {
            peer.session.send(prompt, deadline()).unwrap();
            let mut cancelled = 0;
            let (text, end) = peer.turn(|event| {
                assert!(event.auto_answer.is_none() && event.approval.is_none());
                let Some(dialog) = &event.dialog else {
                    assert!(event.auto_cancel.is_none());
                    return;
                };
                let reply = event.auto_cancel.as_ref().expect("cancelled at once");
                let reply = reply.as_ref().expect("the cancellation was admitted");
                assert_eq!(reply.wait_until(deadline()), Some(ReplyOutcome::Written));
                // Already used: the host can't answer it any more.
                assert!(matches!(dialog.cancel(), Err(SessionError::StaleApproval)));
                cancelled += 1;
            });
            assert_eq!(
                (text.as_str(), end),
                (expected, completed()),
                "{policy:?}: {prompt}"
            );
            assert_eq!(cancelled, expected.split(' ').count(), "{policy:?}");
        }
    }
}

/// A Pi run ends at `agent_settled`, not at an `agent_end` that Pi follows with a retry in
/// the same run.
#[test]
fn a_pi_run_ends_only_at_agent_settled() {
    let peer = start(RpcProtocol::PiRpc, "session");
    ready(&peer);
    peer.session.send("retry", deadline()).unwrap();
    let mut methods = Vec::new();
    let (rendered, end) = peer.turn_end(|event| {
        methods.push(event.portable.native_method.clone());
    });
    assert_eq!(rendered.texts(), ["Recovered."]);
    assert_eq!((end.status, end.rejected), completed());
    assert_eq!(methods.last().map(String::as_str), Some("agent_settled"));
    let first_end = methods.iter().position(|m| m == "agent_end").unwrap();
    assert!(
        methods[first_end..]
            .iter()
            .filter(|m| *m == "agent_start")
            .count()
            == 1,
        "the retry started after the first `agent_end`: {methods:?}"
    );
    assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
}

/// A prompt that starts no run ends its turn at a response: `Completed` when an extension
/// handled it, `Failed` when Pi reported that the extension command's handler threw (Pi
/// answers that prompt as handled too), `Unknown` when Pi queued it or gave no disposition.
/// A queued prompt's turn ends at its own response. The others' end at the identity
/// check's: a prompt without a disposition can have run a command as well as a handled
/// one. There's nothing to interrupt then.
#[test]
fn a_pi_prompt_without_a_run_ends_at_its_response() {
    let peer = start(RpcProtocol::PiRpc, "session");
    ready(&peer);
    let checks = || peer.inputs().iter().filter(|i| *i == "get_state").count();
    for (prompt, status, checked) in [
        ("failed", CompletionStatus::Failed, true),
        // The command error before it was the earlier prompt's.
        ("handled", CompletionStatus::Completed, true),
        ("queued", CompletionStatus::Unknown, false),
        ("unknown", CompletionStatus::Unknown, true),
    ] {
        let before = checks();
        peer.session.send(prompt, deadline()).unwrap();
        // No run has started, so no abort is sent.
        assert!(matches!(
            peer.session.interrupt(deadline()),
            Err(SessionError::NoActiveTurn)
        ));
        let event = loop {
            let event = peer.next();
            if event.turn_end.is_some() {
                break event;
            }
        };
        assert_eq!(event.portable.native_method, "response", "{prompt}");
        let end = event.turn_end.unwrap();
        assert_eq!(
            (end.status, end.rejected, end.interrupt_requested),
            (status, false, false),
            "{prompt}"
        );
        // The check's response names the session again; a queued prompt's own names it too.
        let session = event.portable.context.session_id.as_deref();
        assert_eq!(session, Some("pi-session"), "{prompt}");
        assert_eq!(checks() - before, usize::from(checked), "{prompt}");
    }
    assert!(!peer.inputs().contains(&"abort".into()));
    assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
}

/// Pi answers an abort only once its run has settled. A short `interrupt` deadline is only
/// checked: the run that takes longer to stop still ends normally, with the session alive.
#[test]
fn a_pi_abort_outlives_a_short_interrupt_deadline() {
    let peer = start(RpcProtocol::PiRpc, "session");
    ready(&peer);
    assert!(matches!(
        peer.session.interrupt(deadline()),
        Err(SessionError::NoActiveTurn)
    ));
    peer.session.send("slowstop", deadline()).unwrap();
    let short = Instant::now() + Duration::from_millis(300);
    let mut stopping = false;
    let mut events = Vec::new();
    while !stopping {
        let event = peer.next();
        if matches!(&event.portable.kind, EventKind::Text { text, .. } if text == "working") {
            // An expired deadline is still refused.
            assert!(matches!(
                peer.session.interrupt(Instant::now()),
                Err(SessionError::Transport(agent_link::Error::InvalidInput(_)))
            ));
            peer.session.interrupt(short).unwrap();
        }
        stopping = matches!(
            &event.portable.kind,
            EventKind::Text { text, .. } if text == " stopping"
        );
        assert!(event.turn_end.is_none());
        events.push(event);
    }
    // Past the short deadline, nothing has ended.
    assert!(
        peer.events
            .borrow_mut()
            .recv_until(short + Duration::from_millis(300))
            .is_none()
    );
    assert!(Instant::now() > short);
    assert_eq!(peer.session.failure(), None);
    // The run settles after another abort.
    peer.session.interrupt(deadline()).unwrap();
    let (rendered, end) = peer.turn_end(|_| {});
    assert_eq!(rendered.appended, "");
    assert_eq!(
        (end.status, end.rejected, end.interrupt_requested),
        (CompletionStatus::Interrupted, false, true)
    );
    assert_eq!(peer.session.failure(), None);
    assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
    let aborts = peer.inputs().iter().filter(|i| *i == "abort").count();
    assert_eq!(aborts, 2);
}

/// A Pi resume needs Pi to report exactly the given ID: Pi opens a session whose ID only
/// starts with it, which ends the session. An ID that Pi wouldn't read as one is refused
/// before anything starts.
#[test]
fn a_pi_resume_accepts_only_the_exact_id() {
    let peer = start_with(RpcProtocol::PiRpc, "session", |spec| {
        spec.with_resume("pi-sess")
    });
    assert_eq!(
        peer.session.ready().wait_until(deadline()),
        Some(Err(SessionFailure::Protocol))
    );
    assert_eq!(peer.session.failure(), Some(SessionFailure::Protocol));
    assert_eq!(peer.session.session_id(), None);
    peer.torn_down();
    assert_eq!(peer.inputs(), ["get_state"]);

    for id in ["../pi-session", "pi-session.jsonl", "-pi"] {
        let dir = tempfile::tempdir().unwrap();
        let spec = spec(RpcProtocol::PiRpc, "session", dir.path()).with_resume(id);
        assert!(
            matches!(
                Session::spawn(spec),
                Err(SessionError::Transport(agent_link::Error::InvalidInput(_)))
            ),
            "{id}"
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "{id}");
    }
}

/// An interrupt admitted right after `send` must not reach the agent before the prompt:
/// Claude's and ACP's adapters write control frames ahead of queued ones. It is refused
/// until the prompt is on the wire (or, for Codex and Pi, until the turn is known), and
/// the interrupt that is admitted then stops this turn.
#[test]
fn an_interrupt_never_overtakes_its_prompt() {
    for protocol in PROTOCOLS {
        let peer = start(protocol, "session");
        ready(&peer);
        peer.session.send("wait", deadline()).unwrap();
        common::wait_until("the interrupt's admission", || {
            match peer.session.interrupt(deadline()) {
                Ok(()) => true,
                Err(SessionError::NoActiveTurn | SessionError::Busy) => false,
                Err(error) => panic!("{protocol:?}: {error}"),
            }
        });
        let (_, end) = peer.turn_end(|_| {});
        let status = match protocol {
            RpcProtocol::ClaudeStreamJson => CompletionStatus::Failed,
            _ => CompletionStatus::Interrupted,
        };
        assert_eq!(
            (end.status, end.interrupt_requested),
            (status, true),
            "{protocol:?}"
        );
        assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
    }
}

/// A handled Pi prompt can be an extension command that switched sessions, and so can one
/// whose response has no disposition. The turn ends only after the identity is checked
/// again, so nothing more is sent to another session.
#[test]
fn a_pi_session_switch_by_a_handled_command_ends_the_session() {
    for scene in ["switch", "switchquiet"] {
        let peer = start(RpcProtocol::PiRpc, "session");
        ready(&peer);
        peer.session.send(scene, deadline()).unwrap();
        assert!(!peer.drain(), "{scene}: the turn must not end");
        assert_eq!(peer.session.failure(), Some(SessionFailure::Protocol));
        assert!(matches!(
            peer.session.send("hello", deadline()),
            Err(SessionError::Closed(SessionFailure::Protocol))
        ));
        let prompts = peer
            .inputs()
            .iter()
            .filter(|line| *line == "prompt")
            .count();
        assert_eq!(prompts, 1, "{scene}: {:?}", peer.inputs());
    }
}

/// A Claude approval that its turn left unanswered is stale once the turn's end has been
/// received, although Claude's adapter keeps the request until it expires.
#[test]
fn an_approval_is_stale_after_its_turn_ends() {
    let peer = start(RpcProtocol::ClaudeStreamJson, "session");
    ready(&peer);
    peer.session.send("abandon", deadline()).unwrap();
    let mut token = None;
    let (_, end) = peer.turn_end(|event| {
        if let Some(approval) = &event.approval {
            assert!(approval.offers(Decision::Allow));
            token = Some(approval.clone());
        }
    });
    assert_eq!(end.status, CompletionStatus::Completed);
    let token = token.expect("the approval request");
    for decision in [Decision::Allow, Decision::Deny] {
        assert!(matches!(
            token.answer(decision),
            Err(SessionError::StaleApproval)
        ));
    }
    assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
    assert!(!peer.inputs().iter().any(|line| line == "control_response"));
}

/// A startup timeout that passes before the first request is admitted is still the
/// startup timeout, not a failed write.
#[test]
fn an_already_expired_startup_timeout_is_a_missed_deadline() {
    for protocol in PROTOCOLS {
        let peer = start_with(protocol, "session", |spec| {
            spec.with_startup_timeout(Duration::from_nanos(1))
        });
        assert_eq!(
            peer.session.ready().wait_until(deadline()),
            Some(Err(SessionFailure::DeadlineExceeded)),
            "{protocol:?}"
        );
        assert_eq!(
            peer.session.failure(),
            Some(SessionFailure::DeadlineExceeded)
        );
    }
}

/// Pi's abort names no run. While an extension's own run is active, Pi refuses a prompt;
/// an interrupt before that refusal is read must not abort the extension's run.
#[test]
fn a_pi_interrupt_never_aborts_a_run_that_its_turn_did_not_start() {
    let peer = start(RpcProtocol::PiRpc, "session");
    ready(&peer);
    // An extension command leaves a run of its own active.
    assert_eq!(peer.send_turn("background").1, completed());
    let NativeSession::Pi(pi) = peer.session.native() else {
        unreachable!()
    };
    common::wait_until("the extension's run", || pi.snapshot().running);
    assert_eq!(pi.snapshot().run_prompt, None);
    assert!(matches!(
        peer.session.interrupt(deadline()),
        Err(SessionError::NoActiveTurn)
    ));
    // A turn is pending and a run is active, but the run isn't this turn's.
    peer.session.send("hello", deadline()).unwrap();
    assert!(matches!(
        peer.session.interrupt(deadline()),
        Err(SessionError::NoActiveTurn)
    ));
    let (text, end) = peer.send_turn_end();
    // Pi refuses the prompt, after its extensions' input handlers: never `rejected`.
    assert_eq!(
        (text.as_str(), end),
        ("", self::end(CompletionStatus::Failed, false))
    );
    assert!(pi.snapshot().running, "the extension's run goes on");
    assert!(!peer.inputs().contains(&"abort".into()));
    assert_eq!(peer.session.failure(), None);
}

/// ACP's `session/prompt` stays open for the whole turn. An error after the agent's own
/// messages is a failed turn; only an error before any of them says that it never started.
#[test]
fn an_acp_error_after_the_agents_own_messages_is_not_a_refusal() {
    let peer = start(RpcProtocol::Acp, "session");
    ready(&peer);
    assert_eq!(
        peer.send_turn("midfail"),
        ("partial".into(), end(CompletionStatus::Failed, false))
    );
    assert_eq!(peer.session.failure(), None);
    assert_eq!(
        peer.send_turn("reject"),
        (String::new(), end(CompletionStatus::Failed, true))
    );
    assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
}

/// Whether an ACP error refused the turn follows from what the agent sent while the prompt
/// was outstanding, never from when the host reads events: an update that the agent sent
/// while idle, and that is read only after the next send, isn't that turn's.
#[test]
fn an_acp_update_from_before_the_send_never_hides_a_refusal() {
    let peer = start(RpcProtocol::Acp, "session");
    ready(&peer);
    assert_eq!(peer.send_turn("trail"), ("hi".into(), completed()));
    let NativeSession::Acp(acp) = peer.session.native() else {
        unreachable!()
    };
    // The adapter has read the agent's idle update. Its event is still unread.
    common::wait_until("the idle update", || {
        acp.snapshot().config_options.is_some()
    });
    assert_eq!(
        peer.send_turn("reject"),
        (String::new(), end(CompletionStatus::Failed, true))
    );
    assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
}

/// The two directions of ACP number their requests separately, so an agent's own request
/// can carry the method and ID of the outstanding `session/prompt`. The adapter refuses
/// it and publishes it; only the response ends the turn.
#[test]
fn an_acp_request_with_the_prompts_method_and_id_never_ends_the_turn() {
    let peer = start(RpcProtocol::Acp, "session");
    ready(&peer);
    peer.session.send("mirror", deadline()).unwrap();
    let mut prompts = Vec::new();
    let (rendered, end) = peer.turn_end(|event| {
        if event.portable.native_method == "session/prompt" {
            prompts.push(event.turn_end.is_some());
        }
    });
    assert_eq!(rendered.appended, "hi");
    assert_eq!((end.status, end.rejected), completed());
    assert_eq!(prompts, [false, true], "the request, then the response");
    assert_eq!(peer.session.failure(), None);
    assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
}

/// Claude's results name no message. One that arrived while the session was idle, and is
/// read only after the next send, isn't that turn's end: the turn ends at its own result,
/// and `send` stays `Busy` until then.
#[test]
fn a_claude_result_from_before_the_send_never_ends_the_turn() {
    let peer = start(RpcProtocol::ClaudeStreamJson, "session");
    ready(&peer);
    assert_eq!(peer.send_turn("late"), ("first".into(), completed()));
    let NativeSession::Claude(claude) = peer.session.native() else {
        unreachable!()
    };
    // The adapter has read the idle result. Its event is still unread.
    common::wait_until("the idle result", || {
        let result = claude.snapshot().last_result;
        result.is_some_and(|result| result["uuid"] == "late")
    });
    peer.session.send("hello", deadline()).unwrap();
    let idle = peer.next();
    assert_eq!(idle.portable.native_method, "result");
    assert!(idle.turn_end.is_none(), "the idle result ends nothing");
    assert!(matches!(
        peer.session.send("hello", deadline()),
        Err(SessionError::Busy)
    ));
    assert_eq!(peer.send_turn_end(), ("hi".into(), completed()));
    assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
}

/// Claude names the user messages that a turn consumed in its result, and the facade
/// gives each message a UUID. A result that Claude sends after it read the message, but
/// that names other messages or none of a list, is another turn's: a background task's
/// that was under way, or an interrupted turn's that put the message back. It ends
/// nothing, and `send` stays `Busy` until the result that names the message.
#[test]
fn a_claude_result_that_names_other_messages_never_ends_the_turn() {
    let peer = start(RpcProtocol::ClaudeStreamJson, "session");
    ready(&peer);
    peer.session.send("foreign", deadline()).unwrap();
    let mut results = Vec::new();
    let (rendered, end) = peer.turn_end(|event| {
        if event.portable.native_method != "result" {
            return;
        }
        results.push(event.turn_end.is_some());
        if event.turn_end.is_none() {
            assert!(matches!(
                peer.session.send("hello", deadline()),
                Err(SessionError::Busy)
            ));
        }
    });
    assert_eq!(results, [false, false, false, true]);
    assert_eq!(rendered.appended, "own");
    assert_eq!((end.status, end.rejected), completed());
    // An older Claude names no message: the next result after the send ends the turn.
    assert_eq!(peer.send_turn("unnamed"), ("old".into(), completed()));
    assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
    assert_eq!(peer.session.failure(), None);
}

/// Claude's interrupt names no turn. Once its adapter has read the turn's result, the
/// turn is over, even before the host has received the event that ends it: an interrupt
/// then would stop whichever turn Claude runs next, such as a background task's. So
/// `interrupt` refuses it, and nothing is written.
#[test]
fn a_claude_interrupt_after_the_turns_result_was_read_is_refused() {
    let peer = start(RpcProtocol::ClaudeStreamJson, "session");
    ready(&peer);
    peer.session.send("hello", deadline()).unwrap();
    let NativeSession::Claude(claude) = peer.session.native() else {
        unreachable!()
    };
    common::wait_until("the turn's result", || {
        claude.snapshot().last_result.is_some()
    });
    assert!(matches!(
        peer.session.interrupt(deadline()),
        Err(SessionError::NoActiveTurn)
    ));
    let (_, end) = peer.turn_end(|_| {});
    assert_eq!((end.status, end.rejected), completed());
    assert!(!end.interrupt_requested);
    // An interrupt would have been written ahead of the next message.
    assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
    assert_eq!(peer.inputs(), ["initialize", "user", "user"]);
}

/// The texts of the turn's text events, and whether any event named a session or gave
/// reply text before the stream ended or `until` matched.
fn unattributed(peer: &Peer, until: impl Fn(&SessionEvent) -> bool) -> (Vec<String>, bool) {
    let mut texts = Vec::new();
    let mut attributed = false;
    while let Some(event) = peer.events.borrow_mut().recv_until(deadline()) {
        if until(&event) {
            break;
        }
        attributed |= event.portable.context.session_id.is_some() || event.reply().is_some();
        assert_eq!(event.scope, Scope::Root);
        if let EventKind::Text { text, .. } = &event.portable.kind {
            texts.push(text.clone());
        }
    }
    (texts, attributed)
}

/// A Pi extension command can switch sessions and write before Pi answers its prompt as
/// handled. What arrives from the prompt's write until the identity is checked again can
/// be the other session's, so none of it names this session or is its reply text. The
/// session then ends instead of the turn.
#[test]
fn text_from_a_pi_session_that_a_command_switched_to_is_never_the_roots_reply() {
    let peer = start(RpcProtocol::PiRpc, "session");
    let id = ready(&peer).session_id;
    assert_eq!(id.as_deref(), Some("pi-session"));
    // The handshake's own response is the bound session's.
    let bound = peer.next();
    assert_eq!(bound.portable.context.session_id, id);
    peer.session.send("switchtext", deadline()).unwrap();
    let (texts, attributed) = unattributed(&peer, |event| {
        assert!(event.turn_end.is_none(), "the turn must not end");
        false
    });
    // Each block's delta and then its whole text, before and after the handled response.
    assert_eq!(texts, ["other", "other", "more", "more"]);
    assert!(!attributed, "another session's events as this session's");
    assert_eq!(peer.session.failure(), Some(SessionFailure::Protocol));
}

/// The same doubt covers a command that stays in its session: its text arrives before
/// the identity is confirmed, so it isn't reply text either. The check's own response
/// names the session again and ends the turn, and the next turn's text is the root's.
#[test]
fn pi_text_before_a_handled_prompts_identity_check_has_no_reply() {
    let peer = start(RpcProtocol::PiRpc, "session");
    ready(&peer);
    peer.next();
    peer.session.send("chatty", deadline()).unwrap();
    let ended = std::cell::Cell::new(None);
    let (texts, attributed) = unattributed(&peer, |event| {
        ended.set(event.turn_end);
        event.turn_end.is_some().then(|| {
            let session = event.portable.context.session_id.as_deref();
            assert_eq!(session, Some("pi-session"));
            assert_eq!(event.portable.native_method, "response");
        });
        event.turn_end.is_some()
    });
    assert_eq!(texts, ["aside", "aside"]);
    assert!(!attributed);
    let end = ended.get().expect("the turn's end");
    assert_eq!((end.status, end.rejected), completed());
    assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
    assert_eq!(peer.session.failure(), None);
}

/// A Pi run can end on a tool call: a final tool whose result says `terminate` makes Pi
/// skip the follow-up response. That turn completed.
#[test]
fn a_pi_run_that_ends_on_a_terminating_tool_call_is_completed() {
    let peer = start(RpcProtocol::PiRpc, "session");
    ready(&peer);
    assert_eq!(peer.send_turn("terminate"), ("Done".into(), completed()));
    assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
}

/// A new Codex thread's identity is known only from the `thread/start` response. Text
/// that names a thread before that can be another thread's, so it's never the root's
/// reply. A resumed thread's root is the ID asked for, so its scope is known at once.
#[test]
fn codex_text_before_the_root_is_known_is_never_the_roots_reply() {
    for resume in [false, true] {
        let peer = start_with(RpcProtocol::CodexAppServer, "early", |spec| match resume {
            true => spec.with_resume("t"),
            false => spec,
        });
        let event = peer.next();
        assert_eq!(event.portable.context.session_id.as_deref(), Some("child"));
        assert!(
            matches!(&event.portable.kind, EventKind::Text { text, .. } if text == "early"),
            "resume: {resume}"
        );
        assert!(event.reply().is_none(), "resume: {resume}");
        assert!(event.turn_end.is_none() && event.approval.is_none());
        if resume {
            assert_eq!(event.scope, Scope::Other);
        }
        // The root wasn't known when that event was read.
        assert!(peer.session.ready().outcome().is_none());
        std::fs::write(peer.path("release"), "").unwrap();
        assert_eq!(ready(&peer).session_id.as_deref(), Some("t"));
        assert_eq!(peer.send_turn("hello"), ("hi".into(), completed()));
    }
}

/// A send that waits out a full request budget, which a budget of one request can be
/// right after the handshake's last request: `send` itself never waits.
fn send_when_admitted(peer: &Peer, text: &str) {
    common::wait_until("the send's admission", || {
        match peer.session.send(text, deadline()) {
            Ok(()) => true,
            Err(SessionError::Transport(agent_link::Error::QueueFull)) => false,
            Err(error) => panic!("{error}"),
        }
    });
}

/// An adapter charges a request until its dispatcher has released it, after the ticket's
/// waiter wakes. The handshake's second request waits for that slot instead of failing,
/// so a budget of one request is enough.
#[test]
fn one_request_slot_is_enough_for_the_handshake() {
    for protocol in [RpcProtocol::CodexAppServer, RpcProtocol::Acp] {
        for _ in 0..8 {
            let peer = start_with(protocol, "session", |spec| {
                let mut codex = CodexLimits::default();
                codex.pending_requests = 1;
                let mut acp = AcpLimits::default();
                acp.pending_requests = 1;
                spec.with_codex_limits(codex).with_acp_limits(acp)
            });
            ready(&peer);
            send_when_admitted(&peer, "hello");
            assert_eq!(
                peer.turn(|_| {}),
                ("hi".into(), completed()),
                "{protocol:?}"
            );
        }
    }
}

/// The identity check after a handled Pi prompt waits for a request slot too, without
/// holding up the receive that asked for it: here the only slot is taken by another prompt
/// that Pi answers later.
#[test]
fn a_pi_identity_check_waits_for_a_request_slot() {
    let peer = start_with(RpcProtocol::PiRpc, "session", |spec| {
        let mut limits = agent_link::pi::Limits::default();
        limits.pending_requests = 1;
        spec.with_pi_limits(limits)
    });
    ready(&peer);
    send_when_admitted(&peer, "handled");
    // Once Pi has answered that prompt, the host's own prompt takes the only slot.
    let NativeSession::Pi(pi) = peer.session.native() else {
        unreachable!()
    };
    let mut held = None;
    common::wait_until("the held prompt's admission", || {
        held = pi.prompt("hold", deadline()).ok();
        held.is_some()
    });
    // The handled prompt's response is read with the budget full: the turn stays open,
    // and the session goes on.
    let event = peer.next();
    assert_eq!(event.portable.native_method, "response");
    assert!(event.turn_end.is_none());
    assert!(held.as_ref().unwrap().outcome().is_none());
    assert_eq!(peer.session.failure(), None);
    assert!(matches!(
        peer.session.send("hello", deadline()),
        Err(SessionError::Busy)
    ));
    // The slot is free once Pi answers the held prompt: the check goes out, and its
    // response ends the turn.
    std::fs::write(peer.path("release"), "").unwrap();
    let (_, end) = peer.turn(|_| {});
    assert_eq!(end, completed());
    assert_eq!(peer.session.failure(), None);
    let states = peer.inputs().iter().filter(|i| *i == "get_state").count();
    assert_eq!(states, 2, "{:?}", peer.inputs());
    send_when_admitted(&peer, "hello");
    assert_eq!(peer.turn(|_| {}), ("hi".into(), completed()));
}
