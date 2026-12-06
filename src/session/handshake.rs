//! The short-lived thread that starts or restores the native session.
//!
//! It only waits on request tickets, which settle independently of event consumption,
//! and holds the facade lock only around an admission that event mapping depends on.
//! Closing the adapter settles every ticket, so the thread ends promptly on close.
//!
//! A follow-up request can find the adapter's request budget full: an adapter charges a
//! request until its dispatcher has released it, which is after the ticket's waiter (or
//! the response's reader) wakes. With a budget of one request, the request before still
//! holds the only slot then. So the facade's own follow-up requests wait for a slot within
//! their deadline ([`admit`]), here and in [`pi_recheck`].
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{Adapter, Core, Phase, SessionError, SessionFailure, SessionInfo, Turn, lock};
use crate::{acp, claude, codex, pi};

/// How long to wait before asking an adapter for a request slot again. Adapters don't
/// signal a freed slot; their dispatchers release one within their next pass.
const ADMISSION_RETRY: Duration = Duration::from_millis(2);

/// Whether an adapter refused a request only because its request budget is full.
fn is_full(error: &SessionError) -> bool {
    matches!(error, SessionError::Transport(crate::Error::QueueFull))
}

/// Admits one of the facade's own follow-up requests, asking again while the adapter's
/// request budget is full. It gives up at `deadline` or once `closed` says that the
/// session has ended, with the last refusal; every other result is returned at once.
pub(super) fn admit<T>(
    deadline: Instant,
    closed: impl Fn() -> bool,
    mut request: impl FnMut() -> Result<T, SessionError>,
) -> Result<T, SessionError> {
    loop {
        match request() {
            Err(error) if is_full(&error) && !closed() && Instant::now() < deadline => {
                std::thread::sleep(ADMISSION_RETRY);
            }
            result => return result,
        }
    }
}

pub(super) struct Plan {
    pub(super) client_name: String,
    pub(super) client_version: String,
    pub(super) resume: Option<String>,
    pub(super) cwd: Option<String>,
    pub(super) deadline: Instant,
}

pub(super) fn run(core: Arc<Core>, adapter: Arc<Adapter>, plan: Plan) {
    let result = match &*adapter {
        Adapter::Codex(app) => codex_handshake(&core, app, &plan),
        Adapter::Acp(client) => acp_handshake(&core, client, &plan),
        Adapter::Claude(session) => claude_handshake(session, &plan),
        Adapter::Pi(session) => pi_handshake(session, &plan),
    };
    match result {
        Ok(session_id) => {
            let info = SessionInfo {
                protocol: core.protocol,
                session_id,
            };
            let ready = {
                let mut state = lock(&core.state);
                // A concurrent close or failure has already settled readiness.
                let ready = state.phase == Phase::Starting && state.failure.is_none();
                if ready {
                    state.phase = Phase::Ready;
                }
                ready
            };
            if ready {
                core.ready.finish(Ok(info));
            }
        }
        Err(failure) => core.fail(&adapter, failure),
    }
}

/// Why a handshake step ended: its own failure, or the adapter's if it has one.
fn settle<T>(
    adapter_failure: Option<SessionFailure>,
    outcome: Option<Arc<T>>,
    classify: impl FnOnce(&T) -> Result<(), SessionFailure>,
) -> Result<(), SessionFailure> {
    match outcome {
        None => Err(adapter_failure.unwrap_or(SessionFailure::DeadlineExceeded)),
        Some(outcome) => classify(&outcome),
    }
}

/// An admission that the adapter refused: its terminal reason if it has one.
fn refused(
    adapter_failure: Option<SessionFailure>,
    error: SessionError,
    deadline: Instant,
) -> SessionFailure {
    match error {
        SessionError::Closed(failure) => failure,
        _ => adapter_failure.unwrap_or_else(|| expired_or(deadline, SessionFailure::WriteFailed)),
    }
}

