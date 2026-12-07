//! One single-use approval token over the three adapters' native capabilities, and the
//! write ticket of every reply, Pi's dialog answers included.
use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use serde_json::Value;

use super::{SessionError, SessionFailure, error};
use crate::rpc::RpcTransportError;
use crate::{acp, claude, codex, pi};

/// What to answer an approval request with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Decision {
    /// Allow this one request.
    Allow,
    /// Refuse this one request.
    Deny,
}

/// What to do with approval requests, chosen at spawn
/// ([`SessionSpec::with_approvals`](super::SessionSpec::with_approvals)), and with Pi's
/// extension dialogs ([`SessionDialog`](super::SessionDialog)).
///
/// Every policy delivers the request's event, so the host can audit it. None of them
/// widens permission: no session-wide or persistent grant is ever chosen.
///
/// **No policy ever confirms, selects or types anything in a dialog.** Under
/// [`Surface`](Self::Surface) its event carries a usable token. Under
/// [`AutoDeny`](Self::AutoDeny) and [`AutoAllow`](Self::AutoAllow) the facade cancels it as it
/// delivers its event, and records the reply in
/// [`SessionEvent::auto_cancel`](super::SessionEvent::auto_cancel): a host that answers
/// nothing itself has nobody to ask, and the cancellation is the answer that the dialog's
/// expiry would give anyway (the extension's default: nothing, or `false` for a confirm),
/// without holding up the run until then.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ApprovalPolicy {
    /// The event carries a usable [`SessionApproval`] for the host to answer (default).
    ///
    /// **An unanswered request expires and ends the connection**, after the adapter's
    /// approval timeout: 5 minutes by default on every protocol (the facade's default
    /// [Claude limits](super::SessionSpec::with_claude_limits) raise the Claude adapter's
    /// own 60 seconds). Codex and ACP end with [`SessionFailure::ApprovalExpired`]; Claude
    /// with [`SessionFailure::DeadlineExceeded`], because its adapter ends an expired
    /// approval and a missed request deadline alike. Nothing is granted by expiry.
    ///
    /// **A Pi dialog is different: an unanswered one doesn't end the session.** At its
    /// deadline (Pi's own `timeout`, or 5 minutes by default) the Pi adapter cancels it, and
    /// the run goes on with the extension's default answer.
    #[default]
    Surface,
    /// The facade denies each request as it delivers its event, and records the reply in
    /// [`SessionEvent::auto_answer`](super::SessionEvent::auto_answer).
    ///
    /// A request that offers no deny choice, such as a Codex request with neither
    /// `"decline"` nor `"cancel"`, can't be denied: `auto_answer` then holds
    /// [`SessionError::DecisionNotOffered`], and the request stays pending, so the event's
    /// token can still answer it, or it expires as under [`Surface`](Self::Surface). ACP
    /// and Claude requests always offer a deny.
    AutoDeny,
    /// The facade allows each request as it delivers its event, once and only that
    /// request. A request that doesn't offer a one-time allow is denied instead, as under
    /// [`AutoDeny`](Self::AutoDeny).
    AutoAllow,
}

impl ApprovalPolicy {
    pub(super) fn decision(self) -> Option<Decision> {
        match self {
            Self::Surface => None,
            Self::AutoDeny => Some(Decision::Deny),
            Self::AutoAllow => Some(Decision::Allow),
        }
    }
}

/// The native capability behind a [`SessionApproval`]. Answering it directly bypasses
/// the facade's choice of decisions but not the adapter's own checks.
#[derive(Clone)]
#[non_exhaustive]
pub enum NativeApproval {
    /// A Codex command or file approval.
    Codex(codex::Approval),
    /// An ACP `session/request_permission`.
    Acp(acp::Permission),
    /// A Claude `can_use_tool` request.
    Claude(claude::Approval),
}

