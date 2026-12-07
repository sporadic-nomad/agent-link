//! [`AgentTerminal`]: a [`Terminal`] with an agent controller on top — launch, the startup
//! gate (dialog steering, readiness, the overlay flag), activity, state events, and
//! message delivery.

use std::fmt;
use std::sync::{Arc, Mutex};

use super::state::Controller;
use super::{Activity, TicketId};
use crate::Terminal;
use crate::error::Result;

#[cfg(feature = "turns")]
mod observation;
mod queue;
mod spawn;
mod spec;
#[cfg(all(unix, test))]
mod tests;

pub use spec::AgentSpec;

/// Where the agent is, as [`Event::AgentState`](crate::Event::AgentState) reports it with
/// [`blocking`](AgentTerminal::blocking).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AgentState {
    /// No agent runs: nothing launched yet (or no profile), or it left the foreground.
    ShellOnly,
    /// Launched; waiting for the startup to settle.
    Starting,
    /// A startup dialog is on screen: being answered, or left to the user (by the profile,
    /// no key for it, steering off, its key budget used up, or the trust window over). Never
    /// `Ready` while it is there; one left to the user keeps this state — with `blocking`
    /// lifted once the startup settled, so the user can answer it — until it leaves the
    /// screen, or a waiting delivery finds the shell back in front (the agent exited from
    /// it): `ShellOnly`. With steering on, a dialog that the profile leaves to the user
    /// ([`AgentProfile::leaves_dialog_to_user`](crate::agent::AgentProfile::leaves_dialog_to_user)) can also be found only in the raw output.
    /// It then keeps this state until the composer or another dialog appears.
    TrustPrompt,
    /// Safe for programmatic input.
    Ready,
    /// The session ended.
    Exited,
}

/// A PTY session running an agent CLI, with a controller that watches its screen.
///
/// - [`spawn`](Self::spawn) starts the session (shell or direct child) with its screen
///   model on. A direct child with a profile *is* the agent: the startup gate is armed at
///   once. In a shell, [`launch`](Self::launch) types the profile's launch line.
/// - The startup gate answers recognised startup dialogs (bounded keys, a trust window),
///   decides when the agent is ready for programmatic input, and sets
///   [`blocking`](Self::blocking) while the host should mask the terminal.
/// - [`activity`](Self::activity) follows the agent's title spinner and progress reports
///   (a heuristic; only a reset under the opt-in
///   [`Timing::reset_turn_wait`](crate::agent::Timing::reset_turn_wait) waits on it).
/// - Changes arrive as [`Event::AgentState`](crate::Event::AgentState) and [`Event::Activity`](crate::Event::Activity) on every receiver
///   (also those from [`Terminal::subscribe`] / [`Terminal::attach`]), after every event the
///   controller had received when it changed — its own receiver is served last. The
///   screen may be ahead of the monitor; reactions wait for their source output before
///   publication. The starting values
///   are not sent — read them with [`state`](Self::state) and [`activity`](Self::activity).
///   Without a profile none are sent.
/// - [`send`](Self::send) delivers messages one at a time (see there), and so do
///   [`reset`](Self::reset) and [`reset_and_send`](Self::reset_and_send); each ends on its
///   [`Ticket`](crate::agent::Ticket). Admitted work normally also publishes [`Event::Delivery`](crate::Event::Delivery); immediate
///   admission refusals do not. A delivery with a handshake asks the host
///   first ([`Event::CommitPoint`](crate::Event::CommitPoint), answered with [`confirm`](Self::confirm)).
/// - Two crate threads per terminal: `agent-link-monitor-<id>` and `agent-link-jobs-<id>`
///   (deliveries). Calls never wait on them or on the agent; publishing happens on the
///   monitor, so a full receiver stalls the controller (and the session), never the
///   caller.
///   The internal monitor queue retains at most 1,024 events, each with at most 8 KiB
///   of payload. Overflow logs an error and permanently disables automation for this
///   session; pending deliveries abort `NotConnected`, and new deliveries are refused
///   immediately without an event. Raw terminal events continue. A blocked host callback
///   can delay its thread and delivery events until it returns; tickets remain authoritative.
/// - Dropping it resolves every outstanding ticket as `Aborted(Disposed)`, stops event
///   publication and tears down the underlying [`Terminal`]. Final [`Event::Delivery`](crate::Event::Delivery)
///   events are best effort: omitted if an earlier publication is in flight or a receiver
///   is full. Tickets remain authoritative, including when a running job is inside a host
///   callback. Teardown never waits for receiver capacity. Process cleanup still blocks
///   (see [`Terminal`]); use `kill_async` from async code. No crate thread is joined.
pub struct AgentTerminal {
    term: Terminal,
    pub(super) ctl: Arc<Controller>,
    #[cfg(all(unix, any(test, feature = "turns")))]
    turns: Option<super::turns::Slot>,
    /// What best-effort ambient attachments read their context from.
    #[cfg(feature = "turns")]
    pub(super) ambient: Arc<super::turns::ambient::Base>,
    /// Serializes ticket assignment through enqueue, without holding the state lock.
    pub(super) queueing: Mutex<()>,
    // Dropped after the terminal; never run filesystem cleanup under controller locks.
    #[cfg(feature = "tools")]
    _tools: Option<crate::tools::ToolAttachment>,
}