/// An adapter refuses a request whose deadline has passed before writing anything: that
/// is the startup timeout, not a failed write.
fn expired_or(deadline: Instant, otherwise: SessionFailure) -> SessionFailure {
    if deadline <= Instant::now() {
        SessionFailure::DeadlineExceeded
    } else {
        otherwise
    }
}

fn codex_outcome(outcome: &codex::RequestOutcome) -> Result<(), SessionFailure> {
    match outcome {
        codex::RequestOutcome::Response(_) => Ok(()),
        codex::RequestOutcome::RemoteError(_) => Err(SessionFailure::Rejected),
        codex::RequestOutcome::NotSent(failure)
        | codex::RequestOutcome::OutcomeUnknown { failure, .. } => Err(failure.clone().into()),
    }
}

fn codex_handshake(
    core: &Core,
    app: &codex::CodexAppServer,
    plan: &Plan,
) -> Result<Option<String>, SessionFailure> {
    let failure = || app.failure().map(SessionFailure::from);
    let step = |request: &dyn Fn() -> Result<codex::RequestTicket, codex::CodexError>| {
        let request = || request().map_err(SessionError::from);
        let ticket = admit(plan.deadline, || core.closed(), request)
            .map_err(|e| refused(failure(), e, plan.deadline))?;
        settle(failure(), ticket.wait_until(plan.deadline), codex_outcome)
    };
    step(&|| app.initialize(&plan.client_name, &plan.client_version, plan.deadline))?;
    if core.closed() {
        return Err(SessionFailure::Closed);
    }
    match &plan.resume {
        Some(id) => step(&|| app.thread_resume(id, json!({}), plan.deadline))?,
        None => step(&|| app.thread_start(json!({}), plan.deadline))?,
    }
    Ok(app.snapshot().thread_id)
}

fn acp_outcome(outcome: &acp::RequestOutcome) -> Result<(), SessionFailure> {
    match outcome {
        acp::RequestOutcome::Response(_) => Ok(()),
        acp::RequestOutcome::RemoteError(_) => Err(SessionFailure::Rejected),
        // Only replies settle as written; a request without a response is a violation.
        acp::RequestOutcome::Written => Err(SessionFailure::Protocol),
        acp::RequestOutcome::NotSent(failure)
        | acp::RequestOutcome::OutcomeUnknown { failure, .. } => Err(failure.clone().into()),
    }
}

/// Which restore method the agent's `initialize` result advertises: `session/resume`
/// first, because it doesn't replay history, then `session/load`.
pub(super) fn acp_restore(initialized: &Value) -> Option<&'static str> {
    let caps = &initialized["agentCapabilities"];
    if caps["sessionCapabilities"]["resume"].is_object() {
        Some("session/resume")
    } else if caps["loadSession"].as_bool() == Some(true) {
        Some("session/load")
    } else {
        None
    }
}

fn acp_handshake(
    core: &Core,
    client: &acp::AcpClient,
    plan: &Plan,
) -> Result<Option<String>, SessionFailure> {
    let failure = || client.failure().map(SessionFailure::from);
    let wait = |ticket: acp::RequestTicket| {
        settle(failure(), ticket.wait_until(plan.deadline), acp_outcome)
    };
    let initialize = client
        .initialize(&plan.client_name, &plan.client_version, plan.deadline)
        .map_err(|e| refused(failure(), e.into(), plan.deadline))?;
    wait(initialize)?;
    let cwd = plan.cwd.as_deref().unwrap_or_default();
    let restore = match &plan.resume {
        None => None,
        Some(id) => {
            let initialized = client.snapshot().initialized;
            let method = initialized.as_deref().and_then(acp_restore);
            Some((id, method.ok_or(SessionFailure::ResumeUnsupported)?))
        }
    };
    let request = || -> Result<acp::RequestTicket, SessionError> {
        // Admission and the recorded load request are atomic with event mapping, so
        // every update before the load response is marked as replayed. The lock is held
        // for one attempt only, never while waiting for a slot.
        let mut state = lock(&core.state);
        if state.phase == Phase::Closed {
            return Err(SessionError::Closed(SessionFailure::Closed));
        }
        let ticket = match restore {
            None => client.session_new(cwd, plan.deadline)?,
            Some((id, "session/resume")) => client.session_resume(id, cwd, plan.deadline)?,
            Some((id, _)) => {
                let ticket = client.session_load(id, cwd, plan.deadline)?;
                state.acp_load = Some(ticket.id().to_owned());
                ticket
            }
        };
        Ok(ticket)
    };
    let ticket = admit(plan.deadline, || core.closed(), request)
        .map_err(|e| refused(failure(), e, plan.deadline))?;
    wait(ticket)?;
    Ok(client.snapshot().session_id)
}

