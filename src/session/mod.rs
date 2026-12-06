//! One code path for every profile with a native adapter (`session` feature).
//!
//! [`Session`] drives Codex app-server, ACP, Claude stream-json and Pi's RPC mode through
//! the [`codex`], [`acp`], [`claude`] and [`pi`] adapters,
//! chosen by the profile's [`AgentProfile::rpc_protocol`](crate::agent::AgentProfile::rpc_protocol)
//! or given with a prepared spawn. It performs the handshake, reports readiness once,
//! marks the event that ends each turn, turns approvals into one single-use token, and
//! gives Pi's extension dialogs a token of their own. The adapters keep their own
//! semantics and limits; [`Session::native`] reaches them.
//!
//! ```no_run
//! use std::time::{Duration, Instant};
//! use agent_link::agent::ProfileRegistry;
//! use agent_link::session::{Session, SessionSpec};
//!
//! let profile = ProfileRegistry::builtin().get("codex").expect("built-in");
//! let (session, mut events) = Session::spawn(SessionSpec::from_profile(profile, "/path/to/project"))?;
//! let soon = || Instant::now() + Duration::from_secs(120);
//! // Without reading events meanwhile: see Lifecycle for an ACP resume that loads history.
//! session.ready().wait_until(soon()).expect("handshake finished")?;
//! session.send("Summarise the README", soon())?;
//! while let Some(event) = events.recv_until(soon()) {
//!     if let Some(reply) = event.reply() {
//!         print!("{}", reply.text); // each reply item's text once, on every protocol
//!     }
//!     if let Some(approval) = &event.approval {
//!         approval.deny()?;
//!     }
//!     if let Some(dialog) = &event.dialog {
//!         dialog.cancel()?; // a question from a Pi extension; never an approval
//!     }
//!     if event.turn_end.is_some() {
//!         break; // `send` is admitted again.
//!     }
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Lifecycle
//!
//! [`Session::spawn`] checks the spec, starts the child and returns at once. A
//! short-lived helper thread sends the handshake: Codex `initialize`, then
//! `thread/start` or `thread/resume`; ACP `initialize`, then `session/new`,
//! `session/resume` or `session/load`; Claude `initialize`; Pi `get_state`, whose
//! response binds the session's identity. It waits only on request
//! tickets, so it finishes whether or not events are read, and reading events never
//! waits for it. [`Session::ready`] reports the result once: the session's protocol and
//! native ID, or why it failed. The thread exits then, or as soon as the session closes.
//!
//! Events still queue during the handshake within the adapter's event budget, so read
//! them: an ACP `session/load` that replays more history than that budget holds before
//! its response ends the connection with [`SessionFailure::ConsumerLagged`].
//!
//! # Turns
//!
//! [`Session::send`] starts one turn and never queues: before readiness it returns
//! [`SessionError::NotReady`], and until the turn's end is received it returns
//! [`SessionError::Busy`]. Each admitted send ends in exactly one event with
//! [`SessionEvent::turn_end`], or the event stream closes with [`Session::failure`] set.
//! A turn that the agent refuses before doing anything ends with [`TurnEnd::rejected`];
//! a Pi refusal never does, because Pi's extensions can act before it. Nothing is resent.
//!
//! Claude's `result` ends the turn of the user messages that it names. The facade gives
//! each message a random UUID, and takes a result that names user messages as its turn's
//! end only if that UUID is among them. A result that names none, as older Claude versions
//! write them all, ends the turn by its place in the stream alone: the first one that
//! Claude can have sent after it read the message.
//!
//! The deadline of `send` means the same on every protocol: it bounds the agent's
//! acknowledgement of the turn, never the turn, and missing it ends the connection. That's
//! Codex's `turn/start` response, Pi's `prompt` response, and the write of Claude's
//! message (Claude doesn't answer it) with, for a resumed session, Claude's report of its
//! ID. ACP has no acknowledgement: its `session/prompt` response is the turn's end. So the
//! spec's turn timeout ([`SessionSpec::with_turn_timeout`], 1 hour by default) bounds that
//! request instead, and missing it ends the connection. Nothing bounds a Codex, Claude or
//! Pi turn after its acknowledgement. **A Pi extension can ask a question before Pi
//! acknowledges the prompt**, and Pi waits for its answer, so a host that shows dialogs to
//! a person needs a `send` deadline that leaves time for that person to answer.
//! [`Session::interrupt`] asks the agent to end a turn,
//! and [`Session::close`] ends the session. The deadline of `interrupt` means the same,
//! except for Pi, which answers an abort only once the run has settled: the turn timeout
//! bounds that answer instead.
//!
//! # Reply text
//!
//! [`SessionEvent::reply`] gives the text that an event adds to its reply item, the same
//! way on every protocol: appending it from every event gives each item's text exactly
//! once, as it streams, and a new [`ReplyItem`] starts a new block. The facade reconciles
//! Codex's deltas with its snapshots, Pi's deltas with each block's whole text, and
//! Claude's partial deltas, if its launch asks for them, with its whole messages; it keeps
//! no text for that, only [`REPLY_ITEMS`] items' lengths and digests.
//! [`SessionEvent::portable`] keeps the protocol's own updates.
//!
//! # Threads and locks
//!
//! Each adapter keeps its dispatcher thread; the facade adds the helper thread above.
//! Only one case adds another short-lived one: a Pi prompt whose identity check (after a
//! handled prompt, or one whose disposition the adapter doesn't know) finds the adapter's
//! request budget full, which waits there for a slot instead of in the
//! receive. The facade's own lock is taken before an adapter's and never during blocking
//! I/O, a wait or a host callback; adapters never take it. Events are mapped as they are
//! received, so their order and bounds are the adapter's. Mapping a text event digests at
//! most that event's text under the lock.
//!
//! The facade's own follow-up requests (the handshake's second request, and that
//! identity check) wait for a slot in the adapter's request budget within their deadline,
//! so a budget of one request is enough for them. [`Session::send`] never waits: it
//! returns `Transport(Error::QueueFull)`, and the host can send again.
//!
//! # Approvals
//!
//! Approvals on the root session carry a [`SessionApproval`]; see its table for the native
//! decisions. [`ApprovalPolicy`] can answer them automatically instead, and the event
//! still arrives. **An unanswered request expires and ends the connection.**
//!
//! # Dialogs
//!
//! Pi has no approvals. Its extensions ask the user questions instead: `select`, `confirm`,
//! `input` and `editor` dialogs, which arrive in [`SessionEvent::dialog`] as a
//! [`SessionDialog`], never as an approval. They take typed answers or a cancellation, and
//! no policy ever confirms, selects or types anything: [`ApprovalPolicy::Surface`] leaves
//! them to the host, and the automatic policies cancel them at once. **An unanswered dialog
//! doesn't end the session**: the Pi adapter cancels it at its deadline (5 minutes by
//! default), and the run goes on.
//!
//! # Async
//!
//! With the `tokio` feature too, an async host awaits the same objects without blocking a
//! runtime thread: `ReadyTicket::wait_async`, `ReplyTicket::wait_async` and
//! `SessionEvents::recv` (example there), or `SessionEvents::poll_recv` for a
//! `futures::Stream` wrapper. None of them spawns a thread or a task: the adapters wake the
//! waiting task when a ticket settles, an event arrives or the stream closes. They read
//! the same tickets and the same adapter queue as the blocking calls, so order, event
//! budgets, terminal overflow, turn ends, reply text and automatic approval answers and
//! dialog cancellations don't change, and all of them are cancel-safe. [`Session::send`],
//! [`Session::interrupt`], approval and dialog answers only admit work, so they're fine on
//! a runtime thread too. There's no async
//! close: [`Session::close`] and Drop never block, because the adapters kill and reap the
//! child on their own threads.

