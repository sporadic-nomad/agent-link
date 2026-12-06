//! The short-lived thread that starts or restores the native session.
//!
//! It only waits on request tickets, which settle independently of event consumption,
//! and holds the facade lock only around an admission that event mapping depends on.
//! Closing the adapter settles every ticket, so the thread ends promptly on close.
use std::sync::Arc;
use std::time::Instant;

use serde_json::{Value, json};

use super::{Adapter, Core, Phase, SessionError, SessionFailure, SessionInfo, lock};
use crate::{acp, claude, codex, pi};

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
    let step = |ticket: Result<codex::RequestTicket, codex::CodexError>| {
        let ticket = ticket.map_err(|e| refused(failure(), e.into(), plan.deadline))?;
        settle(failure(), ticket.wait_until(plan.deadline), codex_outcome)
    };
    step(app.initialize(&plan.client_name, &plan.client_version, plan.deadline))?;
    if core.closed() {
        return Err(SessionFailure::Closed);
    }
    match &plan.resume {
        Some(id) => step(app.thread_resume(id, json!({}), plan.deadline))?,
        None => step(app.thread_start(json!({}), plan.deadline))?,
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
    let admit = |ticket: Result<acp::RequestTicket, acp::AcpError>| {
        ticket.map_err(|e| refused(failure(), e.into(), plan.deadline))
    };
    wait(admit(client.initialize(
        &plan.client_name,
        &plan.client_version,
        plan.deadline,
    ))?)?;
    let cwd = plan.cwd.as_deref().unwrap_or_default();
    let ticket = {
        // Admission and the recorded load request are atomic with event mapping, so
        // every update before the load response is marked as replayed.
        let mut state = lock(&core.state);
        if state.phase == Phase::Closed {
            return Err(SessionFailure::Closed);
        }
        match &plan.resume {
            None => admit(client.session_new(cwd, plan.deadline))?,
            Some(id) => {
                let initialized = client.snapshot().initialized;
                let method = initialized.as_deref().and_then(acp_restore);
                match method {
                    Some("session/resume") => admit(client.session_resume(id, cwd, plan.deadline))?,
                    Some(_) => {
                        let ticket = admit(client.session_load(id, cwd, plan.deadline))?;
                        state.acp_load = Some(ticket.id().to_owned());
                        ticket
                    }
                    None => return Err(SessionFailure::ResumeUnsupported),
                }
            }
        }
    };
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
            // Only dialog replies settle as written.
            pi::Outcome::Written => Err(SessionFailure::Protocol),
            pi::Outcome::NotSent(failure) | pi::Outcome::OutcomeUnknown { failure, .. } => {
                Err(failure.clone().into())
            }
        }
    })?;
    Ok(session.snapshot().session_id)
}
