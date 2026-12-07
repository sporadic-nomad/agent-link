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

mod approval;
mod dispatch;
mod encoding;
mod ingress;
mod session;

pub use approval::Approval;
use dispatch::run;
#[cfg(test)]
use dispatch::run_loop;
use encoding::{encode, validate_json};
use ingress::route;
pub use session::ClaudeSession;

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

/// How many lines the transport's reader had read when its writer took this frame.
fn read_before_claim(p: &Pending) -> Option<u64> {
    p.receipt
        .as_ref()
        .and_then(RpcWriteReceipt::lines_read_before_claim)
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

#[cfg(test)]
mod tests;
