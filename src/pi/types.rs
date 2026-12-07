//! Public values of the Pi adapter: budgets, outcomes, tickets, events and dialogs.
use std::fmt;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::Shared;
use crate::SessionId;
use crate::portable::{CompletionStatus, EventV1};
use crate::protocol::{Completion, Queue};
use crate::rpc::{RpcTransportError, RpcWriteOutcome};

/// Retention of native records in events. Ticket outcomes, snapshots and dialog requests
/// don't depend on it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum NativeEvents {
    /// Keep each event's decoded record, including fields that aren't projected (default).
    #[default]
    Retain,
    /// Keep only the portable projection. A dialog still carries its whole request.
    Omit,
}

/// Spawn options. No host callback, automatic dialog policy or reconnection is installed.
///
/// Start from [`Options::default`] and set the public fields.
#[derive(Clone, Copy, Debug, Default)]
#[non_exhaustive]
pub struct Options {
    /// Finite budgets, checked before anything starts.
    pub limits: Limits,
    /// Whether events keep their native records.
    pub native_events: NativeEvents,
}

/// Finite adapter budgets: library policy, not limits of Pi's protocol.
///
/// Byte budgets count serialized records and the strings that the adapter keeps beside
/// them. Each is checked before anything is queued or spawned; see
/// [`PiSession::spawn`](super::PiSession::spawn) for the rules. Start from
/// [`Limits::default`] and set the public fields.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct Limits {
    /// Largest record in either direction, including its newline. Pi's `agent_end` carries
    /// every message of its run, so a long run needs a large frame. Default: 16 MiB.
    pub max_frame_bytes: usize,
    /// Prompts and state requests awaiting their write or response. Default: 16.
    pub pending_requests: usize,
    /// Their serialized bytes. Default: 32 MiB.
    pub pending_bytes: usize,
    /// Aborts and host dialog replies awaiting their write
    /// or response. Separate from ordinary requests, so they are never queued behind them.
    /// Default: 8.
    pub control_capacity: usize,
    /// Their serialized bytes. Default: 32 MiB.
    pub control_bytes: usize,
    /// Unanswered dialogs, including expiry cancellations awaiting their write. Another one fails the session with [`Failure::Overloaded`].
    /// Default: 8.
    pub dialogs: usize,
    /// Serialized bytes of unanswered dialog requests and their IDs once more. On expiry,
    /// the cancellation uses this budget until its write finishes.
    /// Default: 16 MiB.
    pub dialog_bytes: usize,
    /// How long the host has to answer a dialog, from its arrival; Pi's own shorter
    /// `timeout` wins. After it, the adapter cancels the dialog. Default: 5 minutes.
    pub dialog_timeout: Duration,
    /// Write deadline of a dialog reply, including an automatic cancellation. Default:
    /// 10 seconds.
    pub control_timeout: Duration,
    /// Unread events. Pi sends one record per streamed text fragment. Default: 256.
    pub events: usize,
    /// Serialized bytes of unread events, including projected text and every copy of an
    /// ID that an event holds, such as a dialog's in its token. At least
    /// [`max_frame_bytes`](Self::max_frame_bytes). Default: 64 MiB.
    pub event_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_frame_bytes: 16 * 1024 * 1024,
            pending_requests: 16,
            pending_bytes: 32 * 1024 * 1024,
            control_capacity: 8,
            control_bytes: 32 * 1024 * 1024,
            dialogs: 8,
            dialog_bytes: 16 * 1024 * 1024,
            dialog_timeout: Duration::from_secs(300),
            control_timeout: Duration::from_secs(10),
            events: 256,
            event_bytes: 64 * 1024 * 1024,
        }
    }
}

