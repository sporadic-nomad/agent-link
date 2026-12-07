//! Message delivery admission: [`send`](AgentTerminal::send), the resets, and the
//! bounded queue they share.

use super::AgentTerminal;
use crate::agent::controller::{Job, MessageJob};
use crate::agent::delivery::{self, Resolver};
use crate::agent::state::Controller;
use crate::agent::{
    AbortReason, DeliveryOutcome, SendOptions, ShellFallback, Ticket, TicketId, UnreadableComposer,
};

impl AgentTerminal {
    /// Attempts to queue `text` and returns its [`Ticket`] at once. Admitted deliveries
    /// normally also publish [`Event::Delivery`](crate::Event::Delivery) (without a profile too); immediate
    /// admission refusals do not. Deliveries run one at a time in ticket order, each to
    /// its end, so every message owns its Enter.
    ///
    /// Admission checks raw text size before copying or sanitizing it and reserves bytes
    /// and a job slot before any launch. Limits include running jobs and delivery events
    /// still waiting to publish. [`AbortReason::InputTooLarge`] and
    /// [`AbortReason::QueueFull`] resolve immediately **without an `Event::Delivery`**;
    /// nothing is queued or launched. Drain event receivers to release capacity.
    /// A closed session or failed monitor similarly refuses new work as
    /// [`AbortReason::NotConnected`] without queueing an event.
    ///
    /// A delivery waits until the agent is ready (a startup dialog left to the user keeps it
    /// waiting — until the agent leaves: the shell back in front ends the wait, though the
    /// dialog may stay on screen; readiness is read only from what the agent drew since its
    /// launch line), then checks that the agent, not the shell, owns the terminal — every send,
    /// a paste-only one too, before the lull, again right before the paste and right
    /// before every Enter. With the shell in front before the paste it launches the agent
    /// once more and starts over; if the shell is still there it takes the shell fallback
    /// (`opts.on_shell`). It waits for a lull in the output, checks the screen for a
    /// dialog, pastes the text as one bracketed paste (no newline), and for a submit writes the
    /// Enter only after observing the pasted text. Fresh, stable evidence that the text
    /// left a readable composer verifies submission. Silence, unrelated output and an
    /// unreadable composer end
    /// [`AbortReason::SubmitUnverified`](crate::agent::AbortReason::SubmitUnverified), possibly
    /// before Enter. Retries are disabled by default; opting into them can submit twice
    /// if the agent accepts input before redrawing its composer. An unverified outcome
    /// must not be automatically resent. If the host relaunches before the agent paste
    /// is queued, delivery repeats its readiness, foreground and commit-point checks.
    /// After the paste, shell cleanup checks the launch before queueing Ctrl-C and
    /// before marking the agent gone. Only the explicit opt-in
    /// [`SendOptions::unreadable_composer`] lets a composer the profile cannot read get
    /// one Enter without composer evidence, ending
    /// [`AbortReason::UnverifiedEnter`](crate::agent::AbortReason::UnverifiedEnter) — never
    /// `Delivered`. An exact reset command gets the longer reset
    /// verification window and at most one Enter. Only [`reset`](Self::reset) and
    /// [`reset_and_send`](Self::reset_and_send) check the agent's response for refusal.
    ///
    /// A question recognized by [`AgentProfile::question_dialog`](crate::agent::AgentProfile::question_dialog) at the commit point
    /// stops even a paste-only send with [`AbortReason::DialogBlocking`]. A match after
    /// the paste stops the next Enter and rechecks foreground ownership. The agent in
    /// front gives `DialogBlocking`. A shell that took back the terminal gets Ctrl-C to
    /// clear the inherited draft and the ticket reports [`AbortReason::ShellOnly`].
    /// Other or unknown owners give [`AbortReason::ForegroundUnproven`]. Inspect the
    /// session before resending because the paste and an earlier Enter attempt may have
    /// reached the agent. The screen and foreground can change between a check and a write.
    ///
    /// **The text never runs as a shell command** where the crate can tell the shell owns
    /// the terminal (an exact foreground answer, or a heuristic one under
    /// [`ForegroundPolicy::AcceptHeuristic`](crate::agent::ForegroundPolicy::AcceptHeuristic)): the shell fallback leaves only a single line,
    /// without Enter
    /// ([`DeliveryOutcome::PastedUnsubmitted`](crate::agent::DeliveryOutcome::PastedUnsubmitted)),
    /// on a fresh input line (a Ctrl-C first, once the crate typed into the session: a
    /// draft or the last such line is discarded, a line editor in vi mode starts it in
    /// insert mode) — as a bracketed paste where the shell turned that on after the Ctrl-C,
    /// else typed as is (bash 3.2 reads the paste marker's ESC as a key) — and every launch
    /// line the crate types later clears that line first (a Ctrl-C, see
    /// [`launch`](Self::launch), then the line kill); a multi-line text, a `cmd.exe` line
    /// with a launch line still to come, and
    /// [`ShellFallback::Fail`](crate::agent::ShellFallback::Fail) end
    /// [`AbortReason::ShellOnly`](crate::agent::AbortReason::ShellOnly) with nothing typed. The
    /// shell in front right before an Enter (the agent left after the paste) gets no Enter:
    /// its input line is interrupted (Ctrl-C, discarding a paste that landed there) and the
    /// delivery ends `ShellOnly`; so does a multi-line paste without submit that the shell
    /// holds once it settled (read then: an agent leaves only once the input is there).
    ///
    /// **Nor is it typed into another program**: a program other than the shell in front
    /// gets the text — and an Enter — only when it is the agent's own: the one a launch
    /// line this terminal typed into the shell started ([`launch`](Self::launch); unix: its
    /// process group, Windows under [`ForegroundPolicy::AcceptHeuristic`](crate::agent::ForegroundPolicy::AcceptHeuristic): the shell's one
    /// child). Anything else — a nested shell, `ssh`, `nix develop`, an editor, `cat`,
    /// started after the agent exited (noticed or not) or after a launch that started
    /// nothing, or an agent the user started by hand — gets nothing, no launch line either:
    /// [`AbortReason::ForegroundUnproven`](crate::agent::AbortReason::ForegroundUnproven). The
    /// screen never decides it: an inline agent leaves its last frame, ready composer
    /// included, under whatever the user starts next, where a submit would run the text
    /// (on a remote host, for `ssh`). Telling the agent from a program the user started
    /// relies on [`Terminal::write`](crate::Terminal::write): a line the host submits to the shell after the
    /// launch line, before the agent was seen, leaves the agent unknown until the next
    /// launch.
    ///
    /// What stays open: the instant between each foreground read and its write; on unix
    /// the moment between an agent's exit and its shell taking the terminal back (the dead
    /// job's group still reads as the agent); the agent's own program not reading its
    /// input (hung) — the terminal queues the text for whoever reads next, the shell
    /// included; a paste-only single line the agent left unread (`Delivered`; it sits
    /// inert on the shell's line). An owner the policy cannot name (Windows under
    /// `ExactOnly`, or a Windows shell running several programs) is refused with
    /// `ForegroundUnproven`, even after a launch armed the gate.
    ///
    /// With a profile and no agent running in the shell, the agent is launched first —
    /// when the shell is in front (this call reads the foreground then; a program the
    /// policy tells from the shell gets no launch line and the send ends
    /// `ForegroundUnproven`, see above; unknown ownership also gets no launch line). A bare
    /// shell (no profile) gets the same pipeline: the shell is in front, so a one-line send
    /// ends as `PastedUnsubmitted`, a multi-line one as `ShellOnly` — another program in
    /// front, `ForegroundUnproven`.
    ///
    /// The text is pasted with control characters dropped (LF and tab kept, CR turned into
    /// LF; the shell fallback's single line also turns tabs into spaces): an embedded paste
    /// end marker or a ^C would otherwise act as keys. A text with nothing left to paste
    /// (empty, or only whitespace and control characters) ends
    /// [`AbortReason::EmptyText`](crate::agent::AbortReason::EmptyText) with nothing typed and no
    /// launch: an Enter alone would submit the user's draft.
    ///
    /// **Strict** ([`SendOptions::strict`]): every irreversible step needs proof that the
    /// agent's own program owns the terminal — a foreground answer the
    /// [`ForegroundPolicy`](crate::agent::ForegroundPolicy) trusts (`ExactOnly`: unix; `AcceptHeuristic`: Windows too)
    /// naming it — read before the lull, at the commit point, right before the paste,
    /// before every Enter and after the verified submit. The shell in front ends it
    /// `ShellOnly` (before the lull only after the one relaunch; never an inert paste)
    /// and marks the agent gone; anything else ends it
    /// [`AbortReason::ForegroundUnproven`](crate::agent::AbortReason::ForegroundUnproven).
    /// Non-strict sends also refuse unknown ownership. **Revalidation**
    /// ([`SendOptions::revalidate`]): asked at the commit point, before the strict proof and
    /// the dialog check (and before an inert paste into the shell); `Handshake` publishes
    /// [`Event::CommitPoint`](crate::Event::CommitPoint) and waits for [`confirm`](Self::confirm).
    ///
    /// A receiver of this terminal's events that is not drained stalls the session and the
    /// running delivery with it (back-pressure): its ticket resolves once the receiver has
    /// room.
    pub fn send(&self, text: &str, opts: SendOptions) -> Ticket {
        self.queue(text.len(), text.len(), |ticket, resolver| {
            let job = MessageJob::new(ticket, text, opts);
            let launch = job.refusal().is_none();
            (Job::Message { job, resolver }, launch)
        })
    }

