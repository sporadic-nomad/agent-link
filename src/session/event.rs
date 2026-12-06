//! One event type over the four adapters, with the facade's facts about it.
use std::fmt;
use std::sync::Arc;

use serde_json::Value;

use super::reply::{Reply, ReplyText};
use super::{AutoAnswer, ReplyTicket, SessionApproval, SessionDialog, SessionError};
use crate::portable::{CompletionStatus, EventKind, EventV1};

/// Whether an event belongs to the session's own native conversation. Claude and Pi
/// events are always `Root`: Claude's adapter ends the session on another session's ID,
/// and a Pi process has one session at a time, whose events name no other. A Pi extension
/// command can switch that session, though, so a Pi event that
/// [names no session](crate::pi::Event::portable) is `Root` without being known to be the
/// root's: it has no [`reply`](SessionEvent::reply) text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Scope {
    /// The root session or thread, or an event that names none. Also an event that names
    /// a session before the root's own identity is known, which only a new Codex thread's
    /// or ACP session's handshake can deliver: it can be another thread's, so it has no
    /// [`reply`](SessionEvent::reply) text, and the same event read after the handshake
    /// can be [`Other`](Self::Other). A resumed session's root is known from the start.
    Root,
    /// Another native thread that the agent reports, such as a Codex subagent. It never
    /// ends the root turn and never carries a usable approval token.
    Other,
}

/// The end of the turn that [`Session::send`](super::Session::send) started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct TurnEnd {
    /// The native terminal classification. A refused turn is
    /// [`CompletionStatus::Failed`]. An interrupted turn is `Interrupted` for Codex, ACP
    /// and Pi (`agent_settled` with `aborted`), but an error result for Claude: `Failed`, or
    /// `Unknown` for a result subtype that the adapter doesn't know. See
    /// [`interrupt_requested`](Self::interrupt_requested). A Pi prompt that started no run
    /// is `Completed` when an extension handled it, `Failed` when Pi reported that the
    /// extension command's handler failed (Pi answers that prompt as handled too) or when
    /// Pi refused the prompt (`success: false`), and `Unknown` for any other disposition.
    /// `Completed` there means only that Pi reported no failure of the command. A handled
    /// prompt's turn, and one whose disposition the adapter doesn't know, ends only once
    /// the facade's `get_state` has shown the same session: see [`SessionEvent::reply`].
    pub status: CompletionStatus,
    /// The agent refused the turn with a native error, so it never started: Codex's error
    /// response to `turn/start`, or ACP's error response to `session/prompt` when the
    /// agent sent nothing of its own (no update and no request) between the prompt and
    /// that error. Claude has no such answer; its refusals arrive as an error result.
    ///
    /// **Never set for Pi.** A `success: false` response to `prompt` means that no run
    /// started, not that nothing happened: Pi 1.8.0 runs extensions' input handlers before
    /// it checks the model, its credentials and the active run, so a handler can have
    /// asked a question or acted before Pi refused the prompt. That turn ends as `Failed`
    /// with this `false`.
    ///
    /// **An ACP error after the agent's own messages is a failed turn, not a refusal**
    /// (`Failed`, with this `false`): ACP's request stays open for the whole turn, so the
    /// agent can have streamed text or run an approved tool before the error. Don't send
    /// such a turn again as if nothing had happened. ACP gives no stronger proof of a
    /// refusal than that silence: an agent that works without reporting anything and then
    /// answers with an error is indistinguishable from one that refused.
    pub rejected: bool,
    /// [`Session::interrupt`](super::Session::interrupt) was admitted during this turn, on
    /// every protocol alike. The status stays the agent's own: the turn can still have
    /// completed or failed on its own before the interrupt took effect, and Claude's result
    /// doesn't say which, so the facade never reports Claude's turn as `Interrupted`.
    pub interrupt_requested: bool,
}

/// One native event, in arrival order, with what the facade knows about it.
///
/// Sensitive: the projection, envelope and approval can hold prompts, output, commands
/// and paths, so `Debug` shows only the facts.
#[non_exhaustive]
pub struct SessionEvent {
    /// The adapter's version 1 projection, unchanged. Its context has the native session,
    /// turn, item and request identities.
    pub portable: EventV1,
    /// The complete native envelope, unless omitted by
    /// [`SessionSpec::with_native_events`](super::SessionSpec::with_native_events).
    pub native: Option<Arc<Value>>,
    /// A single-use answer for an approval request on the root session. Under an
    /// automatic [`ApprovalPolicy`](super::ApprovalPolicy) it's already been used, and
    /// [`auto_answer`](Self::auto_answer) says how.
    pub approval: Option<SessionApproval>,
    /// What an automatic approval policy answered, if one did.
    pub auto_answer: Option<AutoAnswer>,
    /// A single-use answer to a question from an agent's extension (Pi's `select`,
    /// `confirm`, `input` and `editor` dialogs). **Never an approval**, and never in
    /// [`approval`](Self::approval). A host that ignores it loses nothing but time: the
    /// adapter cancels it at its deadline, and the session goes on. Under an automatic
    /// [`ApprovalPolicy`](super::ApprovalPolicy) it has already been cancelled, and
    /// [`auto_cancel`](Self::auto_cancel) says how.
    pub dialog: Option<SessionDialog>,
    /// Under an automatic [`ApprovalPolicy`](super::ApprovalPolicy), the cancellation
    /// that the facade sent for this event's [`dialog`](Self::dialog): its write ticket,
    /// or why it couldn't be sent. [`SessionError::StaleApproval`] means that the dialog had
    /// already expired or the session had ended before the event was read; after a full
    /// reply queue (`Transport(Error::QueueFull)`) the dialog is still pending, and the
    /// adapter cancels it at its deadline. No policy ever confirms, selects or types
    /// anything.
    pub auto_cancel: Option<Result<ReplyTicket, SessionError>>,
    /// Root session or another native thread.
    pub scope: Scope,
    /// Replayed history, not new activity: ACP `session/load` sends the old conversation
    /// as updates before its response. Never set for Codex, Claude or Pi: a resumed Pi
    /// session sends no history in its RPC mode.
    pub replayed: bool,
    /// Set on exactly the event that ends the turn started by
    /// [`Session::send`](super::Session::send): Codex's root `turn/completed` for that
    /// turn, or its `turn/start` response when that response already shows the turn as
    /// refused or ended (`native_method` is `"turn/start"`); ACP's `session/prompt`
    /// response; Claude's `result`; Pi's `agent_settled` for the run that the prompt
    /// started, or the prompt's response when no run started for it (`native_method` is
    /// `"response"`). After it, `send` is admitted again.
    pub turn_end: Option<TurnEnd>,
    pub(super) reply: Option<Reply>,
}