fn claude_handshake(
    session: &claude::ClaudeSession,
    plan: &Plan,
) -> Result<Option<String>, SessionFailure> {
    let failure = || super::claude_failure(session);
    let ticket = session.initialize(plan.deadline).map_err(|_| {
        failure().unwrap_or_else(|| expired_or(plan.deadline, SessionFailure::WriteFailed))
    })?;
    settle(failure(), ticket.wait_until(plan.deadline), |outcome| {
        match outcome {
            // A control error response is a refusal; the snapshot records only success.
            claude::Outcome::Response(_) if session.snapshot().initialized => Ok(()),
            claude::Outcome::Response(_) => Err(SessionFailure::Rejected),
            claude::Outcome::Written => Err(SessionFailure::Protocol),
            claude::Outcome::Failed { failure: ended, .. } => {
                Err(failure().unwrap_or((*ended).into()))
            }
        }
    })?;
    // A resumed ID is exact: the adapter fails the session if Claude reports another.
    Ok(plan
        .resume
        .clone()
        .or_else(|| session.snapshot().session_id))
}

/// `get_state`, whose response binds the session's identity. For a resumed session the
/// adapter accepts only the exact ID, and fails the session on another one before the
/// ticket settles.
fn pi_handshake(session: &pi::PiSession, plan: &Plan) -> Result<Option<String>, SessionFailure> {
    let failure = || session.failure().map(SessionFailure::from);
    let ticket = session
        .get_state(plan.deadline)
        .map_err(|e| refused(failure(), e.into(), plan.deadline))?;
    settle(failure(), ticket.wait_until(plan.deadline), |outcome| {
        match outcome {
            pi::Outcome::Response(_) if session.snapshot().session_id.is_some() => Ok(()),
            // Another session's identity: the adapter's failure says so.
            pi::Outcome::Response(_) => Err(failure().unwrap_or(SessionFailure::Protocol)),
            pi::Outcome::CommandError(_) => Err(SessionFailure::Rejected),
            // Only dialog replies settle as written, and only aborts as run-ended.
            pi::Outcome::Written | pi::Outcome::RunEnded => Err(SessionFailure::Protocol),
            pi::Outcome::NotSent(failure) | pi::Outcome::OutcomeUnknown { failure, .. } => {
                Err(failure.clone().into())
            }
        }
    })?;
    Ok(session.snapshot().session_id)
}

/// Admits the identity check of a handled Pi prompt that found the request budget full,
/// on a thread of its own: the event receive that asked for it must not wait. Each attempt
/// records the request under the facade lock, so its response can't be mapped before it's
/// known. It ends with the admission, with the session, or at `deadline` by ending the
/// session: without the check, nothing more may be sent.
pub(super) fn pi_recheck(core: &Core, adapter: &Adapter, deadline: Instant) {
    let Adapter::Pi(session) = adapter else {
        return;
    };
    let attempt = || -> Result<(), SessionError> {
        let mut state = lock(&core.state);
        let Some(Turn::Pi { recheck, .. }) = &mut state.turn else {
            // The session ended meanwhile, which also ended the turn's wait.
            return Ok(());
        };
        *recheck = Some(session.get_state(deadline)?.id().to_owned());
        Ok(())
    };
    if admit(deadline, || core.closed(), attempt).is_err() && !core.closed() {
        core.fail(adapter, expired_or(deadline, SessionFailure::Protocol));
    }
}