    /// Requests a fresh conversation with the profile's reset command. A stopped agent
    /// is launched first. The default [`ShellFallback::PasteInert`] can leave a single
    /// editable line on the shell without Enter. Without a reset command the ticket ends
    /// [`AbortReason::Unsupported`] in queue order, with nothing typed or launched.
    ///
    /// After observing the command in the composer, the controller writes Enter once.
    /// It checks for a fresh refusal while verifying submission and after settling fresh
    /// output for up to [`Timing::startup_max`](crate::agent::Timing::startup_max). A recognized refusal yields
    /// [`AbortReason::ResetRejected`]. An ambiguous notice or an unavailable check yields
    /// [`AbortReason::SubmitUnverified`], including after Enter. A notice that scrolls
    /// away between observations can be missed. `Delivered` verifies submission only.
    ///
    /// **Turn gate** (opt-in, [`Timing::reset_turn_wait`](crate::agent::Timing::reset_turn_wait); off by default): once the agent
    /// is ready, the reset waits while its [`activity`](Self::activity) is
    /// [`Activity::Working`](crate::agent::Activity::Working) — at most that long in total — and is then typed as above.
    /// Still working at the end ⇒ [`AbortReason::AgentWorking`], nothing typed. While it
    /// waits the foreground is read every 250 ms: the shell in front means the agent left
    /// (it is relaunched, as for any delivery), another program gives
    /// [`AbortReason::ForegroundUnproven`], a recognized question
    /// [`AbortReason::DialogBlocking`]. Teardown and the session's end stop the wait at
    /// once; [`interrupt`](Self::interrupt) is not held by it. The job keeps its queue slot
    /// and admission meanwhile, and later deliveries wait behind it. Activity is a
    /// heuristic, so the gate makes a reset typed into a running turn less likely without
    /// proving the turn ended; the refusal check above still applies. An agent that never
    /// signals `Working` is never held.
    ///
    /// A composer the profile cannot read gets no Enter; see
    /// [`reset_with`](Self::reset_with).
    pub fn reset(&self) -> Ticket {
        self.reset_with(UnreadableComposer::Refuse)
    }

