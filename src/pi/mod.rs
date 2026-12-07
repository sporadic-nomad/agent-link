//! Pi's RPC mode over owned stdio (`pi` feature).
//!
//! [`PiSession`] drives one `pi --mode rpc` process: JSON records, one per LF-terminated
//! line, with strict UTF-8 and bounded frames. It sends a small subset of Pi's commands,
//! each with an ID that this adapter chooses, and settles a [`Ticket`] when Pi's response
//! with that ID arrives. Pi handles commands concurrently, so responses can arrive in any
//! order. Session events and dialogs are published in arrival order, with the responses,
//! as [`Event`]s.
//!
//! - **Subset.** [`get_state`](PiSession::get_state) (the session's identity),
//!   [`prompt`](PiSession::prompt) (text only), [`abort`](PiSession::abort) and
//!   [`abort_run`](PiSession::abort_run), plus answers to extension dialogs. Commands
//!   that change the session's identity, queue messages into a run, or return model
//!   lists aren't sent.
//! - **Turns.** A prompt's response means accepted, not finished: see
//!   [`PromptDisposition`]. A run ends at `agent_settled`, projected as
//!   [`TurnCompleted`](crate::portable::EventKind::TurnCompleted), never at `agent_end`.
//! - **Identity.** The first successful `get_state` binds the session ID, and every later
//!   one must repeat it. [`PiSession::spawn_resumed`] adds `--session` and accepts only the
//!   exact session asked for; nothing else falls back to another session. An extension
//!   command can switch sessions before Pi answers its prompt, so **events name no session
//!   while a prompt is unanswered, or after one that Pi answered as handled or without a
//!   disposition that this adapter knows, until a later `get_state` matches**: see
//!   [`Event::portable`].
//! - **Dialogs.** Each `select`, `confirm`, `input` or `editor` request carries a
//!   single-use [`Dialog`] with a deadline, after which the adapter cancels it.
//! - **Failure.** EOF, transport errors, invalid records, unread events and missed
//!   deadlines end the session, settle every ticket and never resend anything.
//! - **Shutdown.** [`PiSession::close`] and `Drop` settle the tickets at once, then the
//!   dispatcher thread kills and reaps the process tree, as other adapters do. Pi's own
//!   orderly shutdown (closing its input) waits for pending work without a bound, so it
//!   isn't used. Pi writes each session entry as it happens, so nothing it has saved is
//!   lost.
//!
//! No SDK, async runtime, callbacks, reconnection or persistence. Errors, `Debug` and logs
//! hold no prompt, argument, stderr or Pi text. See
//! `docs/rpc-and-native-adapters.md#pi-rpc-pi` in the public manual for the contract and
//! its evidence.

mod types;
pub use types::*;

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded};
use serde_json::{Value, json};

use crate::agent::compatibility::{Evidence, EvidenceKind};
use crate::agent::launch::has_end_of_options;
use crate::agent::profiles::PiProfile;
use crate::agent::profiles::pi::PI_RPC_FLAGS;
use crate::agent::{AgentProfile, RpcLaunch, RpcLaunchOptions};
use crate::portable::{
    CompletionStatus, EventContext, EventKind, EventV1, ItemState, Provider, RequestId, TextPhase,
    TextUpdate, ToolKind,
};
use crate::protocol::{Completion, Queue, lock};
use crate::rpc::{
    RpcChild, RpcEvent, RpcSpawn, RpcTransportError, RpcUtf8Mode, RpcWriteFailure, RpcWriteOutcome,
    RpcWriteReceipt, RpcWriteStatus,
};
use crate::{Error, SessionId};

/// The Pi release whose documentation and type definitions the synthetic fixtures follow.
/// Not a version check: the adapter accepts any Pi that speaks this protocol.
pub const PROTOCOL_REVISION: &str = "1.8.0";

/// Offline evidence for this subset. No live Pi was run.
pub const COMPATIBILITY_EVIDENCE: &[Evidence] = &[Evidence {
    operation: "Pi RPC get_state, prompt, abort, session events and extension dialogs",
    kind: EvidenceKind::SyntheticFixture,
    cli_version: None,
    platform: None,
    source: "tests/fixtures/pi-rpc/records.json",
}];

/// Options that would choose or change the session behind the adapter's back. Refused in
/// every launch, also as `--name=value`.
const SESSION_OPTIONS: &[&str] = &[
    "--continue",
    "-c",
    "--resume",
    "-r",
    "--session",
    "--session-id",
    "--fork",
];

/// `pi --mode rpc` with the program, model, effort, permission and extra arguments from
/// `options`, for [`PiSession::spawn`].
///
/// **It never adds `--continue`:** `resume` changes nothing, because continuing "the most
/// recent session" isn't an exact identity. Resume with [`PiSession::spawn_resumed`]
/// instead. `probe` adds `--no-session`, as the profile does: the session gets an ID but
/// no file, so it can't be resumed.
///
/// Returns the errors of [`RpcLaunch::for_profile`] for Pi.
pub fn launch_with_options(options: &RpcLaunchOptions) -> crate::Result<RpcLaunch> {
    let profile = PiProfile::new();
    RpcLaunch::new("pi", PI_RPC_FLAGS)
        .with_permissions(&options.permissions, &[], &[])
        .with_options(
            &profile,
            options,
            options.probe.then_some("--no-session"),
            |choice, base| profile.model_args(choice, base),
        )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Command(Command),
    /// An abort for one run only: [`Run::count`] at its admission. It isn't written once
    /// that run has ended.
    AbortRun(u64),
    /// A dialog reply, which Pi doesn't answer.
    Reply,
    /// A cancellation charged to the expired dialog until its write finishes.
    ExpireDialog,
}

impl Action {
    /// The command that the response must name. `None` for a frame that Pi doesn't answer.
    fn command(self) -> Option<Command> {
        match self {
            Self::Command(command) => Some(command),
            Self::AbortRun(_) => Some(Command::Abort),
            Self::Reply | Self::ExpireDialog => None,
        }
    }
}

type Pending = crate::protocol::Pending<Action, Outcome, Outcome>;

/// An unanswered dialog.
struct Offered {
    nonce: u64,
    kind: DialogKind,
    deadline: Instant,
    /// The deadline is this adapter's, so Pi still waits then and gets a cancellation.
    cancel_at_deadline: bool,
    bytes: usize,
    request: Arc<Value>,
}

/// What the projection remembers between records.
#[derive(Default)]
struct Run {
    /// Between `agent_start` and `agent_settled`.
    running: bool,
    /// Runs started so far, which tells the active run from every other one.
    count: u64,
    /// The last assistant message's `stopReason` in this run.
    stop_reason: Option<String>,
    /// Assistant messages so far, for text item IDs.
    messages: u64,
    /// The assistant message being streamed.
    current: Option<u64>,
    /// The prompt request whose response said that a run started for it, until that run's
    /// `agent_start`. Pi sends that response before the run's first record.
    announced: Option<String>,
    /// The unanswered prompts that a failed extension command (`extension_error` with
    /// `event: "command"`) can be for, by request ID. Pi sends that record before the
    /// prompt's response and names no request in it, so it is `true` only for a prompt that
    /// was the only one on the wire then. An entry lasts until its prompt's response.
    command_errors: Vec<(String, bool)>,
}