mod approval;
mod dialog;
mod error;
mod event;
mod handshake;
mod reply;
mod spec;
#[cfg(test)]
mod tests;

pub use crate::agent::RpcProtocol;
pub use approval::{
    ApprovalPolicy, AutoAnswer, Decision, NativeApproval, ReplyOutcome, ReplyTicket,
    SessionApproval,
};
pub use dialog::{DialogKind, NativeDialog, SessionDialog};
pub use error::{SessionError, SessionFailure};
pub use event::{Scope, SessionEvent, TurnEnd};
pub use reply::{REPLY_ITEMS, ReplyItem, ReplyText};
pub use spec::{NativeEvents, SessionSpec, profile_launch};

use std::fmt;
use std::sync::{Arc, Mutex};
#[cfg(feature = "tokio")]
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};

use crate::SessionId;
use crate::acp::{self, AcpClient, AcpEvents};
use crate::claude::{self, ClaudeSession};
use crate::codex::{self, CodexAppServer, CodexEvents};
use crate::pi::{self, PiSession, PromptDisposition};
use crate::portable::{CompletionStatus, EventKind, EventV1, RequestId};
use crate::protocol::{Completion, lock};

use approval::auto_answer;
use reply::{Mode, Replies, Reply};

pub(super) enum Adapter {
    Codex(CodexAppServer),
    Acp(AcpClient),
    Claude(ClaudeSession),
    Pi(PiSession),
}

impl Adapter {
    fn failure(&self) -> Option<SessionFailure> {
        match self {
            Self::Codex(app) => app.failure().map(Into::into),
            Self::Acp(client) => client.failure().map(Into::into),
            Self::Claude(session) => claude_failure(session),
            Self::Pi(session) => session.failure().map(Into::into),
        }
    }

    fn close(&self) {
        match self {
            Self::Codex(app) => app.close(),
            Self::Acp(client) => client.close(),
            Self::Claude(session) => session.close(),
            Self::Pi(session) => session.close(),
        }
    }

    /// The native session that the adapter has bound, if any.
    fn root(&self) -> Option<String> {
        match self {
            Self::Codex(app) => app.snapshot().thread_id,
            Self::Acp(client) => client.snapshot().session_id,
            Self::Claude(session) => session.snapshot().session_id,
            Self::Pi(session) => session.snapshot().session_id,
        }
    }

    fn generation(&self) -> SessionId {
        match self {
            Self::Codex(app) => app.generation(),
            Self::Acp(client) => client.generation(),
            Self::Claude(session) => session.generation(),
            Self::Pi(session) => session.generation(),
        }
    }
}

/// Claude's failure with the transport detail that its adapter keeps.
fn claude_failure(session: &ClaudeSession) -> Option<SessionFailure> {
    let failure = session.failure()?;
    Some(error::claude_failure(failure, session.transport_error()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Starting,
    Ready,
    Closed,
}

/// The turn that `send` started, until the event that ends it is received.
enum Turn {
    /// The ticket identifies the turn even before its response event is consumed.
    CodexStarting(codex::RequestTicket),
    /// The turn ID retained once the response event has been consumed.
    CodexActive(String),
    /// The `session/prompt` request, whose response ends the turn. An error response is a
    /// refusal only if the agent sent nothing of its own while the request was
    /// outstanding, which the adapter records as it reads the agent's records.
    Acp { request: String },
    /// The next `result` that can be the message's. `sent` settles once the message is
    /// written: an interrupt admitted before that would overtake it on the control lane.
    /// `results` is the adapter's record of that result, made as it routes the result and
    /// before it publishes the event: the first one that Claude can have sent after it
    /// read the message, and that names the message's UUID, which the facade made up for
    /// it, or no message at all. An interrupt is admitted only until then.
    Claude {
        sent: claude::Ticket,
        results: Arc<claude::MessageResults>,
    },
    /// The `prompt` request; once its response says that a run started, that run's
    /// `agent_settled`. A handled prompt started no run, but an extension command can have
    /// switched sessions, and so can a prompt whose disposition the adapter doesn't know:
    /// `recheck` is then the `get_state` request whose response ends the turn, after the
    /// adapter has compared the identity, with the status in `checked`. That's `Failed`
    /// when Pi reported that a handled command's handler failed.
    Pi {
        request: String,
        started: bool,
        checked: CompletionStatus,
        recheck: Option<String>,
    },
}

struct State {
    phase: Phase,
    /// The first terminal reason that the facade saw. The adapter's own comes first.
    failure: Option<SessionFailure>,
    root: Option<String>,
    turn: Option<Turn>,
    /// `interrupt` was admitted during the current turn.
    interrupted: bool,
    /// How many turns have ended. An approval token is bound to the count at its
    /// arrival, so the end of its turn makes it stale on every protocol.
    epoch: u64,
    /// An ACP `session/load` request until its response is received.
    acp_load: Option<String>,
    /// The root session's reply text, as lengths and digests.
    replies: Replies,
}

impl State {
    /// The current turn has ended: `send` is admitted again, and its text is settled.
    fn end_turn(&mut self, status: CompletionStatus, rejected: bool) -> TurnEnd {
        self.turn = None;
        self.replies.clear();
        self.epoch = self.epoch.wrapping_add(1);
        TurnEnd {
            status,
            rejected,
            interrupt_requested: std::mem::take(&mut self.interrupted),
        }
    }
}

pub(super) struct Core {
    state: Mutex<State>,
    ready: Arc<Completion<Result<SessionInfo, SessionFailure>>>,
    protocol: RpcProtocol,
    approvals: ApprovalPolicy,
    resume: Option<String>,
    turn_timeout: Duration,
}

impl Core {
    fn closed(&self) -> bool {
        lock(&self.state).phase == Phase::Closed
    }

    /// The handshake succeeded: admits turns and settles readiness with `info`, unless a
    /// close or failure came first, which settles it instead.
    ///
    /// Readiness is decided under the lock that changes the phase. A `send` is admitted
    /// only once the phase is `Ready`, so a close that follows an admitted turn finds
    /// readiness already settled and can't report the handshake as failed. Waiting tasks
    /// are woken once the lock is released.
    fn make_ready(&self, info: SessionInfo) {
        let ready = {
            let mut state = lock(&self.state);
            let ready = state.phase == Phase::Starting && state.failure.is_none();
            if ready {
                state.phase = Phase::Ready;
                self.ready.set(Ok(info));
            }
            ready
        };
        if ready {
            self.ready.wake();
        }
    }

    /// Records the first terminal reason, preferring the adapter's own, then closes the
    /// adapter and settles readiness. Idempotent.
    fn fail(&self, adapter: &Adapter, failure: SessionFailure) {
        let failure = {
            let mut state = lock(&self.state);
            state.phase = Phase::Closed;
            state
                .failure
                .get_or_insert_with(|| adapter.failure().unwrap_or(failure))
                .clone()
        };
        adapter.close();
        self.ready.finish(Err(failure));
    }
}

/// What a finished handshake established.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SessionInfo {
    /// The native protocol.
    pub protocol: RpcProtocol,
    /// The native session ID (Codex thread, ACP session, Claude session or Pi session), for
    /// a later [`SessionSpec::with_resume`]. A new Claude session reports its ID with its
    /// first turn, so it's `None` here: read [`Session::session_id`] later.
    pub session_id: Option<String>,
}

impl fmt::Debug for SessionInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionInfo")
            .field("protocol", &self.protocol)
            .field("has_session_id", &self.session_id.is_some())
            .finish()
    }
}