    /// [`reset`](Self::reset), choosing what happens when the profile cannot read its
    /// composer. [`UnreadableComposer::Refuse`] is `reset()`.
    /// [`UnreadableComposer::EnterOnce`] writes the reset command's Enter once without
    /// composer evidence (see there for the conditions), still checks for a refusal while
    /// fresh output settles, and ends [`AbortReason::UnverifiedEnter`]. Nothing confirms
    /// that a new conversation started: a host should treat the conversation as unknown.
    pub fn reset_with(&self, unreadable_composer: UnreadableComposer) -> Ticket {
        let Some(command) = self.ctl.cfg.reset_command else {
            return self.refuse(AbortReason::Unsupported);
        };
        self.queue(command.len(), command.len(), |ticket, resolver| {
            let job = MessageJob::reset(
                ticket,
                command,
                ShellFallback::PasteInert,
                unreadable_composer,
            );
            let launch = job.refusal().is_none();
            (Job::Message { job, resolver }, launch)
        })
    }

    /// A reset, then `text`, as **one** delivery (one ticket and one [`Event::Delivery`](crate::Event::Delivery)).
    /// 1. The reset follows [`reset`](Self::reset) with [`ShellFallback::Fail`] and no
    ///    strict proof, including its opt-in turn gate ([`Timing::reset_turn_wait`](crate::agent::Timing::reset_turn_wait)).
    ///    A failed reset ends the delivery before the message is pasted.
    /// 2. After submission, the reset checks its response across the fresh-output settle.
    ///    The follow-up checks again at its commit point, after any host revalidation.
    ///    A relaunch between that check and the paste withholds the message and reports
    ///    [`AbortReason::SubmitUnverified`].
    /// 3. The follow-up submits `text` with `Fail` on the shell and the caller's
    ///    `strict` and `revalidate` settings. Only the follow-up carries revalidation.
    ///
    /// Both halves check for questions. If the reset ends with [`AbortReason::DialogBlocking`],
    /// the composite ticket reports that reason and the message is skipped.
    /// A stopped agent is launched first (as for `send`). Ends
    /// [`AbortReason::Unsupported`](crate::agent::AbortReason::Unsupported) without a reset
    /// command and [`AbortReason::EmptyText`](crate::agent::AbortReason::EmptyText) for a text with
    /// nothing to paste — in its turn, nothing typed (no reset either), no launch.
    ///
    /// `opts.unreadable_composer` applies to both halves. With
    /// [`UnreadableComposer::EnterOnce`] a reset that wrote its Enter without composer
    /// evidence permits the follow-up only once fresh output after that Enter settled;
    /// otherwise the follow-up is not pasted and the ticket reports
    /// [`AbortReason::SubmitUnverified`]. When the follow-up runs the ticket reports at
    /// best [`AbortReason::UnverifiedEnter`], never `Delivered`. **Risk:** nothing proves
    /// that the reset took effect, so the follow-up may land in the old conversation, or
    /// in the composer of a CLI still busy with the reset; it is never resent.
    pub fn reset_and_send(&self, text: &str, opts: SendOptions) -> Ticket {
        let Some(command) = self.ctl.cfg.reset_command else {
            return self.refuse(AbortReason::Unsupported);
        };
        let unreadable_composer = opts.unreadable_composer;
        self.queue(
            text.len().saturating_add(command.len()),
            text.len().max(command.len()),
            |ticket, resolver| {
                let message = MessageJob::new(
                    ticket,
                    text,
                    SendOptions {
                        submit: true,
                        strict: opts.strict,
                        on_shell: ShellFallback::Fail,
                        revalidate: opts.revalidate,
                        unreadable_composer,
                    },
                );
                if message.refusal().is_some() {
                    return (
                        Job::Message {
                            job: message,
                            resolver,
                        },
                        false,
                    );
                }
                let reset =
                    MessageJob::reset(ticket, command, ShellFallback::Fail, unreadable_composer);
                let launch = reset.refusal().is_none();
                (
                    Job::ResetAndSend {
                        reset,
                        message,
                        resolver,
                    },
                    launch,
                )
            },
        )
    }