/// Why the session ended. Sticky and readable whether or not events were read.
///
/// Messages and `Debug` hold no prompt, argument, stderr or Pi text.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Failure {
    /// The host closed or dropped the session.
    #[error("Pi session closed")]
    Closed,
    /// Pi ended its output or exited.
    #[error("Pi connection reached EOF")]
    Eof,
    /// The transport failed, for example on an oversized or invalid UTF-8 record. Never
    /// [`RpcTransportError::WriteDeadlineExceeded`]: a write that missed its deadline is
    /// [`Self::DeadlineExceeded`].
    #[error("Pi transport failed: {0}")]
    Transport(RpcTransportError),
    /// A write couldn't be handed to the transport.
    #[error("Pi write failed")]
    WriteFailed,
    /// A request wasn't written and answered by its absolute deadline, whether the
    /// adapter or the transport's own deadline worker noticed first. Whether Pi acted on
    /// it is unknown.
    #[error("Pi request deadline exceeded")]
    DeadlineExceeded,
    /// Events weren't read in time, or their receiver was closed.
    #[error("Pi event consumer lagged or disconnected")]
    ConsumerLagged,
    /// Too many unanswered dialogs, or an automatic dialog cancellation couldn't be queued.
    #[error("Pi adapter capacity exhausted")]
    Overloaded,
    /// An invalid record: not a JSON object, a response without an ID (such as Pi's parse
    /// error), a response that doesn't match its command, or an invalid dialog request.
    #[error("invalid Pi protocol message")]
    Protocol,
    /// `get_state` reported another session than the one resumed or first observed. Pi
    /// announces no session change in RPC mode, so the session can't be trusted any more.
    #[error("Pi reported a different session")]
    SessionMismatch,
}

/// A local refusal: nothing was sent and nothing is retried.
///
/// Messages and `Debug` hold no prompt, argument, stderr or Pi text.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PiError {
    /// Input validation or a full budget ([`crate::Error::QueueFull`]). After Pi's input
    /// closed, [`crate::Error::Closed`] while its remaining output is still read; the
    /// session fails soon after.
    #[error(transparent)]
    Transport(#[from] crate::Error),
    /// The session has ended, for this reason.
    #[error("Pi session is closed: {0}")]
    Closed(Failure),
    /// A resumed session's identity hasn't been confirmed by `get_state` yet, or the run
    /// that [`abort_run`](super::PiSession::abort_run) names isn't active.
    #[error("operation is invalid in the current Pi state")]
    InvalidState,
    /// The dialog was answered, cancelled, expired, or belongs to an ended session.
    #[error("Pi dialog is no longer pending")]
    StaleDialog,
    /// The dialog doesn't take this answer: another kind of dialog, or an option it doesn't
    /// offer. The token wasn't used and stays valid.
    #[error("Pi dialog does not take this answer")]
    InvalidAnswer,
}

/// What a request ended with. A response is never resent, and neither is an unknown
/// outcome. `Debug` leaves out the records.
#[derive(Clone)]
#[non_exhaustive]
pub enum Outcome {
    /// Pi answered with `success: true`. The whole `response` record, including `data`.
    /// For a prompt, this means accepted, queued or handled, not finished: see
    /// [`Outcome::disposition`].
    Response(Arc<Value>),
    /// Pi answered with `success: false`: it refused the command. The whole record,
    /// including Pi's `error` text. No run started for a refused prompt, but extensions'
    /// input handlers can have run before the refusal
    /// ([`PiSession::prompt`](super::PiSession::prompt)), so don't send it again as if
    /// nothing had happened.
    CommandError(Arc<Value>),
    /// A dialog reply was written and flushed. Pi sends nothing back, so this doesn't show
    /// that the dialog was still waiting for it.
    Written,
    /// No byte of the request was written.
    NotSent(Failure),
    /// An [`abort_run`](super::PiSession::abort_run) whose run had ended before the abort
    /// was written. Nothing was sent, and the session goes on.
    RunEnded,
    /// No response arrived. Pi may have received and acted on the request.
    OutcomeUnknown {
        /// Why observation ended.
        failure: Failure,
        /// The write's last receipt, if it finished.
        write: Option<RpcWriteOutcome>,
    },
}