/// A single-use answer to one approval request, from [`SessionEvent::approval`](super::SessionEvent::approval).
///
/// [`allow`](Self::allow) and [`deny`](Self::deny) choose the matching one-time native
/// decision:
///
/// | Protocol | Allow | Deny |
/// |---|---|---|
/// | Codex | `"accept"` | `"decline"`, else `"cancel"` |
/// | ACP | the first option of kind `allow_once` whose ID no other option has | the first such option of kind `reject_once`, else the native `cancelled` outcome |
/// | Claude | allow with the request's own tool input | deny with the adapter's denial message |
///
/// A decision that isn't offered returns [`SessionError::DecisionNotOffered`] without
/// using the token, and no `*_always` or session-wide choice is ever made. Clones share
/// one native claim: once a reply is admitted, every clone is stale. An ended session,
/// the end of the request's turn, the agent's own cancellation or expiry also make it
/// stale. The turn's end is the receive that returns it: an answer on another thread is
/// admitted before that receive or refused as stale, never after it. Dropping it sends
/// nothing. Answers don't wait for the pipe.
///
/// **A request that its turn left unanswered is still pending in the adapter.** Unless the
/// agent withdraws it, it expires and ends the connection as any unanswered request does
/// ([`ApprovalPolicy::Surface`]), and only [`native`](Self::native) can still answer it.
#[derive(Clone)]
pub struct SessionApproval {
    native: NativeApproval,
    /// The facade's state and its count of ended turns when the request arrived.
    turn: Option<(std::sync::Arc<super::Core>, u64)>,
}

impl fmt::Debug for SessionApproval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionApproval(<redacted>)")
    }
}

pub(super) enum Choice {
    Codex(Value),
    AcpSelect(String),
    AcpCancel,
    ClaudeAllow(Value),
    ClaudeDeny,
}

impl SessionApproval {
    pub(super) fn new(native: NativeApproval) -> Self {
        Self { native, turn: None }
    }

    /// Ties the token to the turn in which it arrived: once that turn's end has been
    /// received, [`answer`](Self::answer) is refused as stale, whatever the adapter keeps.
    pub(super) fn bind(&mut self, core: std::sync::Arc<super::Core>, epoch: u64) {
        self.turn = Some((core, epoch));
    }

    /// The native request's parameters: Codex's `params`, ACP's `params` and Claude's
    /// `request` object (`subtype`, `tool_name`, `input`, …). They can hold commands, paths
    /// and file contents, so treat them as sensitive.
    pub fn request(&self) -> &Value {
        match &self.native {
            NativeApproval::Codex(token) => &token.request().params,
            NativeApproval::Acp(token) => token.request(),
            NativeApproval::Claude(token) => {
                let request = token.request();
                request.get("request").unwrap_or(request)
            }
        }
    }

    /// When the request expires, measured from its arrival. Afterwards answers are
    /// stale and the connection ends ([`ApprovalPolicy::Surface`]).
    pub fn deadline(&self) -> Instant {
        match &self.native {
            NativeApproval::Codex(token) => token.request().deadline,
            NativeApproval::Acp(token) => token.deadline(),
            NativeApproval::Claude(token) => token.deadline(),
        }
    }

    /// The native token, for provider-specific answers. Using it bypasses this type's
    /// decision rules and its turn check, not the adapter's own checks: the adapter still
    /// accepts an answer after the request's turn has ended, until the request expires.
    pub fn native(&self) -> &NativeApproval {
        &self.native
    }

    /// Whether the request offers `decision`. It reads only the request, so a token that
    /// has gone stale can still say yes.
    pub fn offers(&self, decision: Decision) -> bool {
        self.choice(decision).is_some()
    }

    /// Allows this one request. See [`answer`](Self::answer).
    pub fn allow(&self) -> Result<ReplyTicket, SessionError> {
        self.answer(Decision::Allow)
    }

    /// Refuses this one request. See [`answer`](Self::answer).
    pub fn deny(&self) -> Result<ReplyTicket, SessionError> {
        self.answer(Decision::Deny)
    }

