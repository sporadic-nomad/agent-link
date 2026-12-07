//! Persistent Claude stream-json adapter (`claude` feature).
//!
//! This is a custom control envelope, not JSON-RPC. Results end turns, never stdin.
//! Raw envelopes preserve extension fields and plural user-message attribution. No
//! turn identity is manufactured. Idle state, background tasks and EOF are separate.
//! Finite event overflow, deadlines and malformed protocol fail the session; failure
//! and tickets remain readable without draining events. No automatic resend occurs.
//! See `docs/rpc-and-native-adapters.md#claude-stream-json-claude` in the public manual
//! for limitations and its validation-evidence section for pinned evidence.

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::agent::launch::has_end_of_options;
use crate::agent::profiles::ClaudeProfile;
use crate::agent::{AgentProfile, RpcLaunch, RpcLaunchOptions};
use crate::portable::{CompletionStatus, EventContext, EventKind, EventV1, Provider};
use crate::protocol::{Completion, Queue, lock};
use crate::rpc::{
    RpcChild, RpcEvent, RpcSpawn, RpcTransportError, RpcUtf8Mode, RpcWriteOutcome, RpcWriteReceipt,
    RpcWriteStatus,
};
use crate::{Error, SessionId};

/// Persistent stream-json launch matching the pinned SDK's transport flags.
/// Defaults to unattended tools. Select AgentDefault/Custom explicitly for restrictions;
/// `stdio_approvals` adds permission routing, but bypass/rules may shadow ask prompts.
/// Uses no `--print`, SDK identity, empty system prompt or credentials override.
pub fn launch(
    permissions: &crate::agent::Permissions,
    stdio_approvals: bool,
) -> crate::agent::RpcLaunch {
    let mut launch = crate::agent::RpcLaunch::new(
        "claude",
        &[
            "--output-format",
            "stream-json",
            "--input-format",
            "stream-json",
            "--verbose",
        ],
    )
    .with_permissions(
        permissions,
        &["--permission-mode", "bypassPermissions"],
        &[],
    );
    if stdio_approvals {
        launch
            .args
            .extend(["--permission-prompt-tool".into(), "stdio".into()]);
    }
    launch
        .env
        .push(("CLAUDE_CODE_SDK_READS_SESSION_STATE".into(), "1".into()));
    launch
}

/// [`launch`] with the program, model, effort and extra arguments from `options`. With
/// none of them set, the result is the same.
///
/// **It never adds a resume argument.** `resume` and `probe` change nothing: give the
/// session ID to [`ClaudeSession::spawn`], which adds it last.
///
/// Returns [`Error::Unsupported`] for an effort Claude doesn't have, and
/// [`Error::InvalidInput`] for anything else that
/// [`RpcLaunch::for_profile`](crate::agent::RpcLaunch::for_profile) refuses for Claude.
/// `--` is also refused in the permission arguments, because the resume ID would become
/// a prompt after it.
pub fn launch_with_options(
    options: &RpcLaunchOptions,
    stdio_approvals: bool,
) -> crate::Result<RpcLaunch> {
    let base = launch(&options.permissions, stdio_approvals);
    if has_end_of_options(&base.args) {
        return Err(Error::InvalidInput(
            "Claude permission arguments cannot contain --: it could hide the resume ID".into(),
        ));
    }
    let profile = ClaudeProfile::new();
    base.with_options(&profile, options, None, |choice, base| {
        profile.model_args(choice, base)
    })
}

/// SDK source revision used by synthetic offline fixtures; not negotiated capability.
pub const PROTOCOL_REVISION: &str = "4720d367f7db9d5df8a166c74d7f36a538ac8c34";

/// Offline evidence for this bounded subset; does not certify live CLI compatibility.
pub const COMPATIBILITY_EVIDENCE: &[crate::agent::compatibility::Evidence] = &[
    crate::agent::compatibility::Evidence {
        operation: "persistent stream-json initialize, user/results, interrupt and stdio permission requests",
        kind: crate::agent::compatibility::EvidenceKind::SyntheticFixture,
        cli_version: None,
        platform: None,
        source: "tests/fixtures/claude-stream-json/events.json",
    },
];

/// Finite library resource policy, not vendor protocol maxima.
/// Pending includes active writes and unpublished completions.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Maximum serialized frame bytes, including newline. Default: 8 MiB.
    pub frame_bytes: usize,
    /// Ordinary queued/active operations.
    pub pending: usize,
    /// Ordinary pending serialized frames and IDs, including active writes. Default: 32 MiB.
    pub pending_bytes: usize,
    /// Reserved control pending serialized frames and IDs. Default: 32 MiB.
    pub control_bytes: usize,
    /// Outgoing control requests; one additional slot is reserved for replies.
    pub control_pending: usize,
    /// Outstanding approval IDs and request envelopes. Default: 16 MiB.
    pub approval_bytes: usize,
    /// Host events retained independently of transport events.
    pub events: usize,
    /// Serialized native bytes plus projected identity bytes retained in events. Default: 32 MiB.
    pub event_bytes: usize,
    /// Incoming unresolved approvals.
    pub approvals: usize,
    /// Maximum tracked finite task IDs.
    pub tasks: usize,
    /// Aggregate bytes in tracked finite task IDs.
    pub task_bytes: usize,
    /// Maximum time a permission capability remains usable.
    pub approval_timeout: Duration,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            frame_bytes: 8 * 1024 * 1024,
            pending: 16,
            pending_bytes: 32 * 1024 * 1024,
            control_bytes: 32 * 1024 * 1024,
            control_pending: 4,
            approval_bytes: 16 * 1024 * 1024,
            events: 64,
            event_bytes: 32 * 1024 * 1024,
            approvals: 8,
            tasks: 16,
            task_bytes: 1024 * 1024,
            approval_timeout: Duration::from_secs(60),
        }
    }
}
/// Whether the limits are valid where an allocation holds at most `address` bytes:
/// `isize::MAX`, and a parameter so that a test can ask for another target's.
fn limits_fit(limits: Limits, address: usize) -> bool {
    // The frame is doubled for the transport's input queue, and counts multiply fixed
    // record sizes, so both keep room for that.
    let scaled = [
        limits.frame_bytes,
        limits.pending,
        limits.control_pending,
        limits.events,
        limits.approvals,
        limits.tasks,
    ];
    // A byte budget is only compared with a total that never exceeds it by more than a
    // frame, so it needs no such room.
    let budgets = [
        limits.pending_bytes,
        limits.control_bytes,
        limits.event_bytes,
        limits.approval_bytes,
        limits.task_bytes,
    ];
    scaled.iter().all(|&n| n != 0 && n <= address / 64)
        && budgets.iter().all(|&n| n != 0 && n <= address)
        && limits.control_bytes >= limits.frame_bytes.saturating_mul(2)
        && !limits.approval_timeout.is_zero()
        && Instant::now()
            .checked_add(limits.approval_timeout)
            .is_some()
}
/// Native event retention policy. Snapshots, tickets and approval requests are independent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NativeEvents {
    /// Retain original event envelopes (default).
    #[default]
    Retain,
    /// Omit event envelopes while preserving conservative portable evidence.
    Omit,
}
/// Spawn options; native event retention defaults on.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Finite adapter budgets.
    pub limits: Limits,
    /// Only event envelopes are affected.
    pub native_events: NativeEvents,
}
/// When a resumed session's ID is checked, for [`ClaudeSession::spawn_resumed`]. **Every
/// check fails the session with [`Failure::Protocol`] if Claude reports another ID,
/// whenever it arrives.**
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ResumeCheck {
    /// Strict (default): no message or interrupt is accepted until Claude reports the
    /// expected ID. Some sessions never report it before their first message, so they
    /// can't be used this way.
    #[default]
    BeforeInput,
    /// Accepts one message before Claude reports an ID. Until the expected ID arrives, every
    /// other message and all interrupts are refused. An ID that arrives before the message
    /// is checked too, and then everything works as usual.
    ///
    /// The session fails, without reporting a completed turn:
    /// - with [`Failure::Protocol`], if a result arrives before the expected ID. A result
    ///   can carry the ID itself.
    /// - with [`Failure::Deadline`], if the ID doesn't arrive by the message's deadline.
    ///   **So that deadline must also leave time for Claude to report its ID,** even
    ///   though the ticket can be [`Outcome::Written`] earlier.
    /// - with any other failure, such as [`Failure::Eof`], if the session ends first.
    ///
    /// **If it fails, the message may already have been sent, even to the wrong session.**
    /// Treat it as sent, unless its ticket has `may_have_been_written: false`. `agent-link`
    /// never resends it, and neither should the host. Until the ID is checked, events
    /// without an ID can still arrive, and approval requests work as usual.
    AfterFirstInput,
}
/// Sticky metadata-only terminal failure. It never includes prompts or stderr.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Failure {
    /// Host closed the generation.
    #[error("Claude session closed")]
    Closed,
    /// Transport ended; this is independent of a preceding result.
    #[error("Claude transport ended")]
    Eof,
    /// Invalid envelope, duplicate request, or mismatched or missing resume identity.
    #[error("Claude protocol violation")]
    Protocol,
    /// An operation, approval or check of a resumed ID exceeded its absolute deadline,
    /// also when the transport refused a frame's write for that reason.
    #[error("Claude operation deadline exceeded")]
    Deadline,
    /// A configured queue or approval bound was exceeded.
    #[error("Claude adapter capacity exceeded")]
    Overload,
    /// Transport failed; mutation outcome can be unknown.
    #[error("Claude transport failed")]
    Transport,
}
/// Control completion. Error envelopes are retained exactly, without success inference.
#[derive(Clone)]
pub enum Outcome {
    /// Native control response, including explicit provider errors.
    Response(Value),
    /// User/approval frame flushed. This does not establish provider acceptance.
    Written,
    /// Session failed. A dispatched operation may have reached the provider.
    Failed {
        /// Sticky terminal cause.
        failure: Failure,
        /// Emission was dispatched; delivery may be partial or complete. Never resend automatically.
        may_have_been_written: bool,
    },
}
/// Independently readable operation completion. Dropping it does not cancel input.
pub struct Ticket(Arc<Completion<Outcome>>);
impl Ticket {
    /// Current terminal outcome, independent of the event receiver.
    pub fn outcome(&self) -> Option<Arc<Outcome>> {
        self.0.get()
    }
    /// Waits to the host's absolute deadline; a wait timeout does not cancel input.
    pub fn wait_until(&self, deadline: Instant) -> Option<Arc<Outcome>> {
        self.0.wait_until(deadline)
    }