impl Outcome {
    /// What Pi did with a prompt, from its successful response. `None` for any other
    /// outcome or command.
    pub fn disposition(&self) -> Option<PromptDisposition> {
        match self {
            Self::Response(record) if record["command"] == "prompt" => {
                Some(PromptDisposition::from_data(&record["data"]))
            }
            _ => None,
        }
    }
}

impl fmt::Debug for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Response(_) => f.write_str("Response(<redacted>)"),
            Self::CommandError(_) => f.write_str("CommandError(<redacted>)"),
            Self::Written => f.write_str("Written"),
            Self::RunEnded => f.write_str("RunEnded"),
            Self::NotSent(failure) => f.debug_tuple("NotSent").field(failure).finish(),
            Self::OutcomeUnknown { failure, write } => f
                .debug_struct("OutcomeUnknown")
                .field("failure", failure)
                .field("write", write)
                .finish(),
        }
    }
}

/// What Pi did with an accepted prompt (`data.disposition` of its response).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PromptDisposition {
    /// A run started for it: wait for its [`TurnCompleted`](crate::portable::EventKind::TurnCompleted).
    Started,
    /// Queued into a running run. This adapter never asks for that, so Pi shouldn't report it.
    Queued,
    /// An extension command or input handler consumed it. No run started for it. A command
    /// whose handler failed is reported this way too: see [`Response::command_failure`].
    Handled,
    /// Missing, or a value this adapter doesn't know. Never read as started, and treated
    /// as possibly handled: the events after it name no session until a `get_state`
    /// matches again ([`Event::portable`]).
    Unknown,
}

impl PromptDisposition {
    pub(super) fn from_data(data: &Value) -> Self {
        match data["disposition"].as_str() {
            Some("started") => Self::Started,
            Some("queued") => Self::Queued,
            Some("handled") => Self::Handled,
            _ => Self::Unknown,
        }
    }
}

/// A request that this adapter sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Command {
    /// `prompt`.
    Prompt,
    /// `abort`.
    Abort,
    /// `get_state`.
    GetState,
}

impl Command {
    /// The command's `type` on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prompt => "prompt",
            Self::Abort => "abort",
            Self::GetState => "get_state",
        }
    }
}

/// A response to one of this session's requests, as published in the event stream after
/// its ticket settled.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Response {
    /// The request's ID, which this adapter chose.
    pub id: String,
    /// The request.
    pub command: Command,
    /// Pi's `success`.
    pub success: bool,
    /// For a successful prompt, what Pi did with it.
    pub disposition: Option<PromptDisposition>,
    /// For a prompt that an extension command handled ([`PromptDisposition::Handled`]):
    /// whether Pi reported that the command's handler failed. Pi 1.8.0 still answers such a
    /// prompt as handled. [`CommandFailure::None`] for every other response.
    pub command_failure: CommandFailure,
}

/// Whether Pi reported a failed extension command for a handled prompt.
///
/// Pi reports the failure in an `extension_error` record for `command`, before the
/// prompt's response. That record names no request, so it is attributed by what was on the
/// wire when it arrived: the prompts that were written and not yet answered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum CommandFailure {
    /// No such record arrived while this prompt was unanswered. It doesn't prove that the
    /// command did what it should.
    #[default]
    None,
    /// One arrived while this was the only unanswered prompt, so it was this prompt's.
    Reported,
    /// One arrived while several prompts were unanswered, this one among them: the failed
    /// command can be this prompt's or another's. Send one prompt at a time to avoid it.
    Indeterminate,
}

/// A request's completion. Dropping it cancels nothing; it settles whether or not events
/// are read. `Debug` shows only the outcome: a dialog reply's ID is Pi's.
#[derive(Clone)]
pub struct Ticket {
    pub(super) id: String,
    pub(super) completion: Arc<Completion<Outcome>>,
}

impl Ticket {
    /// The request's ID, which this adapter chose; for a dialog reply, the dialog's ID.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The outcome, if settled.
    pub fn outcome(&self) -> Option<Arc<Outcome>> {
        self.completion.get()
    }

