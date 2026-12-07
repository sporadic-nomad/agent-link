//! Incoming Claude envelopes, state observations, and event projection.

use super::*;

/// Routes one line, then counts it as routed, whatever came of it.
pub(super) fn route(shared: &Arc<Shared>, seq: u64, line: &str) -> Result<(), Failure> {
    let routed = route_line(shared, seq, line);
    lock(&shared.state).lines_routed = seq.saturating_add(1);
    routed
}
fn route_line(shared: &Arc<Shared>, seq: u64, line: &str) -> Result<(), Failure> {
    let native: Value = serde_json::from_str(line).map_err(|_| Failure::Protocol)?;
    let kind = native
        .get("type")
        .and_then(Value::as_str)
        .ok_or(Failure::Protocol)?;
    let response_id = if kind == "control_response" {
        Some(
            native
                .pointer("/response/request_id")
                .and_then(Value::as_str)
                .ok_or(Failure::Protocol)?,
        )
    } else {
        None
    };
    if kind == "control_response"
        && lock(&shared.state)
            .pending
            .iter()
            .any(|p| Some(p.id.as_str()) == response_id && p.action != Action::Write)
    {
        let response = native.get("response").ok_or(Failure::Protocol)?;
        let id = response
            .get("request_id")
            .and_then(Value::as_str)
            .ok_or(Failure::Protocol)?;
        let completion = {
            let mut state = lock(&shared.state);
            // An ended session's tickets are being settled with what was known at its end.
            if state.snapshot.failure.is_some() {
                return Ok(());
            }
            let Some(p) = state
                .pending
                .iter_mut()
                .find(|p| p.id == id && p.action != Action::Write)
            else {
                return Ok(());
            };
            if p.line.is_some() || p.committed.is_some() {
                return Err(Failure::Protocol);
            }
            if p.deadline <= Instant::now() {
                return Err(Failure::Deadline);
            }
            let outcome = Outcome::Response(native.clone());
            p.committed = Some(outcome.clone());
            let initialize = p.action == Action::Initialize;
            let ticket = Arc::clone(&p.ticket);
            if initialize {
                state.snapshot.initialize_response = Some(Arc::new(native.clone()));
                state.initializing = false;
                if response.get("subtype").and_then(Value::as_str) == Some("success") {
                    state.snapshot.initialized = true;
                }
            }
            (ticket, outcome)
        };
        completion.0.finish(completion.1);
        return Ok(());
    }
    let mut cancelled = Vec::new();
    let mut approval = None;
    let mut projection = EventKind::Other;
    let session_id = native
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let request_id = native
        .get("request_id")
        .or_else(|| native.pointer("/response/request_id"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    {
        let mut state = lock(&shared.state);
        // As above: nothing is recorded for the frames that a close still holds.
        if state.snapshot.failure.is_some() {
            return Ok(());
        }
        if let Some(id) = &session_id {
            if id.is_empty()
                || shared
                    .expected_resume
                    .as_ref()
                    .is_some_and(|expected| expected != id)
                || state
                    .snapshot
                    .session_id
                    .as_ref()
                    .is_some_and(|observed| observed != id)
            {
                return Err(Failure::Protocol);
            }
            if state
                .unchecked_until
                .take()
                .is_some_and(|deadline| deadline <= Instant::now())
            {
                return Err(Failure::Deadline);
            }
            state.snapshot.session_id = Some(id.clone());
        }
        // Before anything is recorded, so that this never looks like a completed turn.
        if kind == "result"
            && shared.resume_check == ResumeCheck::AfterFirstInput
            && shared.awaits_resume_id(&state)
        {
            return Err(Failure::Protocol);
        }
        match kind {
            "result" => {
                state.snapshot.last_result = Some(Arc::new(native.clone()));
                state.last_result_seq = Some(seq);
                // No byte of a message that the transport's writer hasn't taken has
                // reached Claude, so this result can't answer it. Nor can a result that
                // the reader already had when the writer took the message, however long
                // it then waited in the receiver.
                for p in &state.pending {
                    let earlier = match &p.receipt {
                        None => !p.dispatched,
                        Some(receipt) => {
                            matches!(
                                receipt.status(),
                                RpcWriteStatus::Queued
                                    | RpcWriteStatus::Finished(RpcWriteOutcome::NotWritten(_))
                            ) || read_before_claim(p).is_some_and(|read| seq < read)
                        }
                    };
                    if let Some(before) = p.results_before.as_ref().filter(|_| earlier) {
                        before.note(seq);
                    }
                }
                // Then the turn that this result ends, if any, in the step that routes
                // it: an interrupt admitted after this would come after the turn's end.
                state.awaiting_answer.retain(|message| {
                    message
                        .upgrade()
                        .is_some_and(|message| !message.answered_by(seq, &native))
                });
                projection = EventKind::TurnCompleted {
                    status: match native.get("subtype").and_then(Value::as_str) {
                        Some("success")
                            if native.get("is_error").and_then(Value::as_bool) == Some(false) =>
                        {
                            CompletionStatus::Completed
                        }
                        Some(
                            "error_during_execution"
                            | "error_max_turns"
                            | "error_max_budget_usd"
                            | "error_max_structured_output_retries",
                        ) => CompletionStatus::Failed,
                        _ => CompletionStatus::Unknown,
                    },
                }
            }
            "assistant" => {
                if let Some(content) = native.pointer("/message/content").and_then(Value::as_array)
                {
                    if !content.is_empty()
                        && content.iter().all(|block| {
                            block.get("type").and_then(Value::as_str) == Some("text")
                                && block.get("text").and_then(Value::as_str).is_some()
                        })
                    {
                        let text = content
                            .iter()
                            .filter_map(|block| block.get("text").and_then(Value::as_str))
                            .collect::<String>();
                        projection = EventKind::Text {
                            text,
                            update: crate::portable::TextUpdate::Replace,
                            phase: crate::portable::TextPhase::Unknown,
                        };
                    }
                }
            }
            "stream_event"
                if native.pointer("/event/type").and_then(Value::as_str)
                    == Some("content_block_delta")
                    && native.pointer("/event/delta/type").and_then(Value::as_str)
                        == Some("text_delta") =>
            {
                if let Some(text) = native.pointer("/event/delta/text").and_then(Value::as_str) {
                    projection = EventKind::Text {
                        text: text.to_owned(),
                        update: crate::portable::TextUpdate::Delta,
                        phase: crate::portable::TextPhase::Unknown,
                    };
                }
            }
            "system" => match native.get("subtype").and_then(Value::as_str) {
                // init also occurs for resumed conversations: it is binding evidence,
                // not proof that a provider session was newly created.
                Some("init") => {}
                Some("session_state_changed") => {
                    state.snapshot.session_state = native
                        .get("state")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                Some("task_started") => {
                    if matches!(
                        native.get("task_type").and_then(Value::as_str),
                        Some("local_agent" | "local_workflow")
                    ) {
                        if let Some(id) = native.get("task_id").and_then(Value::as_str) {
                            if !state.tasks.contains_key(id)
                                && (state.tasks.len() >= shared.limits.tasks
                                    || id.len()
                                        > shared.limits.task_bytes.saturating_sub(
                                            state.tasks.keys().map(String::len).sum(),
                                        ))
                            {
                                return Err(Failure::Overload);
                            }
                            state.tasks.insert(id.to_owned(), ());
                        }
                    }
                }
                Some("task_updated")
                    if matches!(
                        native.pointer("/patch/status").and_then(Value::as_str),
                        Some("completed" | "failed" | "stopped" | "killed")
                    ) =>
                {
                    if let Some(id) = native.get("task_id").and_then(Value::as_str) {
                        state.tasks.remove(id);
                    }
                }
                Some("task_notification") => {
                    if let Some(id) = native.get("task_id").and_then(Value::as_str) {
                        state.tasks.remove(id);
                    }
                }
                _ => {}
            },
            "control_cancel_request" => {
                let id = request_id.as_ref().ok_or(Failure::Protocol)?;
                state.approvals.remove(id);
                state.pending.retain(|p| {
                    if p.approval_id.as_ref() == Some(id) && p.line.is_some() {
                        cancelled.push(Arc::clone(&p.ticket));
                        false
                    } else {
                        true
                    }
                });
            }
            "control_request" => {
                let id = request_id.as_ref().ok_or(Failure::Protocol)?;
                if native.pointer("/request/subtype").and_then(Value::as_str)
                    != Some("can_use_tool")
                {
                    return Err(Failure::Protocol);
                }
                prune(&mut state);
                if state.approvals.contains_key(id)
                    || state
                        .pending
                        .iter()
                        .any(|p| p.approval_id.as_ref() == Some(id))
                {
                    return Err(Failure::Protocol);
                }
                let bytes = line.len().saturating_add(id.len());
                if state.approvals.len() >= shared.limits.approvals
                    || bytes
                        > shared
                            .limits
                            .approval_bytes
                            .saturating_sub(state.approvals.values().map(|p| p.bytes).sum())
                {
                    return Err(Failure::Overload);
                }
                let nonce = state.next;
                state.next = state.next.checked_add(1).ok_or(Failure::Protocol)?;
                let deadline = Instant::now()
                    .checked_add(shared.limits.approval_timeout)
                    .ok_or(Failure::Deadline)?;
                state.approvals.insert(
                    id.clone(),
                    Permission {
                        nonce,
                        deadline,
                        bytes,
                    },
                );
                approval = Some(Approval {
                    shared: Arc::downgrade(shared),
                    id: id.clone(),
                    nonce,
                    deadline,
                    request: Arc::new(native.clone()),
                    seq,
                    generation: shared.generation,
                });
                projection = EventKind::ApprovalRequested;
            }
            _ => {}
        }
        state.snapshot.finite_tasks = state.tasks.len();
    }
    for ticket in cancelled {
        ticket.finish(Outcome::Failed {
            failure: Failure::Closed,
            may_have_been_written: false,
        });
    }
    let portable = EventV1 {
        context: EventContext {
            provider: Provider::Claude,
            generation: shared.generation,
            seq,
            session_id,
            turn_id: None,
            item_id: match kind {
                "assistant" => native.pointer("/message/id"),
                "stream_event" => native.pointer("/event/message/id"),
                _ => native.get("uuid"),
            }
            .and_then(Value::as_str)
            .map(str::to_owned),
            request_id: request_id.map(crate::portable::RequestId::String),
        },
        native_method: kind.to_owned(),
        kind: projection,
    };
    let bytes = portable
        .retained_bytes()
        .saturating_add(if shared.native_events == NativeEvents::Retain {
            line.len()
        } else {
            0
        })
        .saturating_add(if approval.is_some() { line.len() } else { 0 });
    let native = (shared.native_events == NativeEvents::Retain).then_some(native);
    if !shared.events.push(
        Event {
            native,
            portable,
            approval,
        },
        bytes,
    ) {
        return Err(Failure::Overload);
    }
    Ok(())
}