    /// Answers with the native choice for `decision`, from the table on this type. The
    /// ticket only observes writing the reply, not the tool's execution.
    ///
    /// # Errors
    ///
    /// [`SessionError::DecisionNotOffered`] without using the token, and
    /// [`SessionError::StaleApproval`] for a token that can't be used any more.
    /// [`SessionError::Closed`] and [`SessionError::Transport`] come from the adapter. An
    /// expired Codex token also ends its connection, as the adapter does.
    ///
    /// **A full reply queue depends on the protocol.** ACP and Claude return
    /// `Transport(Error::QueueFull)` and leave the token usable, so the answer can be
    /// repeated once earlier replies are written. Codex can't retry: its adapter uses the
    /// token up and ends the connection with [`SessionFailure::Overloaded`], and this
    /// returns [`SessionError::Closed`] with that failure. Its replies share
    /// [`CodexLimits::control_capacity`](crate::codex::CodexLimits::control_capacity) and
    /// `control_bytes` with interrupts and the adapter's own replies until each is written.
    pub fn answer(&self, decision: Decision) -> Result<ReplyTicket, SessionError> {
        let (reply, ended) = self.claim(decision);
        // With the facade's lock released: publishing a failure settles tickets and closes
        // the event stream, and a host's waker that runs then may call back into the
        // session.
        if let Some(ended) = ended {
            ended.publish();
        }
        reply
    }

    /// Makes the native claim under the facade's lock, and returns the failure that a
    /// Codex claim caused, to be published without it.
    fn claim(
        &self,
        decision: Decision,
    ) -> (Result<ReplyTicket, SessionError>, Option<codex::Ended>) {
        // Held until the native claim is made: receiving the turn's end takes the same
        // lock, so a reply is admitted before that end or refused as stale, never after
        // it. The adapters only admit the reply here: none of them waits for the pipe,
        // settles a ticket or closes the event stream.
        let _turn = match &self.turn {
            Some((core, epoch)) => {
                let state = crate::protocol::lock(&core.state);
                if state.epoch != *epoch {
                    return (Err(SessionError::StaleApproval), None);
                }
                Some(state)
            }
            None => None,
        };
        let Some(choice) = self.choice(decision) else {
            return (Err(SessionError::DecisionNotOffered), None);
        };
        if let (NativeApproval::Codex(token), Choice::Codex(decision)) = (&self.native, &choice) {
            let (reply, ended) = token.claim(decision.clone());
            let reply = reply.map(|ticket| ReplyTicket(Reply::Codex(ticket)));
            return (reply.map_err(Into::into), ended);
        }
        (self.admit(choice), None)
    }

    /// Admits an ACP or Claude reply. Neither adapter ends its connection here.
    fn admit(&self, choice: Choice) -> Result<ReplyTicket, SessionError> {
        let reply = match (&self.native, choice) {
            (NativeApproval::Acp(token), Choice::AcpSelect(option)) => {
                Reply::Acp(token.select(&option)?)
            }
            (NativeApproval::Acp(token), Choice::AcpCancel) => Reply::Acp(token.cancel()?),
            (NativeApproval::Claude(token), choice) => {
                let input = match choice {
                    Choice::ClaudeAllow(input) => Some(input),
                    Choice::ClaudeDeny => None,
                    _ => return Err(SessionError::DecisionNotOffered),
                };
                // Taken first: once the session is gone, `respond` fails too.
                let transport = token.transport_error().unwrap_or_default();
                let ticket = token
                    .respond(input.as_ref(), None)
                    .map_err(claude_reply_error)?;
                Reply::Claude(ticket, transport)
            }
            _ => return Err(SessionError::DecisionNotOffered),
        };
        Ok(ReplyTicket(reply))
    }

    fn choice(&self, decision: Decision) -> Option<Choice> {
        match &self.native {
            NativeApproval::Codex(token) => {
                codex_choice(&token.request().decisions(), decision).map(Choice::Codex)
            }
            NativeApproval::Acp(token) => acp_choice(token.request(), decision),
            NativeApproval::Claude(token) => claude_choice(token.request(), decision),
        }
    }
}

/// `accept` to allow; `decline`, else `cancel`, to deny. Never `acceptForSession` or an
/// amendment, which widen permission.
pub(super) fn codex_choice(offered: &[Value], decision: Decision) -> Option<Value> {
    let wanted: &[&str] = match decision {
        Decision::Allow => &["accept"],
        Decision::Deny => &["decline", "cancel"],
    };
    wanted
        .iter()
        .find(|choice| offered.iter().any(|offer| offer == **choice))
        .map(|choice| Value::from(*choice))
}

