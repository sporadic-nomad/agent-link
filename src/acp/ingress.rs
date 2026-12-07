use super::*;

pub(super) fn ingress(shared: &Arc<Shared>, seq: u64, line: &str) -> Result<(), Failure> {
    if line.len() + 1 > shared.limits.max_frame_bytes {
        return Err(Failure::Protocol);
    }
    let frame: Value = serde_json::from_str(line).map_err(|_| Failure::Protocol)?;
    if !frame.is_object() || frame["jsonrpc"] != "2.0" {
        return Err(Failure::Protocol);
    }
    if let Some(method) = frame.get("method") {
        let method = method
            .as_str()
            .filter(|m| !m.is_empty())
            .ok_or(Failure::Protocol)?;
        if frame.get("result").is_some() || frame.get("error").is_some() {
            return Err(Failure::Protocol);
        }
        let params = frame.get("params").unwrap_or(&Value::Null);
        if !params.is_null() && !params.is_object() && !params.is_array() {
            return Err(Failure::Protocol);
        }
        if matches!(method, "session/update" | "session/request_permission") && !params.is_object()
        {
            return Err(Failure::Protocol);
        }
        note_prompt_activity(&mut lock(&shared.state), seq);
        let mut permission = None;
        let mut kind = EventKind::Other;
        if let Some(id) = frame.get("id") {
            let key = request_key(id)?;
            let mut state = lock(&shared.state);
            if state.snapshot.failure.is_some() {
                return Ok(());
            }
            if method == "session/request_permission"
                && params["sessionId"].as_str() == state.snapshot.session_id.as_deref()
                && state.snapshot.session_id.is_some()
            {
                let options = params["options"].as_array().ok_or(Failure::Protocol)?;
                if options.is_empty()
                    || !params["toolCall"].is_object()
                    || options
                        .iter()
                        .any(|o| o["optionId"].as_str().is_none_or(|id| id.is_empty()))
                {
                    return Err(Failure::Protocol);
                }
                let bytes = line.len() + key.len();
                if state.permissions.contains_key(&key) {
                    return Err(Failure::Protocol);
                }
                if state.permissions.len() >= shared.limits.approvals
                    || bytes
                        > shared
                            .limits
                            .approval_bytes
                            .saturating_sub(state.permissions.values().map(|p| p.bytes).sum())
                {
                    return Err(Failure::Overloaded);
                }
                let nonce = next_nonce(&mut state).map_err(|_| Failure::Overloaded)?;
                let params = Arc::new(params.clone());
                let deadline = Instant::now() + shared.limits.approval_timeout;
                state.permissions.insert(
                    key.clone(),
                    Offered {
                        nonce,
                        id: id.clone(),
                        params: Arc::clone(&params),
                        deadline,
                        bytes,
                    },
                );
                permission = Some(Permission {
                    id: id.clone(),
                    deadline,
                    origin: (shared.generation, seq),
                    shared: Arc::downgrade(shared),
                    key,
                    nonce,
                    request: params,
                });
                kind = EventKind::ApprovalRequested;
            } else if !state.input_closed {
                shared.enqueue(&mut state,None,Action::Control,json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unsupported reverse method"}}),true,Instant::now()+shared.limits.control_timeout).map_err(|_|Failure::Overloaded)?;
            }
        } else if method == "session/update" {
            let mut state = lock(&shared.state);
            if params["sessionId"].as_str() != state.snapshot.session_id.as_deref()
                || state.snapshot.session_id.is_none()
            {
                return Err(Failure::Protocol);
            }
            let update = &params["update"];
            let tag = update["sessionUpdate"].as_str().ok_or(Failure::Protocol)?;
            if tag == "agent_message_chunk" && update["content"]["type"] == "text" {
                kind = EventKind::Text {
                    text: update["content"]["text"]
                        .as_str()
                        .ok_or(Failure::Protocol)?
                        .into(),
                    update: TextUpdate::Delta,
                    phase: TextPhase::Unknown,
                };
            } else if tag == "current_mode_update" {
                let id = update["currentModeId"].as_str();
                state.snapshot.set_current_mode(id);
            } else if tag == "config_option_update" {
                state.snapshot.set_config_options(&update["configOptions"]);
            }
        }
        publish(shared, seq, method, &frame, kind, permission)?;
        return Ok(());
    }
    let id = frame.get("id").ok_or(Failure::Protocol)?;
    request_key(id)?;
    let result = frame.get("result");
    let error = frame.get("error");
    if result.is_some() == error.is_some() {
        return Err(Failure::Protocol);
    }
    if error.is_some_and(|e| !e["code"].is_i64() || !e["message"].is_string()) {
        return Err(Failure::Protocol);
    }
    let (completion, outcome, method, kind, cleanup_failed) = {
        let mut state = lock(&shared.state);
        // An ended session's tickets are being settled with what was known at its end.
        if state.snapshot.failure.is_some() {
            return Ok(());
        }
        let Some(index) = state
            .pending
            .iter()
            .position(|p| p.id.is_some() && p.id.as_deref() == id.as_str())
        else {
            return Ok(());
        };
        if !state.pending[index].dispatched {
            return Err(Failure::Protocol);
        }
        if state.pending[index].responded {
            return Ok(());
        }
        if state.pending[index].deadline <= Instant::now() {
            return Err(Failure::DeadlineExceeded);
        }
        let action = state.pending[index].action.clone();
        let mut kind = EventKind::Other;
        let method = match &action {
            Action::Initialize => "initialize",
            Action::New => "session/new",
            Action::Restore { method, .. } => method,
            Action::SetMode(_) => "session/set_mode",
            Action::SetConfigOption => "session/set_config_option",
            Action::Prompt => "session/prompt",
            Action::Cancel | Action::Control => "control",
        };
        if let Some(result) = result {
            if !result.is_object() {
                return Err(Failure::Protocol);
            }
            match &action {
                Action::Initialize => {
                    if result["protocolVersion"].as_u64() != Some(1)
                        || !result["agentCapabilities"].is_object()
                    {
                        return Err(Failure::Protocol);
                    }
                    state.snapshot.initialized = Some(Arc::new(result.clone()));
                    state.mutation = false;
                }
                Action::New => {
                    let id = result["sessionId"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .ok_or(Failure::Protocol)?;
                    state.snapshot.session_id = Some(id.into());
                    state.snapshot.set_controls(result);
                    state.mutation = false;
                    kind = EventKind::SessionStarted;
                }
                Action::Restore { id: expected, .. } => {
                    if result
                        .get("sessionId")
                        .is_some_and(|id| id.as_str() != Some(expected))
                    {
                        return Err(Failure::Protocol);
                    }
                    state.snapshot.set_controls(result);
                    state.mutation = false;
                }
                Action::SetMode(mode) => {
                    state.snapshot.set_current_mode(Some(mode));
                    state.mutation = false;
                }
                Action::SetConfigOption => {
                    state.snapshot.set_config_options(&result["configOptions"]);
                    state.mutation = false;
                }
                Action::Prompt => {
                    let reason = result["stopReason"].as_str().ok_or(Failure::Protocol)?;
                    kind = EventKind::TurnCompleted {
                        status: match reason {
                            "end_turn" => crate::portable::CompletionStatus::Completed,
                            "cancelled" => crate::portable::CompletionStatus::Interrupted,
                            _ => crate::portable::CompletionStatus::Unknown,
                        },
                    };
                    state.snapshot.prompting = false;
                }
                Action::Cancel | Action::Control => {}
            }
        } else {
            match &action {
                Action::Initialize | Action::New | Action::SetMode(_) | Action::SetConfigOption => {
                    state.mutation = false
                }
                Action::Restore { .. } => {
                    state.mutation = false;
                    state.snapshot.session_id = None;
                    state.snapshot.modes = None;
                    state.snapshot.config_options = None;
                }
                Action::Prompt => state.snapshot.prompting = false,
                Action::Cancel | Action::Control => {}
            }
        }
        let outcome = if let Some(result) = result {
            RequestOutcome::Response(Arc::new(result.clone()))
        } else {
            RequestOutcome::RemoteError(Arc::new(error.unwrap().clone()))
        };
        if matches!(action, Action::Prompt) {
            state.snapshot.last_prompt = Some(PromptObservation {
                context: EventContext {
                    provider: Provider::Acp,
                    generation: shared.generation,
                    seq,
                    session_id: state.snapshot.session_id.clone(),
                    turn_id: None,
                    item_id: None,
                    request_id: id.as_str().map(|s| RequestId::String(s.into())),
                },
                outcome: outcome.clone(),
            });
        }
        let pending = &mut state.pending[index];
        pending.responded = true;
        pending.request_outcome = Some(outcome.clone());
        let completion = pending.request.clone();
        let mut cleanup_failed = false;
        if matches!(action, Action::Prompt) {
            // Terminal prompt observation revokes permission authority before the
            // host can start another prompt. Reply cancelled, never implicitly allow.
            for (_, permission) in std::mem::take(&mut state.permissions) {
                if state.input_closed {
                    continue;
                }
                let frame = json!({"jsonrpc":"2.0","id":permission.id,"result":{"outcome":{"outcome":"cancelled"}}});
                if shared
                    .enqueue(
                        &mut state,
                        None,
                        Action::Control,
                        frame,
                        true,
                        Instant::now() + shared.limits.control_timeout,
                    )
                    .is_err()
                {
                    cleanup_failed = true;
                }
            }
        }
        (completion, outcome, method, kind, cleanup_failed)
    };
    // Native outcomes commit before wakeups/event publication; a racing close sees them.
    if let Some(c) = completion {
        c.finish(outcome);
    }
    if cleanup_failed {
        return Err(Failure::Overloaded);
    }
    publish(shared, seq, method, &frame, kind, None)
}
/// Records that the agent sent the record at `seq` of its own while a prompt was
/// outstanding. The prompt counts from the moment its frame is handed to the writer: the
/// agent can answer before the write is known to have finished, and only an agent that is
/// known to have sent nothing may be said to have refused the turn. A record that the
/// agent sent before any byte of the prompt was written isn't an answer to it, however
/// late the dispatcher comes to it.
fn note_prompt_activity(state: &mut State, seq: u64) {
    let outstanding = |p: &Pending| {
        matches!(p.action, Action::Prompt) && p.dispatched && !p.responded && !predates(p, seq)
    };
    if state.pending.iter().any(outstanding) {
        if let Some((_, active)) = &mut state.prompt_activity {
            *active = true;
        }
    }
}
/// Whether the transport's reader had read the line at `seq` before its writer took this
/// frame: the writer hasn't come to it, never did, or had that line read at its claim.
/// The reader can be ahead of the dispatcher, so such a line can be routed only after the
/// frame is handed over. A lower bound, as
/// [`lines_read_before_claim`](crate::rpc::RpcWriteReceipt::lines_read_before_claim) is.
fn predates(p: &Pending, seq: u64) -> bool {
    p.receipt.as_ref().is_some_and(|receipt| {
        matches!(
            receipt.status(),
            RpcWriteStatus::Queued | RpcWriteStatus::Finished(RpcWriteOutcome::NotWritten(_))
        ) || receipt
            .lines_read_before_claim()
            .is_some_and(|read| seq < read)
    })
}
fn request_key(id: &Value) -> Result<String, Failure> {
    match id {
        Value::String(s) => Ok(format!("s:{s}")),
        Value::Number(n) if n.is_i64() || n.is_u64() => Ok(format!("n:{n}")),
        _ => Err(Failure::Protocol),
    }
}
fn publish(
    shared: &Arc<Shared>,
    seq: u64,
    method: &str,
    frame: &Value,
    kind: EventKind,
    permission: Option<Permission>,
) -> Result<(), Failure> {
    let session = frame["params"]["sessionId"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| {
            if frame.get("method").is_none() {
                lock(&shared.state).snapshot.session_id.clone()
            } else {
                None
            }
        });
    let portable = EventV1 {
        context: EventContext {
            provider: Provider::Acp,
            generation: shared.generation,
            seq,
            session_id: session,
            turn_id: None,
            item_id: frame["params"]["update"]["toolCallId"]
                .as_str()
                .or_else(|| frame["params"]["toolCall"]["toolCallId"].as_str())
                .map(str::to_owned),
            request_id: match frame.get("id") {
                Some(Value::String(s)) => Some(RequestId::String(s.clone())),
                Some(Value::Number(n)) => n.as_i64().map(RequestId::Number),
                _ => None,
            },
        },
        native_method: method.into(),
        kind,
    };
    let bytes = frame
        .to_string()
        .len()
        .saturating_mul(if permission.is_some() { 2 } else { 1 })
        .saturating_add(portable.retained_bytes());
    let event = AcpEvent {
        portable,
        native: (shared.native_events == NativeEvents::Retain).then(|| Arc::new(frame.clone())),
        permission,
    };
    let response = frame.get("method").is_none();
    if !shared.events.push(QueuedEvent { event, response }, bytes) {
        return Err(Failure::ConsumerLagged);
    }
    Ok(())
}