    /// The completion, for the session facade's async reply tickets.
    #[cfg(all(feature = "session", feature = "tokio"))]
    pub(crate) fn completion(&self) -> &Completion<Outcome> {
        &self.0
    }
}
/// Latest provider observations; absence never means idle or quiescent.
#[derive(Clone, Default)]
pub struct Snapshot {
    /// Sticky terminal failure, independent of event capacity.
    pub failure: Option<Failure>,
    /// Successful initialize control response observed.
    pub initialized: bool,
    /// Exact provider identity; never the local generation.
    pub session_id: Option<String>,
    /// Latest explicit session-state value. Unknown values remain unchanged strings.
    pub session_state: Option<String>,
    /// Number of tracked finite task IDs; excludes shell tasks. Not a quiescence proof.
    pub finite_tasks: usize,
    /// Latest result envelope, including usage and plural user-message UUIDs; committed before events.
    pub last_result: Option<Arc<Value>>,
    /// Native initialize response; no capability or CLI version inferred.
    pub initialize_response: Option<Arc<Value>>,
}
/// Raw native envelope and conservative versioned projection. Sensitive: no Debug.
pub struct Event {
    /// Exact decoded native object, including unknown fields and content blocks.
    pub native: Option<Value>,
    /// Provider evidence only; no synthetic turn ID.
    pub portable: EventV1,
    /// Present only for supported can_use_tool reverse requests.
    pub approval: Option<Approval>,
}
/// Single-consumer event stream; overflow fails the generation without blocking routing.
pub struct Events(Arc<Queue<Event>>);
impl Events {
    /// Waits to an absolute deadline. None means timeout or closed/drained stream.
    pub fn recv_until(&self, deadline: Instant) -> Option<Event> {
        self.0.recv_until(deadline)
    }

    /// Refuses further publication, so the next event fails the session with
    /// [`Failure::Overload`], as a dropped Codex receiver does. Queued events stay readable.
    /// For the session facade's dropped receiver.
    #[cfg(feature = "session")]
    pub(crate) fn close(&self) {
        self.0.close();
    }