/// Whether Pi's session can have changed since a `get_state` last matched the bound one.
/// An extension command can switch sessions, and Pi answers its prompt as handled only
/// once the command's handler has returned. So does a prompt that an input handler
/// consumed, and the response doesn't say which it was. A response without a disposition
/// that this adapter knows can be such a prompt's too, for example from a Pi that names
/// the disposition otherwise.
#[derive(Default)]
struct Doubt {
    /// Pi answered a prompt as handled, or without a disposition that this adapter knows
    /// ([`PromptDisposition::Unknown`]), and no `get_state` that was written after that
    /// response was read has matched since.
    unchecked: bool,
    /// The `get_state` requests that were already on their way when that response was
    /// read. Pi handles commands concurrently and can have answered one of them before
    /// the command switched sessions, so their match confirms nothing. At most the
    /// request budget's worth of IDs.
    early: Vec<String>,
}

#[derive(Default)]
struct State {
    snapshot: Snapshot,
    /// Pi's input closed; its output is still read until the end.
    input_closed: bool,
    pending: VecDeque<Pending>,
    dialogs: HashMap<String, Offered>,
    run: Run,
    identity: Doubt,
}

impl State {
    /// Whether a record that Pi sends now can be another session's: after a handled
    /// prompt ([`Doubt`]), and while any prompt is on its way or unanswered, because Pi
    /// can already be running its command. The adapter can't tell an extension command
    /// from any other prompt. A prompt whose response says that a run started, that it was
    /// queued or that Pi refused it ran no command. One that Pi answered as handled, or
    /// without a disposition that this adapter knows, leaves the doubt: nothing shows that
    /// it ran no command.
    fn identity_unconfirmed(&self) -> bool {
        let unanswered = |p: &Pending| {
            p.action == Action::Command(Command::Prompt) && p.dispatched && !p.responded
        };
        self.identity.unchecked || self.pending.iter().any(unanswered)
    }
}

struct Shared {
    generation: SessionId,
    limits: Limits,
    native_events: NativeEvents,
    resume: Option<Resume>,
    next: AtomicU64,
    state: Mutex<State>,
    events: Arc<Queue<Event>>,
    wake: Sender<()>,
}

/// One received record.
struct Record {
    seq: u64,
    bytes: usize,
    frame: Arc<Value>,
}

/// What an event says, besides its origin.
struct Projected {
    kind: EventKind,
    item_id: Option<String>,
    request_id: Option<String>,
}

impl Projected {
    fn other() -> Self {
        Self::kind(EventKind::Other)
    }

    fn kind(kind: EventKind) -> Self {
        Self {
            kind,
            item_id: None,
            request_id: None,
        }
    }
}

