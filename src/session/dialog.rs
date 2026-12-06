//! A single-use answer to a question that an agent's extension asks the user. Never an
//! approval: it has no allow or deny, and no approval policy answers it affirmatively.
use std::fmt;
use std::time::Instant;

use serde_json::Value;

use super::{ReplyTicket, SessionError};
use crate::pi;

/// What a [`SessionDialog`] asks for, and so which answer it takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DialogKind {
    /// Choose one of the offered [`options`](SessionDialog::options):
    /// [`select`](SessionDialog::select).
    Select,
    /// Yes or no: [`confirm`](SessionDialog::confirm).
    Confirm,
    /// One line of text: [`answer`](SessionDialog::answer).
    Input,
    /// Multi-line text: [`answer`](SessionDialog::answer).
    Editor,
}

/// The native capability behind a [`SessionDialog`]. The adapter checks every answer
/// itself, so answering it directly bypasses only this type's error mapping.
#[derive(Clone)]
#[non_exhaustive]
pub enum NativeDialog {
    /// A Pi extension's `select`, `confirm`, `input` or `editor` request.
    Pi(pi::Dialog),
}

/// A single-use answer to one question that an agent's extension asks the user, from
/// [`SessionEvent::dialog`](super::SessionEvent::dialog). Only Pi sends them: its
/// extensions' `select`, `confirm`, `input` and `editor` requests (`extension_ui_request`).
///
/// **It isn't an approval.** It never arrives in
/// [`SessionEvent::approval`](super::SessionEvent::approval), and it has no allow or deny:
/// its meaning is the extension's, so nothing is inferred from its title or options. Answer
/// it with the typed answer for its [`kind`](Self::kind), or [`cancel`](Self::cancel) it,
/// which gives the extension its default: nothing, or `false` for a confirm.
///
/// | Kind | Answer |
/// |---|---|
/// | [`Select`](DialogKind::Select) | [`select(option)`](Self::select), one of [`options`](Self::options) |
/// | [`Confirm`](DialogKind::Confirm) | [`confirm(bool)`](Self::confirm) |
/// | [`Input`](DialogKind::Input), [`Editor`](DialogKind::Editor) | [`answer(text)`](Self::answer) |
/// | Any | [`cancel()`](Self::cancel) |
///
/// An answer that doesn't fit returns [`SessionError::DecisionNotOffered`] and keeps the
/// token. Clones share one native claim: once an answer is admitted, every clone returns
/// [`SessionError::StaleApproval`], as does a token whose deadline has passed or whose
/// session has ended. A dialog doesn't end with its turn: it stays answerable until its
/// deadline, and Pi ignores an answer to a dialog that it has already resolved, for
/// example after an abort.
///
/// **The session can end before that deadline.** An extension can open a dialog before Pi
/// answers the prompt, which Pi then answers only once the dialog is resolved: if
/// [`Session::send`](super::Session::send)'s deadline passes first, the session ends with
/// [`SessionFailure::DeadlineExceeded`](super::SessionFailure::DeadlineExceeded), and the
/// token is stale. A host whose user answers dialogs needs a `send` deadline that leaves
/// time for that answer.
///
/// **Unanswered, it doesn't end the session**, unlike an approval: at its
/// [`deadline`](Self::deadline) the Pi adapter cancels it and the run goes on. Under an
/// automatic [`ApprovalPolicy`](super::ApprovalPolicy) the facade has already cancelled it:
/// see [`SessionEvent::auto_cancel`](super::SessionEvent::auto_cancel). Dropping it sends
/// nothing. Answers don't wait for the pipe.
#[derive(Clone)]
pub struct SessionDialog {
    native: NativeDialog,
}

impl fmt::Debug for SessionDialog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionDialog")
            .field("kind", &self.kind())
            .finish_non_exhaustive()
    }
}

impl SessionDialog {
    pub(super) fn new(native: NativeDialog) -> Self {
        Self { native }
    }

    /// What it asks for.
    pub fn kind(&self) -> DialogKind {
        match &self.native {
            NativeDialog::Pi(dialog) => match dialog.kind() {
                pi::DialogKind::Select => DialogKind::Select,
                pi::DialogKind::Confirm => DialogKind::Confirm,
                pi::DialogKind::Input => DialogKind::Input,
                pi::DialogKind::Editor => DialogKind::Editor,
            },
        }
    }

    /// The question's title, as the extension wrote it.
    pub fn title(&self) -> Option<&str> {
        self.request()["title"].as_str()
    }

    /// The options of a [`Select`](DialogKind::Select) dialog, in order; empty for the
    /// other kinds.
    pub fn options(&self) -> Vec<&str> {
        match self.kind() {
            DialogKind::Select => self.request()["options"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The whole native request: for Pi, the `extension_ui_request` record, with its title,
    /// options, message, placeholder or prefill. It can hold anything the extension shows,
    /// so treat it as sensitive.
    pub fn request(&self) -> &Value {
        match &self.native {
            NativeDialog::Pi(dialog) => dialog.request(),
        }
    }

    /// When the token stops working, measured from the dialog's arrival: the earlier of
    /// Pi's own `timeout` and the adapter's `dialog_timeout` (5 minutes by default). Pi
    /// resolves a dialog with its own timeout itself; any other, the adapter cancels then.
    pub fn deadline(&self) -> Instant {
        match &self.native {
            NativeDialog::Pi(dialog) => dialog.deadline(),
        }
    }

    /// The native token, for what this type doesn't cover.
    pub fn native(&self) -> &NativeDialog {
        &self.native
    }

    /// Chooses `option`, which must equal one of a select dialog's [`options`](Self::options).
    ///
    /// # Errors
    ///
    /// [`SessionError::DecisionNotOffered`] without using the token for another kind or an
    /// option that isn't offered. Otherwise as for [`cancel`](Self::cancel).
    pub fn select(&self, option: &str) -> Result<ReplyTicket, SessionError> {
        match &self.native {
            NativeDialog::Pi(dialog) => answered(dialog.select(option)),
        }
    }

    /// Answers a confirm dialog.
    ///
    /// # Errors
    ///
    /// As for [`select`](Self::select).
    pub fn confirm(&self, confirmed: bool) -> Result<ReplyTicket, SessionError> {
        match &self.native {
            NativeDialog::Pi(dialog) => answered(dialog.confirm(confirmed)),
        }
    }

    /// Answers an input or editor dialog with `text`.
    ///
    /// # Errors
    ///
    /// As for [`select`](Self::select).
    pub fn answer(&self, text: &str) -> Result<ReplyTicket, SessionError> {
        match &self.native {
            NativeDialog::Pi(dialog) => answered(dialog.answer(text)),
        }
    }

    /// Dismisses the dialog, whatever its kind: the extension gets its default, nothing or
    /// `false` for a confirm. The ticket only observes the write.
    ///
    /// # Errors
    ///
    /// [`SessionError::StaleApproval`] for a token that can't be used any more, including
    /// one whose session has ended. [`SessionError::Transport`] for an answer that doesn't
    /// fit in a frame, or a full reply queue (`Error::QueueFull`); both leave the token
    /// usable.
    pub fn cancel(&self) -> Result<ReplyTicket, SessionError> {
        match &self.native {
            NativeDialog::Pi(dialog) => answered(dialog.cancel()),
        }
    }
}

fn answered(ticket: Result<pi::Ticket, pi::PiError>) -> Result<ReplyTicket, SessionError> {
    Ok(ReplyTicket::pi(ticket?))
}