impl AgentTerminal {
    /// Starts the agent in the session's shell: arms the startup gate (the state is
    /// [`AgentState::Starting`] when this returns) and types the launch line with the
    /// shell's line terminator (`\n`, or `\r` for `cmd.exe`, where a bare LF does not
    /// complete a line) — in a POSIX shell after the keys that kill its input line
    /// ([`ShellKind::clear_line`](super::ShellKind::clear_line)), so a single line left there (an unsubmitted paste, a
    /// draft) never runs with it. Whatever is in front of the terminal gets the line — call
    /// it once per shell, not while an agent runs.
    ///
    /// With the shell in front (the foreground, read now) a Ctrl-C goes first — once the
    /// crate has typed anything into this session (a launch line, a paste; before that the
    /// shell may still be reading its startup files, which a SIGINT would cut short): one
    /// line kill leaves the earlier lines of a multi-line buffer in zsh, which would run
    /// with the launch line, and the terminal flushes input the shell has not read yet. A
    /// draft the user left on the shell's line is discarded and `$?` changes (130 in zsh
    /// and bash 5). The line then follows once the shell took the Ctrl-C (its answer and
    /// 150 ms of quiet, at most 1 s: a shell handling an interrupt can drop input that
    /// arrives meanwhile) — typed by a crate thread, after this call returned. Right after
    /// a Ctrl-C of the crate's own that the shell is still handling (a delivery that found
    /// the shell before its Enter) the new one waits until that one settled: two in one
    /// handling made bash 3.2 drop the line's first character. The same goes for every
    /// launch line the crate types for a delivery. The startup it armed restarts when the
    /// held line is typed. What is held back (the line; that later Ctrl-C) is written only
    /// if the shell still owns the terminal then and the host submitted no line to it
    /// since; otherwise the launch is dropped — nothing more typed, state
    /// [`AgentState::ShellOnly`] — so a program the user started meanwhile gets neither a
    /// SIGINT nor the launch line.
    ///
    /// The screen the line is typed over is remembered: the startup gate (and a delivery's
    /// dialog and lull checks) read only the rows drawn since, so the last agent's frame
    /// left there — ready composer, a dialog — never reads as this one's. With the shell in
    /// front the agent's program is expected too: the first program other than the shell
    /// seen owning the terminal afterwards (unix: its process group) is the one deliveries
    /// type into — unless a line the host submitted to the shell came first
    /// ([`send`](Self::send) explains why).
    ///
    /// No-op without a profile, and for a direct child (it already is the agent).
    /// [`Error::Closed`](crate::Error::Closed) once the session ended; a write error (the
    /// Ctrl-C's, when the line is held back).
    pub fn launch(&self) -> Result<()> {
        self.ctl.launch()
    }

