//! Bounded stable-v1 Agent Client Protocol over owned stdio (`acp` feature).
//!
//! Initialize before creating or strictly restoring one session. Prompts complete
//! only on their native response; updates, writes and cancellation are not completion.
//! All requests have absolute deadlines. EOF, protocol errors, event saturation and
//! timeout terminate the connection and settle tickets without automatic replay.
//! Filesystem/terminal reverse methods are unadvertised and rejected with -32601.
//! No SDK, async runtime, callbacks, persistence or automatic permission policy.
//! Use the built-in `opencode` or `antigravity` profile for ACP launch options.
//! Profile-based launches use unattended permission settings by default.
//! OpenCode and Antigravity restore using the exact session ID with
//! [`AcpClient::session_load`] or [`AcpClient::session_resume`] after initialization.
//! A session's model, effort and mode are set with
//! [`AcpClient::session_set_config_option`] and [`AcpClient::session_set_mode`], and only
//! to values that it offers.
//! See `docs/rpc-and-native-adapters.md#agent-client-protocol-acp` in the public manual
//! for the supported subset; its validation-evidence section records provenance.
//!
//! Once input closure is observed, new ordinary/control requests return
//! `Transport(crate::Error::Closed)` and approval replies return `StaleApproval`
//! without consuming their tokens. This is input-only: `snapshot().failure` stays
//! unset while incoming native responses/events drain. Existing absolute request
//! and approval deadlines still apply; automatic replies are skipped when unsendable.

mod client;
mod dispatch;
mod framing;
mod ingress;
mod types;
pub use types::*;

use dispatch::run;
#[cfg(test)]
use dispatch::{maintenance, run_loop, take_write};
use framing::{encode, validate_json, validate_limits};
use ingress::ingress;

use crate::portable::{
    EventContext, EventKind, EventV1, Provider, RequestId, TextPhase, TextUpdate,
};
use crate::protocol::{Completion, Queue, lock};
use crate::rpc::{RpcChild, RpcEvent, RpcSpawn, RpcUtf8Mode, RpcWriteOutcome, RpcWriteStatus};
use crate::{Error, SessionId};
use crossbeam_channel::{Receiver, Sender, bounded};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Stable-v1 schema provenance; not a provider version allowlist.
pub const PROTOCOL_REVISION: &str = "0849001ca66fb975fc01111ddab9093bc8304e98";

/// Offline evidence for this bounded subset; not live provider interoperability.
pub const COMPATIBILITY_EVIDENCE: &[crate::agent::compatibility::Evidence] = &[
    crate::agent::compatibility::Evidence {
        operation: "ACP stable-v1 initialize, strict session restore, modes and config options, prompt/cancel and permissions",
        kind: crate::agent::compatibility::EvidenceKind::SyntheticFixture,
        cli_version: None,
        platform: None,
        source: "tests/fixtures/acp/stable-v1.json",
    },
];

