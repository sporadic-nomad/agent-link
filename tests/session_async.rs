//! The session facade's async adapters (features `session` and `tokio`) against the fake
//! agent's session peer (`tests/support/fake_agent/session_peer.rs`) in isolated homes,
//! one body for all four protocols, as in `tests/session_facade.rs`: readiness, events and
//! approval and dialog replies awaited, also through `poll_recv`; a pending receive that is dropped
//! after its wake-up loses nothing; close ends a pending receive and settles a pending
//! readiness; an unread receiver still overflows and ends the stream. Every wait has a
//! deadline, and a pending future is shown pending by polling it once with a waker that
//! records its wake-up (never a bare sleep).
mod common;

use std::future::{Future, poll_fn};
use std::path::Path;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Wake, Waker};
use std::time::{Duration, Instant};

use agent_link::acp::AcpLimits;
use agent_link::agent::{ProfileRegistry, RpcLaunchOptions, RpcProtocol};
use agent_link::codex::CodexLimits;
use agent_link::portable::{CompletionStatus, EventKind};
use agent_link::rpc::RpcSpawnSpec;
use agent_link::session::{
    ApprovalPolicy, Decision, DialogKind, ReplyItem, ReplyOutcome, Session, SessionError,
    SessionEvent, SessionEvents, SessionFailure, SessionSpec, TurnEnd, profile_launch,
};
use tokio::sync::Notify;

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

/// One wait: a child's start is two execs, which endpoint-security vetting under load has
/// slowed past 20 s (as in `tests/rpc_roundtrip.rs`).
const WAIT: Duration = common::SHELL_START_WAIT;

fn deadline() -> Instant {
    common::deadline()
}

/// `fut`, failing the test after [`WAIT`].
async fn within<T>(what: &str, fut: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, fut)
        .await
        .unwrap_or_else(|_| panic!("timed out after {WAIT:?} waiting for {what}"))
}

/// A waker that records its wake-up, so a test can see a future woken without polling it
/// again. The wake-up is kept until awaited.
#[derive(Default)]
struct Woken(Notify);

impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        self.0.notify_one();
    }
}

fn recording_waker() -> (Arc<Woken>, Waker) {
    let woken = Arc::new(Woken::default());
    let waker = Waker::from(Arc::clone(&woken));
    (woken, waker)
}

/// The built-in profile that speaks `protocol`.
fn profile_id(protocol: RpcProtocol) -> &'static str {
    match protocol {
        RpcProtocol::CodexAppServer => "codex",
        RpcProtocol::Acp => "opencode",
        RpcProtocol::ClaudeStreamJson => "claude",
        RpcProtocol::PiRpc => "pi",
        _ => unreachable!(),
    }
}