impl SessionEvent {
    /// The reply text that this event adds, the same way on every protocol: **append
    /// `text` from every event that has one, and each reply item's text arrives exactly
    /// once**, as it streams. Start a new line or block when
    /// [`item`](ReplyText::item) changes, and replace the item's text when
    /// [`rewrite`](ReplyText::rewrite) is set.
    ///
    /// The facade reconciles each protocol's text updates, which
    /// [`portable`](Self::portable) keeps unchanged:
    ///
    /// | Protocol | Native text | What `reply` gives |
    /// |---|---|---|
    /// | Codex | Deltas, then snapshots of the same item (`item/started`, `item/completed`) | Each delta, and only the part of a snapshot that its item hasn't delivered |
    /// | ACP | Deltas without an item ID | Each delta. A new item starts after a root event that names a tool call |
    /// | Claude | Each content block whole, one `assistant` message each; partial deltas before it only if the launch has `--include-partial-messages` | Each delta, then only the part of the whole block that its deltas didn't deliver; each whole block without deltas whole. Each block is its own item |
    /// | Pi | Deltas (`text_delta`), then the block's whole text (`text_end`), with the adapter's item `"<message>:<contentIndex>"` | Each delta, and only the part of the whole block that its deltas didn't deliver. Each text block is its own item |
    ///
    /// A snapshot that doesn't extend what its item has delivered, such as a Codex
    /// `item/completed` that differs from its deltas, a whole Claude block that its partial
    /// deltas contradict, or a Pi `text_end` that differs from its deltas, is a rewrite:
    /// `text` is then the whole new text. The
    /// facade's own Claude launch doesn't ask for partial messages, so Claude's text
    /// arrives a block at a time; see [`profile_launch`](super::profile_launch).
    ///
    /// `None` for an event without new reply text, for another thread's text
    /// ([`Scope::Other`]), for text that names a session before the root's identity is
    /// known (see [`Scope::Root`]) and for replayed history: read those from `portable`.
    ///
    /// **Also `None` for Pi text whose session isn't confirmed:** while a prompt is
    /// unanswered, and after a prompt that an extension handled, or that Pi answered
    /// without a disposition that the adapter knows, until the facade's `get_state` has
    /// shown the same session, which is that turn's end. An extension
    /// command can switch sessions and write text before Pi answers its prompt, and that
    /// text is the other session's; if it was, the session then ends with
    /// [`SessionFailure::Protocol`](super::SessionFailure::Protocol) instead of the turn.
    /// Such an event's `portable` context names no session. **Don't save its text to
    /// this session's conversation.** Text of the root's that arrived in that time isn't
    /// given again as it was; a block that goes on afterwards gives its later deltas, and
    /// then its whole text as a [`rewrite`](ReplyText::rewrite), with Pi's `text_end`.
    /// Root text
    /// that arrives outside a turn is given the same way, and its items are forgotten at
    /// the next turn end.
    ///
    /// The facade keeps no reply text: at most [`REPLY_ITEMS`](super::REPLY_ITEMS) items'
    /// lengths and digests, cleared at each turn end (see there for what happens past
    /// that). The result borrows the event's own text; after a change to `portable`, it's
    /// `None` if it no longer fits.
    pub fn reply(&self) -> Option<ReplyText<'_>> {
        let reply = self.reply?;
        let EventKind::Text { text, .. } = &self.portable.kind else {
            return None;
        };
        Some(ReplyText {
            text: text.get(reply.start..)?,
            item: reply.item,
            phase: reply.phase,
            rewrite: reply.rewrite,
        })
    }
}

impl fmt::Debug for SessionEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionEvent")
            .field("seq", &self.portable.context.seq)
            .field("has_native", &self.native.is_some())
            .field("has_approval", &self.approval.is_some())
            .field("auto_answer", &self.auto_answer)
            .field("dialog", &self.dialog)
            .field("auto_cancel", &self.auto_cancel)
            .field("scope", &self.scope)
            .field("replayed", &self.replayed)
            .field("turn_end", &self.turn_end)
            .field("reply", &self.reply())
            .finish_non_exhaustive()
    }
}