#[derive(Clone)]
enum Action {
    Initialize,
    New,
    Restore { id: String, method: &'static str },
    SetMode(String),
    SetConfigOption,
    Prompt,
    Cancel,
    Control,
}
type Pending = crate::protocol::Pending<Action, RequestOutcome, RequestOutcome>;
struct Offered {
    nonce: u64,
    id: Value,
    params: Arc<Value>,
    deadline: Instant,
    bytes: usize,
}
#[derive(Default)]
struct State {
    snapshot: Snapshot,
    // Sticky input-only closure; output continues until its genuine terminal event.
    input_closed: bool,
    next: u64,
    mutation: bool,
    pending: VecDeque<Pending>,
    permissions: HashMap<String, Offered>,
    /// The last admitted prompt's request ID, and whether the agent has sent a
    /// notification or a request of its own while that prompt was on its way or awaiting
    /// its response. Recorded as each record is read, never as its event is.
    #[cfg_attr(not(feature = "session"), allow(dead_code))]
    prompt_activity: Option<(String, bool)>,
}
struct Shared {
    generation: SessionId,
    limits: AcpLimits,
    native_events: NativeEvents,
    state: Mutex<State>,
    events: Arc<Queue<QueuedEvent>>,
    wake: Sender<()>,
    #[cfg(feature = "tools")]
    mcp_servers: Value,
}

/// Owned connection. Drop settles tickets and asynchronously tears down the child.
/// Event consumers never own process lifetime. No host call waits on child I/O.
pub struct AcpClient {
    shared: Arc<Shared>,
}

impl Shared {
    fn wake(&self) {
        let _ = self.wake.try_send(());
    }
    fn check_open(&self, state: &State, deadline: Instant) -> Result<(), AcpError> {
        if let Some(failure) = &state.snapshot.failure {
            return Err(AcpError::Closed(failure.clone()));
        }
        if state.input_closed {
            return Err(Error::Closed.into());
        }
        if deadline <= Instant::now() {
            return Err(Error::InvalidInput("ACP deadline already expired".into()).into());
        }
        Ok(())
    }
    fn enqueue(
        &self,
        state: &mut State,
        id: Option<String>,
        action: Action,
        value: Value,
        control: bool,
        deadline: Instant,
    ) -> Result<RequestTicket, AcpError> {
        if state.input_closed {
            return Err(Error::Closed.into());
        }
        let line = encode(&value, self.limits.max_frame_bytes)?;
        let bytes = line.len() + 1;
        crate::protocol::admit(
            &state.pending,
            bytes,
            control,
            if control {
                self.limits.control_capacity
            } else {
                self.limits.pending_requests
            },
            if control {
                self.limits.control_bytes
            } else {
                self.limits.pending_bytes
            },
        )?;
        let completion = Completion::new();
        let ticket = RequestTicket {
            id: id.clone().unwrap_or_default(),
            completion: Arc::clone(&completion),
        };
        state.pending.push_back(Pending {
            id,
            action,
            line: Some(line),
            dispatched: false,
            receipt: None,
            deadline,
            bytes,
            control,
            request: Some(completion),
            request_outcome: None,
            reply: None,
            responded: false,
        });
        Ok(ticket)
    }
    fn permission_reply(
        &self,
        key: &str,
        nonce: u64,
        option: Option<&str>,
    ) -> Result<RequestTicket, AcpError> {
        let mut state = lock(&self.state);
        let offered = state.permissions.get(key).ok_or(AcpError::StaleApproval)?;
        if offered.nonce != nonce
            || offered.deadline <= Instant::now()
            || state.snapshot.failure.is_some()
            || state.input_closed
        {
            return Err(AcpError::StaleApproval);
        }
        if option.is_some_and(|id| {
            !offered.params["options"]
                .as_array()
                .is_some_and(|opts| opts.iter().any(|opt| opt["optionId"].as_str() == Some(id)))
        }) {
            return Err(AcpError::InvalidDecision);
        }
        let outcome = match option {
            Some(id) => json!({"outcome":"selected","optionId":id}),
            None => json!({"outcome":"cancelled"}),
        };
        let frame = json!({"jsonrpc":"2.0","id":offered.id,"result":{"outcome":outcome}});
        let deadline = offered
            .deadline
            .min(Instant::now() + self.limits.control_timeout);
        let ticket = self.enqueue(&mut state, None, Action::Control, frame, true, deadline)?;
        state.permissions.remove(key);
        drop(state);
        self.wake();
        Ok(ticket)
    }
    fn cancel(&self, prompt: Option<&str>, deadline: Instant) -> Result<RequestTicket, AcpError> {
        let mut state = lock(&self.state);
        self.check_open(&state, deadline)?;
        if !state.snapshot.prompting {
            return Err(AcpError::InvalidState);
        }
        if let Some(prompt) = prompt {
            let written = state.pending.iter().any(|p| {
                p.id.as_deref() == Some(prompt)
                    && !p.responded
                    && matches!(
                        p.receipt.as_ref().map(crate::rpc::RpcWriteReceipt::status),
                        Some(RpcWriteStatus::Finished(RpcWriteOutcome::Written))
                    )
            });
            if !written {
                return Err(AcpError::InvalidState);
            }
        }
        let id = state
            .snapshot
            .session_id
            .as_ref()
            .ok_or(AcpError::InvalidState)?;
        // Preflight the entire cancellation batch so refusal has no wire side effects.
        let cancel = json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}});
        let replies: Vec<_> = state
            .permissions
            .values()
            .map(
                |p| json!({"jsonrpc":"2.0","id":p.id,"result":{"outcome":{"outcome":"cancelled"}}}),
            )
            .collect();
        let batch_bytes =
            std::iter::once(&cancel)
                .chain(&replies)
                .try_fold(0usize, |bytes, frame| {
                    encode(frame, self.limits.max_frame_bytes)
                        .map(|line| bytes.saturating_add(line.len() + 1))
                })?;
        let (count, bytes) = state
            .pending
            .iter()
            .filter(|p| p.control)
            .fold((0, 0), |(n, b), p| (n + 1, b + p.bytes));
        if 1 + replies.len() > self.limits.control_capacity.saturating_sub(count)
            || batch_bytes > self.limits.control_bytes.saturating_sub(bytes)
        {
            return Err(Error::QueueFull.into());
        }
        let ticket = self.enqueue(&mut state, None, Action::Cancel, cancel, true, deadline)?;
        for frame in replies {
            self.enqueue(&mut state, None, Action::Control, frame, true, deadline)?;
        }
        state.permissions.clear();
        drop(state);
        self.wake();
        Ok(ticket)
    }
    fn stop(&self, failure: Failure) {
        let settled = {
            let mut state = lock(&self.state);
            let failure = state.snapshot.failure.get_or_insert(failure).clone();
            state.permissions.clear();
            // Every completion stays registered until it is settled below. A second
            // caller, such as a host's close that races the dispatcher's own failure,
            // then settles them too, instead of returning before the first has finished.
            let mut settled = Vec::new();
            for p in &mut state.pending {
                let write = p.receipt.as_ref().and_then(|r| match r.status() {
                    RpcWriteStatus::Finished(w) => Some(w),
                    _ => None,
                });
                let outcome = p.request_outcome.get_or_insert_with(|| {
                    if p.id.is_none() && write == Some(RpcWriteOutcome::Written) {
                        RequestOutcome::Written
                    } else if !p.dispatched || matches!(write, Some(RpcWriteOutcome::NotWritten(_)))
                    {
                        RequestOutcome::NotSent(failure.clone())
                    } else {
                        RequestOutcome::OutcomeUnknown {
                            failure: failure.clone(),
                            write,
                        }
                    }
                });
                for completion in p.request.iter().chain(&p.reply) {
                    settled.push((Arc::clone(completion), outcome.clone()));
                }
            }
            settled
        };
        // Never under the lock: settling a ticket wakes its waiters.
        for (completion, outcome) in settled {
            completion.finish(outcome);
        }
        // The failure refuses every admission, so all that was registered is settled now.
        let pending = std::mem::take(&mut lock(&self.state).pending);
        drop(pending);
        self.events.close();
        self.wake();
    }
}
fn next_nonce(state: &mut State) -> Result<u64, AcpError> {
    state.next = state.next.checked_add(1).ok_or(AcpError::InvalidState)?;
    Ok(state.next)
}
fn next_id(state: &mut State, generation: SessionId) -> Result<String, AcpError> {
    Ok(format!("acp-{generation}-{}", next_nonce(state)?))
}

#[cfg(test)]
mod tests;