    /// The queue, for the session facade's async receive.
    #[cfg(all(feature = "session", feature = "tokio"))]
    pub(crate) fn queue(&self) -> &Queue<Event> {
        &self.0
    }
}
/// The results around one user message, by transport sequence, as the dispatcher routes
/// them: both are recorded before the result's event is published.
///
/// [`last`](Self::last) is the last `result` that can't be the message's answer: the last
/// one read before the message's admission, and every one that the transport's reader had
/// read when its writer took the message, whenever the dispatcher comes to route it.
/// Claude can't have read a message of which no byte was written. A later result can
/// still answer something else, such as a background task: only the messages that it
/// names tell (`result_matches_message`), and not every result names any. A lower bound: a
/// result that Claude had sent but the reader hadn't read yet when the writer took the
/// message, such as one that the pipe still held, isn't told apart.
///
/// [`answer`](Self::answer), for a message sent with `ClaudeSession::send_after_results`,
/// is the first later result that can end its turn: one that names the message's UUID, or
/// no message at all. It is recorded under the lock that admits frames, so
/// `ClaudeSession::interrupt_turn` never admits an interrupt after it.
#[derive(Default)]
pub(crate) struct MessageResults {
    // Zero is "none" in both, so a sequence is kept as its successor.
    last: AtomicU64,
    answer: AtomicU64,
    // The UUID that an answer names, for a message whose answer is recorded.
    uuid: Option<String>,
}
impl MessageResults {
    fn note(&self, seq: u64) {
        self.last.store(seq.saturating_add(1), Ordering::Release);
    }
    /// That result's transport sequence, if there was one.
    pub(crate) fn last(&self) -> Option<u64> {
        self.last.load(Ordering::Acquire).checked_sub(1)
    }
    /// The transport sequence of the result that ends the message's turn, once the
    /// dispatcher has routed it. Always `None` for a message sent without
    /// `ClaudeSession::send_after_results`.
    pub(crate) fn answer(&self) -> Option<u64> {
        self.answer.load(Ordering::Acquire).checked_sub(1)
    }
    /// Records the result at `seq` as the answer if it is the first
    /// one after [`last`](Self::last) that names this message or none. Under the state
    /// lock, after the result has been noted for every message that it can't answer.
    /// Whether the message has its answer now.
    fn answered_by(&self, seq: u64, result: &Value) -> bool {
        let Some(uuid) = &self.uuid else {
            return true;
        };
        if self.answer().is_some() {
            return true;
        }
        let later = self.last().is_none_or(|last| seq > last);
        let answers = later && result_matches_message(result, uuid);
        if answers {
            self.answer.store(seq.saturating_add(1), Ordering::Release);
        }
        answers
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Initialize,
    Control,
    Write,
}
struct Pending {
    id: String,
    action: Action,
    line: Option<String>,
    receipt: Option<RpcWriteReceipt>,
    deadline: Instant,
    ticket: Arc<Completion<Outcome>>,
    committed: Option<Outcome>,
    control: bool,
    bytes: usize,
    approval_id: Option<String>,
    dispatched: bool,
    // Only a user message has one.
    results_before: Option<Arc<MessageResults>>,
}
struct Permission {
    bytes: usize,
    nonce: u64,
    deadline: Instant,
}
#[derive(Default)]
struct State {
    snapshot: Snapshot,
    next: u64,
    initializing: bool,
    draining: bool,
    // Deadline of the only message accepted before the resumed ID is checked, until the ID
    // matches. Set where that message is queued, under the same lock.
    unchecked_until: Option<Instant>,
    // Transport sequence of the last `result` read. A message admitted after it can't be
    // what that result answers, even while the result's event is still unread: where each
    // message's `MessageResults::last` starts.
    last_result_seq: Option<u64>,
    // How many of the transport's lines have been routed: the sequence of the next one.
    lines_routed: u64,
    // The messages whose answer is still to be recorded, while anything holds them: the
    // session facade's current turn's, and each one's own registration until it's pruned.
    awaiting_answer: Vec<Weak<MessageResults>>,
    pending: VecDeque<Pending>,
    approvals: HashMap<String, Permission>,
    tasks: HashMap<String, ()>,
}
struct Shared {
    generation: SessionId,
    limits: Limits,
    expected_resume: Option<String>,
    resume_check: ResumeCheck,
    native_events: NativeEvents,
    state: Mutex<State>,
    events: Arc<Queue<Event>>,
    // `Failure::Transport` can't say why. Set just before the dispatcher stops with it, if
    // the transport said why, so it's final once that failure is. Read by model lookups
    // and the session facade, whose reply tickets keep it without the rest of the session.
    #[cfg_attr(
        not(any(feature = "probe-models", feature = "session")),
        allow(dead_code)
    )]
    transport_error: Arc<OnceLock<RpcTransportError>>,
    // Set once the child has been torn down. Read by model lookups only.
    #[cfg_attr(not(feature = "probe-models"), allow(dead_code))]
    dispatcher_finished: AtomicBool,
}
impl Shared {
    /// Whether this is a resumed session whose expected ID hasn't arrived yet.
    fn awaits_resume_id(&self, state: &State) -> bool {
        self.expected_resume
            .as_ref()
            .is_some_and(|id| state.snapshot.session_id.as_ref() != Some(id))
    }
    fn stop(&self, failure: Failure) {
        let completions = {
            let mut state = lock(&self.state);
            let failure = *state.snapshot.failure.get_or_insert(failure);
            // An in-flight result no longer records which messages it could answer.
            state.awaiting_answer.clear();
            state.approvals.clear();
            // Every ticket stays registered until it is settled below. A second caller,
            // such as a host's close that races the dispatcher's own failure, then
            // settles them too, instead of returning before the first has finished.
            let settle = |p: &mut Pending| {
                let status = p.receipt.as_ref().map(RpcWriteReceipt::status);
                let outcome = p.committed.get_or_insert_with(|| match status {
                    Some(RpcWriteStatus::Finished(RpcWriteOutcome::Written))
                        if p.action == Action::Write =>
                    {
                        Outcome::Written
                    }
                    _ => Outcome::Failed {
                        failure,
                        may_have_been_written: p.dispatched
                            && !matches!(
                                status,
                                Some(RpcWriteStatus::Finished(RpcWriteOutcome::NotWritten(_)))
                            ),
                    },
                });
                (Arc::clone(&p.ticket), outcome.clone())
            };
            state.pending.iter_mut().map(settle).collect::<Vec<_>>()
        };
        // Never under the lock: settling a ticket wakes its waiters.
        for (ticket, outcome) in completions {
            ticket.finish(outcome);
        }
        // The failure refuses every admission, so all that was registered is settled now.
        let pending = std::mem::take(&mut lock(&self.state).pending);
        drop(pending);
        self.events.close();
    }
    fn enqueue(
        &self,
        action: Action,
        payload: Value,
        deadline: Instant,
        control: bool,
    ) -> crate::Result<Ticket> {
        self.admit(action, payload, deadline, control, Bind::None)
            .map(|(ticket, _)| ticket)
    }
    /// Admits a frame. Also returns its [`MessageResults`], whose `last` starts at the
    /// last `result` read before this admission, taken under the same lock, and which
    /// `bind` can watch for the message's answer.
    fn admit(
        &self,
        action: Action,
        payload: Value,
        deadline: Instant,
        control: bool,
        bind: Bind<'_>,
    ) -> crate::Result<(Ticket, Arc<MessageResults>)> {
        if deadline <= Instant::now() {
            return Err(Error::InvalidInput("expired Claude deadline".into()));
        }
        let mut state = lock(&self.state);
        if state.snapshot.failure.is_some() || state.draining {
            return Err(Error::Closed);
        }
        let unchecked = action != Action::Initialize && self.awaits_resume_id(&state);
        if action == Action::Initialize {
            if state.snapshot.initialized || state.initializing {
                return Err(Error::InvalidInput(
                    "Claude already initialized or initializing".into(),
                ));
            }
        } else {
            let first_message = self.resume_check == ResumeCheck::AfterFirstInput
                && action == Action::Write
                && state.unchecked_until.is_none();
            if !state.snapshot.initialized || (unchecked && !first_message) {
                return Err(Error::InvalidInput(
                    "Claude initialization/resume identity not established".into(),
                ));
            }
        }
        // The dispatcher records a turn's end under this lock, before its event is
        // published: an interrupt admitted after it would stop whichever turn Claude runs
        // when it reads it, such as a background task's.
        if let Bind::Turn(message) = bind {
            if message.answer().is_some() {
                return Err(Error::InvalidInput("Claude turn already ended".into()));
            }
        }
        prune(&mut state);
        let count = state
            .pending
            .iter()
            .filter(|p| p.control == control)
            .count();
        if count
            >= if control {
                self.limits.control_pending
            } else {
                self.limits.pending
            }
        {
            return Err(Error::QueueFull);
        }
        let id = format!("agent-link-{}-{}", self.generation, state.next);
        let value = if action == Action::Write {
            payload
        } else {
            json!({"type":"control_request","request_id":id,"request":payload})
        };
        let line = encode(&value, self.limits.frame_bytes)?;
        if line.len() >= self.limits.frame_bytes {
            return Err(Error::InvalidInput("Claude frame exceeds limit".into()));
        }
        let bytes = line.len().saturating_add(id.len());
        if bytes
            > (if control {
                self.limits
                    .control_bytes
                    .saturating_sub(self.limits.frame_bytes)
            } else {
                self.limits.pending_bytes
            })
            .saturating_sub(
                state
                    .pending
                    .iter()
                    .filter(|p| p.control == control)
                    .map(|p| p.bytes)
                    .sum(),
            )
        {
            return Err(Error::QueueFull);
        }
        state.next = state.next.checked_add(1).ok_or(Error::Closed)?;
        if action == Action::Initialize {
            state.initializing = true;
        }
        if unchecked {
            state.unchecked_until = Some(deadline);
        }
        let ticket = Completion::new();
        let results_before = Arc::new(MessageResults {
            uuid: match bind {
                Bind::Watch(uuid) => Some(uuid.to_owned()),
                _ => None,
            },
            ..MessageResults::default()
        });
        if let Some(seq) = state.last_result_seq {
            results_before.note(seq);
        }
        if results_before.uuid.is_some() {
            // Nothing else holds a released one: the registry is as long as what does.
            state
                .awaiting_answer
                .retain(|message| message.strong_count() > 0);
            state.awaiting_answer.push(Arc::downgrade(&results_before));
        }
        state.pending.push_back(Pending {
            id,
            action,
            line: Some(line),
            receipt: None,
            deadline,
            ticket: Arc::clone(&ticket),
            committed: None,
            control,
            bytes,
            approval_id: None,
            dispatched: false,
            results_before: (action == Action::Write).then(|| Arc::clone(&results_before)),
        });
        Ok((Ticket(ticket), results_before))
    }
}
/// What an admission binds to a user message's turn, under the lock that the dispatcher
/// records the turn's end under.
#[derive(Clone, Copy)]
#[cfg_attr(not(any(test, feature = "session")), allow(dead_code))]
enum Bind<'a> {
    None,
    /// A user message with this UUID, whose answer the dispatcher records.
    Watch(&'a str),
    /// An interrupt for this message's turn: refused once its answer is recorded.
    Turn(&'a MessageResults),
}
/// Owned persistent connection. Drop settles tickets immediately; dispatcher then
/// kills/reaps the isolated process tree. No callback executor or async runtime.
pub struct ClaudeSession {
    shared: Arc<Shared>,
}
impl ClaudeSession {
    /// Spawn explicit owned stdio from an [`RpcSpawnSpec`](crate::rpc::RpcSpawnSpec), or
    /// an [`RpcSpawn`] with a final environment step. For resume, supply an exact nonempty provider ID;
    /// appends `--resume=ID` and rejects conflicting resume/continue/session flags, and any
    /// `--` in the launch's arguments, before starting anything. Its ID
    /// is checked with [`ResumeCheck::BeforeInput`]; [`Self::spawn_resumed`] has a choice.
    /// Forces strict UTF-8 and bounded frame/write limits. Does not initialize yet.
    /// The supplied launch controls permissions; built-in profiles default unattended.
    pub fn spawn(
        spawn: impl Into<RpcSpawn>,
        limits: Limits,
        resume: Option<String>,
    ) -> crate::Result<(Self, Events)> {
        Self::spawn_with_options(
            spawn,
            Options {
                limits,
                ..Options::default()
            },
            resume,
        )
    }
    /// Spawn with explicit event retention. Omission never erases snapshots, ticket
    /// outcomes or the immutable native details attached to an approval capability.
    pub fn spawn_with_options(
        spawn: impl Into<RpcSpawn>,
        options: Options,
        resume: Option<String>,
    ) -> crate::Result<(Self, Events)> {
        Self::start(spawn.into(), options, resume, ResumeCheck::default())
    }
    /// [`Self::spawn_with_options`] for the session `resume`, with a choice of when its ID
    /// is checked. [`ResumeCheck::BeforeInput`] gives the same session as that function.
    pub fn spawn_resumed(
        spawn: impl Into<RpcSpawn>,
        options: Options,
        resume: String,
        check: ResumeCheck,
    ) -> crate::Result<(Self, Events)> {
        Self::start(spawn.into(), options, Some(resume), check)
    }
    fn start(
        mut spawn: RpcSpawn,
        options: Options,
        resume: Option<String>,
        resume_check: ResumeCheck,
    ) -> crate::Result<(Self, Events)> {
        let spec = &mut spawn.spec;
        let limits = options.limits;
        #[cfg(feature = "tools")]
        if let Some(tools) = &spec.launch.tools {
            tools.require_backend(crate::tools::McpBackend::Claude)?;
        }
        if !limits_fit(limits, isize::MAX as usize) {
            return Err(Error::InvalidInput("invalid Claude limits".into()));
        }
        if spec.launch.args.iter().any(|a| {
            [
                "--resume",
                "--continue",
                "--session-id",
                "--fork-session",
                "--resume-session-at",
                "-r",
                "-c",
            ]
            .iter()
            .any(|flag| a == flag || a.starts_with(&format!("{flag}=")))
        }) {
            return Err(Error::InvalidInput(
                "Claude identity flags must use explicit adapter resume".into(),
            ));
        }
        if let Some(id) = &resume {
            if id.is_empty() || id.len() >= limits.frame_bytes {
                return Err(Error::InvalidInput("invalid Claude resume ID".into()));
            }
            // A caller-built launch skips `launch_with_options`. After `--`, Claude would
            // read the resume argument as a prompt and start another session.
            if has_end_of_options(&spec.launch.args) {
                return Err(Error::InvalidInput(
                    "Claude launch arguments cannot contain -- with a resume ID: it would hide the resume ID"
                        .into(),
                ));
            }
            spec.launch.args.push(format!("--resume={id}"));
        }
        spec.stdout_utf8 = RpcUtf8Mode::Strict;
        spec.limits.max_stdout_line_bytes = limits.frame_bytes;
        spec.limits.max_stdin_line_bytes = limits.frame_bytes;
        spec.limits.max_pending_stdin_lines = 2;
        spec.limits.max_pending_stdin_bytes = limits.frame_bytes * 2;
        let (child, incoming) = RpcChild::spawn(spawn)?;
        let shared = Arc::new(Shared {
            generation: child.id(),
            limits,
            expected_resume: resume,
            resume_check,
            native_events: options.native_events,
            state: Mutex::new(State::default()),
            events: Queue::new(limits.events, limits.event_bytes),
            transport_error: Arc::default(),
            dispatcher_finished: AtomicBool::new(false),
        });
        let worker = Arc::clone(&shared);
        std::thread::Builder::new()
            .name(format!("agent-link-claude-{}", child.id()))
            .spawn(move || run(worker, child, incoming))
            .map_err(|e| Error::Spawn(format!("Claude dispatcher: {e}")))?;
        Ok((
            Self {
                shared: Arc::clone(&shared),
            },
            Events(Arc::clone(&shared.events)),
        ))
    }
    /// Exact local transport generation; not a provider resume token.
    pub fn generation(&self) -> SessionId {
        self.shared.generation
    }
    /// Latest bounded state, committed before corresponding event publication.
    pub fn snapshot(&self) -> Snapshot {
        lock(&self.shared.state).snapshot.clone()
    }
    /// Sticky terminal reason independent of event queue capacity.
    pub fn failure(&self) -> Option<Failure> {
        self.snapshot().failure
    }
    /// Whether the dispatcher has torn down its child after the session ended. It's bounded
    /// as in [`RpcChild`].
    #[cfg(feature = "probe-models")]
    pub(crate) fn has_finished(&self) -> bool {
        self.shared.dispatcher_finished.load(Ordering::Acquire)
    }
    /// Why the transport failed, if it did.
    #[cfg(any(feature = "probe-models", feature = "session"))]
    pub(crate) fn transport_error(&self) -> Option<RpcTransportError> {
        self.shared.transport_error.get().cloned()
    }
    /// Initialize the pinned minimal control subset (no hooks or SDK MCP bridge).
    /// External MCP servers may be registered through launch configuration, including
    /// the optional tools facade; the CLI owns those connections.
    pub fn initialize(&self, deadline: Instant) -> crate::Result<Ticket> {
        self.shared.enqueue(
            Action::Initialize,
            json!({"subtype":"initialize","hooks":null}),
            deadline,
            true,
        )
    }
    /// Send a user message after initialization. Optional UUID is caller supplied,
    /// preserved exactly, and is never treated as a generated turn identity.
    /// Written means flushed only; results may attribute multiple user messages.
    /// After a resume, [`ResumeCheck`] decides what is accepted before Claude reports its
    /// ID, and whether the first message's deadline also covers that ID.
    pub fn send(&self, text: &str, uuid: Option<&str>, deadline: Instant) -> crate::Result<Ticket> {
        let message = self.user_message(text, uuid)?;
        self.shared
            .admit(Action::Write, message, deadline, false, Bind::None)
            .map(|(ticket, _)| ticket)
    }
    fn user_message(&self, text: &str, uuid: Option<&str>) -> crate::Result<Value> {
        if text.len().saturating_add(uuid.map_or(0, str::len)) >= self.shared.limits.frame_bytes {
            return Err(Error::InvalidInput("Claude message exceeds limit".into()));
        }
        let mut message = json!({"type":"user","message":{"role":"user","content":text},"parent_tool_use_id":null,"session_id":""});
        if let Some(uuid) = uuid {
            message["uuid"] = json!(uuid);
        }
        Ok(message)
    }
    /// [`send`](Self::send) with `uuid`, and the message's [`MessageResults`].
    ///
    /// Its `last` is the last `result` that isn't this message's, because the adapter
    /// read it before the admission (under the same lock), or the transport's reader had
    /// read it when its writer took the message. The transport records that count with
    /// the writer's claim, so it also covers a result that reached the receiver while the
    /// dispatcher was busy and is routed only after the write.
    ///
    /// Its `answer` is the first later result that names `uuid` or no message at all
    /// (`user_message_uuids` and `user_message_uuid`): the end of the message's turn,
    /// which the session facade takes from it. The dispatcher records it as it routes
    /// that result, before the result's event is published, so it's known while the event
    /// is still unread.
    #[cfg(feature = "session")]
    pub(crate) fn send_after_results(
        &self,
        text: &str,
        uuid: &str,
        deadline: Instant,
    ) -> crate::Result<(Ticket, Arc<MessageResults>)> {
        let message = self.user_message(text, Some(uuid))?;
        self.shared
            .admit(Action::Write, message, deadline, false, Bind::Watch(uuid))
    }
    /// Reserved control admission. A successful response is not turn completion.
    /// After a resume, it's refused until Claude reports the expected ID.
    ///
    /// Claude's interrupt names no turn, so any message sent after this call enters the
    /// transport after the interrupt, even while another control frame is being written.
    pub fn interrupt(&self, deadline: Instant) -> crate::Result<Ticket> {
        self.shared.enqueue(
            Action::Control,
            json!({"subtype":"interrupt"}),
            deadline,
            true,
        )
    }
    /// [`interrupt`](Self::interrupt) for the turn of a message sent with
    /// [`send_after_results`](Self::send_after_results): refused with
    /// [`Error::InvalidInput`] once the dispatcher has routed that turn's
    /// [`answer`](MessageResults::answer), whether or not its event has been read. The
    /// check and the admission share the lock that the answer is recorded under.
    ///
    /// Claude's interrupt still names no turn, and one that is admitted before the answer
    /// is routed is written: Claude stops whichever turn is active when it reads it. If
    /// the message's turn has ended and another started by then, such as a background
    /// task's, which the adapter can't see until Claude's records arrive, the other one is
    /// stopped.
    #[cfg(feature = "session")]
    pub(crate) fn interrupt_turn(
        &self,
        message: &MessageResults,
        deadline: Instant,
    ) -> crate::Result<Ticket> {
        let interrupt = json!({"subtype":"interrupt"});
        self.shared
            .admit(
                Action::Control,
                interrupt,
                deadline,
                true,
                Bind::Turn(message),
            )
            .map(|(ticket, _)| ticket)
    }
    /// Settle all tickets and asynchronously tear down the owned process tree.
    pub fn close(&self) {
        self.shared.stop(Failure::Closed);
    }
}
impl Drop for ClaudeSession {
    fn drop(&mut self) {
        self.close();
    }
}
/// Generation-bound single-use capability. Cancellation, timeout and close revoke it.
/// No host code executes in the dispatcher. Dropping the token does not authorize.
#[derive(Clone)]
pub struct Approval {
    shared: Weak<Shared>,
    id: String,
    nonce: u64,
    deadline: Instant,
    request: Arc<Value>,
    seq: u64,
    generation: SessionId,
}
impl Approval {
    /// Full native request, including tool input and extension fields.
    pub fn request(&self) -> &Value {
        &self.request
    }
    /// Local generation and transport sequence that originated this capability.
    pub fn origin(&self) -> (SessionId, u64) {
        (self.generation, self.seq)
    }
    /// Opaque native control request ID, preserved exactly.
    pub fn request_id(&self) -> &str {
        &self.id
    }
    /// Absolute local capability deadline.
    pub fn deadline(&self) -> Instant {
        self.deadline
    }
    /// Where the session keeps why its transport failed, for the session facade's reply
    /// tickets: final once a ticket has settled with [`Failure::Transport`]. `None` once
    /// the session is gone, when [`Self::respond`] fails too.
    #[cfg(feature = "session")]
    pub(crate) fn transport_error(&self) -> Option<Arc<OnceLock<RpcTransportError>>> {
        Some(Arc::clone(&self.shared.upgrade()?.transport_error))
    }
    /// Allow with provider-native updated input, or deny with a message. Responses
    /// use reserved control admission; a queue rejection leaves the token usable.
    /// `updated_input` is serialized and bounded before locking. No permissions added.
    pub fn respond(
        &self,
        updated_input: Option<&Value>,
        denial: Option<&str>,
    ) -> crate::Result<Ticket> {
        let shared = self.shared.upgrade().ok_or(Error::Closed)?;
        if updated_input.is_some() && denial.is_some()
            || updated_input.is_some_and(|v| !v.is_object())
        {
            return Err(Error::InvalidInput(
                "approval requires either object input or denial".into(),
            ));
        }
        if let Some(input) = updated_input {
            validate_json(input, shared.limits.frame_bytes)?;
        }
        if denial.is_some_and(|text| text.len() >= shared.limits.frame_bytes) {
            return Err(Error::InvalidInput("Claude denial exceeds limit".into()));
        }
        let response = if let Some(input) = updated_input {
            json!({"behavior":"allow","updatedInput":input})
        } else {
            json!({"behavior":"deny","message":denial.unwrap_or("Denied by host")})
        };
        let value = json!({"type":"control_response","response":{"subtype":"success","request_id":self.id,"response":response}});
        let line = encode(&value, shared.limits.frame_bytes)?;
        if line.len() >= shared.limits.frame_bytes {
            return Err(Error::InvalidInput("Claude approval exceeds limit".into()));
        }
        let mut state = lock(&shared.state);
        if state.snapshot.failure.is_some()
            || state.draining
            || !state
                .approvals
                .get(&self.id)
                .is_some_and(|p| p.nonce == self.nonce && p.deadline > Instant::now())
        {
            return Err(Error::Closed);
        }
        prune(&mut state);
        let bytes = line.len().saturating_add(64);
        if state.pending.iter().filter(|p| p.control).count() > shared.limits.control_pending
            || bytes
                > shared.limits.control_bytes.saturating_sub(
                    state
                        .pending
                        .iter()
                        .filter(|p| p.control)
                        .map(|p| p.bytes)
                        .sum(),
                )
        {
            return Err(Error::QueueFull);
        }
        state.approvals.remove(&self.id);
        let local_id = format!("agent-link-reply-{}-{}", shared.generation, state.next);
        state.next = state.next.checked_add(1).ok_or(Error::Closed)?;
        let ticket = Completion::new();
        state.pending.push_back(Pending {
            id: local_id,
            action: Action::Write,
            line: Some(line),
            receipt: None,
            deadline: self.deadline,
            ticket: Arc::clone(&ticket),
            committed: None,
            control: true,
            bytes,
            approval_id: Some(self.id.clone()),
            dispatched: false,
            results_before: None,
        });
        Ok(Ticket(ticket))
    }
}

/// Releases settled registrations. A written message stays, and stays charged, while a
/// line that the reader had read before the writer took it is still to be routed: a
/// `result` among those lines must still find the message's [`MessageResults`]. That is at
/// most what the transport's receiver held then, which the dispatcher routes at once.
fn prune(state: &mut State) {
    let routed = state.lines_routed;
    state.pending.retain(|p| {
        p.ticket.get().is_none()
            || !p
                .receipt
                .as_ref()
                .is_some_and(|r| matches!(r.status(), RpcWriteStatus::Finished(_)))
            || p.results_before.is_some() && read_before_claim(p).is_some_and(|read| read > routed)
    });
}

/// An interrupt that the dispatcher hasn't handed to the transport. The interrupt is the
/// only control request besides `initialize`; approval replies are writes.
fn is_unsent_interrupt(p: &Pending) -> bool {
    p.action == Action::Control && p.line.is_some()
}

/// How many lines the transport's reader had read when its writer took this frame.
fn read_before_claim(p: &Pending) -> Option<u64> {
    p.receipt
        .as_ref()
        .and_then(RpcWriteReceipt::lines_read_before_claim)
}

fn run(shared: Arc<Shared>, child: RpcChild, incoming: crossbeam_channel::Receiver<RpcEvent>) {
    run_loop(Arc::clone(&shared), incoming, |line, deadline| {
        child.send_line_tracked(line, deadline)
    });
    drop(child);
    shared.dispatcher_finished.store(true, Ordering::Release);
}
fn run_loop(
    shared: Arc<Shared>,
    incoming: crossbeam_channel::Receiver<RpcEvent>,
    mut send: impl FnMut(&str, Instant) -> crate::Result<RpcWriteReceipt>,
) {
    let mut draining = false;
    // The user message that is next to write, by ID, and how many of the lines that the
    // receiver already held when it became so are still to be routed. They go first, so
    // that what Claude had already said, such as another session's ID, is acted on before
    // the message is written. Bounded by the receiver's length then, so later output
    // never holds a message back; control frames never wait. It isn't what keeps an
    // earlier `result` from ending the message's turn: the reader can add lines while
    // these are routed, so that is the transport's count at the writer's claim
    // (`MessageResults::last`).
    let mut backlog: Option<(String, usize)> = None;
    loop {
        let (dispatch, complete, failure) = {
            let mut state = lock(&shared.state);
            // Under the lock that `stop` classifies the frames under: one that it has
            // settled as unwritten must never be written afterwards.
            if state.snapshot.failure.is_some() {
                break;
            }
            let now = Instant::now();
            let mut failure = state
                .approvals
                .values()
                .map(|p| p.deadline)
                .chain(state.unchecked_until)
                .any(|deadline| deadline <= now)
                .then_some(Failure::Deadline);
            let mut complete = Vec::new();
            for p in &mut state.pending {
                // The receipt first, read once: `Written` says that the transport's writer
                // flushed the line before its deadline, which can be just before it while
                // this pass comes just after it. A write that needs only that is on time.
                let status = p.receipt.as_ref().map(RpcWriteReceipt::status);
                let written = status == Some(RpcWriteStatus::Finished(RpcWriteOutcome::Written));
                match status {
                    Some(RpcWriteStatus::Finished(RpcWriteOutcome::Written))
                        if p.action == Action::Write =>
                    {
                        p.committed = Some(Outcome::Written);
                    }
                    Some(RpcWriteStatus::Finished(RpcWriteOutcome::Written)) => {}
                    Some(RpcWriteStatus::Finished(_)) => {
                        draining = true;
                    }
                    _ => {}
                }
                if p.deadline <= now && (p.committed.is_none() || !written) {
                    failure = Some(Failure::Deadline);
                }
                if let Some(outcome) = p.committed.clone() {
                    complete.push((Arc::clone(&p.ticket), outcome));
                }
            }
            if draining {
                state.draining = true;
            }
            // Registration remains charged until publication on the next pass.
            prune(&mut state);
            let ordinary_active = state.pending.iter().any(|p| {
                !p.control
                    && p.line.is_none()
                    && !p.receipt.as_ref().is_some_and(|r| {
                        matches!(
                            r.status(),
                            RpcWriteStatus::Finished(RpcWriteOutcome::Written)
                        )
                    })
            });
            let control_active = state.pending.iter().any(|p| {
                p.control
                    && p.line.is_none()
                    && !p.receipt.as_ref().is_some_and(|r| {
                        matches!(
                            r.status(),
                            RpcWriteStatus::Finished(RpcWriteOutcome::Written)
                        )
                    })
            });
            // An interrupt names no turn. A message admitted after one may enter the
            // transport's FIFO only after it, even while the control lane is busy with
            // another frame: written after the message, the interrupt would stop the
            // message's turn instead of the one that it was admitted for.
            let interrupt = state.pending.iter().position(is_unsent_interrupt);
            let dispatch = state
                .pending
                .iter_mut()
                .enumerate()
                .filter(|(index, p)| {
                    failure.is_none()
                        && !draining
                        && p.line.is_some()
                        && if p.control {
                            !control_active
                        } else {
                            !ordinary_active && interrupt.is_none_or(|at| *index < at)
                        }
                })
                .map(|(_, p)| p)
                .min_by_key(|p| !p.control)
                .and_then(|p| {
                    if !p.control {
                        if !matches!(&backlog, Some((id, _)) if *id == p.id) {
                            backlog = Some((p.id.clone(), incoming.len()));
                        }
                        if matches!(&backlog, Some((_, left)) if *left > 0) {
                            return None;
                        }
                        backlog = None;
                    }
                    p.line.take().map(|line| {
                        p.dispatched = true;
                        (p.id.clone(), line, p.deadline)
                    })
                });
            (dispatch, complete, failure)
        };
        for (ticket, outcome) in complete {
            ticket.finish(outcome);
        }
        if let Some(failure) = failure {
            shared.stop(failure);
            break;
        }
        if let Some((id, line, deadline)) = dispatch.filter(|_| !draining) {
            match send(&line, deadline) {
                Ok(receipt) => {
                    if let Some(p) = lock(&shared.state)
                        .pending
                        .iter_mut()
                        .find(|p| p.id == id && p.receipt.is_none())
                    {
                        p.receipt = Some(receipt);
                    }
                }
                Err(Error::Closed) => {
                    let mut state = lock(&shared.state);
                    state.draining = true;
                    if let Some(p) = state.pending.iter_mut().find(|p| p.id == id) {
                        p.dispatched = false;
                    }
                    draining = true;
                }
                Err(_) => {
                    // A refused admission wrote nothing.
                    let mut state = lock(&shared.state);
                    if let Some(p) = state.pending.iter_mut().find(|p| p.id == id) {
                        p.dispatched = false;
                    }
                    drop(state);
                    // The transport refuses a line whose deadline passed after this
                    // pass's check: the same failure as when that check sees it.
                    shared.stop(if deadline <= Instant::now() {
                        Failure::Deadline
                    } else {
                        Failure::Transport
                    });
                    break;
                }
            }
        }
        let received = incoming.recv_timeout(Duration::from_millis(5));
        if let (Ok(_), Some((_, left))) = (&received, &mut backlog) {
            *left = left.saturating_sub(1);
        }
        match received {
            Ok(RpcEvent::Line { seq, line, .. }) => {
                if let Err(failure) = route(&shared, seq, &line) {
                    shared.stop(failure);
                }
            }
            Ok(RpcEvent::StdinError { .. }) => {
                draining = true;
                lock(&shared.state).draining = true;
            }
            Ok(RpcEvent::Exit { .. }) => shared.stop(Failure::Eof),
            Ok(RpcEvent::Error { error, .. }) => {
                // Before the failure, which settles the tickets: whoever reads one of them
                // reads this too.
                let _ = shared.transport_error.set(error);
                shared.stop(Failure::Transport);
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => shared.stop(Failure::Eof),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
        }
    }
}
/// Routes one line, then counts it as routed, whatever came of it.
fn route(shared: &Arc<Shared>, seq: u64, line: &str) -> Result<(), Failure> {
    let routed = route_line(shared, seq, line);
    lock(&shared.state).lines_routed = seq.saturating_add(1);
    routed
}
fn route_line(shared: &Arc<Shared>, seq: u64, line: &str) -> Result<(), Failure> {
    let native: Value = serde_json::from_str(line).map_err(|_| Failure::Protocol)?;
    let kind = native
        .get("type")
        .and_then(Value::as_str)
        .ok_or(Failure::Protocol)?;
    let response_id = if kind == "control_response" {
        Some(
            native
                .pointer("/response/request_id")
                .and_then(Value::as_str)
                .ok_or(Failure::Protocol)?,
        )
    } else {
        None
    };
    if kind == "control_response"
        && lock(&shared.state)
            .pending
            .iter()
            .any(|p| Some(p.id.as_str()) == response_id && p.action != Action::Write)
    {
        let response = native.get("response").ok_or(Failure::Protocol)?;
        let id = response
            .get("request_id")
            .and_then(Value::as_str)
            .ok_or(Failure::Protocol)?;
        let completion = {
            let mut state = lock(&shared.state);
            // An ended session's tickets are being settled with what was known at its end.
            if state.snapshot.failure.is_some() {
                return Ok(());
            }
            let Some(p) = state
                .pending
                .iter_mut()
                .find(|p| p.id == id && p.action != Action::Write)
            else {
                return Ok(());
            };
            if p.line.is_some() || p.committed.is_some() {
                return Err(Failure::Protocol);
            }
            if p.deadline <= Instant::now() {
                return Err(Failure::Deadline);
            }
            let outcome = Outcome::Response(native.clone());
            p.committed = Some(outcome.clone());
            let initialize = p.action == Action::Initialize;
            let ticket = Arc::clone(&p.ticket);
            if initialize {
                state.snapshot.initialize_response = Some(Arc::new(native.clone()));
                state.initializing = false;
                if response.get("subtype").and_then(Value::as_str) == Some("success") {
                    state.snapshot.initialized = true;
                }
            }
            (ticket, outcome)
        };
        completion.0.finish(completion.1);
        return Ok(());
    }
    let mut cancelled = Vec::new();
    let mut approval = None;
    let mut projection = EventKind::Other;
    let session_id = native
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let request_id = native
        .get("request_id")
        .or_else(|| native.pointer("/response/request_id"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    {
        let mut state = lock(&shared.state);
        // As above: nothing is recorded for the frames that a close still holds.
        if state.snapshot.failure.is_some() {
            return Ok(());
        }
        if let Some(id) = &session_id {
            if id.is_empty()
                || shared
                    .expected_resume
                    .as_ref()
                    .is_some_and(|expected| expected != id)
                || state
                    .snapshot
                    .session_id
                    .as_ref()
                    .is_some_and(|observed| observed != id)
            {
                return Err(Failure::Protocol);
            }
            if state
                .unchecked_until
                .take()
                .is_some_and(|deadline| deadline <= Instant::now())
            {
                return Err(Failure::Deadline);
            }
            state.snapshot.session_id = Some(id.clone());
        }
        // Before anything is recorded, so that this never looks like a completed turn.
        if kind == "result"
            && shared.resume_check == ResumeCheck::AfterFirstInput
            && shared.awaits_resume_id(&state)
        {
            return Err(Failure::Protocol);
        }
        match kind {
            "result" => {
                state.snapshot.last_result = Some(Arc::new(native.clone()));
                state.last_result_seq = Some(seq);
                // No byte of a message that the transport's writer hasn't taken has
                // reached Claude, so this result can't answer it. Nor can a result that
                // the reader already had when the writer took the message, however long
                // it then waited in the receiver.
                for p in &state.pending {
                    let earlier = match &p.receipt {
                        None => !p.dispatched,
                        Some(receipt) => {
                            matches!(
                                receipt.status(),
                                RpcWriteStatus::Queued
                                    | RpcWriteStatus::Finished(RpcWriteOutcome::NotWritten(_))
                            ) || read_before_claim(p).is_some_and(|read| seq < read)
                        }
                    };
                    if let Some(before) = p.results_before.as_ref().filter(|_| earlier) {
                        before.note(seq);
                    }
                }
                // Then the turn that this result ends, if any, in the step that routes
                // it: an interrupt admitted after this would come after the turn's end.
                state.awaiting_answer.retain(|message| {
                    message
                        .upgrade()
                        .is_some_and(|message| !message.answered_by(seq, &native))
                });
                projection = EventKind::TurnCompleted {
                    status: match native.get("subtype").and_then(Value::as_str) {
                        Some("success")
                            if native.get("is_error").and_then(Value::as_bool) == Some(false) =>
                        {
                            CompletionStatus::Completed
                        }
                        Some(
                            "error_during_execution"
                            | "error_max_turns"
                            | "error_max_budget_usd"
                            | "error_max_structured_output_retries",
                        ) => CompletionStatus::Failed,
                        _ => CompletionStatus::Unknown,
                    },
                }
            }
            "assistant" => {
                if let Some(content) = native.pointer("/message/content").and_then(Value::as_array)
                {
                    if !content.is_empty()
                        && content.iter().all(|block| {
                            block.get("type").and_then(Value::as_str) == Some("text")
                                && block.get("text").and_then(Value::as_str).is_some()
                        })
                    {
                        let text = content
                            .iter()
                            .filter_map(|block| block.get("text").and_then(Value::as_str))
                            .collect::<String>();
                        projection = EventKind::Text {
                            text,
                            update: crate::portable::TextUpdate::Replace,
                            phase: crate::portable::TextPhase::Unknown,
                        };
                    }
                }
            }
            "stream_event"
                if native.pointer("/event/type").and_then(Value::as_str)
                    == Some("content_block_delta")
                    && native.pointer("/event/delta/type").and_then(Value::as_str)
                        == Some("text_delta") =>
            {
                if let Some(text) = native.pointer("/event/delta/text").and_then(Value::as_str) {
                    projection = EventKind::Text {
                        text: text.to_owned(),
                        update: crate::portable::TextUpdate::Delta,
                        phase: crate::portable::TextPhase::Unknown,
                    };
                }
            }
            "system" => match native.get("subtype").and_then(Value::as_str) {
                // init also occurs for resumed conversations: it is binding evidence,
                // not proof that a provider session was newly created.
                Some("init") => {}
                Some("session_state_changed") => {
                    state.snapshot.session_state = native
                        .get("state")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                Some("task_started") => {
                    if matches!(
                        native.get("task_type").and_then(Value::as_str),
                        Some("local_agent" | "local_workflow")
                    ) {
                        if let Some(id) = native.get("task_id").and_then(Value::as_str) {
                            if !state.tasks.contains_key(id)
                                && (state.tasks.len() >= shared.limits.tasks
                                    || id.len()
                                        > shared.limits.task_bytes.saturating_sub(
                                            state.tasks.keys().map(String::len).sum(),
                                        ))
                            {
                                return Err(Failure::Overload);
                            }
                            state.tasks.insert(id.to_owned(), ());
                        }
                    }
                }
                Some("task_updated")
                    if matches!(
                        native.pointer("/patch/status").and_then(Value::as_str),
                        Some("completed" | "failed" | "stopped" | "killed")
                    ) =>
                {
                    if let Some(id) = native.get("task_id").and_then(Value::as_str) {
                        state.tasks.remove(id);
                    }
                }
                Some("task_notification") => {
                    if let Some(id) = native.get("task_id").and_then(Value::as_str) {
                        state.tasks.remove(id);
                    }
                }
                _ => {}
            },
            "control_cancel_request" => {
                let id = request_id.as_ref().ok_or(Failure::Protocol)?;
                state.approvals.remove(id);
                state.pending.retain(|p| {
                    if p.approval_id.as_ref() == Some(id) && p.line.is_some() {
                        cancelled.push(Arc::clone(&p.ticket));
                        false
                    } else {
                        true
                    }
                });
            }
            "control_request" => {
                let id = request_id.as_ref().ok_or(Failure::Protocol)?;
                if native.pointer("/request/subtype").and_then(Value::as_str)
                    != Some("can_use_tool")
                {
                    return Err(Failure::Protocol);
                }
                prune(&mut state);
                if state.approvals.contains_key(id)
                    || state
                        .pending
                        .iter()
                        .any(|p| p.approval_id.as_ref() == Some(id))
                {
                    return Err(Failure::Protocol);
                }
                let bytes = line.len().saturating_add(id.len());
                if state.approvals.len() >= shared.limits.approvals
                    || bytes
                        > shared
                            .limits
                            .approval_bytes
                            .saturating_sub(state.approvals.values().map(|p| p.bytes).sum())
                {
                    return Err(Failure::Overload);
                }
                let nonce = state.next;
                state.next = state.next.checked_add(1).ok_or(Failure::Protocol)?;
                let deadline = Instant::now()
                    .checked_add(shared.limits.approval_timeout)
                    .ok_or(Failure::Deadline)?;
                state.approvals.insert(
                    id.clone(),
                    Permission {
                        nonce,
                        deadline,
                        bytes,
                    },
                );
                approval = Some(Approval {
                    shared: Arc::downgrade(shared),
                    id: id.clone(),
                    nonce,
                    deadline,
                    request: Arc::new(native.clone()),
                    seq,
                    generation: shared.generation,
                });
                projection = EventKind::ApprovalRequested;
            }
            _ => {}
        }
        state.snapshot.finite_tasks = state.tasks.len();
    }
    for ticket in cancelled {
        ticket.finish(Outcome::Failed {
            failure: Failure::Closed,
            may_have_been_written: false,
        });
    }
    let portable = EventV1 {
        context: EventContext {
            provider: Provider::Claude,
            generation: shared.generation,
            seq,
            session_id,
            turn_id: None,
            item_id: match kind {
                "assistant" => native.pointer("/message/id"),
                "stream_event" => native.pointer("/event/message/id"),
                _ => native.get("uuid"),
            }
            .and_then(Value::as_str)
            .map(str::to_owned),
            request_id: request_id.map(crate::portable::RequestId::String),
        },
        native_method: kind.to_owned(),
        kind: projection,
    };
    let bytes = portable
        .retained_bytes()
        .saturating_add(if shared.native_events == NativeEvents::Retain {
            line.len()
        } else {
            0
        })
        .saturating_add(if approval.is_some() { line.len() } else { 0 });
    let native = (shared.native_events == NativeEvents::Retain).then_some(native);
    if !shared.events.push(
        Event {
            native,
            portable,
            approval,
        },
        bytes,
    ) {
        return Err(Failure::Overload);
    }
    Ok(())
}

/// A list (even an empty one) or a nonempty single name attributes the result only to
/// those messages. Older versions can omit both, leaving only transport order.
fn result_matches_message(result: &Value, uuid: &str) -> bool {
    let list = result.get("user_message_uuids").and_then(Value::as_array);
    let one = result
        .get("user_message_uuid")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty());
    (list.is_none() && one.is_none())
        || one.is_some_and(|name| name.eq_ignore_ascii_case(uuid))
        || list
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|name| name.eq_ignore_ascii_case(uuid))
}

fn validate_json(value: &Value, max: usize) -> crate::Result<()> {
    // Validate nesting before serde's recursive serializer. This traversal does not
    // allocate and stops after a frame's worth of minimum encoded bytes.
    fn validate(value: &Value, depth: usize, remaining: &mut usize) -> bool {
        if depth > 64 {
            return false;
        }
        let cost = match value {
            Value::String(text) => text.len().saturating_add(2),
            _ => 1,
        };
        if cost > *remaining {
            return false;
        }
        *remaining -= cost;
        match value {
            Value::Array(values) => values.iter().all(|v| validate(v, depth + 1, remaining)),
            Value::Object(values) => values.iter().all(|(key, v)| {
                let cost = key.len().saturating_add(3);
                if cost > *remaining {
                    return false;
                }
                *remaining -= cost;
                validate(v, depth + 1, remaining)
            }),
            _ => true,
        }
    }
    if !validate(value, 0, &mut (max - 1)) {
        return Err(Error::InvalidInput(
            "Claude JSON exceeds frame or nesting limits".into(),
        ));
    }
    Ok(())
}

/// Serializes without allocating beyond the frame budget, even for oversized input.
fn encode(value: &Value, max: usize) -> crate::Result<String> {
    validate_json(value, max)?;
    struct Capped {
        bytes: Vec<u8>,
        max: usize,
    }
    impl Write for Capped {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.max - self.bytes.len() {
                return Err(std::io::ErrorKind::FileTooLarge.into());
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut sink = Capped {
        bytes: Vec::new(),
        max: max - 1,
    };
    serde_json::to_writer(&mut sink, value).map_err(|_| Error::InputTooLarge {
        size: max.saturating_add(1),
        limit: max,
    })?;
    String::from_utf8(sink.bytes).map_err(|_| Error::InvalidInput("invalid JSON encoding".into()))
}

#[cfg(test)]
mod tests;
