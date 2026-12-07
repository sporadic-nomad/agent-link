//! Single-use permission capabilities and response admission.

use super::*;

/// Generation-bound single-use capability. Cancellation, timeout and close revoke it.
/// No host code executes in the dispatcher. Dropping the token does not authorize.
#[derive(Clone)]
pub struct Approval {
    pub(super) shared: Weak<Shared>,
    pub(super) id: String,
    pub(super) nonce: u64,
    pub(super) deadline: Instant,
    pub(super) request: Arc<Value>,
    pub(super) seq: u64,
    pub(super) generation: SessionId,
}
impl Approval {
    /// Full native request, including tool input and extension fields.
    pub fn request(&self) -> &Value {
        &self.request
    }
    /// Local generation and transport sequence that originated this capability.
    pub fn origin(&self) -> (SessionId, u64) {
        (self.generation, self.seq)
    }
    /// Opaque native control request ID, preserved exactly.
    pub fn request_id(&self) -> &str {
        &self.id
    }
    /// Absolute local capability deadline.
    pub fn deadline(&self) -> Instant {
        self.deadline
    }
    /// Where the session keeps why its transport failed, for the session facade's reply
    /// tickets: final once a ticket has settled with [`Failure::Transport`]. `None` once
    /// the session is gone, when [`Self::respond`] fails too.
    #[cfg(feature = "session")]
    pub(crate) fn transport_error(&self) -> Option<Arc<OnceLock<RpcTransportError>>> {
        Some(Arc::clone(&self.shared.upgrade()?.transport_error))
    }
    /// Allow with provider-native updated input, or deny with a message. Responses
    /// use reserved control admission; a queue rejection leaves the token usable.
    /// `updated_input` is serialized and bounded before locking. No permissions added.
    pub fn respond(
        &self,
        updated_input: Option<&Value>,
        denial: Option<&str>,
    ) -> crate::Result<Ticket> {
        let shared = self.shared.upgrade().ok_or(Error::Closed)?;
        if updated_input.is_some() && denial.is_some()
            || updated_input.is_some_and(|v| !v.is_object())
        {
            return Err(Error::InvalidInput(
                "approval requires either object input or denial".into(),
            ));
        }
        if let Some(input) = updated_input {
            validate_json(input, shared.limits.frame_bytes)?;
        }
        if denial.is_some_and(|text| text.len() >= shared.limits.frame_bytes) {
            return Err(Error::InvalidInput("Claude denial exceeds limit".into()));
        }
        let response = if let Some(input) = updated_input {
            json!({"behavior":"allow","updatedInput":input})
        } else {
            json!({"behavior":"deny","message":denial.unwrap_or("Denied by host")})
        };
        let value = json!({"type":"control_response","response":{"subtype":"success","request_id":self.id,"response":response}});
        let line = encode(&value, shared.limits.frame_bytes)?;
        if line.len() >= shared.limits.frame_bytes {
            return Err(Error::InvalidInput("Claude approval exceeds limit".into()));
        }
        let mut state = lock(&shared.state);
        if state.snapshot.failure.is_some()
            || state.draining
            || !state
                .approvals
                .get(&self.id)
                .is_some_and(|p| p.nonce == self.nonce && p.deadline > Instant::now())
        {
            return Err(Error::Closed);
        }
        prune(&mut state);
        let bytes = line.len().saturating_add(64);
        if state.pending.iter().filter(|p| p.control).count() > shared.limits.control_pending
            || bytes
                > shared.limits.control_bytes.saturating_sub(
                    state
                        .pending
                        .iter()
                        .filter(|p| p.control)
                        .map(|p| p.bytes)
                        .sum(),
                )
        {
            return Err(Error::QueueFull);
        }
        state.approvals.remove(&self.id);
        let local_id = format!("agent-link-reply-{}-{}", shared.generation, state.next);
        state.next = state.next.checked_add(1).ok_or(Error::Closed)?;
        let ticket = Completion::new();
        state.pending.push_back(Pending {
            id: local_id,
            action: Action::Write,
            line: Some(line),
            receipt: None,
            deadline: self.deadline,
            ticket: Arc::clone(&ticket),
            committed: None,
            control: true,
            bytes,
            approval_id: Some(self.id.clone()),
            dispatched: false,
            results_before: None,
        });
        Ok(Ticket(ticket))
    }
}
