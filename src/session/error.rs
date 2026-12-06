//! Local refusals and sticky terminal reasons, with total mappings from the adapters.
use crate::acp::{self, AcpError};
use crate::claude;
use crate::codex::{self, CodexError};
use crate::pi::{self, PiError};
use crate::rpc::RpcTransportError;

/// Why a session ended. Sticky: [`Session::failure`](super::Session::failure) keeps
/// returning it, whether or not its events were read.
///
/// The adapters' own reasons map onto it one for one, except where noted. Messages and
/// `Debug` hold no prompt, argument, stderr or provider text. The native reason stays
/// readable through [`Session::native`](super::Session::native).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SessionFailure {
    /// The host closed or dropped the session.
    #[error("session closed")]
    Closed,
    /// The agent ended its output or exited.
    #[error("agent connection reached EOF")]
    Eof,
    /// The transport failed. The detail is `None` when the adapter didn't keep it: Claude
    /// keeps it for read failures, but not for a write that its pipe refused.
    ///
    /// Never [`RpcTransportError::WriteDeadlineExceeded`]: a write that missed its
    /// deadline is [`DeadlineExceeded`](Self::DeadlineExceeded).
    #[error("agent transport failed{}", .0.as_ref().map(|e| format!(": {e}")).unwrap_or_default())]
    Transport(Option<RpcTransportError>),
    /// A write could not be admitted to the transport, including a handshake request
    /// that the adapter refused.
    #[error("agent write failed")]
    WriteFailed,
    /// A request's absolute deadline passed: an acknowledgement after `send`'s or
    /// `interrupt`'s deadline, an ACP turn or a Pi abort after the turn timeout, or a
    /// handshake after the startup timeout. Whether the agent acted on the request is
    /// unknown. Claude's expired approvals end with this too: its adapter doesn't tell them
    /// apart.
    ///
    /// On every protocol, whether the adapter, the transport's admission or its deadline
    /// worker noticed first: the Codex, ACP and Claude adapters report the worker's
    /// [`RpcTransportError::WriteDeadlineExceeded`] as a transport failure, which stays
    /// readable through [`Session::native`](super::Session::native).
    #[error("session deadline exceeded")]
    DeadlineExceeded,
    /// An approval request wasn't answered in time (Codex and ACP). Nothing was granted.
    /// Pi's dialogs never end the session this way: the adapter cancels them instead.
    #[error("approval deadline exceeded")]
    ApprovalExpired,
    /// Events weren't read in time, or their receiver was dropped (Codex, ACP and Pi).
    #[error("session events were not read in time")]
    ConsumerLagged,
    /// A finite queue or registry filled. For Claude this also means unread events,
    /// which its adapter doesn't tell apart. For Pi, too many unanswered dialogs, or a
    /// cancellation at a dialog's deadline that the adapter couldn't queue.
    #[error("session capacity exhausted")]
    Overloaded,
    /// The agent sent an invalid message or a conflicting identity, such as another
    /// session's ID. Pi's `get_state` reporting another session than the one resumed or
    /// first reported ([`pi::Failure::SessionMismatch`]) ends with this.
    #[error("invalid native protocol message")]
    Protocol,
    /// The agent answered a handshake request with an error: it refused to start or
    /// restore the session. No other session was started in its place.
    #[error("agent refused the session handshake")]
    Rejected,
    /// A resume was asked for, but the ACP agent advertises neither `session/resume` nor
    /// `session/load`. Nothing was sent after `initialize`, and no new session started.
    #[error("agent cannot restore a session")]
    ResumeUnsupported,
}

/// A transport failure. One that a write's deadline caused is the request's missed
/// deadline: the transport's deadline worker and the adapter's own check report the same
/// expired write, and which comes first depends on scheduling.
pub(super) fn transport(error: RpcTransportError) -> SessionFailure {
    match error {
        RpcTransportError::WriteDeadlineExceeded => SessionFailure::DeadlineExceeded,
        error => SessionFailure::Transport(Some(error)),
    }
}

/// Claude's failure with `detail`, the transport failure that its adapter kept, if any.
pub(super) fn claude_failure(
    failure: claude::Failure,
    detail: Option<RpcTransportError>,
) -> SessionFailure {
    match (failure, detail) {
        (claude::Failure::Transport, Some(error)) => transport(error),
        (failure, _) => failure.into(),
    }
}

/// A transport failure that a write's deadline caused is
/// [`DeadlineExceeded`](SessionFailure::DeadlineExceeded).
impl From<codex::Failure> for SessionFailure {
    fn from(failure: codex::Failure) -> Self {
        match failure {
            codex::Failure::Closed => Self::Closed,
            codex::Failure::Eof => Self::Eof,
            codex::Failure::Transport(error) => transport(error),
            codex::Failure::WriteFailed => Self::WriteFailed,
            codex::Failure::DeadlineExceeded => Self::DeadlineExceeded,
            codex::Failure::ApprovalExpired => Self::ApprovalExpired,
            codex::Failure::ConsumerLagged => Self::ConsumerLagged,
            codex::Failure::Overloaded => Self::Overloaded,
            codex::Failure::Protocol => Self::Protocol,
        }
    }
}