    /// Waits until the outcome or `deadline`. Timing out cancels nothing; the request's
    /// own deadline still applies.
    pub fn wait_until(&self, deadline: Instant) -> Option<Arc<Outcome>> {
        self.completion.wait_until(deadline)
    }

    /// The completion, for the session facade's async tickets.
    #[cfg(all(feature = "session", feature = "tokio"))]
    pub(crate) fn completion(&self) -> &Completion<Outcome> {
        &self.completion
    }
}

impl fmt::Debug for Ticket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ticket")
            .field("outcome", &self.outcome())
            .finish_non_exhaustive()
    }
}

/// The session's current state. Changes are stored before their event is published, and
/// before a response's ticket settles. No `Debug`: it holds a file path.
#[derive(Clone, Default)]
#[non_exhaustive]
pub struct Snapshot {
    /// Sticky terminal reason.
    pub failure: Option<Failure>,
    /// Pi's session ID, from the first successful `get_state`. For a resumed session, only
    /// once it matched. Every later `get_state` must report it again. It stays while an
    /// extension command can have switched sessions; events name no session then
    /// ([`Event::portable`]).
    pub session_id: Option<String>,
    /// Pi's session file, as `get_state` reported it with the ID. `None` without a file,
    /// for example with `--no-session`.
    pub session_file: Option<String>,
    /// A run is active: an `agent_start` arrived since the last `agent_settled`.
    pub running: bool,
    /// The ID of the prompt request ([`Ticket::id`]) that started the active run: Pi
    /// answered it as [`PromptDisposition::Started`], and the run's `agent_start`
    /// followed. `None` while idle, and for a run that something else started, such as an
    /// extension.
    pub run_prompt: Option<String>,
    /// How the last run settled.
    pub last_settled: Option<CompletionStatus>,
    /// Unanswered dialogs.
    pub dialogs: usize,
    /// Dialogs whose time ran out, on Pi's side or this adapter's.
    pub expired_dialogs: u64,
}

/// One record from Pi, in arrival order. It holds Pi's text, so it has no `Debug`.
#[non_exhaustive]
pub struct Event {
    /// The conservative projection.
    ///
    /// Its context names the bound session ([`Snapshot::session_id`]) only while that's
    /// known to be the session that Pi is in. **It names none while a prompt is on its way
    /// or unanswered, or after a prompt that Pi answered as
    /// [`Handled`](PromptDisposition::Handled) or with an
    /// [`Unknown`](PromptDisposition::Unknown) disposition, until a `get_state` that was
    /// sent after that response matches:** an extension command can switch sessions
    /// before Pi answers its prompt, and what Pi sends meanwhile, text included, can be the
    /// other session's. A mismatch then ends the session with
    /// [`Failure::SessionMismatch`]. **Never save such an event under the bound session's
    /// ID.** A `get_state` that was already on its way when that response arrived settles
    /// nothing, because Pi can have answered it before the command switched. So after such
    /// a prompt, send `get_state` once its response has arrived.
    pub portable: EventV1,
    /// The decoded record, unless [`NativeEvents::Omit`].
    pub native: Option<Arc<Value>>,
    /// For a response to this session's request.
    pub response: Option<Response>,
    /// For a dialog request that waits for an answer.
    pub dialog: Option<Dialog>,
}

/// The single consumer of a session's events. Dropping it doesn't cancel anything, but the
/// next event then fails the session with [`Failure::ConsumerLagged`].
pub struct Events(pub(super) Arc<Queue<Event>>);

impl Events {
    /// Waits until an event, the end of the stream or `deadline`. `None` means a timeout
    /// or the end; [`PiSession::failure`](super::PiSession::failure) tells them apart.
    pub fn recv_until(&self, deadline: Instant) -> Option<Event> {
        self.0.recv_until(deadline)
    }