/// The handshake's single outcome. Clones observe the same result.
#[derive(Clone)]
pub struct ReadyTicket(Arc<Completion<Result<SessionInfo, SessionFailure>>>);

impl fmt::Debug for ReadyTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ReadyTicket").field(&self.outcome()).finish()
    }
}

impl ReadyTicket {
    /// The sticky outcome, if the handshake has finished.
    pub fn outcome(&self) -> Option<Result<SessionInfo, SessionFailure>> {
        self.0.get().map(|outcome| (*outcome).clone())
    }

    /// Blocks until the outcome or `deadline`. `None` is a timeout, which cancels nothing:
    /// the startup timeout still applies. Use a blocking worker in async code, or
    /// `wait_async` (feature `tokio`).
    pub fn wait_until(&self, deadline: Instant) -> Option<Result<SessionInfo, SessionFailure>> {
        self.0
            .wait_until(deadline)
            .map(|outcome| (*outcome).clone())
    }

    /// The outcome, without blocking a thread (feature `tokio`): the handshake wakes the
    /// task when it settles. It always settles: by the handshake, the startup timeout
    /// ([`SessionSpec::with_startup_timeout`]), [`Session::close`] or Drop, so the future
    /// resolves by the end of the startup timeout at the latest. Once settled, every call
    /// returns the same outcome at once, and any number of tasks may wait, as on clones.
    ///
    /// Cancel-safe: dropping the future cancels nothing and loses nothing. It spawns
    /// nothing and keeps nothing alive but the ticket.
    #[cfg(feature = "tokio")]
    pub async fn wait_async(&self) -> Result<SessionInfo, SessionFailure> {
        (*self.0.settled().await).clone()
    }
}