/// A dialog answer, before it is checked against the dialog.
#[derive(Clone, Copy)]
enum Answer<'a> {
    Select(&'a str),
    Confirm(bool),
    Text(&'a str),
    Cancel,
}

/// One `pi --mode rpc` process and its session.
///
/// Every method returns without waiting for Pi. Dropping it closes the session: tickets
/// settle at once, then the dispatcher kills and reaps the process tree.
pub struct PiSession {
    shared: Arc<Shared>,
}

impl PiSession {
    /// Starts an [`RpcSpawnSpec`](crate::rpc::RpcSpawnSpec), or an [`RpcSpawn`] with a
    /// final environment step, as a new Pi session. Its launch should come from
    /// [`launch_with_options`].
    ///
    /// Before anything starts, it checks the budgets and refuses launch arguments that
    /// choose a session: `--continue`, `-c`, `--resume`, `-r`, `--session`,
    /// `--session-id` and `--fork`, also as `--name=value`. Then it forces strict UTF-8,
    /// frames of [`Limits::max_frame_bytes`] and two queued writes. Other transport
    /// settings are kept. Nothing is sent until the first request.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`] for invalid budgets or a refused argument, without its
    /// value. Budgets are invalid when a count or size is zero or huge, when
    /// `max_frame_bytes` is below 128, `control_capacity` below 2, `control_bytes` below
    /// twice `max_frame_bytes`, `pending_bytes` or `event_bytes` below `max_frame_bytes`, or
    /// a timeout is zero or overflows. With `tools`, [`Error::Unsupported`] for an
    /// attachment that isn't Pi's. Spawn errors as in [`RpcChild::spawn`].
    pub fn spawn(spawn: impl Into<RpcSpawn>, options: Options) -> crate::Result<(Self, Events)> {
        Self::start(spawn.into(), options, None)
    }

    /// [`Self::spawn`] for an existing session: appends `--session` with the session's
    /// file, or its ID, last.
    ///
    /// Prompts and aborts are refused with [`PiError::InvalidState`] until a `get_state`
    /// reports exactly this session ID, and this file if one was given. If it reports
    /// another, the session fails with [`Failure::SessionMismatch`]. Pi starts a new session
    /// for a file that doesn't exist, and opens a session whose ID merely starts with the
    /// one given; both end this way. A session ID that Pi finds only in another project
    /// makes Pi ask on its terminal whether to fork it, which ends the session too. **Pi
    /// saves a session's file with its first message**, so a session without one can't be
    /// resumed. Pi runs the session in the folder recorded in it.
    ///
    /// # Errors
    ///
    /// As [`Self::spawn`], and [`Error::InvalidInput`] without the value for: an ID that
    /// Pi wouldn't read as an ID (only ASCII letters, digits, `.`, `_` and `-`, starting
    /// and ending with a letter or digit, and not ending in `.jsonl`), an empty ID, a file
    /// path that isn't absolute, or `--no-session` or `--` in the launch's arguments.
    pub fn spawn_resumed(
        spawn: impl Into<RpcSpawn>,
        options: Options,
        resume: Resume,
    ) -> crate::Result<(Self, Events)> {
        Self::start(spawn.into(), options, Some(resume))
    }

    fn start(
        mut spawn: RpcSpawn,
        options: Options,
        resume: Option<Resume>,
    ) -> crate::Result<(Self, Events)> {
        let limits = options.limits;
        validate_limits(limits)?;
        let spec = &mut spawn.spec;
        #[cfg(feature = "tools")]
        if let Some(tools) = &spec.launch.tools {
            tools.require_backend(crate::tools::McpBackend::Pi)?;
        }
        check_launch(&spec.launch.args, resume.as_ref(), limits)?;
        if let Some(resume) = &resume {
            let target = resume.session_file.as_ref().unwrap_or(&resume.session_id);
            spec.launch.args.push("--session".into());
            spec.launch.args.push(target.clone());
        }
        spec.stdout_utf8 = RpcUtf8Mode::Strict;
        spec.limits.max_stdout_line_bytes = limits.max_frame_bytes;
        spec.limits.max_stdin_line_bytes = limits.max_frame_bytes;
        spec.limits.max_pending_stdin_lines = 2;
        spec.limits.max_pending_stdin_bytes = limits.max_frame_bytes * 2;
        let (child, incoming) = RpcChild::spawn(spawn)?;
        let (wake, wakes) = bounded(1);
        let shared = Arc::new(Shared {
            generation: child.id(),
            limits,
            native_events: options.native_events,
            resume,
            next: AtomicU64::new(0),
            state: Mutex::new(State::default()),
            events: Queue::new(limits.events, limits.event_bytes),
            wake,
        });
        let worker = Arc::clone(&shared);
        let id = child.id();
        std::thread::Builder::new()
            .name(format!("agent-link-pi-{id}"))
            .spawn(move || run(worker, child, incoming, wakes))
            .map_err(|e| Error::Spawn(format!("Pi dispatcher: {e}")))?;
        let events = Events(Arc::clone(&shared.events));
        Ok((Self { shared }, events))
    }

    /// The local transport generation; never a Pi session ID.
    pub fn generation(&self) -> SessionId {
        self.shared.generation
    }

    /// The current state.
    pub fn snapshot(&self) -> Snapshot {
        let state = lock(&self.shared.state);
        let mut snapshot = state.snapshot.clone();
        snapshot.dialogs = state.dialogs.len();
        snapshot
    }

    /// The sticky terminal reason, readable whether or not events were read.
    pub fn failure(&self) -> Option<Failure> {
        lock(&self.shared.state).snapshot.failure.clone()
    }

    /// Ends the session: settles every ticket before returning, revokes dialogs and closes
    /// the event stream after its queued events. The dispatcher then kills and reaps the
    /// process tree.
    pub fn close(&self) {
        self.shared.stop(Failure::Closed);
    }

    /// Asks for the session's state. Its response's `data` has the session ID and file,
    /// which the first success binds ([`Snapshot::session_id`]); later ones must match.
    /// Allowed at any time, also before a resumed session is confirmed. `data` also holds
    /// the selected model's whole description.
    ///
    /// # Errors
    ///
    /// [`PiError::Closed`] after the session ended; [`PiError::Transport`] for an expired
    /// deadline, a full budget, or Pi's closed input.
    pub fn get_state(&self, deadline: Instant) -> Result<Ticket, PiError> {
        self.shared.command(Command::GetState, None, deadline)
    }

    /// Sends `text` as a prompt, unchanged: Pi expands skills, templates and extension
    /// commands in it.
    ///
    /// The ticket settles with Pi's response: [`Outcome::Response`] when Pi accepted it
    /// ([`Outcome::disposition`] tells whether a run started), or
    /// [`Outcome::CommandError`] when it refused it, for example because a run is
    /// already active. **A refusal doesn't show that nothing happened:** Pi 1.8.0 runs
    /// extensions' input handlers before it checks the model, its credentials and the
    /// active run, so a handler can have asked a question or acted before the refusal.
    /// Pi reports failures after acceptance in the run's events, which end with
    /// `agent_settled`. The deadline covers the write and the response, not the run.
    ///
    /// **A dialog can hold up the response:** an extension's input handler or command can
    /// open one ([`Event::dialog`]) before Pi answers, and Pi answers only once the dialog
    /// is resolved. Missing the deadline then ends the session with
    /// [`Failure::DeadlineExceeded`] while the dialog's own deadline is still ahead, so
    /// if a person answers dialogs, leave time for that answer.
    ///
    /// # Errors
    ///
    /// As [`Self::get_state`], [`PiError::InvalidState`] before a resumed session is
    /// confirmed, and [`Error::InputTooLarge`] for text that can't fit in a frame.
    pub fn prompt(&self, text: &str, deadline: Instant) -> Result<Ticket, PiError> {
        self.shared.command(Command::Prompt, Some(text), deadline)
    }

    /// Asks Pi to abort the active run, retry or compaction. Sent ahead of queued prompts.
    /// Pi's abort names no run: it stops whichever is active, including one that an
    /// extension started. [`Snapshot::run_prompt`] tells whose the active run is, and
    /// [`abort_run`](Self::abort_run) aborts only a prompt's own.
    ///
    /// **Pi answers only once the session is idle**, after the run's `agent_settled`, so
    /// `deadline` must leave time for the run to stop: missing it ends the session with
    /// [`Failure::DeadlineExceeded`]. An abort while idle is answered at once.
    ///
    /// # Errors
    ///
    /// As [`Self::get_state`], and [`PiError::InvalidState`] before a resumed session is
    /// confirmed.
    pub fn abort(&self, deadline: Instant) -> Result<Ticket, PiError> {
        self.shared.command(Command::Abort, None, deadline)
    }

    /// [`abort`](Self::abort) for one run only: the run that the prompt request `prompt`
    /// ([`Ticket::id`]) started, as [`Snapshot::run_prompt`] names it.
    ///
    /// The run is checked together with the admission. If the run ends before the
    /// transport's writer takes the abort, nothing is sent, and the ticket settles with
    /// [`Outcome::RunEnded`]: the abort is withdrawn in the same step that records the
    /// run's `agent_settled`, before [`Snapshot::running`] changes or the record's event
    /// is published. That covers an abort that already waits in the transport's queue
    /// behind another write, which is withdrawn from it. So an abort that waited for the
    /// pipe never stops a later run, such as one that an extension started meanwhile.
    ///
    /// **Pi's abort still names no run.** Once the writer has taken the abort, Pi stops
    /// whichever run is active when it reads it. If this run settles and another starts in
    /// that time, which the adapter can't see until Pi's records arrive, the other run is
    /// aborted. Nothing sent to Pi can prevent that.
    ///
    /// The deadline is as for [`abort`](Self::abort).
    ///
    /// # Errors
    ///
    /// As [`abort`](Self::abort), and [`PiError::InvalidState`] if that prompt's run isn't
    /// active: not yet (its `agent_start` hasn't arrived), not any more, or never.
    pub fn abort_run(&self, prompt: &str, deadline: Instant) -> Result<Ticket, PiError> {
        self.abort_run_before(prompt, deadline, deadline)
    }

    pub(crate) fn abort_run_before(
        &self,
        prompt: &str,
        admit_by: Instant,
        deadline: Instant,
    ) -> Result<Ticket, PiError> {
        self.shared
            .request(Command::Abort, None, Some(prompt), admit_by, deadline)
    }
}

impl Drop for PiSession {
    fn drop(&mut self) {
        self.close();
    }
}

impl Shared {
    fn wake(&self) {
        let _ = self.wake.try_send(());
    }

    fn next(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    fn check_open(&self, state: &State, deadline: Instant) -> Result<(), PiError> {
        if let Some(failure) = &state.snapshot.failure {
            return Err(PiError::Closed(failure.clone()));
        }
        if state.input_closed {
            return Err(Error::Closed.into());
        }
        if deadline <= Instant::now() {
            return Err(Error::InvalidInput("Pi deadline already expired".into()).into());
        }
        Ok(())
    }

    fn command(
        &self,
        command: Command,
        message: Option<&str>,
        deadline: Instant,
    ) -> Result<Ticket, PiError> {
        self.request(command, message, None, deadline, deadline)
    }

    /// Admits a command. With `run`, only while the run that this prompt request started
    /// is active.
    fn request(
        &self,
        command: Command,
        message: Option<&str>,
        run: Option<&str>,
        admit_by: Instant,
        deadline: Instant,
    ) -> Result<Ticket, PiError> {
        let limit = self.limits.max_frame_bytes;
        if let Some(text) = message.filter(|text| text.len() >= limit) {
            return Err(Error::InputTooLarge {
                size: text.len(),
                limit,
            }
            .into());
        }
        let id = format!("pi-{}-{}", self.generation, self.next());
        let mut value = json!({"id": id, "type": command.as_str()});
        if let Some(text) = message {
            value["message"] = json!(text);
        }
        // Encoded before the lock: a large prompt never holds up the dispatcher.
        let line = encode(&value, limit)?;
        let mut state = lock(&self.state);
        self.check_open(&state, admit_by.min(deadline))?;
        if command != Command::GetState
            && self.resume.is_some()
            && state.snapshot.session_id.is_none()
        {
            return Err(PiError::InvalidState);
        }
        let action = match run {
            // Under the lock that the run's records are applied under, so the run can't
            // end between this check and the admission.
            Some(prompt) if state.snapshot.run_prompt.as_deref() != Some(prompt) => {
                return Err(PiError::InvalidState);
            }
            Some(_) => Action::AbortRun(state.run.count),
            None => Action::Command(command),
        };
        let control = command == Command::Abort;
        let ticket = self.enqueue(&mut state, Some(id), action, line, control, deadline)?;
        drop(state);
        self.wake();
        Ok(ticket)
    }

    /// Registers a frame, charged until its write and response are both done.
    fn enqueue(
        &self,
        state: &mut State,
        id: Option<String>,
        action: Action,
        line: String,
        control: bool,
        deadline: Instant,
    ) -> Result<Ticket, PiError> {
        let bytes = line.len() + 1;
        let (count, budget) = if control {
            (self.limits.control_capacity, self.limits.control_bytes)
        } else {
            (self.limits.pending_requests, self.limits.pending_bytes)
        };
        // Expiry writes use the slots and bytes of the dialogs they replace.
        if action != Action::ExpireDialog {
            let requests = state
                .pending
                .iter()
                .filter(|p| p.action != Action::ExpireDialog);
            crate::protocol::admit(requests, bytes, control, count, budget)?;
        }
        let completion = Completion::new();
        let ticket_id = id.clone().unwrap_or_default();
        state.pending.push_back(Pending {
            id,
            action,
            line: Some(line),
            dispatched: false,
            receipt: None,
            deadline,
            bytes,
            control,
            request: Some(Arc::clone(&completion)),
            request_outcome: None,
            reply: None,
            responded: false,
        });
        Ok(Ticket {
            id: ticket_id,
            completion,
        })
    }

    /// Queues a dialog reply and uses up the dialog, or refuses it and keeps the dialog.
    fn reply(&self, dialog: &str, nonce: u64, answer: Answer<'_>) -> Result<Ticket, PiError> {
        // Checked on the borrowed text: building the frame first would copy an answer of
        // any size before the frame limit could refuse it.
        if let Answer::Select(text) | Answer::Text(text) = answer {
            if text.len() >= self.limits.max_frame_bytes {
                return Err(Error::InputTooLarge {
                    size: text.len(),
                    limit: self.limits.max_frame_bytes,
                }
                .into());
            }
        }
        let mut frame = json!({"type": "extension_ui_response", "id": dialog});
        match answer {
            Answer::Select(text) | Answer::Text(text) => frame["value"] = json!(text),
            Answer::Confirm(confirmed) => frame["confirmed"] = json!(confirmed),
            Answer::Cancel => frame["cancelled"] = json!(true),
        }
        let line = encode(&frame, self.limits.max_frame_bytes)?;
        let mut state = lock(&self.state);
        let offered = state.dialogs.get(dialog).filter(|o| o.nonce == nonce);
        let offered = offered.ok_or(PiError::StaleDialog)?;
        if offered.deadline <= Instant::now()
            || state.snapshot.failure.is_some()
            || state.input_closed
        {
            return Err(PiError::StaleDialog);
        }
        let fits = match (answer, offered.kind) {
            (Answer::Cancel, _)
            | (Answer::Confirm(_), DialogKind::Confirm)
            | (Answer::Text(_), DialogKind::Input | DialogKind::Editor) => true,
            (Answer::Select(option), DialogKind::Select) => offered.request["options"]
                .as_array()
                .is_some_and(|options| options.iter().any(|o| o.as_str() == Some(option))),
            _ => false,
        };
        if !fits {
            return Err(PiError::InvalidAnswer);
        }
        let deadline = Instant::now() + self.limits.control_timeout;
        let mut ticket = self.enqueue(&mut state, None, Action::Reply, line, true, deadline)?;
        ticket.id = dialog.to_owned();
        state.dialogs.remove(dialog);
        drop(state);
        self.wake();
        Ok(ticket)
    }

    fn stop(&self, failure: Failure) {
        let settled: Vec<_> = {
            let mut state = lock(&self.state);
            let failure = state.snapshot.failure.get_or_insert(failure).clone();
            state.dialogs.clear();
            // Every completion stays registered until it is settled below. A second
            // caller, such as a host's close that races the dispatcher's own failure,
            // then settles them too, instead of returning before the first has finished.
            let mut settled = Vec::new();
            for p in &mut state.pending {
                let write = p.receipt.as_ref().and_then(|r| match r.status() {
                    RpcWriteStatus::Finished(write) => Some(write),
                    _ => None,
                });
                let outcome = p.request_outcome.get_or_insert_with(|| {
                    if p.id.is_none() && write == Some(RpcWriteOutcome::Written) {
                        Outcome::Written
                    } else if !p.dispatched || matches!(write, Some(RpcWriteOutcome::NotWritten(_)))
                    {
                        Outcome::NotSent(failure.clone())
                    } else {
                        Outcome::OutcomeUnknown {
                            failure: failure.clone(),
                            write,
                        }
                    }
                });
                // Pi's requests have no separate reply completion; settled like the
                // others' for the shared record.
                for completion in p.reply.iter().chain(&p.request) {
                    settled.push((Arc::clone(completion), outcome.clone()));
                }
            }
            settled
        };
        // Never under the lock: settling a ticket wakes its waiters.
        for (completion, outcome) in settled {
            completion.finish(outcome);
        }
        // The failure refuses every admission, so all that was registered is settled now.
        let pending = std::mem::take(&mut lock(&self.state).pending);
        drop(pending);
        self.events.close();
        self.wake();
    }
}

/// Pi's session ID grammar (`assertValidSessionId` in 1.8.0's `session-manager.js`), so
/// that `--session` reads it as an ID and not as a path.
fn is_session_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    let inner = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-');
    bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.iter().all(inner)
        && !id.ends_with(".jsonl")
}

fn check_launch(args: &[String], resume: Option<&Resume>, limits: Limits) -> crate::Result<()> {
    let named = |flag: &str| {
        args.iter().any(|arg| {
            arg.strip_prefix(flag)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('='))
        })
    };
    if SESSION_OPTIONS.iter().any(|flag| named(flag)) {
        return Err(Error::InvalidInput(
            "Pi session options must use the adapter's resume".into(),
        ));
    }
    let Some(resume) = resume else {
        return Ok(());
    };
    if named("--no-session") {
        return Err(Error::InvalidInput(
            "Pi --no-session can't resume a session".into(),
        ));
    }
    if has_end_of_options(args) {
        return Err(Error::InvalidInput(
            "Pi launch arguments cannot contain -- with a resume: it could hide the session".into(),
        ));
    }
    let limit = limits.max_frame_bytes;
    let id = &resume.session_id;
    let valid = match &resume.session_file {
        None => is_session_id(id),
        Some(file) => !id.is_empty() && std::path::Path::new(file).is_absolute(),
    };
    let sizes = id.len() < limit && resume.session_file.as_ref().is_none_or(|f| f.len() < limit);
    if !valid || !sizes {
        return Err(Error::InvalidInput("invalid Pi session to resume".into()));
    }
    Ok(())
}