/// The profile's own launch, with the fake agent as its program and `scene` for its peer.
fn spec(protocol: RpcProtocol, scene: &str, dir: &Path) -> SessionSpec {
    let profile = ProfileRegistry::builtin()
        .get(profile_id(protocol))
        .unwrap();
    let options = RpcLaunchOptions::default()
        .with_launcher_override(common::fake_agent_path().to_str().unwrap());
    let (launch, declared) = profile_launch(profile.as_ref(), &options).unwrap();
    assert_eq!(declared, protocol);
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

struct Peer {
    _dir: tempfile::TempDir,
    session: Session,
    events: SessionEvents,
}

fn start_with(
    protocol: RpcProtocol,
    scene: &str,
    configure: impl FnOnce(SessionSpec) -> SessionSpec,
) -> Peer {
    let dir = tempfile::tempdir().unwrap();
    let (session, events) = Session::spawn(configure(spec(protocol, scene, dir.path()))).unwrap();
    Peer {
        _dir: dir,
        session,
        events,
    }
}

fn start(protocol: RpcProtocol, scene: &str) -> Peer {
    start_with(protocol, scene, |spec| spec)
}

/// A turn end's status and whether the turn was refused.
type Ended = (CompletionStatus, bool);

fn completed() -> Ended {
    (CompletionStatus::Completed, false)
}

impl Peer {
    async fn ready(&self) {
        let outcome = within("readiness", self.session.ready().wait_async()).await;
        outcome.expect("session ready");
    }

    async fn next(&mut self) -> SessionEvent {
        let event = within("an event", self.events.recv()).await;
        event.expect("an event before the stream's end")
    }

    /// Reads one turn through its end: its reply text, appended, and its end. An approval
    /// is answered with `answer`, and every reply, an automatic one too, is awaited.
    async fn turn(&mut self, answer: Option<Decision>) -> (String, Ended) {
        let (text, end) = self.turn_end(answer).await;
        (text, (end.status, end.rejected))
    }

    async fn turn_end(&mut self, answer: Option<Decision>) -> (String, TurnEnd) {
        let mut text = String::new();
        loop {
            let event = self.next().await;
            if let Some(reply) = event.reply() {
                text.push_str(reply.text);
            }
            if let Some(auto) = &event.auto_answer {
                let reply = auto
                    .reply
                    .as_ref()
                    .expect("the automatic answer was admitted");
                let outcome = within("the automatic reply", reply.wait_async()).await;
                assert_eq!(outcome, ReplyOutcome::Written);
            } else if let (Some(approval), Some(decision)) = (&event.approval, answer) {
                let reply = approval.answer(decision).unwrap();
                let outcome = within("the reply", reply.wait_async()).await;
                assert_eq!(outcome, ReplyOutcome::Written);
                // Settled: every later wait answers at once.
                assert_eq!(reply.wait_async().await, ReplyOutcome::Written);
                assert_eq!(reply.outcome(), Some(ReplyOutcome::Written));
            }
            if let Some(end) = event.turn_end {
                return (text, end);
            }
        }
    }

    /// Reads one turn through its end with `poll_recv`, as a `futures::Stream` wrapper
    /// would call it: each reply item's text, and the turn's status.
    async fn polled_turn(&mut self) -> (Vec<String>, CompletionStatus) {
        let mut items: Vec<(ReplyItem, String)> = Vec::new();
        loop {
            let events = &mut self.events;
            let event = within("a polled event", poll_fn(|cx| events.poll_recv(cx)))
                .await
                .expect("an event before the stream's end");
            if let Some(reply) = event.reply() {
                match items.last_mut() {
                    Some((item, text)) if *item == reply.item => text.push_str(reply.text),
                    _ => items.push((reply.item, reply.text.into())),
                }
            }
            if let Some(end) = event.turn_end {
                return (
                    items.into_iter().map(|(_, text)| text).collect(),
                    end.status,
                );
            }
        }
    }

    /// Reads until the turn's agent waits for an interrupt: nothing more is queued then.
    async fn until_working(&mut self) {
        loop {
            let event = self.next().await;
            assert!(event.turn_end.is_none());
            if matches!(&event.portable.kind, EventKind::Text { text, .. } if text == "working") {
                return;
            }
        }
    }

    /// Reads the stream to its end; returns how many events were left.
    async fn drain(&mut self) -> usize {
        let mut left = 0;
        while let Some(event) = within("the stream's end", self.events.recv()).await {
            assert!(event.turn_end.is_none(), "no turn ends after the last one");
            left += 1;
        }
        // The end is final.
        assert!(self.events.recv().await.is_none());
        left
    }
}

/// Readiness, then three turns: one through `recv`, two through `poll_recv` as a
/// `futures::Stream` wrapper would call it. Each gives the same reply text, each item's
/// once, as `recv_until` does. Close then ends the stream.
#[tokio::test]
async fn every_protocol_awaits_readiness_and_events_to_each_turn_end() {
    for protocol in PROTOCOLS {
        let mut peer = start(protocol, "session");
        let info = within("readiness", peer.session.ready().wait_async())
            .await
            .expect("session ready");
        assert_eq!(info.protocol, protocol);
        // Settled: another wait, on a new ticket, answers at once with the same outcome.
        assert_eq!(peer.session.ready().wait_async().await, Ok(info));

        peer.session.send("hello", deadline()).unwrap();
        assert_eq!(
            peer.turn(None).await,
            ("hi".into(), completed()),
            "{protocol:?}"
        );

        // Codex ends this turn before its `turn/start` response: that response ends it.
        peer.session.send("quick", deadline()).unwrap();
        let (texts, status) = peer.polled_turn().await;
        assert_eq!(texts, ["hi"], "{protocol:?}");
        assert_eq!(status, CompletionStatus::Completed, "{protocol:?}");
        // Two items, streamed in pieces, with a tool call between them.
        peer.session.send("story", deadline()).unwrap();
        let (texts, status) = peer.polled_turn().await;
        assert_eq!(texts, ["Hello", "World"], "{protocol:?}");
        assert_eq!(status, CompletionStatus::Completed, "{protocol:?}");

        peer.session.close();
        peer.drain().await;
        assert_eq!(peer.session.failure(), Some(SessionFailure::Closed));
    }
}

/// A receive that is pending when an event arrives, woken and then dropped without being
/// polled again, has taken nothing: the next receive gets that event. The interrupted
/// turn's end is the only event that the interrupt brings, so had the dropped receive
/// taken it, the turn would never end. Pi first ends the message that it was streaming,
/// so that `message_end` must be the next event there.
#[tokio::test]
async fn a_dropped_pending_receive_loses_no_event() {
    for protocol in PROTOCOLS {
        let mut peer = start(protocol, "session");
        peer.ready().await;
        peer.session.send("wait", deadline()).unwrap();
        peer.until_working().await;

        let (woken, waker) = recording_waker();
        {
            let mut pending = pin!(peer.events.recv());
            let poll = pending.as_mut().poll(&mut Context::from_waker(&waker));
            assert!(poll.is_pending(), "{protocol:?}: nothing queued yet");
            peer.session.interrupt(deadline()).unwrap();
            within("the receive's wake-up", woken.0.notified()).await;
            // Dropped here, woken but not polled again.
        }

        let first = peer.next().await;
        let (text, end) = match first.turn_end {
            Some(end) => (String::new(), end),
            None => {
                assert_eq!(protocol, RpcProtocol::PiRpc);
                assert_eq!(first.portable.native_method, "message_end");
                peer.turn_end(None).await
            }
        };
        // Claude reports an interrupted turn as an error result; every protocol says that
        // the host asked for it.
        let status = match protocol {
            RpcProtocol::ClaudeStreamJson => CompletionStatus::Failed,
            _ => CompletionStatus::Interrupted,
        };
        assert_eq!(
            (text.as_str(), end.status, end.interrupt_requested),
            ("", status, true),
            "{protocol:?}"
        );
        // The turn's end admits the next send.
        peer.session.send("hello", deadline()).unwrap();
        assert_eq!(peer.turn(None).await, ("hi".into(), completed()));
    }
}

/// Close settles a readiness wait that the handshake never would, and ends a receive
/// that waits on a turn the agent never ends: both were pending, then woken.
#[tokio::test]
async fn close_ends_pending_waits() {
    for protocol in PROTOCOLS {
        // The peer never answers `initialize`.
        let mut peer = start(protocol, "hang");
        let (woken, waker) = recording_waker();
        let ready = peer.session.ready();
        let mut pending = pin!(ready.wait_async());
        let poll = pending.as_mut().poll(&mut Context::from_waker(&waker));
        assert!(
            poll.is_pending(),
            "{protocol:?}: the handshake can't finish"
        );
        peer.session.close();
        within("readiness's wake-up", woken.0.notified()).await;
        assert_eq!(
            within("readiness", pending).await,
            Err(SessionFailure::Closed)
        );
        peer.drain().await;

        let mut peer = start(protocol, "session");
        peer.ready().await;
        peer.session.send("wait", deadline()).unwrap();
        peer.until_working().await;
        let (woken, waker) = recording_waker();
        let mut pending = pin!(peer.events.recv());
        let poll = pending.as_mut().poll(&mut Context::from_waker(&waker));
        assert!(poll.is_pending(), "{protocol:?}: nothing queued yet");
        peer.session.close();
        within("the receive's wake-up", woken.0.notified()).await;
        // Nothing was queued: the same receive returns the stream's end.
        assert!(within("the stream's end", pending).await.is_none());
        assert_eq!(peer.session.failure(), Some(SessionFailure::Closed));
    }
}

/// A one-time allow or deny chosen by the host, and an automatic deny answered inside the
/// receive: each reply's write is awaited, and the agent saw that decision.
#[tokio::test]
async fn approval_replies_are_awaited() {
    for protocol in APPROVING {
        let mut peer = start(protocol, "session");
        peer.ready().await;
        for (decision, word) in [(Decision::Allow, "allowed"), (Decision::Deny, "denied")] {
            peer.session.send("approve", deadline()).unwrap();
            assert_eq!(
                peer.turn(Some(decision)).await,
                (word.into(), completed()),
                "{protocol:?}"
            );
        }

        let mut peer = start_with(protocol, "session", |spec| {
            spec.with_approvals(ApprovalPolicy::AutoDeny)
        });
        peer.ready().await;
        peer.session.send("approve", deadline()).unwrap();
        // `turn` never answers here: the receive already has.
        assert_eq!(
            peer.turn(None).await,
            ("denied".into(), completed()),
            "{protocol:?}"
        );
    }
}

/// Nothing buffers between the adapter and `recv`: a receiver nobody reads fills the
/// adapter's own event budget and ends the session, and `recv` then returns what that
/// budget held, then the end.
#[tokio::test]
async fn an_unread_receiver_still_overflows_and_the_stream_ends() {
    for protocol in PROTOCOLS {
        // Claude's adapter reports unread events as overload.
        let (failure, budget) = match protocol {
            RpcProtocol::CodexAppServer => (
                SessionFailure::ConsumerLagged,
                CodexLimits::default().events,
            ),
            RpcProtocol::Acp => (SessionFailure::ConsumerLagged, AcpLimits::default().events),
            RpcProtocol::PiRpc => (
                SessionFailure::ConsumerLagged,
                agent_link::pi::Limits::default().events,
            ),
            _ => (
                SessionFailure::Overloaded,
                agent_link::claude::Limits::default().events,
            ),
        };
        let mut peer = start(protocol, "session");
        peer.ready().await;
        peer.session.send("flood", deadline()).unwrap();
        let until = Instant::now() + WAIT;
        while peer.session.failure().is_none() {
            assert!(
                Instant::now() < until,
                "{protocol:?}: the flood never overflowed"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(peer.session.failure(), Some(failure), "{protocol:?}");
        let left = peer.drain().await;
        assert!(left <= budget, "{protocol:?}: {left} events left");
    }
}

/// Pi's dialogs: the host's typed answers awaited, and an automatic policy's cancellation,
/// sent inside the receive, awaited too. No policy answers a dialog affirmatively.
#[tokio::test]
async fn pi_dialog_replies_are_awaited() {
    let mut peer = start(RpcProtocol::PiRpc, "session");
    peer.ready().await;
    peer.session.send("dialog", deadline()).unwrap();
    let mut text = String::new();
    loop {
        let event = peer.next().await;
        if let Some(reply) = event.reply() {
            text.push_str(reply.text);
        }
        if let Some(dialog) = &event.dialog {
            assert!(event.approval.is_none() && event.auto_cancel.is_none());
            let reply = match dialog.kind() {
                DialogKind::Select => dialog.select("First"),
                DialogKind::Confirm => dialog.confirm(true),
                DialogKind::Input => dialog.answer("Ada"),
                _ => dialog.answer("notes"),
            };
            let reply = reply.unwrap();
            let outcome = within("the dialog reply", reply.wait_async()).await;
            assert_eq!(outcome, ReplyOutcome::Written);
            assert!(matches!(dialog.cancel(), Err(SessionError::StaleApproval)));
        }
        if let Some(end) = event.turn_end {
            assert_eq!((end.status, end.rejected), completed());
            break;
        }
    }
    assert_eq!(text, "First true Ada notes");

    let mut peer = start_with(RpcProtocol::PiRpc, "session", |spec| {
        spec.with_approvals(ApprovalPolicy::AutoAllow)
    });
    peer.ready().await;
    peer.session.send("approve", deadline()).unwrap();
    let mut text = String::new();
    loop {
        let event = peer.next().await;
        if let Some(reply) = event.reply() {
            text.push_str(reply.text);
        }
        if event.dialog.is_some() {
            assert!(event.auto_answer.is_none());
            let reply = event.auto_cancel.as_ref().expect("cancelled at once");
            let reply = reply.as_ref().expect("the cancellation was admitted");
            let outcome = within("the automatic cancellation", reply.wait_async()).await;
            assert_eq!(outcome, ReplyOutcome::Written);
        }
        if let Some(end) = event.turn_end {
            assert_eq!((end.status, end.rejected), completed());
            break;
        }
    }
    assert_eq!(text, "cancelled");
}