/// A borrowed native adapter, from [`Session::native`].
#[non_exhaustive]
pub enum NativeSession<'a> {
    /// The Codex app-server connection.
    Codex(&'a CodexAppServer),
    /// The ACP connection.
    Acp(&'a AcpClient),
    /// The Claude stream-json session.
    Claude(&'a ClaudeSession),
    /// The Pi RPC session.
    Pi(&'a PiSession),
}

/// One native agent session over stdio. `Send + Sync`; no async runtime.
///
/// Drop and [`close`](Self::close) settle readiness and tear the child down
/// asynchronously, through the adapter. Event receivers never keep it alive.
pub struct Session {
    core: Arc<Core>,
    adapter: Arc<Adapter>,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("protocol", &self.core.protocol)
            .field("generation", &self.generation())
            .field("failure", &self.failure())
            .finish_non_exhaustive()
    }
}

impl Session {
    /// Checks `spec`, starts the child and its adapter, and starts the handshake on a
    /// helper thread. Returns without waiting for the agent: see [`ready`](Self::ready).
    ///
    /// # Errors
    ///
    /// Nothing has started for any of these:
    /// - [`SessionError::Unsupported`] for a profile that declares no protocol, such as
    ///   `cursor`.
    /// - [`SessionError::Transport`] for launch options that the profile refuses, launch
    ///   options with a prepared spawn, an empty resume ID, a zero startup or turn
    ///   timeout, an empty client name or version, an ACP folder that isn't absolute
    ///   UTF-8, invalid adapter limits, a Pi launch that chooses a session itself, a Pi
    ///   resume ID that Pi wouldn't read as one, and spawn failures.
    pub fn spawn(spec: SessionSpec) -> Result<(Self, SessionEvents), SessionError> {
        let now = Instant::now();
        let deadline = now
            .checked_add(spec.startup_timeout)
            .ok_or_else(|| invalid("session startup timeout is too long"))?;
        now.checked_add(spec.turn_timeout)
            .ok_or_else(|| invalid("session turn timeout is too long"))?;
        if spec.client_name.is_empty() || spec.client_version.is_empty() {
            return Err(invalid("session client name and version must not be empty"));
        }
        let approvals = spec.approvals;
        let turn_timeout = spec.turn_timeout;
        let resume = spec.resume.clone();
        let plan = handshake::Plan {
            client_name: spec.client_name.clone(),
            client_version: spec.client_version.clone(),
            resume: resume.clone(),
            cwd: None,
            deadline,
        };
        let native_events = spec.native_events;
        let (codex_limits, acp_limits, claude_limits, pi_limits) = (
            spec.codex_limits,
            spec.acp_limits,
            spec.claude_limits,
            spec.pi_limits,
        );
        let prepared = spec.prepare()?;
        let plan = handshake::Plan {
            cwd: prepared.cwd,
            ..plan
        };
        let retain = native_events == NativeEvents::Retain;
        let (adapter, receiver) = match prepared.protocol {
            RpcProtocol::CodexAppServer => {
                let options = codex::CodexOptions {
                    limits: codex_limits,
                    native_events: if retain {
                        codex::NativeEvents::Retain
                    } else {
                        codex::NativeEvents::Omit
                    },
                };
                let (app, events) = CodexAppServer::spawn_for_session(prepared.spawn, options)?;
                (Adapter::Codex(app), Receiver::Codex(events))
            }
            RpcProtocol::Acp => {
                let options = acp::AcpOptions {
                    limits: acp_limits,
                    native_events: if retain {
                        acp::NativeEvents::Retain
                    } else {
                        acp::NativeEvents::Omit
                    },
                };
                let (client, events) = AcpClient::spawn_with_options(prepared.spawn, options)?;
                (Adapter::Acp(client), Receiver::Acp(events))
            }
            RpcProtocol::ClaudeStreamJson => {
                let options = claude::Options {
                    limits: claude_limits,
                    native_events: if retain {
                        claude::NativeEvents::Retain
                    } else {
                        claude::NativeEvents::Omit
                    },
                };
                // Some sessions report their ID only with the first turn.
                let (session, events) = match &resume {
                    Some(id) => ClaudeSession::spawn_resumed(
                        prepared.spawn,
                        options,
                        id.clone(),
                        claude::ResumeCheck::AfterFirstInput,
                    )?,
                    None => ClaudeSession::spawn_with_options(prepared.spawn, options, None)?,
                };
                (Adapter::Claude(session), Receiver::Claude(events))
            }
            RpcProtocol::PiRpc => {
                let options = pi::Options {
                    limits: pi_limits,
                    native_events: if retain {
                        pi::NativeEvents::Retain
                    } else {
                        pi::NativeEvents::Omit
                    },
                };
                // `get_state` must then report exactly this ID.
                let (session, events) = match &resume {
                    Some(id) => PiSession::spawn_resumed(
                        prepared.spawn,
                        options,
                        pi::Resume::id(id.clone()),
                    )?,
                    None => PiSession::spawn(prepared.spawn, options)?,
                };
                (Adapter::Pi(session), Receiver::Pi(events))
            }
        };
        let core = Arc::new(Core {
            state: Mutex::new(State {
                phase: Phase::Starting,
                failure: None,
                root: None,
                turn: None,
                interrupted: false,
                epoch: 0,
                acp_load: None,
                replies: Replies::new(match prepared.protocol {
                    RpcProtocol::ClaudeStreamJson => Mode::Blocks,
                    RpcProtocol::CodexAppServer | RpcProtocol::Acp | RpcProtocol::PiRpc => {
                        Mode::Items
                    }
                }),
            }),
            ready: Completion::new(),
            protocol: prepared.protocol,
            approvals,
            resume,
            turn_timeout,
        });
        let adapter = Arc::new(adapter);
        let worker = (Arc::clone(&core), Arc::clone(&adapter));
        std::thread::Builder::new()
            .name(format!("agent-link-session-{}", adapter.generation()))
            .spawn(move || handshake::run(worker.0, worker.1, plan))
            .map_err(|e| {
                adapter.close();
                crate::Error::Spawn(format!("spawn session handshake: {e}"))
            })?;
        let events = SessionEvents {
            core: Arc::clone(&core),
            adapter: Arc::clone(&adapter),
            receiver,
        };
        Ok((Self { core, adapter }, events))
    }

    /// The native protocol.
    pub fn protocol(&self) -> RpcProtocol {
        self.core.protocol
    }

    /// The adapter's local transport generation; never a native session ID.
    pub fn generation(&self) -> SessionId {
        self.adapter.generation()
    }

    /// The handshake's outcome, once.
    pub fn ready(&self) -> ReadyTicket {
        ReadyTicket(Arc::clone(&self.core.ready))
    }

    /// The native session ID for a later resume, once the handshake has succeeded: the
    /// resumed ID, or the one that the agent reported. A new Claude session has one once
    /// Claude reports it, usually with its first turn. Pi saves a session's file only with
    /// its first message, so a Pi session without a turn can't be resumed. Still readable
    /// after a failure.
    pub fn session_id(&self) -> Option<String> {
        let state = lock(&self.core.state);
        if state.phase == Phase::Starting
            || matches!(self.core.ready.get().as_deref(), None | Some(Err(_)))
        {
            return None;
        }
        state
            .root
            .clone()
            .or_else(|| self.adapter.root())
            .or_else(|| self.core.resume.clone())
    }

    /// The sticky reason that the session ended, whether or not events were read: a
    /// handshake failure, the host's close, or the adapter's own failure.
    pub fn failure(&self) -> Option<SessionFailure> {
        let state = lock(&self.core.state);
        state.failure.clone().or_else(|| self.adapter.failure())
    }

    /// Starts one turn with `text`. Returns once the adapter has admitted it; the turn
    /// ends with an event that has [`SessionEvent::turn_end`].
    ///
    /// `deadline` bounds the agent's acknowledgement of the turn, never the turn itself,
    /// and missing it ends the connection with [`SessionFailure::DeadlineExceeded`]:
    ///
    /// - Codex: the `turn/start` response.
    /// - Pi: the `prompt` response, which says whether a run started; the run ends at its
    ///   `agent_settled`.
    /// - Claude: the write of the message, which Claude doesn't answer, and for a resumed
    ///   session also Claude's report of its ID
    ///   ([`with_resume`](SessionSpec::with_resume)). The message carries a random UUID of
    ///   the facade's, by which Claude's `result` names it.
    /// - ACP: nothing, because its `session/prompt` response ends the turn. The spec's
    ///   [turn timeout](SessionSpec::with_turn_timeout) bounds that request after admission.
    ///   The caller's deadline must still be in the future at admission.
    ///
    /// So a short deadline suits every protocol, **except a Pi session whose dialogs a
    /// person answers**: an extension's input handler or command can open a
    /// [dialog](SessionDialog) before Pi answers the prompt, and Pi answers only once it's
    /// resolved. If this deadline passes first, the session ends and the dialog's token
    /// becomes stale, although its own [deadline](SessionDialog::deadline) is later (5
    /// minutes by default). Leave time for the person's answer then, such as the dialog
    /// timeout ([`pi::Limits::dialog_timeout`](crate::pi::Limits)). The automatic
    /// [`ApprovalPolicy`] values cancel dialogs at once, so a short deadline suits them, as
    /// it does a host that answers dialogs without asking anyone. See the module's
    /// [turns](self#turns).
    ///
    /// # Errors
    ///
    /// Nothing is sent for any of these: [`SessionError::NotReady`] before the handshake
    /// has succeeded, [`SessionError::Busy`] until the previous turn's end has been received
    /// (or while a resumed Codex thread is still active), [`SessionError::Closed`] after
    /// the session has ended, and [`SessionError::Transport`] for empty or oversized text,
    /// an expired deadline (on every protocol), a full queue, or, for Claude, an OS that
    /// gives no randomness for the message's UUID.
    pub fn send(&self, text: &str, deadline: Instant) -> Result<(), SessionError> {
        if text.is_empty() {
            return Err(invalid("session message must not be empty"));
        }
        let mut state = lock(&self.core.state);
        if deadline <= Instant::now() {
            return Err(invalid("session deadline already expired"));
        }
        self.check_open(&state)?;
        if state.turn.is_some() {
            return Err(SessionError::Busy);
        }
        let turn = match &*self.adapter {
            Adapter::Codex(app) => Turn::CodexStarting(app.turn_start(text, deadline)?),
            Adapter::Acp(client) => {
                // The response is the turn's end, so it gets the turn's bound.
                let turn_deadline = Instant::now()
                    .checked_add(self.core.turn_timeout)
                    .ok_or_else(|| invalid("session turn timeout is too long"))?;
                Turn::Acp {
                    request: client
                        .prompt_before(text, deadline, turn_deadline)?
                        .id()
                        .to_owned(),
                }
            }
            Adapter::Claude(session) => {
                // Claude names it in the result of the turn that consumes the message.
                let uuid = message_uuid().map_err(SessionError::Transport)?;
                let (sent, results) = session
                    .send_after_results(text, &uuid, deadline)
                    .map_err(|e| self.claude_error(e))?;
                Turn::Claude { sent, results }
            }
            Adapter::Pi(session) => Turn::Pi {
                request: session.prompt(text, deadline)?.id().to_owned(),
                started: false,
                checked: CompletionStatus::Unknown,
                recheck: None,
            },
        };
        state.turn = Some(turn);
        state.interrupted = false;
        Ok(())
    }

    /// Asks the agent to stop the current turn: Codex `turn/interrupt` for the observed
    /// active turn, ACP `session/cancel` (which also cancels its pending permissions),
    /// Claude's `interrupt` control request and Pi's `abort`. The turn still ends with its
    /// own event, whose [`TurnEnd::interrupt_requested`] is then set on every protocol. Its
    /// status is the agent's: [`CompletionStatus::Interrupted`] for Codex (its
    /// `interrupted` status), ACP (its `cancelled` stop reason) and Pi (`agent_settled` with
    /// `aborted`), but an error result for Claude, which has no interrupted status:
    /// `Failed`, or `Unknown` for a result subtype that its adapter doesn't know. A turn can
    /// also complete or fail before the interrupt takes effect.
    ///
    /// `deadline` bounds the agent's acknowledgement, and missing it ends the connection:
    /// Codex's `turn/interrupt` response and Claude's control response. ACP's
    /// `session/cancel` is a notification, so it bounds the write. **Pi answers an abort
    /// only once the run has settled**, so a short `deadline` there would end a session
    /// whose run is stopping normally: `deadline` is checked at admission, and the spec's
    /// [turn timeout](SessionSpec::with_turn_timeout), from this call, bounds the abort's
    /// write and response instead. Missing that ends the connection with
    /// [`SessionFailure::DeadlineExceeded`].
    ///
    /// # Errors
    ///
    /// [`SessionError::NoActiveTurn`] if there's no turn to interrupt, or not yet: Codex
    /// needs its own `turn/start` response and the identified turn must still be active.
    /// A Codex thread that was active on resume can be interrupted by its observed turn ID.
    /// A resumed Claude session needs Claude to have reported its ID, and a Pi turn needs the run
    /// that its prompt started to be active (Pi's `started` response, then `agent_start`),
    /// so that the abort can't arrive before the run or stop a run that isn't this turn's,
    /// such as one that an extension started. The Pi adapter withdraws an unwritten abort
    /// in the step that records the run's end, so nothing is sent for an ended run; **once the
    /// abort is written, Pi stops whichever run is active when it reads it**, which can be
    /// an extension's if this turn's run settled in that time
    /// ([`PiSession::abort_run`](crate::pi::PiSession::abort_run)). An ACP
    /// or Claude turn needs its prompt to be written first, because those adapters write a
    /// cancel or control request ahead of queued messages: retry until it's admitted.
    /// ACP writes the admitted cancel ahead of every subsequent prompt.
    /// **Claude's interrupt names no turn either**, so a Claude turn has none to interrupt
    /// once its adapter has read the turn's result, even before you receive the event that
    /// ends it: an interrupt then would stop a later turn, such as a background task's.
    /// Once one is admitted, Claude stops whichever turn is active when it reads it.
    /// [`SessionError::Busy`] while a Codex interrupt is pending. Otherwise as for
    /// [`send`](Self::send).
    pub fn interrupt(&self, deadline: Instant) -> Result<(), SessionError> {
        let mut state = lock(&self.core.state);
        if deadline <= Instant::now() {
            return Err(invalid("session deadline already expired"));
        }
        self.check_open(&state)?;
        match &*self.adapter {
            Adapter::Codex(app) => {
                let expected = match &state.turn {
                    Some(Turn::CodexStarting(start)) => {
                        let outcome = start.outcome();
                        let Some(codex::RequestOutcome::Response(result)) = outcome.as_deref()
                        else {
                            return Err(SessionError::NoActiveTurn);
                        };
                        result
                            .pointer("/turn/id")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned)
                    }
                    Some(Turn::CodexActive(id)) => Some(id.clone()),
                    // A resumed thread can already have an active turn.
                    None => app.snapshot().active_turn,
                    _ => None,
                }
                .ok_or(SessionError::NoActiveTurn)?;
                app.turn_interrupt(&expected, deadline)?;
            }
            Adapter::Acp(client) => {
                let Some(Turn::Acp { request }) = &state.turn else {
                    return Err(SessionError::NoActiveTurn);
                };
                client
                    .cancel_prompt(request, deadline)
                    .map_err(|e| match e {
                        acp::AcpError::InvalidState => SessionError::NoActiveTurn,
                        e => e.into(),
                    })?;
            }
            Adapter::Claude(session) => {
                // Control requests are written ahead of messages: before the message is
                // on the wire, the interrupt would arrive first and stop nothing.
                let results = match &state.turn {
                    Some(Turn::Claude { sent, results })
                        if matches!(sent.outcome().as_deref(), Some(claude::Outcome::Written)) =>
                    {
                        results
                    }
                    _ => return Err(SessionError::NoActiveTurn),
                };
                // Claude's interrupt names no turn. Once the adapter has read this turn's
                // result, even if its event is still unread here, it would stop a later
                // turn, such as a background task's: the adapter refuses it then, under the
                // lock that it records the result under.
                session
                    .interrupt_turn(results, deadline)
                    .map_err(|e| match e {
                        // The resumed ID hasn't been checked yet, or the turn has ended. The
                        // deadline was checked.
                        crate::Error::InvalidInput(_) => SessionError::NoActiveTurn,
                        e => self.claude_error(e),
                    })?;
            }
            Adapter::Pi(session) => {
                let Some(Turn::Pi { request, .. }) = &state.turn else {
                    return Err(SessionError::NoActiveTurn);
                };
                // Pi answers only once the run has settled, so `deadline` can't bound it
                // without ending a run that is stopping normally.
                let settled = Instant::now()
                    .checked_add(self.core.turn_timeout)
                    .ok_or_else(|| invalid("session turn timeout is too long"))?;
                // Only the run that this turn's prompt started. Pi's abort names no run,
                // so it would stop one that an extension started while this prompt is
                // still unanswered or refused; and before the run's `agent_start`, it
                // would be answered at once and the run would start anyway. The adapter
                // checks the run with the admission, and withdraws the abort if the run
                // ends before it is written.
                session
                    .abort_run_before(request, deadline, settled)
                    .map_err(|e| match e {
                        pi::PiError::InvalidState => SessionError::NoActiveTurn,
                        e => e.into(),
                    })?;
            }
        }
        // Only for a turn that `send` started; a resumed Codex thread's isn't one.
        state.interrupted |= state.turn.is_some();
        Ok(())
    }

    /// Ends the session: settles readiness with [`SessionFailure::Closed`] if the
    /// handshake hasn't finished, settles the adapter's tickets, and tears the child down
    /// asynchronously. The event stream closes after its queued events. Idempotent; Drop
    /// does the same. It cancels no remote work explicitly.
    pub fn close(&self) {
        self.core.fail(&self.adapter, SessionFailure::Closed);
    }

    /// The native adapter, for what the facade doesn't cover: snapshots, native outcomes,
    /// model or mode settings, steering. **Using it bypasses the facade's state:** a turn
    /// started or ended there isn't tracked here, so `send` can be refused or a turn end
    /// can be missed. Closing it ends the session.
    pub fn native(&self) -> NativeSession<'_> {
        match &*self.adapter {
            Adapter::Codex(app) => NativeSession::Codex(app),
            Adapter::Acp(client) => NativeSession::Acp(client),
            Adapter::Claude(session) => NativeSession::Claude(session),
            Adapter::Pi(session) => NativeSession::Pi(session),
        }
    }

    fn check_open(&self, state: &State) -> Result<(), SessionError> {
        if let Some(failure) = state.failure.clone().or_else(|| self.adapter.failure()) {
            return Err(SessionError::Closed(failure));
        }
        if state.phase != Phase::Ready {
            return Err(SessionError::NotReady);
        }
        Ok(())
    }

    /// Claude's adapter says `Closed` both for a failed session and for closed input.
    fn claude_error(&self, error: crate::Error) -> SessionError {
        match (error, self.adapter.failure()) {
            (crate::Error::Closed, Some(failure)) => SessionError::Closed(failure),
            (error, _) => SessionError::Transport(error),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

enum Receiver {
    Codex(CodexEvents),
    Acp(AcpEvents),
    Claude(claude::Events),
    Pi(pi::Events),
}

/// The session's single event consumer, in arrival order.
///
/// Read it promptly: the adapter's event budget bounds what waits here, and a full queue
/// ends the connection ([`SessionFailure::ConsumerLagged`], or
/// [`SessionFailure::Overloaded`] for Claude). A turn ends only when its turn-end event
/// is received. Dropping the receiver makes the next event end the connection the same
/// way; it never keeps the session alive or delays its teardown.
pub struct SessionEvents {
    core: Arc<Core>,
    adapter: Arc<Adapter>,
    receiver: Receiver,
}

impl fmt::Debug for SessionEvents {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionEvents")
            .field("protocol", &self.core.protocol)
            .finish_non_exhaustive()
    }
}

impl SessionEvents {
    /// Waits until an event, the end of the stream or `deadline`. `None` is a timeout or
    /// the end of the stream: read [`Session::failure`] to tell them apart. Under an
    /// automatic [`ApprovalPolicy`] the approval is answered, and a dialog cancelled, before
    /// the event is returned.
    ///
    /// Receiving takes `&mut self`, as the async receives do: taking an event and applying
    /// it to the turn state are two steps, so there's one consumer at a time.
    pub fn recv_until(&mut self, deadline: Instant) -> Option<SessionEvent> {
        loop {
            let event = match &self.receiver {
                Receiver::Codex(events) => self.codex(events.recv_until(deadline)?),
                Receiver::Acp(events) => self.acp(events.recv_queued_until(deadline)?),
                Receiver::Claude(events) => self.claude(events.recv_until(deadline)?),
                Receiver::Pi(events) => self.pi(events.recv_until(deadline)?),
            };
            // Hidden: a Codex `turn/start` response that ends nothing.
            if let Some(event) = event {
                return Some(self.answered(event));
            }
        }
    }

    /// The next event, without blocking a thread (feature `tokio`). `None` is the end of
    /// the stream: the session ended (read [`Session::failure`] for why) and every event
    /// queued before that was read. There's no timeout; wrap it in one of your own.
    ///
    /// The same receive as [`recv_until`](Self::recv_until): the same adapter queue, so
    /// the same order, event budget and terminal overflow, the same turn ends, and an
    /// automatic [`ApprovalPolicy`] answers (or cancels a dialog) before the event is
    /// returned. It spawns nothing and occupies no thread while it waits: the adapter wakes
    /// the task when an event arrives or the stream closes. Mapping an event takes only the
    /// facade's and the adapter's short locks, and an automatic answer is only admitted,
    /// not waited for, so the polling thread never waits on the agent.
    ///
    /// **Cancel-safe:** an event is taken from the queue only in the poll that returns
    /// it, so dropping the future (a `select!` branch that lost, a timeout) loses no
    /// event; the next receive gets it. The future borrows the receiver and nothing else,
    /// so it never keeps the session or its child alive: [`Session::close`] or Drop ends
    /// a pending receive with the queued events, then `None`.
    ///
    /// `&mut self` keeps one consumer: a host that shares the receiver uses
    /// [`recv_until`](Self::recv_until) on a blocking worker instead.
    ///
    /// ```no_run
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// use std::time::{Duration, Instant};
    /// use agent_link::agent::ProfileRegistry;
    /// use agent_link::session::{Session, SessionSpec};
    ///
    /// let profile = ProfileRegistry::builtin().get("codex").expect("built-in");
    /// let (session, mut events) =
    ///     Session::spawn(SessionSpec::from_profile(profile, "/path/to/project"))?;
    /// session.ready().wait_async().await?;
    /// // `send` waits only for the turn's acknowledgement, never for the turn.
    /// session.send("Summarise the README", Instant::now() + Duration::from_secs(30))?;
    /// while let Some(event) = events.recv().await {
    ///     if let Some(reply) = event.reply() {
    ///         print!("{}", reply.text);
    ///     }
    ///     if let Some(approval) = &event.approval {
    ///         approval.deny()?.wait_async().await;
    ///     }
    ///     if let Some(dialog) = &event.dialog {
    ///         dialog.cancel()?.wait_async().await;
    ///     }
    ///     if event.turn_end.is_some() {
    ///         break; // `send` is admitted again.
    ///     }
    /// }
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(feature = "tokio")]
    pub async fn recv(&mut self) -> Option<SessionEvent> {
        std::future::poll_fn(|cx| self.poll_recv(cx)).await
    }

    /// The polling form of [`recv`](Self::recv) (feature `tokio`), for a host that
    /// implements `futures::Stream` on a wrapper of its own: `Ready(Some(event))` in
    /// arrival order, `Ready(None)` at the end of the stream, and `Pending` after
    /// registering `cx`'s waker, which the next event or the end of the stream wakes.
    /// Only the latest poll's waker is kept. Every `Ready(None)` after the end is final.
    ///
    /// It never blocks and takes an event only when it returns it, as `recv` does.
    #[cfg(feature = "tokio")]
    pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<SessionEvent>> {
        loop {
            let event = match &self.receiver {
                Receiver::Codex(events) => {
                    ready!(events.queue().poll_recv(cx)).map(|event| self.codex(event))
                }
                Receiver::Acp(events) => {
                    ready!(events.queue().poll_recv(cx)).map(|event| self.acp(event))
                }
                Receiver::Claude(events) => {
                    ready!(events.queue().poll_recv(cx)).map(|event| self.claude(event))
                }
                Receiver::Pi(events) => {
                    ready!(events.queue().poll_recv(cx)).map(|event| self.pi(event))
                }
            };
            match event {
                None => return Poll::Ready(None),
                // Hidden: a Codex `turn/start` response that ends nothing.
                Some(None) => {}
                Some(Some(event)) => return Poll::Ready(Some(self.answered(event))),
            }
        }
    }

    /// Answers the event's approval, and cancels its dialog, under an automatic policy.
    fn answered(&self, mut event: SessionEvent) -> SessionEvent {
        if let Some(approval) = &mut event.approval {
            let epoch = lock(&self.core.state).epoch;
            approval.bind(Arc::clone(&self.core), epoch);
        }
        if let Some(approval) = &event.approval {
            event.auto_answer = auto_answer(approval, self.core.approvals);
        }
        if let Some(dialog) = &event.dialog {
            if self.core.approvals.decision().is_some() {
                event.auto_cancel = Some(dialog.cancel());
            }
        }
        event
    }

    fn codex(&self, event: codex::CodexEvent) -> Option<SessionEvent> {
        let mut state = lock(&self.core.state);
        let (scope, known) = self.scope(&mut state, &event.portable);
        let mut end = None;
        if let Some(response) = &event.turn_start {
            if let Some(Turn::CodexStarting(start)) = &state.turn {
                if is_request(&event.portable, start.id()) {
                    if response.rejected {
                        end = Some(REJECTED);
                    } else if let Some(status) = response.terminal {
                        end = Some((status, false));
                    } else if let Some(id) = &event.portable.context.turn_id {
                        state.turn = Some(Turn::CodexActive(id.clone()));
                    }
                }
            }
            // Not an end: hidden, as the plain adapter hides every response.
            end?;
        } else if let (EventKind::TurnCompleted { status }, Scope::Root) =
            (&event.portable.kind, scope)
        {
            if let Some(Turn::CodexActive(id)) = &state.turn {
                if event.portable.context.turn_id.as_ref() == Some(id) {
                    end = Some((*status, false));
                }
            }
        }
        let reply = match (scope, known) {
            (Scope::Root, true) => reply(&mut state.replies, &event.portable),
            _ => None,
        };
        let turn_end = end.map(|(status, rejected)| state.end_turn(status, rejected));
        drop(state);
        let approval = event.approval.map(NativeApproval::Codex);
        Some(session_event(
            event.portable,
            event.native,
            approval,
            Facts {
                scope,
                replayed: false,
                turn_end,
                reply,
            },
        ))
    }

    fn acp(&self, queued: acp::QueuedEvent) -> Option<SessionEvent> {
        let acp::QueuedEvent { event, response } = queued;
        let mut state = lock(&self.core.state);
        let (scope, known) = self.scope(&mut state, &event.portable);
        let method = event.portable.native_method.as_str();
        let replayed = state.acp_load.is_some() && method == "session/update";
        // Only a response: the agent numbers its own requests separately, so one of them
        // can carry the method and ID of a request that this client has outstanding.
        if response
            && method == "session/load"
            && state
                .acp_load
                .as_ref()
                .is_some_and(|load| is_request(&event.portable, load))
        {
            state.acp_load = None;
        }
        let mut end = None;
        if let (Some(Turn::Acp { request }), Adapter::Acp(client)) = (&state.turn, &*self.adapter) {
            if response && method == "session/prompt" && is_request(&event.portable, request) {
                end = Some(match &event.portable.kind {
                    EventKind::TurnCompleted { status } => (*status, false),
                    // Only a native error response has no stop reason. The request stays
                    // open for the whole turn, so the error refused the turn only if the
                    // agent sent nothing of its own first. The adapter recorded that as
                    // it read the agent's records: an update that was already queued when
                    // the turn was sent, and is only read now, isn't the turn's.
                    _ => (CompletionStatus::Failed, !client.prompt_was_active(request)),
                });
            }
        }
        let reply = match (scope, known && !replayed, &event.portable.kind) {
            (Scope::Root, true, EventKind::Text { .. }) => {
                reply(&mut state.replies, &event.portable)
            }
            // A tool call, or a permission request for one, between message chunks.
            (Scope::Root, true, _) if event.portable.context.item_id.is_some() => {
                state.replies.boundary();
                None
            }
            _ => None,
        };
        let turn_end = end.map(|(status, rejected)| state.end_turn(status, rejected));
        drop(state);
        let approval = event.permission.map(NativeApproval::Acp);
        Some(session_event(
            event.portable,
            event.native,
            approval,
            Facts {
                scope,
                replayed,
                turn_end,
                reply,
            },
        ))
    }

    fn claude(&self, event: claude::Event) -> Option<SessionEvent> {
        let mut state = lock(&self.core.state);
        let (scope, known) = self.scope(&mut state, &event.portable);
        let reply = match (scope, known) {
            (Scope::Root, true) => reply(&mut state.replies, &event.portable),
            _ => None,
        };
        let mut turn_end = None;
        if let (EventKind::TurnCompleted { status }, Some(Turn::Claude { results, .. })) =
            (&event.portable.kind, &state.turn)
        {
            // The adapter decided as it routed the result, before it published it. A
            // result that it read before it admitted this turn's message, or that the
            // transport had read before its writer took the message (such as a background
            // task's, only read here now), isn't this turn's end. Nor is a later one that
            // names other user messages, or none of a list: the result of a turn that was
            // running when Claude read the message, such as a background task's, or of one
            // that an interrupt stopped before the message's own. A result without names is
            // an older Claude's, or a turn's that no client message started: only its place
            // in the stream is known.
            if results.answer() == Some(event.portable.context.seq) {
                let status = *status;
                turn_end = Some(state.end_turn(status, false));
            }
        }
        drop(state);
        let approval = event.approval.map(NativeApproval::Claude);
        Some(session_event(
            event.portable,
            event.native.map(Arc::new),
            approval,
            Facts {
                scope,
                replayed: false,
                turn_end,
                reply,
            },
        ))
    }

    /// Asks Pi for its state after a prompt that can have switched sessions; the adapter
    /// compares the identity.
    /// It never waits: the caller holds the facade lock, possibly on a runtime thread.
    fn pi_identity_check(&self) -> Recheck {
        let Adapter::Pi(session) = &*self.adapter else {
            return Recheck::Refused;
        };
        let Some(deadline) = Instant::now().checked_add(self.core.turn_timeout) else {
            return Recheck::Refused;
        };
        match session.get_state(deadline) {
            Ok(ticket) => Recheck::Admitted(ticket.id().to_owned()),
            // The prompt that was just answered can still hold the only request slot.
            Err(pi::PiError::Transport(crate::Error::QueueFull)) => Recheck::Full(deadline),
            Err(_) => Recheck::Refused,
        }
    }

    /// Leaves the identity check to a short-lived thread that waits for a request slot.
    /// `false` if the thread couldn't start.
    fn pi_recheck_later(&self, deadline: Instant) -> bool {
        let worker = (Arc::clone(&self.core), Arc::clone(&self.adapter));
        std::thread::Builder::new()
            .name(format!("agent-link-session-{}", self.adapter.generation()))
            .spawn(move || handshake::pi_recheck(&worker.0, &worker.1, deadline))
            .is_ok()
    }

    fn pi(&self, event: pi::Event) -> Option<SessionEvent> {
        let mut state = lock(&self.core.state);
        let (scope, known) = self.scope(&mut state, &event.portable);
        let mut end = None;
        let mut broken = false;
        let mut later = None;
        match (&mut state.turn, &event.response) {
            (
                Some(Turn::Pi {
                    request,
                    started,
                    checked,
                    recheck,
                }),
                Some(response),
            ) if response.id == *request => {
                // The status that the turn ends with once `get_state` has shown the same
                // identity, for a prompt that can have run an extension command.
                let mut check = None;
                end = match (response.success, response.disposition) {
                    // Refused, and no run started. Never `rejected`, which says that
                    // nothing happened: Pi runs extensions' input handlers before it
                    // checks the model, its credentials and the active run, so a handler
                    // can have asked a question or acted before the refusal.
                    (false, _) => Some((CompletionStatus::Failed, false)),
                    (true, Some(PromptDisposition::Started)) => {
                        *started = true;
                        None
                    }
                    // An extension command or input handler consumed it: no run started.
                    // Pi answers a command whose handler failed as handled too. A failure
                    // that can be another prompt's leaves the status unknown; that needs
                    // a prompt sent beside this turn's, through the native adapter.
                    (true, Some(PromptDisposition::Handled)) => {
                        check = Some(match response.command_failure {
                            pi::CommandFailure::Reported => CompletionStatus::Failed,
                            pi::CommandFailure::Indeterminate => CompletionStatus::Unknown,
                            _ => CompletionStatus::Completed,
                        });
                        None
                    }
                    // Queued into a run that this turn didn't start: never read as
                    // started, and no command ran.
                    (true, Some(PromptDisposition::Queued)) => {
                        Some((CompletionStatus::Unknown, false))
                    }
                    // A disposition that the adapter doesn't know: never read as started,
                    // and nothing shows that no command ran.
                    (true, _) => {
                        check = Some(CompletionStatus::Unknown);
                        None
                    }
                };
                // The command can have switched sessions, so the turn ends only once
                // `get_state` has shown the same identity. Until then the adapter's events
                // name no session, and none is the root's reply.
                if let Some(status) = check {
                    *checked = status;
                    match self.pi_identity_check() {
                        Recheck::Admitted(id) => *recheck = Some(id),
                        Recheck::Full(deadline) => later = Some(deadline),
                        Recheck::Refused => broken = true,
                    }
                }
            }
            (
                Some(Turn::Pi {
                    recheck: Some(check),
                    checked,
                    ..
                }),
                Some(response),
            ) if response.id == *check => {
                // A changed identity never gets here: the adapter fails the session first.
                if response.success {
                    end = Some((*checked, false));
                } else {
                    broken = true;
                }
            }
            (Some(Turn::Pi { started: true, .. }), None) => {
                if let EventKind::TurnCompleted { status } = &event.portable.kind {
                    end = Some((*status, false));
                }
            }
            _ => {}
        }
        let reply = match (scope, known) {
            (Scope::Root, true) => reply(&mut state.replies, &event.portable),
            _ => None,
        };
        let turn_end = end.map(|(status, rejected)| state.end_turn(status, rejected));
        drop(state);
        if let Some(deadline) = later {
            broken = !self.pi_recheck_later(deadline);
        }
        if broken {
            // The session's identity can't be confirmed, so nothing more may be sent to it.
            self.core.fail(&self.adapter, SessionFailure::Protocol);
        }
        let mut mapped = session_event(
            event.portable,
            event.native,
            None,
            Facts {
                scope,
                replayed: false,
                turn_end,
                reply,
            },
        );
        mapped.dialog = event
            .dialog
            .map(|dialog| SessionDialog::new(NativeDialog::Pi(dialog)));
        Some(mapped)
    }

    /// The event's scope, and whether it's known. Another thread only if the event names
    /// a session and the root is known to differ. An event that names a session before a
    /// new Codex thread or ACP session is bound stays `Root`, but unknown: it can be
    /// another thread's, so it gives no reply text. Nor does a Pi event that names no
    /// session: its adapter names the bound one unless an extension command can have
    /// switched sessions, and such an event can be the other session's.
    fn scope(&self, state: &mut State, portable: &EventV1) -> (Scope, bool) {
        let Some(id) = &portable.context.session_id else {
            return (Scope::Root, self.core.protocol != RpcProtocol::PiRpc);
        };
        // A bound root never changes: each adapter refuses a second session.
        if state.root.is_none() {
            state.root = self.adapter.root();
        }
        // Until then, a resumed session's root can only be the one asked for.
        match state.root.as_ref().or(self.core.resume.as_ref()) {
            Some(root) if root != id => (Scope::Other, true),
            Some(_) => (Scope::Root, true),
            // Claude's and Pi's events are always the root's: see `Scope`.
            None => {
                let single = matches!(
                    self.core.protocol,
                    RpcProtocol::ClaudeStreamJson | RpcProtocol::PiRpc
                );
                (Scope::Root, single)
            }
        }
    }
}

impl Drop for SessionEvents {
    fn drop(&mut self) {
        // Codex's and Pi's receivers close their queues themselves when dropped.
        match &self.receiver {
            Receiver::Codex(_) | Receiver::Pi(_) => {}
            Receiver::Acp(events) => events.close(),
            Receiver::Claude(events) => events.close(),
        }
    }
}

fn is_request(portable: &EventV1, id: &str) -> bool {
    matches!(&portable.context.request_id, Some(RequestId::String(seen)) if seen == id)
}

/// A turn that the agent refused: it never started.
const REJECTED: (CompletionStatus, bool) = (CompletionStatus::Failed, true);

/// How the identity check of a Pi prompt that can have run a command was admitted.
enum Recheck {
    /// The `get_state` request's ID.
    Admitted(String),
    /// The request budget is full: ask again until this deadline.
    Full(Instant),
    Refused,
}

/// What a root, live text event adds to its reply item.
fn reply(replies: &mut Replies, portable: &EventV1) -> Option<Reply> {
    let EventKind::Text {
        text,
        update,
        phase,
    } = &portable.kind
    else {
        return None;
    };
    replies.text(portable.context.item_id.as_deref(), text, *update, *phase)
}

/// The facade's facts about one event.
struct Facts {
    scope: Scope,
    replayed: bool,
    turn_end: Option<TurnEnd>,
    reply: Option<Reply>,
}

fn session_event(
    portable: EventV1,
    native: Option<Arc<serde_json::Value>>,
    approval: Option<NativeApproval>,
    facts: Facts,
) -> SessionEvent {
    SessionEvent {
        portable,
        native,
        approval: approval.map(SessionApproval::new),
        auto_answer: None,
        dialog: None,
        auto_cancel: None,
        scope: facts.scope,
        replayed: facts.replayed,
        turn_end: facts.turn_end,
        reply: facts.reply,
    }
}

/// A random (version 4) UUID for one Claude user message, as Claude's own clients send:
/// Claude names it in the result of the turn that consumes the message. From the OS, so
/// that it's also new to a resumed conversation, whose earlier messages Claude knows.
fn message_uuid() -> crate::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| crate::Error::Io {
        context: "OS randomness for a Claude message's UUID".into(),
        source: std::io::Error::other(e.to_string()),
    })?;
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let hex = |range: std::ops::Range<usize>| -> String {
        bytes[range].iter().map(|b| format!("{b:02x}")).collect()
    };
    Ok([hex(0..4), hex(4..6), hex(6..8), hex(8..10), hex(10..16)].join("-"))
}

fn invalid(message: &str) -> SessionError {
    SessionError::Transport(crate::Error::InvalidInput(message.into()))
}