    /// The host's answer to [`Event::CommitPoint`](crate::Event::CommitPoint) for `ticket` (a delivery sent with
    /// [`Revalidate::Handshake`](super::Revalidate::Handshake)): `proceed` pastes, `false` ends the delivery
    /// [`AbortReason::Revalidate`](super::AbortReason::Revalidate). Ignored (a `debug`
    /// line) when that delivery does not await an answer — an unknown or finished ticket,
    /// an answer after the timeout, a second answer. Never waits.
    pub fn confirm(&self, ticket: TicketId, proceed: bool) {
        self.ctl.confirm(ticket, proceed);
    }

    /// Writes Ctrl-C (`\x03`): the terminal turns it into `SIGINT` for whatever is in
    /// front — the agent (most interrupt their turn; some exit), or the shell. Like the
    /// crate's own Ctrl-C, a launch line typed right after it (a relaunch, a send's launch)
    /// waits until the shell took it. Changes no state: a delivery finds out who is in front
    /// by reading the foreground. [`Error::Closed`](crate::Error::Closed) once the session
    /// is gone.
    pub fn interrupt(&self) -> Result<()> {
        self.ctl.host_interrupt()
    }

    /// The agent's state now.
    pub fn state(&self) -> AgentState {
        self.ctl.read(|st| st.agent_state())
    }

    /// Whether the host should mask the terminal (a loading overlay): set while the agent
    /// starts, lifted when its startup first settles, set again while a dialog is steered.
    /// Lifted after monitor failure, queue overflow, or session teardown.
    pub fn blocking(&self) -> bool {
        self.ctl.read(|st| st.blocking())
    }

    /// The agent's activity now.
    pub fn activity(&self) -> Activity {
        self.ctl.read(|st| st.activity.state())
    }

    /// [`state`](Self::state), [`blocking`](Self::blocking) and
    /// [`activity`](Self::activity) read together under one lock as a consistent snapshot.
    /// This call does not synchronize with event receivers: events received afterward
    /// may describe older transitions that were queued or awaiting publication.
    ///
    /// To display current status, subscribe before taking the initial snapshot, then use
    /// state and activity events as prompts to read `status()` again instead of applying
    /// their potentially older values over the snapshot.
    pub fn status(&self) -> (AgentState, bool, Activity) {
        self.ctl
            .read(|st| (st.agent_state(), st.blocking(), st.activity.state()))
    }

    /// The underlying session (write, resize, foreground, screen, subscribe, …).
    pub fn terminal(&self) -> &Terminal {
        &self.term
    }

    #[cfg(all(unix, any(test, feature = "turns")))]
    pub(super) fn turn_claim(&self) -> Option<&super::turns::Claim> {
        self.turns.as_ref().map(|slot| slot.claim.as_ref())
    }

    #[cfg(all(unix, any(test, feature = "turns")))]
    pub(super) fn attach_turns(
        &self,
        source: impl super::turns::Source,
        parser: impl super::turns::Parser,
        options: super::turns::Options,
    ) -> std::result::Result<super::turns::TurnReceiver, super::turns::AttachError> {
        self.turns
            .as_ref()
            .ok_or(super::turns::AttachError::NoLaunch)?
            .attach(&self.ctl, source, parser, options)
    }
}

impl Drop for AgentTerminal {
    fn drop(&mut self) {
        // Resolve tickets and close event publication without waiting for consumers;
        // then `term` drops and kills/reaps the session.
        self.ctl.dispose();
    }
}

impl fmt::Debug for AgentTerminal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentTerminal")
            .field("term", &self.term)
            .field("profile", &self.ctl.cfg.profile_id)
            .field("state", &self.state())
            .finish_non_exhaustive()
    }
}