    /// Reserve before cloning/sanitizing text or launching the agent. A rejected ticket
    /// has no event, so rejected calls cannot grow the monitor's outbox.
    pub(super) fn queue(
        &self,
        bytes: usize,
        largest: usize,
        build: impl FnOnce(TicketId, Resolver) -> (Job, bool),
    ) -> Ticket {
        let _queueing = self.queueing.lock().unwrap_or_else(|e| e.into_inner());
        let (id, refusal) = self.ctl.reserve_delivery(bytes, largest);
        let (ticket, resolver) = delivery::ticket(id);
        if let Some(reason) = refusal {
            resolver.resolve(DeliveryOutcome::Aborted(reason));
            return ticket;
        }
        let mut reservation = Admission {
            ctl: &self.ctl,
            id,
            committed: false,
        };
        if !self.ctl.track_admission(id, resolver.resolution()) {
            resolver.resolve(DeliveryOutcome::Aborted(AbortReason::Disposed));
            return ticket;
        }
        let (job, launch) = build(id, resolver);
        if launch {
            self.ctl.launch_if_stopped();
        }
        let mut job = Some(job);
        self.ctl.update(|st, _| {
            if !st.disposed {
                st.jobs.extend(job.take());
                reservation.committed = true;
            }
        });
        // Host callbacks in a refused job are dropped outside the controller lock.
        drop(job);
        ticket
    }

    /// A bounded delivery that ends with `reason` in its turn, nothing typed.
    fn refuse(&self, reason: AbortReason) -> Ticket {
        self.queue(0, 0, |ticket, resolver| {
            (
                Job::Message {
                    job: MessageJob::refused(ticket, reason),
                    resolver,
                },
                false,
            )
        })
    }
}

/// Releases capacity if job construction or launch unwinds before enqueueing it.
struct Admission<'a> {
    ctl: &'a Controller,
    id: TicketId,
    committed: bool,
}

impl Drop for Admission<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.ctl.cancel_admission(self.id);
        }
    }
}