/// By the option's spec-defined `kind`, never its ID, name or position. Never an
/// `*_always` option.
pub(super) fn acp_choice(params: &Value, decision: Decision) -> Option<Choice> {
    let kind = match decision {
        Decision::Allow => "allow_once",
        Decision::Deny => "reject_once",
    };
    let options = || params["options"].as_array().into_iter().flatten();
    // The reply carries only the option's ID. An ID that another option shares could
    // mean that one too, such as a persistent grant, so it's never sent: the first
    // option of the kind whose ID is its own is the choice.
    let unique = |id: &str| options().filter(|other| other["optionId"] == id).count() == 1;
    let option = options()
        .filter(|option| option["kind"] == kind)
        .filter_map(|option| option["optionId"].as_str())
        .find(|id| unique(id));
    match (option, decision) {
        (Some(id), _) => Some(Choice::AcpSelect(id.to_owned())),
        (None, Decision::Deny) => Some(Choice::AcpCancel),
        (None, Decision::Allow) => None,
    }
}

/// Allow replays the request's own input object unchanged; without one, there's nothing
/// to allow.
pub(super) fn claude_choice(request: &Value, decision: Decision) -> Option<Choice> {
    match decision {
        Decision::Allow => request
            .pointer("/request/input")
            .filter(|input| input.is_object())
            .cloned()
            .map(Choice::ClaudeAllow),
        Decision::Deny => Some(Choice::ClaudeDeny),
    }
}

/// Claude's adapter says `Closed` for a token that isn't live any more.
fn claude_reply_error(error: crate::Error) -> SessionError {
    match error {
        crate::Error::Closed => SessionError::StaleApproval,
        error => SessionError::Transport(error),
    }
}

enum Reply {
    Codex(codex::ReplyTicket),
    Acp(acp::RequestTicket),
    /// With the session's transport detail, which the ticket's failure doesn't carry.
    Claude(claude::Ticket, Arc<OnceLock<RpcTransportError>>),
    Pi(pi::Ticket),
}

/// Observes writing one approval reply or dialog answer. Dropping it changes nothing.
pub struct ReplyTicket(Reply);

impl fmt::Debug for ReplyTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ReplyTicket").field(&self.outcome()).finish()
    }
}

impl ReplyTicket {
    /// A Pi dialog answer's ticket.
    pub(super) fn pi(ticket: pi::Ticket) -> Self {
        Self(Reply::Pi(ticket))
    }

    /// The settled outcome, if any.
    pub fn outcome(&self) -> Option<ReplyOutcome> {
        match &self.0 {
            Reply::Codex(ticket) => ticket.outcome().map(|o| codex_reply(&o)),
            Reply::Acp(ticket) => ticket.outcome().map(|o| acp_reply(&o)),
            Reply::Claude(ticket, transport) => {
                ticket.outcome().map(|o| claude_reply(&o, transport.get()))
            }
            Reply::Pi(ticket) => ticket.outcome().map(|o| pi_reply(&o)),
        }
    }

    /// Blocks until the outcome or `deadline`. `None` is a timeout; it cancels nothing.
    /// Use a blocking worker in async code, or `wait_async` (feature `tokio`).
    pub fn wait_until(&self, deadline: Instant) -> Option<ReplyOutcome> {
        match &self.0 {
            Reply::Codex(ticket) => ticket.wait_until(deadline).map(|o| codex_reply(&o)),
            Reply::Acp(ticket) => ticket.wait_until(deadline).map(|o| acp_reply(&o)),
            Reply::Claude(ticket, transport) => ticket
                .wait_until(deadline)
                .map(|o| claude_reply(&o, transport.get())),
            Reply::Pi(ticket) => ticket.wait_until(deadline).map(|o| pi_reply(&o)),
        }
    }

    /// The outcome, without blocking a thread (feature `tokio`): the adapter wakes the
    /// task when the reply is written or proven otherwise. It always settles: when the
    /// write finishes, or when the session ends ([`Session::close`](super::Session::close),
    /// Drop or a failure settle every ticket). Once settled, every call returns the same
    /// outcome at once.
    ///
    /// Cancel-safe: dropping the future cancels nothing, and the reply is still written.
    /// It spawns nothing and keeps nothing alive but the ticket.
    #[cfg(feature = "tokio")]
    pub async fn wait_async(&self) -> ReplyOutcome {
        match &self.0 {
            Reply::Codex(ticket) => codex_reply(&*ticket.completion().settled().await),
            Reply::Acp(ticket) => acp_reply(&*ticket.completion().settled().await),
            Reply::Claude(ticket, transport) => {
                claude_reply(&*ticket.completion().settled().await, transport.get())
            }
            Reply::Pi(ticket) => pi_reply(&*ticket.completion().settled().await),
        }
    }
}