fn validate_limits(l: Limits) -> crate::Result<()> {
    if limits_fit(l, isize::MAX as usize) {
        Ok(())
    } else {
        Err(Error::InvalidInput("invalid Pi adapter limits".into()))
    }
}

/// Whether the budgets are valid where an allocation holds at most `address` bytes:
/// `isize::MAX`, and a parameter so that a test can ask for another target's.
fn limits_fit(l: Limits, address: usize) -> bool {
    let memory = [
        (l.pending_requests, std::mem::size_of::<Pending>()),
        (l.control_capacity, std::mem::size_of::<Pending>()),
        (
            l.dialogs,
            std::mem::size_of::<Offered>().max(std::mem::size_of::<Pending>()),
        ),
        (l.events, std::mem::size_of::<Event>()),
    ];
    // A byte budget is only compared with a total that never exceeds it, so it needs no
    // room for arithmetic.
    let budgets = [
        l.pending_bytes,
        l.control_bytes,
        l.dialog_bytes,
        l.event_bytes,
    ];
    let later = |d: Duration| Instant::now().checked_add(d).is_none();
    memory.iter().all(|(n, size)| {
        *n != 0 && n.checked_mul(*size).is_some_and(|bytes| bytes <= address)
    }) && budgets.iter().all(|&n| n != 0 && n <= address)
        // The frame is the only size that is multiplied: doubled here and for the
        // transport's input queue, which has a stricter bound of its own.
        && (128..=address / 32).contains(&l.max_frame_bytes)
        && l.control_capacity >= 2
        && l.control_bytes >= l.max_frame_bytes * 2
        && l.pending_bytes >= l.max_frame_bytes
        && l.event_bytes >= l.max_frame_bytes
        && !l.dialog_timeout.is_zero()
        && !l.control_timeout.is_zero()
        && !later(l.dialog_timeout)
        && !later(l.control_timeout)
}