/// A transport failure that a write's deadline caused is
/// [`DeadlineExceeded`](SessionFailure::DeadlineExceeded).
impl From<acp::Failure> for SessionFailure {
    fn from(failure: acp::Failure) -> Self {
        match failure {
            acp::Failure::Closed => Self::Closed,
            acp::Failure::Eof => Self::Eof,
            acp::Failure::Transport(error) => transport(error),
            acp::Failure::WriteFailed => Self::WriteFailed,
            acp::Failure::DeadlineExceeded => Self::DeadlineExceeded,
            acp::Failure::ApprovalExpired => Self::ApprovalExpired,
            acp::Failure::ConsumerLagged => Self::ConsumerLagged,
            acp::Failure::Overloaded => Self::Overloaded,
            acp::Failure::Protocol => Self::Protocol,
        }
    }
}

/// Pi's [`SessionMismatch`](pi::Failure::SessionMismatch) is a conflicting identity:
/// [`Protocol`](SessionFailure::Protocol).
impl From<pi::Failure> for SessionFailure {
    fn from(failure: pi::Failure) -> Self {
        match failure {
            pi::Failure::Closed => Self::Closed,
            pi::Failure::Eof => Self::Eof,
            // The adapter already reports a write's missed deadline as `DeadlineExceeded`.
            pi::Failure::Transport(error) => transport(error),
            pi::Failure::WriteFailed => Self::WriteFailed,
            pi::Failure::DeadlineExceeded => Self::DeadlineExceeded,
            pi::Failure::ConsumerLagged => Self::ConsumerLagged,
            pi::Failure::Overloaded => Self::Overloaded,
            pi::Failure::Protocol | pi::Failure::SessionMismatch => Self::Protocol,
        }
    }
}

/// Without the transport detail; [`Session::failure`](super::Session::failure) and reply
/// tickets add it when Claude's adapter kept it, and read a write's missed deadline as
/// [`DeadlineExceeded`](SessionFailure::DeadlineExceeded).
impl From<claude::Failure> for SessionFailure {
    fn from(failure: claude::Failure) -> Self {
        match failure {
            claude::Failure::Closed => Self::Closed,
            claude::Failure::Eof => Self::Eof,
            claude::Failure::Protocol => Self::Protocol,
            claude::Failure::Deadline => Self::DeadlineExceeded,
            claude::Failure::Overload => Self::Overloaded,
            claude::Failure::Transport => Self::Transport(None),
        }
    }
}

/// A local refusal: nothing was sent, unless noted, and nothing is retried.
///
/// Messages and `Debug` hold no prompt, argument, stderr or provider text.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SessionError {
    /// The handshake hasn't finished. Wait for [`Session::ready`](super::Session::ready).
    #[error("session is not ready")]
    NotReady,
    /// A turn is active: its turn end hasn't been received yet, or a Codex interrupt is
    /// already pending. Messages are never queued.
    #[error("a turn is already active")]
    Busy,
    /// There's no turn to interrupt, or not yet: a Codex turn is interruptible once its
    /// ID has been observed, a resumed Claude session once Claude has reported the
    /// expected session ID, and a Pi turn once its run has started (`agent_start`).
    #[error("no interruptible turn")]
    NoActiveTurn,
    /// The profile declares no native protocol
    /// ([`AgentProfile::rpc_protocol`](crate::agent::AgentProfile::rpc_protocol)), such as
    /// `cursor`, or the session can't do this.
    #[error("not supported by this profile or session")]
    Unsupported,
    /// The session has ended, for this reason.
    #[error("session is closed: {0}")]
    Closed(SessionFailure),
    /// Spawn, launch or input validation failed, or the transport refused the write.
    /// [`crate::Error::Closed`] means the agent's input closed while its output is still
    /// being read; the session fails soon after.
    #[error(transparent)]
    Transport(#[from] crate::Error),
    /// The approval or dialog was answered, cancelled, expired or belongs to an ended
    /// session.
    #[error("approval is no longer pending")]
    StaleApproval,
    /// The request doesn't offer that decision, or the dialog doesn't take that answer:
    /// another kind of dialog, or an option that it doesn't offer. The token wasn't used
    /// and stays valid.
    #[error("approval decision was not offered")]
    DecisionNotOffered,
}

impl From<CodexError> for SessionError {
    fn from(error: CodexError) -> Self {
        match error {
            CodexError::Transport(error) => Self::Transport(error),
            CodexError::Closed(failure) => Self::Closed(failure.into()),
            CodexError::InvalidState => Self::NotReady,
            CodexError::Busy => Self::Busy,
            CodexError::TurnMismatch => Self::NoActiveTurn,
            CodexError::StaleApproval => Self::StaleApproval,
            CodexError::InvalidDecision => Self::DecisionNotOffered,
        }
    }
}

impl From<AcpError> for SessionError {
    fn from(error: AcpError) -> Self {
        match error {
            AcpError::Transport(error) => Self::Transport(error),
            AcpError::Closed(failure) => Self::Closed(failure.into()),
            AcpError::InvalidState => Self::NotReady,
            AcpError::Busy => Self::Busy,
            AcpError::StaleApproval => Self::StaleApproval,
            AcpError::InvalidDecision => Self::DecisionNotOffered,
            AcpError::NotOffered => Self::Unsupported,
        }
    }
}

impl From<PiError> for SessionError {
    fn from(error: PiError) -> Self {
        match error {
            PiError::Transport(error) => Self::Transport(error),
            PiError::Closed(failure) => Self::Closed(failure.into()),
            // A resumed session whose identity `get_state` hasn't confirmed yet.
            PiError::InvalidState => Self::NotReady,
            PiError::StaleDialog => Self::StaleApproval,
            PiError::InvalidAnswer => Self::DecisionNotOffered,
        }
    }
}