/// Whether an approval reply or a dialog answer was written. Not the agent's acceptance or
/// the tool's result.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReplyOutcome {
    /// Written and flushed to the agent.
    Written,
    /// Proven not written, because the session ended or the agent withdrew the request.
    NotWritten(SessionFailure),
    /// Not confirmed: it may have reached the agent. Never resend it.
    Unknown(SessionFailure),
}

pub(super) fn codex_reply(outcome: &codex::ReplyOutcome) -> ReplyOutcome {
    match outcome {
        codex::ReplyOutcome::Written => ReplyOutcome::Written,
        codex::ReplyOutcome::Unknown(failure) => ReplyOutcome::Unknown(failure.clone().into()),
    }
}

pub(super) fn acp_reply(outcome: &acp::RequestOutcome) -> ReplyOutcome {
    match outcome {
        // A reply has no native response; any answer comes after the write.
        acp::RequestOutcome::Written
        | acp::RequestOutcome::Response(_)
        | acp::RequestOutcome::RemoteError(_) => ReplyOutcome::Written,
        acp::RequestOutcome::NotSent(failure) => ReplyOutcome::NotWritten(failure.clone().into()),
        acp::RequestOutcome::OutcomeUnknown { failure, .. } => {
            ReplyOutcome::Unknown(failure.clone().into())
        }
    }
}

/// `transport` is why the session's transport failed, if the adapter kept it.
pub(super) fn claude_reply(
    outcome: &claude::Outcome,
    transport: Option<&RpcTransportError>,
) -> ReplyOutcome {
    let mapped = |failure: &claude::Failure| error::claude_failure(*failure, transport.cloned());
    match outcome {
        claude::Outcome::Written | claude::Outcome::Response(_) => ReplyOutcome::Written,
        claude::Outcome::Failed {
            failure,
            may_have_been_written: false,
        } => ReplyOutcome::NotWritten(mapped(failure)),
        claude::Outcome::Failed { failure, .. } => ReplyOutcome::Unknown(mapped(failure)),
    }
}

/// A dialog answer has no response: Pi sends nothing back.
pub(super) fn pi_reply(outcome: &pi::Outcome) -> ReplyOutcome {
    match outcome {
        pi::Outcome::Written | pi::Outcome::Response(_) | pi::Outcome::CommandError(_) => {
            ReplyOutcome::Written
        }
        pi::Outcome::NotSent(failure) => ReplyOutcome::NotWritten(failure.clone().into()),
        pi::Outcome::OutcomeUnknown { failure, .. } => {
            ReplyOutcome::Unknown(failure.clone().into())
        }
        // Only an abort settles this way, never a dialog answer.
        pi::Outcome::RunEnded => ReplyOutcome::NotWritten(SessionFailure::Protocol),
    }
}

/// What an automatic [`ApprovalPolicy`] answered, on the request's event.
#[non_exhaustive]
pub struct AutoAnswer {
    /// The decision sent: the policy's, or [`Decision::Deny`] when
    /// [`ApprovalPolicy::AutoAllow`] found no one-time allow.
    pub decision: Decision,
    /// The reply's write ticket, or why it couldn't be sent. After an error the request
    /// is still pending: the event's token can answer it, or it expires.
    pub reply: Result<ReplyTicket, SessionError>,
}

impl fmt::Debug for AutoAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AutoAnswer")
            .field("decision", &self.decision)
            .field("reply", &self.reply)
            .finish()
    }
}

/// Answers `approval` with `policy`'s decision, falling back from allow to deny.
pub(super) fn auto_answer(
    approval: &SessionApproval,
    policy: ApprovalPolicy,
) -> Option<AutoAnswer> {
    let mut decision = policy.decision()?;
    if decision == Decision::Allow && !approval.offers(Decision::Allow) {
        decision = Decision::Deny;
    }
    Some(AutoAnswer {
        decision,
        reply: approval.answer(decision),
    })
}