/// Checks nesting and size before serde's recursive serializer runs.
fn validate_json(value: &Value, max: usize) -> crate::Result<()> {
    fn charge(remaining: &mut usize, bytes: usize, max: usize) -> crate::Result<()> {
        *remaining = remaining.checked_sub(bytes).ok_or(Error::InputTooLarge {
            size: max.saturating_add(1),
            limit: max,
        })?;
        Ok(())
    }
    fn validate(
        value: &Value,
        depth: usize,
        remaining: &mut usize,
        max: usize,
    ) -> crate::Result<()> {
        if depth > 64 {
            return Err(Error::InvalidInput("Pi JSON exceeds nesting limit".into()));
        }
        let cost = match value {
            Value::String(text) => text.len().saturating_add(2),
            _ => 1,
        };
        charge(remaining, cost, max)?;
        match value {
            Value::Array(values) => {
                for v in values {
                    validate(v, depth + 1, remaining, max)?;
                }
            }
            Value::Object(values) => {
                for (key, v) in values {
                    charge(remaining, key.len().saturating_add(3), max)?;
                    validate(v, depth + 1, remaining, max)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    validate(value, 0, &mut (max - 1), max)
}

/// Serializes without allocating past the frame budget.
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

fn run(shared: Arc<Shared>, child: RpcChild, incoming: Receiver<RpcEvent>, wakes: Receiver<()>) {
    run_loop(shared, incoming, wakes, |line, deadline| {
        child.send_line_tracked(line, deadline)
    });
    drop(child);
}

fn run_loop(
    shared: Arc<Shared>,
    incoming: Receiver<RpcEvent>,
    wakes: Receiver<()>,
    mut send: impl FnMut(&str, Instant) -> crate::Result<RpcWriteReceipt>,
) {
    let mut draining = false;
    loop {
        if let Err(failure) = maintenance(&shared, &mut draining) {
            shared.stop(failure);
        }
        if lock(&shared.state).snapshot.failure.is_some() {
            break;
        }
        if !draining {
            dispatch(&shared, &mut draining, &mut send);
        }
        crossbeam_channel::select! {
            recv(incoming) -> event => {
                let result = match event {
                    Ok(RpcEvent::Line { seq, line, .. }) => ingress(&shared, seq, &line),
                    Ok(RpcEvent::StdinError { .. }) => {
                        lock(&shared.state).input_closed = true;
                        draining = true;
                        Ok(())
                    }
                    // The transport's deadline worker reports a write that missed its
                    // deadline, which is the request's. This thread can read that before
                    // its own pass sees the receipt or the deadline: the same failure
                    // either way.
                    Ok(RpcEvent::Error {
                        error: RpcTransportError::WriteDeadlineExceeded,
                        ..
                    }) => Err(Failure::DeadlineExceeded),
                    Ok(RpcEvent::Error { error, .. }) => Err(Failure::Transport(error)),
                    Ok(RpcEvent::Exit { .. }) | Err(_) => Err(Failure::Eof),
                };
                if let Err(failure) = result {
                    shared.stop(failure);
                }
            }
            recv(wakes) -> _ => {}
            default(Duration::from_millis(5)) => {}
        }
    }
}

/// Writes at most one frame per lane: controls first, then ordinary requests.
fn dispatch(
    shared: &Shared,
    draining: &mut bool,
    send: &mut impl FnMut(&str, Instant) -> crate::Result<RpcWriteReceipt>,
) {
    for control in [true, false] {
        let outgoing = {
            let mut state = lock(&shared.state);
            // Under the lock that `stop` classifies the requests under: one that it has
            // settled as never sent must never be written afterwards.
            if state.snapshot.failure.is_some() {
                return;
            }
            let busy = state.pending.iter().any(|p| {
                p.control == control
                    && p.dispatched
                    && !matches!(
                        p.receipt.as_ref().map(RpcWriteReceipt::status),
                        Some(RpcWriteStatus::Finished(_))
                    )
            });
            if busy {
                None
            } else {
                let next = state.pending.iter_mut();
                let mut next = next.filter(|p| p.control == control && !p.dispatched);
                next.next().and_then(|p| {
                    let line = p.line.take()?;
                    p.dispatched = true;
                    Some((p.request.clone(), line, p.deadline))
                })
            }
        };
        let Some((completion, line, deadline)) = outgoing else {
            continue;
        };
        let same = |p: &Pending| match (&p.request, &completion) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        match send(&line, deadline) {
            Ok(receipt) => {
                let mut state = lock(&shared.state);
                if matches!(receipt.status(), RpcWriteStatus::Finished(o) if o != RpcWriteOutcome::Written)
                {
                    state.input_closed = true;
                    *draining = true;
                }
                if let Some(p) = state.pending.iter_mut().find(|p| same(p)) {
                    p.receipt = Some(receipt);
                }
                if *draining {
                    return;
                }
            }
            Err(error) => {
                // A refused admission wrote nothing. `Closed` can precede responses that
                // are still buffered and the ordered end of the output.
                {
                    let mut state = lock(&shared.state);
                    if matches!(error, Error::Closed) {
                        state.input_closed = true;
                    }
                    if let Some(p) = state.pending.iter_mut().find(|p| same(p)) {
                        p.dispatched = false;
                    }
                }
                if matches!(error, Error::Closed) {
                    *draining = true;
                } else if deadline <= Instant::now() {
                    // The transport refuses a line whose deadline passed after this
                    // pass's maintenance: the same failure as when maintenance sees it.
                    shared.stop(Failure::DeadlineExceeded);
                } else {
                    shared.stop(Failure::WriteFailed);
                }
                return;
            }
        }
    }
}

/// Withdraws the unwritten aborts of a run that has just ended
/// ([`PiSession::abort_run`]): those that this adapter still holds, and those that wait
/// in the transport's queue behind another write. Only an abort that the writer has
/// already claimed stays. Returns the tickets to settle with [`settle_ended_aborts`], once
/// the lock is released.
///
/// **Under the lock hold that records the run's end**, before the lock is released, the
/// record is published or any consumer wakes: the transport's writer works independently
/// of this thread, so a later pass would let it claim a queued abort after the host has
/// already seen the run end, and Pi would read it in a later run. A run starts and ends
/// only as this thread reads Pi's records. So an abort that the writer claims was for the
/// run that was active at the last record read before the claim. What Pi does before it
/// reads the abort isn't known here.
fn withdraw_ended_aborts(state: &mut State) -> Vec<Arc<Completion<Outcome>>> {
    // A close is settling every request with what was known at the session's end.
    if state.snapshot.failure.is_some() {
        return Vec::new();
    }
    let active = state.run.running.then_some(state.run.count);
    let mut ended = Vec::new();
    for p in &mut state.pending {
        let Action::AbortRun(run) = p.action else {
            continue;
        };
        if Some(run) == active || p.responded {
            continue;
        }
        // The transport removes a queued line under the lock that its writer claims
        // lines under, so a withdrawn abort is never written. That lock guards no
        // pipe I/O and no callback, and nothing that holds it takes this one.
        let withdrawn = p
            .receipt
            .as_ref()
            .is_some_and(RpcWriteReceipt::cancel_queued);
        if p.dispatched && !withdrawn {
            continue;
        }
        // Committed first, so that a racing close settles the ticket the same way.
        p.dispatched = false;
        p.receipt = None;
        p.responded = true;
        p.request_outcome = Some(Outcome::RunEnded);
        p.line = None;
        ended.extend(p.request.clone());
    }
    ended
}

/// Settles the tickets of withdrawn aborts, then frees their admission. Never under the
/// lock: settling a ticket wakes its waiters.
fn settle_ended_aborts(shared: &Shared, ended: Vec<Arc<Completion<Outcome>>>) {
    if ended.is_empty() {
        return;
    }
    for completion in ended {
        completion.finish(Outcome::RunEnded);
    }
    lock(&shared.state)
        .pending
        .retain(|p| !(matches!(p.action, Action::AbortRun(_)) && !p.dispatched && p.responded));
}

/// Settles written replies, enforces deadlines and expires dialogs.
fn maintenance(shared: &Shared, draining: &mut bool) -> Result<(), Failure> {
    let now = Instant::now();
    let mut finish = Vec::new();
    {
        let mut state = lock(&shared.state);
        if state.snapshot.failure.is_some() {
            return Ok(());
        }
        *draining |= state.input_closed;
        let mut write_failed = false;
        for p in &mut state.pending {
            let status = p.receipt.as_ref().map(RpcWriteReceipt::status);
            match status {
                Some(RpcWriteStatus::Finished(RpcWriteOutcome::Written))
                    if p.id.is_none() && !p.responded =>
                {
                    p.responded = true;
                    p.request_outcome = Some(Outcome::Written);
                    if let Some(c) = &p.request {
                        finish.push(Arc::clone(c));
                    }
                }
                Some(RpcWriteStatus::Finished(RpcWriteOutcome::Written)) => {}
                Some(RpcWriteStatus::Finished(outcome)) => {
                    *draining = true;
                    write_failed = true;
                    if p.deadline <= now && !p.responded {
                        // The transport's deadline worker can expire a line before this
                        // pass sees its deadline: the same failure either way.
                        return Err(match outcome {
                            RpcWriteOutcome::NotWritten(RpcWriteFailure::DeadlineExceeded)
                            | RpcWriteOutcome::PossiblyWritten(RpcWriteFailure::DeadlineExceeded) => {
                                Failure::DeadlineExceeded
                            }
                            _ => Failure::WriteFailed,
                        });
                    }
                }
                _ => {}
            }
            if p.deadline <= now && !p.responded {
                return Err(Failure::DeadlineExceeded);
            }
        }
        state.input_closed |= write_failed;
        expire_dialogs(shared, &mut state, now)?;
    }
    for completion in finish {
        completion.finish(Outcome::Written);
    }
    lock(&shared.state).pending.retain(|p| {
        !(p.responded
            && p.request.as_ref().is_none_or(|c| c.get().is_some())
            && matches!(
                p.receipt.as_ref().map(RpcWriteReceipt::status),
                Some(RpcWriteStatus::Finished(RpcWriteOutcome::Written))
            ))
    });
    Ok(())
}

/// Revokes dialogs whose time ran out. Pi resolved one with its own `timeout` already;
/// any other gets a cancellation, as Pi's default answer for every dialog.
fn expire_dialogs(shared: &Shared, state: &mut State, now: Instant) -> Result<(), Failure> {
    let expired: Vec<String> = state
        .dialogs
        .iter()
        .filter(|(_, d)| d.deadline <= now)
        .map(|(id, _)| id.clone())
        .collect();
    for id in expired {
        let Some(offered) = state.dialogs.remove(&id) else {
            continue;
        };
        state.snapshot.expired_dialogs = state.snapshot.expired_dialogs.saturating_add(1);
        if !offered.cancel_at_deadline || state.input_closed {
            continue;
        }
        let frame = json!({"type": "extension_ui_response", "id": id, "cancelled": true});
        let line =
            encode(&frame, shared.limits.max_frame_bytes).map_err(|_| Failure::Overloaded)?;
        // The cancellation repeats the ID once and has less framing than even
        // the smallest dialog request. Transfer its registry charge under this lock.
        debug_assert!(line.len() < offered.bytes);
        let deadline = now + shared.limits.control_timeout;
        shared
            .enqueue(state, None, Action::ExpireDialog, line, true, deadline)
            .map_err(|_| Failure::Overloaded)?;
    }
    Ok(())
}

fn ingress(shared: &Arc<Shared>, seq: u64, line: &str) -> Result<(), Failure> {
    if line.len() >= shared.limits.max_frame_bytes {
        return Err(Failure::Protocol);
    }
    let frame: Value = serde_json::from_str(line).map_err(|_| Failure::Protocol)?;
    let record = Record {
        seq,
        bytes: line.len(),
        frame: Arc::new(frame),
    };
    match record.frame.get("type").and_then(Value::as_str) {
        Some("response") => response(shared, &record),
        Some("extension_ui_request") => dialog(shared, &record),
        Some(_) => {
            let (projected, ended) = {
                let mut state = lock(&shared.state);
                let projected = project(&mut state, &record.frame);
                // With the run's end, before anything can show it: see the function.
                let ended = match projected.kind {
                    EventKind::TurnCompleted { .. } => withdraw_ended_aborts(&mut state),
                    _ => Vec::new(),
                };
                (projected, ended)
            };
            settle_ended_aborts(shared, ended);
            publish(shared, &record, projected, None, None)
        }
        None => Err(Failure::Protocol),
    }
}

/// Settles a request's ticket with its response, then publishes the response.
fn response(shared: &Shared, record: &Record) -> Result<(), Failure> {
    let frame = &record.frame;
    let Some(Value::String(id)) = frame.get("id") else {
        // Pi's parse error, or a response that names no request: nothing can be attributed.
        return Err(Failure::Protocol);
    };
    let command = frame["command"].as_str().ok_or(Failure::Protocol)?;
    let success = frame["success"].as_bool().ok_or(Failure::Protocol)?;
    let (completion, outcome, response) = {
        let mut state = lock(&shared.state);
        // An ended session's tickets are being settled with what was known at its end.
        if state.snapshot.failure.is_some() {
            return Ok(());
        }
        let found = state.pending.iter().position(|p| p.id.as_ref() == Some(id));
        let Some(index) = found else {
            return Ok(());
        };
        let p = &state.pending[index];
        if !p.dispatched {
            return Err(Failure::Protocol);
        }
        if p.responded {
            return Ok(());
        }
        if p.deadline <= Instant::now() {
            return Err(Failure::DeadlineExceeded);
        }
        let Some(sent) = p.action.command() else {
            return Err(Failure::Protocol);
        };
        if command != sent.as_str() {
            return Err(Failure::Protocol);
        }
        let mut disposition = None;
        let mut matches = true;
        let mut command_failure = CommandFailure::None;
        // Whatever it says, this response is no longer one that was on its way.
        let early = &mut state.identity.early;
        let was_early = early.iter().position(|early| early == id);
        let was_early = was_early.map(|index| early.swap_remove(index)).is_some();
        // Whatever the response says, no later command error is this prompt's.
        let errors = &mut state.run.command_errors;
        let reported = errors.iter().position(|(prompt, _)| prompt == id);
        let reported = reported.map(|index| errors.swap_remove(index).1);
        if success {
            match sent {
                Command::GetState => {
                    matches = bind(shared, &mut state, &frame["data"])?;
                    // Written after the last doubtful prompt's response was read, so Pi
                    // read it after that prompt's command, if any, had returned.
                    if matches && !was_early {
                        state.identity.unchecked = false;
                    }
                }
                Command::Prompt => {
                    let prompt = PromptDisposition::from_data(&frame["data"]);
                    disposition = Some(prompt);
                    if matches!(
                        prompt,
                        PromptDisposition::Handled | PromptDisposition::Unknown
                    ) {
                        // A command can have switched sessions: see `Doubt`.
                        let on_its_way = |p: &&Pending| {
                            p.action == Action::Command(Command::GetState)
                                && p.dispatched
                                && !p.responded
                        };
                        let early = state.pending.iter().filter(on_its_way);
                        let early = early.filter_map(|p| p.id.clone()).collect();
                        state.identity = Doubt {
                            unchecked: true,
                            early,
                        };
                    }
                    match (prompt, reported) {
                        // The run's `agent_start` comes next.
                        (PromptDisposition::Started, _) => state.run.announced = Some(id.clone()),
                        (PromptDisposition::Handled, Some(true)) => {
                            command_failure = CommandFailure::Reported;
                        }
                        (PromptDisposition::Handled, Some(false)) => {
                            command_failure = CommandFailure::Indeterminate;
                        }
                        _ => {}
                    }
                }
                Command::Abort => {}
            }
        }
        let outcome = if success {
            Outcome::Response(Arc::clone(frame))
        } else {
            Outcome::CommandError(Arc::clone(frame))
        };
        let p = &mut state.pending[index];
        p.responded = true;
        p.request_outcome = Some(outcome.clone());
        if !matches {
            // The ticket settles with the response, after the failure is set.
            return Err(Failure::SessionMismatch);
        }
        let response = Response {
            id: id.clone(),
            command: sent,
            success,
            disposition,
            command_failure,
        };
        (p.request.clone(), outcome, response)
    };
    if let Some(completion) = completion {
        completion.finish(outcome);
    }
    let mut projected = Projected::other();
    projected.request_id = Some(response.id.clone());
    publish(shared, record, projected, Some(response), None)
}

/// Records the identity in a successful `get_state`. `false` if it isn't the session
/// expected or already bound.
fn bind(shared: &Shared, state: &mut State, data: &Value) -> Result<bool, Failure> {
    let id = data["sessionId"].as_str().filter(|id| !id.is_empty());
    let id = id.ok_or(Failure::Protocol)?;
    let file = match data.get("sessionFile") {
        None | Some(Value::Null) => None,
        Some(Value::String(file)) => Some(file.as_str()),
        Some(_) => return Err(Failure::Protocol),
    };
    if let Some(bound) = &state.snapshot.session_id {
        return Ok(bound == id && state.snapshot.session_file.as_deref() == file);
    }
    if let Some(resume) = &shared.resume {
        let wanted_file = resume.session_file.as_deref();
        if resume.session_id != id || wanted_file.is_some_and(|wanted| Some(wanted) != file) {
            return Ok(false);
        }
    }
    state.snapshot.session_id = Some(id.to_owned());
    state.snapshot.session_file = file.map(str::to_owned);
    Ok(true)
}

/// Registers a dialog that waits for an answer and publishes it with its capability.
fn dialog(shared: &Arc<Shared>, record: &Record) -> Result<(), Failure> {
    let frame = &record.frame;
    let id = frame["id"].as_str().filter(|id| !id.is_empty());
    let id = id.ok_or(Failure::Protocol)?.to_owned();
    let kind = match frame["method"].as_str().ok_or(Failure::Protocol)? {
        "select" => DialogKind::Select,
        "confirm" => DialogKind::Confirm,
        "input" => DialogKind::Input,
        "editor" => DialogKind::Editor,
        // Notifications, status, widgets, titles, editor text, and methods this adapter
        // doesn't know: Pi waits for no answer to those it sends.
        _ => {
            let mut projected = Projected::other();
            projected.request_id = Some(id);
            return publish(shared, record, projected, None, None);
        }
    };
    let options = frame["options"].as_array();
    let options_valid = options.is_some_and(|o| o.iter().all(Value::is_string));
    if !frame["title"].is_string() || (kind == DialogKind::Select && !options_valid) {
        return Err(Failure::Protocol);
    }
    let limits = shared.limits;
    // Pi resolves a dialog itself after a positive `timeout`; a negative one at once, and
    // 0 never.
    let timeout = match frame.get("timeout") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let ms = value.as_f64().filter(|ms| ms.is_finite());
            let ms = ms.ok_or(Failure::Protocol)?;
            let cap = limits.dialog_timeout.as_secs_f64();
            (ms != 0.0).then(|| Duration::from_secs_f64((ms / 1000.0).clamp(0.0, cap)))
        }
    };
    let now = Instant::now();
    let (deadline, cancel_at_deadline) = match timeout {
        Some(timeout) if timeout < limits.dialog_timeout => (now + timeout, false),
        _ => (now + limits.dialog_timeout, true),
    };
    let nonce = shared.next();
    // The request, and the ID that the registry keeps beside it as its key.
    let bytes = record.bytes.saturating_add(id.len());
    {
        let mut state = lock(&shared.state);
        if state.dialogs.contains_key(&id) {
            return Err(Failure::Protocol);
        }
        let cancellations = state
            .pending
            .iter()
            .filter(|p| p.action == Action::ExpireDialog);
        let (count, used) = cancellations.fold(
            (
                state.dialogs.len(),
                state.dialogs.values().map(|d| d.bytes).sum::<usize>(),
            ),
            |(count, used), p| (count + 1, used + p.bytes),
        );
        if count >= limits.dialogs || bytes > limits.dialog_bytes.saturating_sub(used) {
            return Err(Failure::Overloaded);
        }
        state.dialogs.insert(
            id.clone(),
            Offered {
                nonce,
                kind,
                deadline,
                cancel_at_deadline,
                bytes,
                request: Arc::clone(frame),
            },
        );
    }
    let dialog = Dialog {
        shared: Arc::downgrade(shared),
        id: id.clone(),
        nonce,
        kind,
        deadline,
        origin: (shared.generation, record.seq),
        request: Arc::clone(frame),
    };
    let mut projected = Projected::other();
    projected.request_id = Some(id);
    publish(shared, record, projected, None, Some(dialog))
}

/// The conservative projection of a session event. Updates the run state first.
fn project(state: &mut State, frame: &Value) -> Projected {
    let run = &mut state.run;
    match frame["type"].as_str().unwrap_or_default() {
        // A later `agent_start` in the same run (a retry or a continuation) isn't a new turn.
        "agent_start" if !run.running => {
            run.running = true;
            run.count += 1;
            run.stop_reason = None;
            state.snapshot.running = true;
            state.snapshot.run_prompt = run.announced.take();
            Projected::kind(EventKind::TurnStarted)
        }
        "agent_settled" => {
            let status = match frame["aborted"].as_bool() {
                Some(true) => CompletionStatus::Interrupted,
                // Pi's own outcome rule (`_dispatchTurnEndBoundary`): its last assistant
                // message's stop reason, with unknown ones left unknown. A run also ends
                // on a tool call, without another assistant message, when every result of
                // that tool batch says `terminate` (a final structured-output tool).
                Some(false) => match run.stop_reason.as_deref() {
                    Some("stop" | "length" | "toolUse") => CompletionStatus::Completed,
                    Some("error") => CompletionStatus::Failed,
                    Some("aborted") => CompletionStatus::Interrupted,
                    _ => CompletionStatus::Unknown,
                },
                None => CompletionStatus::Unknown,
            };
            run.running = false;
            // Also a run that settled without an `agent_start`.
            run.announced = None;
            run.stop_reason = None;
            run.current = None;
            state.snapshot.running = false;
            state.snapshot.run_prompt = None;
            state.snapshot.last_settled = Some(status);
            Projected::kind(EventKind::TurnCompleted { status })
        }
        "message_start" => {
            if frame["message"]["role"] == "assistant" {
                run.messages += 1;
                run.current = Some(run.messages);
            }
            Projected::other()
        }
        "message_end" => {
            let message = &frame["message"];
            if message["role"] == "assistant" {
                run.stop_reason = message["stopReason"].as_str().map(str::to_owned);
                run.current = None;
            }
            Projected::other()
        }
        "message_update" => text(run.current, &frame["assistantMessageEvent"]),
        // Pi reports a command handler that threw this way, and still answers the prompt as
        // handled. The record names no request: it's a prompt's own only if no other
        // prompt was on the wire and unanswered with it.
        "extension_error" => {
            if frame["event"] == "command" {
                let unanswered = state.pending.iter().filter(|p| {
                    p.action == Action::Command(Command::Prompt) && p.dispatched && !p.responded
                });
                let prompts: Vec<&String> = unanswered.filter_map(|p| p.id.as_ref()).collect();
                let only = prompts.len() == 1;
                for prompt in prompts {
                    let errors = &mut run.command_errors;
                    match errors.iter_mut().find(|(seen, _)| seen == prompt) {
                        Some((_, own)) => *own |= only,
                        None => errors.push((prompt.clone(), only)),
                    }
                }
            }
            Projected::other()
        }
        kind @ ("tool_execution_start" | "tool_execution_update" | "tool_execution_end") => {
            let item_id = frame["toolCallId"].as_str().filter(|id| !id.is_empty());
            let tool = match frame["toolName"].as_str() {
                Some("bash" | "powershell") => Some(ToolKind::Command),
                Some("edit" | "write") => Some(ToolKind::FileChange),
                _ => None,
            };
            let lifecycle = match kind {
                "tool_execution_start" => Some(ItemState::Started),
                "tool_execution_end" => Some(ItemState::Completed),
                _ => None,
            };
            let kind = match (tool, lifecycle, item_id) {
                (Some(tool), Some(state), Some(_)) => EventKind::Tool { tool, state },
                _ => EventKind::Other,
            };
            Projected {
                kind,
                item_id: item_id.map(str::to_owned),
                request_id: None,
            }
        }
        _ => Projected::other(),
    }
}

/// Assistant text: `text_delta` appends, `text_end` replaces with the block's whole text.
/// The item is the adapter's `"<message>:<contentIndex>"`, because Pi's records name no
/// message.
fn text(current: Option<u64>, update: &Value) -> Projected {
    let Some(message) = current else {
        return Projected::other();
    };
    let Some(index) = update["contentIndex"].as_u64() else {
        return Projected::other();
    };
    let (text, update) = match update["type"].as_str() {
        Some("text_delta") => (update["delta"].as_str(), TextUpdate::Delta),
        Some("text_end") => (update["content"].as_str(), TextUpdate::Replace),
        _ => return Projected::other(),
    };
    let Some(text) = text else {
        return Projected::other();
    };
    Projected {
        kind: EventKind::Text {
            text: text.to_owned(),
            update,
            phase: TextPhase::Unknown,
        },
        item_id: Some(format!("{message}:{index}")),
        request_id: None,
    }
}

fn publish(
    shared: &Shared,
    record: &Record,
    projected: Projected,
    response: Option<Response>,
    dialog: Option<Dialog>,
) -> Result<(), Failure> {
    // No session while it can have changed: a record of another session must never carry
    // the bound one's ID. Read here, after the record's own effect: a response that settles
    // the identity is itself the bound session's.
    let session_id = {
        let state = lock(&shared.state);
        let confirmed = !state.identity_unconfirmed();
        state.snapshot.session_id.clone().filter(|_| confirmed)
    };
    let native_method = record.frame["type"].as_str().unwrap_or_default().to_owned();
    let portable = EventV1 {
        context: EventContext {
            provider: Provider::Pi,
            generation: shared.generation,
            seq: record.seq,
            session_id,
            turn_id: None,
            item_id: projected.item_id,
            request_id: projected.request_id.map(RequestId::String),
        },
        native_method,
        kind: projected.kind,
    };
    let retain = shared.native_events == NativeEvents::Retain;
    let kept = if retain || dialog.is_some() {
        record.bytes
    } else {
        0
    };
    // The IDs that a response and a dialog token own, beside the projection's copy.
    let ids =
        response.as_ref().map_or(0, |r| r.id.len()) + dialog.as_ref().map_or(0, |d| d.id.len());
    let bytes = kept
        .saturating_add(portable.retained_bytes())
        .saturating_add(ids);
    let event = Event {
        portable,
        native: retain.then(|| Arc::clone(&record.frame)),
        response,
        dialog,
    };
    if shared.events.push(event, bytes) {
        Ok(())
    } else {
        Err(Failure::ConsumerLagged)
    }
}

#[cfg(test)]
mod tests;