    /// The queue, for the session facade's async receive.
    #[cfg(all(feature = "session", feature = "tokio"))]
    pub(crate) fn queue(&self) -> &Queue<Event> {
        &self.0
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// The kind of a dialog that waits for an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DialogKind {
    /// Choose one of `options`: [`Dialog::select`].
    Select,
    /// Yes or no: [`Dialog::confirm`].
    Confirm,
    /// One line of text: [`Dialog::answer`].
    Input,
    /// Multi-line text: [`Dialog::answer`].
    Editor,
}

/// A single-use answer to one extension dialog (`extension_ui_request`).
///
/// Clones share it: the first accepted answer uses it up. Its meaning is the extension's,
/// so nothing is inferred from its title or options, and it is never answered on the
/// host's behalf except by [`cancel`](Self::cancel)'s reply when its time runs out.
/// `Debug` shows only its kind: its ID and request are Pi's.
#[derive(Clone)]
pub struct Dialog {
    pub(super) shared: Weak<Shared>,
    pub(super) id: String,
    pub(super) nonce: u64,
    pub(super) kind: DialogKind,
    pub(super) deadline: Instant,
    pub(super) origin: (SessionId, u64),
    pub(super) request: Arc<Value>,
}

impl Dialog {
    /// The kind of answer it takes.
    pub fn kind(&self) -> DialogKind {
        self.kind
    }

    /// Pi's ID for the dialog.
    pub fn request_id(&self) -> &str {
        &self.id
    }

    /// The whole request, including its title, options, message, placeholder or prefill.
    pub fn request(&self) -> &Value {
        &self.request
    }

    /// When the token stops working: the earlier of Pi's `timeout` and
    /// [`Limits::dialog_timeout`], from the dialog's arrival.
    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// The session generation and record sequence that carried the dialog.
    pub fn origin(&self) -> (SessionId, u64) {
        self.origin
    }

    /// Chooses `option`, which must equal one of a select dialog's options.
    pub fn select(&self, option: &str) -> Result<Ticket, PiError> {
        self.reply(super::Answer::Select(option))
    }

    /// Answers a confirm dialog.
    pub fn confirm(&self, confirmed: bool) -> Result<Ticket, PiError> {
        self.reply(super::Answer::Confirm(confirmed))
    }

    /// Answers an input or editor dialog with `text`.
    pub fn answer(&self, text: &str) -> Result<Ticket, PiError> {
        self.reply(super::Answer::Text(text))
    }

    /// Dismisses any dialog. Pi gives the extension its default: nothing, or `false` for a
    /// confirm dialog.
    pub fn cancel(&self) -> Result<Ticket, PiError> {
        self.reply(super::Answer::Cancel)
    }

    fn reply(&self, answer: super::Answer<'_>) -> Result<Ticket, PiError> {
        let shared = self.shared.upgrade().ok_or(PiError::StaleDialog)?;
        shared.reply(&self.id, self.nonce, answer)
    }
}

impl fmt::Debug for Dialog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dialog")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// The session to resume, for [`PiSession::spawn_resumed`](super::PiSession::spawn_resumed).
/// `Debug` leaves out the session ID and the file's path, which are launch arguments.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Resume {
    pub(super) session_id: String,
    pub(super) session_file: Option<String>,
}

impl Resume {
    /// By ID, from Pi's session folder: Pi opens a session with exactly this ID in the
    /// working folder's project, or one whose ID starts with it. The adapter accepts only
    /// the exact ID.
    pub fn id(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            session_file: None,
        }
    }

    /// By file, with the ID that it must hold. `path` must be absolute and spelled as Pi
    /// reported it ([`Snapshot::session_file`]): it is compared as text.
    pub fn file(session_id: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            session_file: Some(path.into()),
        }
    }

    /// The session ID that `get_state` must report.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// The session file that `get_state` must report, if resuming by file.
    pub fn session_file(&self) -> Option<&str> {
        self.session_file.as_deref()
    }
}

impl fmt::Debug for Resume {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Resume")
            .field("by_file", &self.session_file.is_some())
            .finish_non_exhaustive()
    }
}
