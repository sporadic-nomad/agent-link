use super::*;
fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(5)
}
fn shared(limits: Limits, resume: Option<&str>) -> Arc<Shared> {
    Arc::new(Shared {
        generation: SessionId::next(),
        limits,
        expected_resume: resume.map(str::to_owned),
        resume_check: ResumeCheck::default(),
        native_events: NativeEvents::Retain,
        state: Mutex::new(State::default()),
        events: Queue::new(limits.events, limits.event_bytes),
        transport_error: Arc::default(),
        dispatcher_finished: AtomicBool::new(false),
    })
}
#[test]
fn native_event_preserves_literal_json_keys_in_extensions() {
    let shared = shared(Limits::default(), None);
    for (seq, value) in [json!("[]"), json!(42)].into_iter().enumerate() {
        let extension = json!({ "$serde_json::private::RawValue": value });
        let line = json!({ "type": "future", "extension": [extension.clone()] }).to_string();
        route(&shared, seq as u64, &line).unwrap();
        let native = shared
            .events
            .recv_until(deadline())
            .unwrap()
            .native
            .unwrap();
        assert_eq!(native["extension"][0], extension);
    }
}

#[test]
fn result_idle_tasks_unknown_identity_and_eof_are_separate() {
    let shared = shared(Limits::default(), None);
    route(
        &shared,
        0,
        r#"{"type":"system","subtype":"task_started","task_id":"t","task_type":"local_agent"}"#,
    )
    .unwrap();
    route(&shared, 1, r#"{"type":"result","subtype":"future","session_id":"s","user_message_uuids":["u1","u2"],"extra":42}"#).unwrap();
    assert_eq!(lock(&shared.state).snapshot.finite_tasks, 1);
    assert!(lock(&shared.state).snapshot.session_state.is_none());
    shared.events.recv_until(deadline()).unwrap();
    let result = shared.events.recv_until(deadline()).unwrap();
    assert!(matches!(
        result.portable.kind,
        EventKind::TurnCompleted {
            status: CompletionStatus::Unknown
        }
    ));
    assert!(result.portable.context.turn_id.is_none());
    assert_eq!(
        result.native.as_ref().unwrap()["user_message_uuids"],
        json!(["u1", "u2"])
    );
    route(
        &shared,
        2,
        r#"{"type":"system","subtype":"session_state_changed","state":"idle"}"#,
    )
    .unwrap();
    assert_eq!(lock(&shared.state).snapshot.finite_tasks, 1);
    assert_eq!(
        lock(&shared.state).snapshot.session_state.as_deref(),
        Some("idle")
    );
    assert!(lock(&shared.state).snapshot.failure.is_none());
    shared.stop(Failure::Eof);
    assert_eq!(lock(&shared.state).snapshot.failure, Some(Failure::Eof));
}
#[test]
fn capability_cancel_reuse_and_single_use() {
    let shared = shared(Limits::default(), None);
    let request = r#"{"type":"control_request","request_id":"opaque","request":{"subtype":"can_use_tool","input":{"a":1}}}"#;
    route(&shared, 0, request).unwrap();
    let old = shared
        .events
        .recv_until(deadline())
        .unwrap()
        .approval
        .unwrap();
    route(
        &shared,
        1,
        r#"{"type":"control_cancel_request","request_id":"opaque"}"#,
    )
    .unwrap();
    route(&shared, 2, request).unwrap();
    assert!(matches!(old.respond(None, None), Err(Error::Closed)));
    shared.events.recv_until(deadline()).unwrap();
    let current = shared
        .events
        .recv_until(deadline())
        .unwrap()
        .approval
        .unwrap();
    let clone = current.clone();
    current.respond(Some(&json!({"a":2})), None).unwrap();
    assert!(matches!(clone.respond(None, None), Err(Error::Closed)));
    assert_eq!(lock(&shared.state).pending.len(), 1);
}
#[test]
fn resume_mismatch_overflow_and_registration_cleanup() {
    let shared = shared(
        Limits {
            events: 1,
            ..Limits::default()
        },
        Some("wanted"),
    );
    assert_eq!(
        route(&shared, 0, r#"{"type":"system","session_id":"other"}"#),
        Err(Failure::Protocol)
    );
    assert!(lock(&shared.state).snapshot.session_id.is_none());
    let ticket = shared
        .enqueue(
            Action::Initialize,
            json!({"subtype":"initialize"}),
            deadline(),
            true,
        )
        .unwrap();
    route(&shared, 1, r#"{"type":"future","session_id":"wanted"}"#).unwrap();
    let failure = route(&shared, 2, r#"{"type":"future"}"#).unwrap_err();
    shared.stop(failure);
    assert!(matches!(
        &*ticket.outcome().unwrap(),
        Outcome::Failed {
            failure: Failure::Overload,
            may_have_been_written: false
        }
    ));
    assert!(lock(&shared.state).pending.is_empty());
}
#[test]
fn bounded_input_and_control_reserve() {
    let shared = shared(
        Limits {
            pending: 1,
            frame_bytes: 256,
            ..Limits::default()
        },
        None,
    );
    lock(&shared.state).snapshot.initialized = true;
    shared
        .enqueue(Action::Write, json!({"type":"user"}), deadline(), false)
        .unwrap();
    assert!(matches!(
        shared.enqueue(Action::Write, json!({}), deadline(), false),
        Err(Error::QueueFull)
    ));
    shared
        .enqueue(
            Action::Control,
            json!({"subtype":"interrupt"}),
            deadline(),
            true,
        )
        .unwrap();
    assert!(encode(&json!("\n".repeat(256)), 256).is_err());
    assert_eq!(lock(&shared.state).pending.len(), 2);
    shared.stop(Failure::Closed);
}

fn result_line(shared: &Shared, seq: u64) -> RpcEvent {
    RpcEvent::Line {
        id: shared.generation,
        seq,
        line: json!({"type":"result","subtype":"success","is_error":false}).to_string(),
    }
}

/// Not every result names a message. One that already waits in the receiver when a
/// message is admitted was sent before Claude could read that message, so the dispatcher routes it
/// before it hands the message to the writer, and records it as not the message's. A
/// result that arrives once the message is written can be its answer.
#[test]
fn a_result_that_waited_in_the_receiver_is_routed_before_the_message_is_written() {
    let shared = shared(Limits::default(), None);
    lock(&shared.state).snapshot.initialized = true;
    let (tx, rx) = crossbeam_channel::bounded(8);
    route(
        &shared,
        1,
        &json!({"type":"result","subtype":"success"}).to_string(),
    )
    .unwrap();
    let user = json!({"type":"user"});
    let (ticket, before) = shared
        .admit(Action::Write, user, deadline(), false, Bind::None)
        .unwrap();
    assert_eq!(before.last(), Some(1), "read before the admission");
    // Two more wait in the receiver, behind another record.
    tx.send(result_line(&shared, 2)).unwrap();
    tx.send(RpcEvent::Line {
        id: shared.generation,
        seq: 3,
        line: json!({"type":"system","subtype":"status"}).to_string(),
    })
    .unwrap();
    tx.send(result_line(&shared, 4)).unwrap();
    let worker = Arc::clone(&shared);
    let mut writes = 0;
    run_loop(Arc::clone(&shared), rx, |_, _| {
        writes += 1;
        assert_eq!(
            lock(&worker.state).last_result_seq,
            Some(4),
            "everything that waited was routed first"
        );
        // The message's own result, and the end of the output.
        tx.send(result_line(&worker, 5)).unwrap();
        tx.send(RpcEvent::Exit {
            id: worker.generation,
            stderr_tail: String::new(),
        })
        .unwrap();
        Ok(RpcWriteReceipt::finished_for_test(RpcWriteOutcome::Written))
    });
    assert_eq!(writes, 1);
    assert!(matches!(&*ticket.outcome().unwrap(), Outcome::Written));
    assert_eq!(lock(&shared.state).last_result_seq, Some(5));
    assert_eq!(before.last(), Some(4), "the fifth can be this message's");
}

/// Control frames never wait for the receiver. A message waits for the lines that are
/// there when its turn comes, and a wrong session ID among them ends the session before
/// the message is written.
#[test]
fn only_a_message_waits_for_the_lines_that_are_already_there() {
    let shared = shared(Limits::default(), None);
    lock(&shared.state).snapshot.initialized = true;
    let (tx, rx) = crossbeam_channel::bounded(8);
    message(&shared).unwrap();
    interrupt(&shared).unwrap();
    tx.send(result_line(&shared, 0)).unwrap();
    let worker = Arc::clone(&shared);
    let mut order = Vec::new();
    run_loop(Arc::clone(&shared), rx, |line, _| {
        let control = line.contains("control_request");
        let routed = lock(&worker.state).last_result_seq;
        order.push((control, routed));
        if control {
            // Output that arrives after the message's turn came.
            tx.send(result_line(&worker, 1)).unwrap();
        } else {
            tx.send(RpcEvent::Exit {
                id: worker.generation,
                stderr_tail: String::new(),
            })
            .unwrap();
        }
        Ok(RpcWriteReceipt::finished_for_test(RpcWriteOutcome::Written))
    });
    // The interrupt goes at once, before the line that waited. The message follows that
    // line and the one that arrived before its own turn.
    assert_eq!(order, [(true, None), (false, Some(1))]);

    let shared = checked_after_input(Limits::default());
    let ticket = message(&shared).unwrap();
    let (tx, rx) = crossbeam_channel::bounded(1);
    tx.send(RpcEvent::Line {
        id: shared.generation,
        seq: 0,
        line: r#"{"type":"system","session_id":"other"}"#.into(),
    })
    .unwrap();
    run_loop(Arc::clone(&shared), rx, |_, _| {
        panic!("the session ended before the message's turn")
    });
    assert!(matches!(
        &*ticket.outcome().unwrap(),
        Outcome::Failed {
            failure: Failure::Protocol,
            may_have_been_written: false
        }
    ));
}

/// A message that the transport's writer hasn't taken yet has reached Claude with no byte,
/// so a result read then isn't its answer either. Once the writer has it, nothing here
/// can tell.
#[test]
fn a_result_read_while_the_message_waits_for_the_writer_is_not_its_answer() {
    use crate::rpc::QueueForTest;

    let shared = shared(Limits::default(), None);
    lock(&shared.state).snapshot.initialized = true;
    let user = json!({"type":"user"});
    let (_ticket, before) = shared
        .admit(Action::Write, user, deadline(), false, Bind::None)
        .unwrap();
    let reply = interrupt(&shared).unwrap();
    let result = json!({"type":"result","subtype":"success"}).to_string();
    route(&shared, 0, &result).unwrap();
    assert_eq!(before.last(), Some(0), "still held by the adapter");
    // Handed to the transport, whose writer hasn't come to it.
    let queue = QueueForTest::new(2);
    {
        let mut state = lock(&shared.state);
        let p = &mut state.pending[0];
        let line = p.line.take().unwrap();
        p.dispatched = true;
        p.receipt = Some(queue.send(&line, deadline()).unwrap());
    }
    route(&shared, 1, &result).unwrap();
    assert_eq!(before.last(), Some(1), "queued in the transport");
    // The writer takes the message; the pipe holds it up.
    assert!(queue.claim().is_some_and(|line| line.contains("user")));
    route(&shared, 2, &result).unwrap();
    assert_eq!(before.last(), Some(1), "possibly read by Claude");
    // Only user messages are tracked.
    assert!(lock(&shared.state).pending[1].results_before.is_none());
    drop(reply);
    shared.stop(Failure::Closed);
}

/// The transport's reader works while the dispatcher is busy: a result can reach the
/// receiver after the dispatcher looked at it and be routed only once the writer has the
/// message. The reader had it before the writer's claim, so it isn't the message's
/// answer; one that the reader gets afterwards can be.
#[test]
fn a_result_that_the_reader_had_before_the_writers_claim_is_not_the_messages_answer() {
    use crate::rpc::QueueForTest;

    let shared = shared(Limits::default(), None);
    lock(&shared.state).snapshot.initialized = true;
    let user = json!({"type":"user"});
    let (ticket, before) = shared
        .admit(Action::Write, user, deadline(), false, Bind::None)
        .unwrap();
    let (tx, rx) = crossbeam_channel::bounded(8);
    let queue = QueueForTest::new(2);
    let worker = Arc::clone(&shared);
    run_loop(Arc::clone(&shared), rx, |line, deadline| {
        // Nothing waited when the dispatcher looked. Since then the reader has read
        // three lines, the last a background task's result; then the writer takes the
        // message, and its own result follows.
        let status = json!({"type":"system","subtype":"status"}).to_string();
        for seq in 0..2 {
            let line = status.clone();
            let id = worker.generation;
            tx.send(RpcEvent::Line { id, seq, line }).unwrap();
        }
        tx.send(result_line(&worker, 2)).unwrap();
        queue.read_lines(3);
        let receipt = queue.send(line, deadline)?;
        assert!(queue.write().is_some());
        tx.send(result_line(&worker, 3)).unwrap();
        tx.send(RpcEvent::Exit {
            id: worker.generation,
            stderr_tail: String::new(),
        })
        .unwrap();
        Ok(receipt)
    });
    assert!(matches!(&*ticket.outcome().unwrap(), Outcome::Written));
    assert_eq!(lock(&shared.state).last_result_seq, Some(3));
    assert_eq!(before.last(), Some(2), "the fourth can be this message's");
}

/// A written message keeps its place in the budget until every line that the reader had
/// before the writer's claim is routed: only then is no earlier result left to record.
#[test]
fn a_written_message_stays_registered_until_the_lines_read_before_it_are_routed() {
    use crate::rpc::QueueForTest;

    let limits = Limits {
        pending: 1,
        ..Limits::default()
    };
    let shared = shared(limits, None);
    lock(&shared.state).snapshot.initialized = true;
    let user = json!({"type":"user"});
    let (ticket, before) = shared
        .admit(Action::Write, user, deadline(), false, Bind::None)
        .unwrap();
    // Written after the reader has read two lines, and settled as the dispatcher does.
    let queue = QueueForTest::new(2);
    queue.read_lines(2);
    {
        let mut state = lock(&shared.state);
        let p = &mut state.pending[0];
        let line = p.line.take().unwrap();
        p.dispatched = true;
        p.receipt = Some(queue.send(&line, deadline()).unwrap());
        assert!(queue.write().is_some());
        p.committed = Some(Outcome::Written);
        p.ticket.finish(Outcome::Written);
    }
    assert!(matches!(&*ticket.outcome().unwrap(), Outcome::Written));
    assert!(
        matches!(message(&shared), Err(Error::QueueFull)),
        "two lines still to route"
    );
    let result = json!({"type":"result","subtype":"success"}).to_string();
    route(&shared, 0, &result).unwrap();
    assert_eq!(before.last(), Some(0));
    assert!(matches!(message(&shared), Err(Error::QueueFull)));
    route(&shared, 1, &result).unwrap();
    assert_eq!(before.last(), Some(1));
    // Both are routed: the place is free, and a later result can be the message's.
    message(&shared).unwrap();
    route(&shared, 2, &result).unwrap();
    assert_eq!(before.last(), Some(1));
    shared.stop(Failure::Closed);
}

#[test]
fn a_buffered_result_cannot_answer_a_message_the_transport_never_wrote() {
    let shared = shared(Limits::default(), None);
    lock(&shared.state).snapshot.initialized = true;
    let (ticket, results) = shared
        .admit(
            Action::Write,
            json!({"type":"user"}),
            deadline(),
            false,
            Bind::Watch("abc"),
        )
        .unwrap();
    let (tx, rx) = crossbeam_channel::bounded(2);
    run_loop(Arc::clone(&shared), rx, |_, _| {
        tx.send(result_line(&shared, 0)).unwrap();
        tx.send(RpcEvent::Exit {
            id: shared.generation,
            stderr_tail: String::new(),
        })
        .unwrap();
        Ok(RpcWriteReceipt::finished_for_test(
            RpcWriteOutcome::NotWritten(crate::rpc::RpcWriteFailure::Closed),
        ))
    });
    assert_eq!((results.last(), results.answer()), (Some(0), None));
    assert!(matches!(
        ticket.outcome().as_deref(),
        Some(Outcome::Failed {
            failure: Failure::Eof,
            may_have_been_written: false,
        })
    ));
}

#[test]
fn refused_write_drains_already_queued_response_before_eof() {
    let shared = shared(Limits::default(), None);
    let ticket = shared
        .enqueue(
            Action::Initialize,
            json!({"subtype":"initialize"}),
            deadline(),
            true,
        )
        .unwrap();
    let id = lock(&shared.state).pending[0].id.clone();
    let (tx, rx) = crossbeam_channel::bounded(3);
    tx.send(RpcEvent::Line { id: shared.generation, seq: 0, line: json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"retained":true}}}).to_string() }).unwrap();
    tx.send(RpcEvent::Line { id: shared.generation, seq: 1, line: json!({"type":"result","subtype":"success","is_error":false,"usage":{"input_tokens":12}}).to_string() }).unwrap();
    tx.send(RpcEvent::Exit {
        id: shared.generation,
        stderr_tail: String::new(),
    })
    .unwrap();
    run_loop(Arc::clone(&shared), rx, |_, _| Err(Error::Closed));
    assert!(
        matches!(&*ticket.outcome().unwrap(), Outcome::Response(value) if value["response"]["response"]["retained"] == true)
    );
    assert_eq!(lock(&shared.state).snapshot.failure, Some(Failure::Eof));
    assert_eq!(
        lock(&shared.state).snapshot.last_result.as_ref().unwrap()["usage"]["input_tokens"],
        12
    );
}
/// The transport refuses a line whose deadline passed after the dispatcher's check and
/// before the admission. That is the frame's missed deadline, as when that check sees it.
/// Any other refusal of an unexpired frame is a transport failure. Either way, nothing was
/// written.
#[test]
fn a_deadline_that_passes_before_admission_is_a_missed_deadline() {
    for (expire, failure) in [(true, Failure::Deadline), (false, Failure::Transport)] {
        let shared = shared(Limits::default(), None);
        let soon = Instant::now() + Duration::from_millis(20);
        let ticket = shared
            .enqueue(
                Action::Initialize,
                json!({"subtype":"initialize"}),
                if expire { soon } else { deadline() },
                true,
            )
            .unwrap();
        let (_tx, rx) = crossbeam_channel::bounded::<RpcEvent>(1);
        let mut writes = 0;
        run_loop(Arc::clone(&shared), rx, |_, deadline| {
            writes += 1;
            if expire {
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
            }
            Err(Error::InvalidInput("refused".into()))
        });
        assert_eq!(writes, 1, "{failure:?}");
        assert_eq!(lock(&shared.state).snapshot.failure, Some(failure));
        assert!(matches!(
            &*ticket.outcome().unwrap(),
            Outcome::Failed { failure: seen, may_have_been_written: false } if *seen == failure
        ));
    }
}

#[test]
fn failed_write_and_stdin_error_drain_native_response_before_eof() {
    let shared = shared(Limits::default(), None);
    let ticket = shared
        .enqueue(
            Action::Initialize,
            json!({"subtype":"initialize"}),
            deadline(),
            true,
        )
        .unwrap();
    let id = lock(&shared.state).pending[0].id.clone();
    let (tx, rx) = crossbeam_channel::bounded(4);
    tx.send(RpcEvent::StdinError {
        id: shared.generation,
        kind: std::io::ErrorKind::BrokenPipe,
    })
    .unwrap();
    tx.send(RpcEvent::Line { id: shared.generation, seq: 0, line: json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":{"retained":true}}}).to_string() }).unwrap();
    tx.send(RpcEvent::Line { id: shared.generation, seq: 1, line: json!({"type":"result","subtype":"success","is_error":false,"usage":{"input_tokens":12}}).to_string() }).unwrap();
    tx.send(RpcEvent::Exit {
        id: shared.generation,
        stderr_tail: String::new(),
    })
    .unwrap();
    let mut writes = 0;
    run_loop(Arc::clone(&shared), rx, |_, _| {
        writes += 1;
        assert_eq!(writes, 1, "failed stdin must not dispatch again");
        Ok(RpcWriteReceipt::finished_for_test(
            RpcWriteOutcome::PossiblyWritten(crate::rpc::RpcWriteFailure::Io(
                std::io::ErrorKind::BrokenPipe,
            )),
        ))
    });
    assert!(
        matches!(&*ticket.outcome().unwrap(), Outcome::Response(value) if value["response"]["response"]["retained"] == true)
    );
    assert_eq!(lock(&shared.state).snapshot.failure, Some(Failure::Eof));
    assert_eq!(
        lock(&shared.state).snapshot.last_result.as_ref().unwrap()["usage"]["input_tokens"],
        12
    );
}
#[test]
fn cancellation_revokes_queued_reply_and_deadlines_settle_independently() {
    let shared = shared(Limits::default(), None);
    route(
        &shared,
        0,
        r#"{"type":"control_request","request_id":"opaque","request":{"subtype":"can_use_tool"}}"#,
    )
    .unwrap();
    let token = shared
        .events
        .recv_until(deadline())
        .unwrap()
        .approval
        .unwrap();
    let ticket = token.respond(None, None).unwrap();
    route(
        &shared,
        1,
        r#"{"type":"control_cancel_request","request_id":"opaque"}"#,
    )
    .unwrap();
    assert!(matches!(
        &*ticket.outcome().unwrap(),
        Outcome::Failed {
            may_have_been_written: false,
            ..
        }
    ));
    assert!(lock(&shared.state).pending.is_empty());
    let init = shared
        .enqueue(
            Action::Initialize,
            json!({"subtype":"initialize"}),
            deadline(),
            true,
        )
        .unwrap();
    lock(&shared.state).pending[0].deadline = Instant::now();
    let (_tx, rx) = crossbeam_channel::bounded(1);
    run_loop(Arc::clone(&shared), rx, |_, _| {
        panic!("expired operation must not write")
    });
    assert!(matches!(
        &*init.outcome().unwrap(),
        Outcome::Failed {
            failure: Failure::Deadline,
            may_have_been_written: false
        }
    ));
}
/// The transport's receipt says whether a write was on time: `Written` is flushed before
/// its deadline. A message that the writer flushed just before its deadline, while the
/// dispatcher's next pass comes only after it, is written and the session goes on. One
/// that the transport still holds at its deadline ends the session.
#[test]
fn a_write_is_on_time_if_its_receipt_says_so_however_late_it_is_seen() {
    let shared = shared(Limits::default(), None);
    lock(&shared.state).snapshot.initialized = true;
    let ticket = message(&shared).unwrap();
    let (tx, rx) = crossbeam_channel::bounded(1);
    let (written, event, failure) = std::thread::scope(|scope| {
        scope.spawn(|| {
            run_loop(Arc::clone(&shared), rx, |_, _| {
                // Flushed in time; the deadline passes before the dispatcher looks again.
                lock(&shared.state).pending[0].deadline = Instant::now();
                Ok(RpcWriteReceipt::finished_for_test(RpcWriteOutcome::Written))
            })
        });
        let written = ticket.wait_until(deadline());
        // Routed only if the pass that settled the ticket didn't end the session.
        let _ = tx.send(RpcEvent::Line {
            id: shared.generation,
            seq: 0,
            line: json!({"type":"system","subtype":"status"}).to_string(),
        });
        let event = shared.events.recv_until(deadline());
        let failure = lock(&shared.state).snapshot.failure;
        // Ends the loop, so that this test can't hang.
        shared.stop(Failure::Closed);
        (written, event, failure)
    });
    assert!(matches!(written.as_deref(), Some(Outcome::Written)));
    assert!(event.is_some(), "the session went on");
    assert_eq!(failure, None);

    use crate::rpc::QueueForTest;
    let shared = self::shared(Limits::default(), None);
    lock(&shared.state).snapshot.initialized = true;
    let ticket = message(&shared).unwrap();
    let queue = QueueForTest::new(1);
    let (_tx, rx) = crossbeam_channel::bounded(1);
    run_loop(Arc::clone(&shared), rx, |line, deadline| {
        // The writer hasn't come to it when the deadline passes.
        lock(&shared.state).pending[0].deadline = Instant::now();
        queue.send(line, deadline)
    });
    assert!(matches!(
        &*ticket.outcome().unwrap(),
        Outcome::Failed {
            failure: Failure::Deadline,
            may_have_been_written: true
        }
    ));
}

#[test]
fn launch_permissions_are_explicit_and_unknown_envelopes_survive() {
    use crate::agent::Permissions;
    let unattended = launch(&Permissions::Unattended, false);
    assert!(unattended.args.iter().any(|a| a == "bypassPermissions"));
    let native = launch(&Permissions::AgentDefault, true);
    assert!(!native.args.iter().any(|a| a == "bypassPermissions"));
    assert!(native.args.iter().any(|a| a == "--permission-prompt-tool"));
    let shared = shared(Limits::default(), None);
    route(&shared, 0, r#"{"type":"control_response","response":{"subtype":"future","request_id":"unknown","extra":42}}"#).unwrap();
    let event = shared.events.recv_until(deadline()).unwrap();
    assert!(matches!(event.portable.kind, EventKind::Other));
    assert_eq!(event.native.as_ref().unwrap()["response"]["extra"], 42);
    assert_eq!(route(&shared, 1, "{broken"), Err(Failure::Protocol));
}

#[test]
fn reversed_control_responses_commit_exact_ids_and_unknown_errors() {
    let shared = shared(Limits::default(), None);
    lock(&shared.state).snapshot.initialized = true;
    let a = shared
        .enqueue(
            Action::Control,
            json!({"subtype":"interrupt"}),
            deadline(),
            true,
        )
        .unwrap();
    let b = shared
        .enqueue(
            Action::Control,
            json!({"subtype":"interrupt"}),
            deadline(),
            true,
        )
        .unwrap();
    let ids = {
        let mut state = lock(&shared.state);
        state
            .pending
            .iter_mut()
            .map(|p| {
                p.line = None;
                p.id.clone()
            })
            .collect::<Vec<_>>()
    };
    assert!(ids[0].contains(&shared.generation.to_string()));
    route(&shared, 0, &json!({"type":"control_response","response":{"request_id":ids[1],"subtype":"error","error":"future vendor error"}}).to_string()).unwrap();
    assert!(a.outcome().is_none());
    assert!(
        matches!(&*b.outcome().unwrap(), Outcome::Response(value) if value["response"]["subtype"] == "error")
    );
    route(&shared, 1, &json!({"type":"control_response","response":{"request_id":ids[0],"subtype":"success","response":{}}}).to_string()).unwrap();
    assert!(
        matches!(&*a.outcome().unwrap(), Outcome::Response(value) if value["response"]["request_id"] == ids[0])
    );
}

#[test]
fn native_omission_preserves_early_exit_result_and_approval_details() {
    for retention in [NativeEvents::Retain, NativeEvents::Omit] {
        let mut shared = shared(Limits::default(), None);
        Arc::get_mut(&mut shared).unwrap().native_events = retention;
        route(&shared, 0, r#"{"type":"result","subtype":"success","is_error":false,"usage":{"input_tokens":21},"user_message_uuids":["one","two"]}"#).unwrap();
        let result = shared.events.recv_until(deadline()).unwrap();
        assert_eq!(result.native.is_some(), retention == NativeEvents::Retain);
        drop(result); // an event-only consumer stops at the result
        let snapshot = lock(&shared.state).snapshot.clone();
        assert_eq!(
            snapshot.last_result.as_ref().unwrap()["usage"]["input_tokens"],
            21
        );
        assert_eq!(
            snapshot.last_result.as_ref().unwrap()["user_message_uuids"],
            json!(["one", "two"])
        );
        route(&shared, 1, r#"{"type":"control_request","request_id":"permission","request":{"subtype":"can_use_tool","tool_name":"Read","input":{"path":"fixture"}}}"#).unwrap();
        let event = shared.events.recv_until(deadline()).unwrap();
        let approval = event.approval.unwrap();
        assert_eq!(approval.request()["request"]["input"]["path"], "fixture");
        assert_eq!(approval.origin(), (shared.generation, 1));
    }
}

#[test]
fn assistant_text_projection_never_infers_finality_or_flattens_unknown_blocks() {
    let shared = shared(Limits::default(), None);
    route(&shared, 0, r#"{"type":"assistant","uuid":"transcript-exact","message":{"id":"message-exact","content":[{"type":"text","text":"observed"},{"type":"text","text":" continuation"}]}}"#).unwrap();
    let text = shared.events.recv_until(deadline()).unwrap();
    assert_eq!(
        text.portable.context.item_id.as_deref(),
        Some("message-exact")
    );
    assert!(text.portable.context.turn_id.is_none());
    assert!(matches!(
        text.portable.kind,
        EventKind::Text {
            phase: crate::portable::TextPhase::Unknown,
            update: crate::portable::TextUpdate::Replace,
            ..
        }
    ));
    route(&shared, 1, r#"{"type":"assistant","message":{"content":[{"type":"text","text":"one"},{"type":"future","kept":true}]}}"#).unwrap();
    let unknown = shared.events.recv_until(deadline()).unwrap();
    assert!(matches!(unknown.portable.kind, EventKind::Other));
    assert_eq!(
        unknown.native.unwrap()["message"]["content"][1]["kept"],
        true
    );
}

#[test]
fn strict_resume_requires_observed_exact_binding_before_any_user_admission() {
    let shared = shared(Limits::default(), Some("exact-provider-id"));
    lock(&shared.state).snapshot.initialized = true;
    assert!(matches!(
        shared.enqueue(Action::Write, json!({"type":"user"}), deadline(), false),
        Err(Error::InvalidInput(_))
    ));
    assert!(lock(&shared.state).pending.is_empty());
    route(
        &shared,
        0,
        r#"{"type":"system","subtype":"init","session_id":"exact-provider-id"}"#,
    )
    .unwrap();
    shared
        .enqueue(Action::Write, json!({"type":"user"}), deadline(), false)
        .unwrap();
    assert_eq!(lock(&shared.state).pending.len(), 1);
}

#[test]
fn provider_cannot_rebind_an_id_while_its_reply_is_queued() {
    let shared = shared(Limits::default(), None);
    let request =
        r#"{"type":"control_request","request_id":"same","request":{"subtype":"can_use_tool"}}"#;
    route(&shared, 0, request).unwrap();
    let approval = shared
        .events
        .recv_until(deadline())
        .unwrap()
        .approval
        .unwrap();
    approval.respond(Some(&json!({})), None).unwrap();
    assert_eq!(route(&shared, 1, request), Err(Failure::Protocol));
}

#[test]
fn explicit_text_deltas_do_not_invent_item_or_turn_identity() {
    let shared = shared(Limits::default(), None);
    route(&shared, 0, r#"{"type":"stream_event","uuid":"stream-envelope","session_id":"s","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"fragment"}}}"#).unwrap();
    let event = shared.events.recv_until(deadline()).unwrap();
    assert!(event.portable.context.item_id.is_none());
    assert!(event.portable.context.turn_id.is_none());
    assert!(
        matches!(event.portable.kind, EventKind::Text { ref text, update: crate::portable::TextUpdate::Delta, phase: crate::portable::TextPhase::Unknown } if text == "fragment")
    );
}

/// An initialized session that checks the ID after the first message.
fn checked_after_input(limits: Limits) -> Arc<Shared> {
    let mut shared = shared(limits, Some("wanted"));
    Arc::get_mut(&mut shared).unwrap().resume_check = ResumeCheck::AfterFirstInput;
    lock(&shared.state).snapshot.initialized = true;
    shared
}
fn message(shared: &Shared) -> crate::Result<Ticket> {
    let user = json!({"type":"user"});
    shared.enqueue(Action::Write, user, deadline(), false)
}
fn interrupt(shared: &Shared) -> crate::Result<Ticket> {
    let interrupt = json!({"subtype":"interrupt"});
    shared.enqueue(Action::Control, interrupt, deadline(), true)
}

#[test]
fn only_one_message_passes_before_the_id_is_checked() {
    let shared = checked_after_input(Limits::default());
    lock(&shared.state).snapshot.initialized = false;
    assert!(matches!(message(&shared), Err(Error::InvalidInput(_))));
    lock(&shared.state).snapshot.initialized = true;
    assert!(matches!(interrupt(&shared), Err(Error::InvalidInput(_))));
    message(&shared).unwrap();
    for line in [
        r#"{"type":"system","subtype":"status"}"#,
        r#"{"type":"assistant","session_id":null,"message":{"content":[]}}"#,
        r#"{"type":"system","subtype":"session_state_changed","state":"idle"}"#,
    ] {
        route(&shared, 0, line).unwrap();
        assert!(matches!(message(&shared), Err(Error::InvalidInput(_))));
        assert!(matches!(interrupt(&shared), Err(Error::InvalidInput(_))));
    }
    assert_eq!(lock(&shared.state).pending.len(), 1);
    route(&shared, 1, r#"{"type":"system","session_id":"wanted"}"#).unwrap();
    message(&shared).unwrap();
    interrupt(&shared).unwrap();
    assert_eq!(lock(&shared.state).pending.len(), 3);
    // A later ID is still checked.
    assert_eq!(
        route(&shared, 2, r#"{"type":"system","session_id":"other"}"#),
        Err(Failure::Protocol)
    );
}

#[test]
fn approvals_still_work_but_admit_nothing_before_the_id_is_checked() {
    let shared = checked_after_input(Limits::default());
    message(&shared).unwrap();
    route(
        &shared,
        0,
        r#"{"type":"control_request","request_id":"tool","request":{"subtype":"can_use_tool"}}"#,
    )
    .unwrap();
    let event = shared.events.recv_until(deadline()).unwrap();
    event.approval.unwrap().respond(None, None).unwrap();
    assert_eq!(lock(&shared.state).pending.len(), 2);
    assert!(matches!(message(&shared), Err(Error::InvalidInput(_))));
    assert!(matches!(interrupt(&shared), Err(Error::InvalidInput(_))));
}

#[test]
fn simultaneous_first_messages_admit_exactly_one() {
    for _ in 0..50 {
        let shared = checked_after_input(Limits::default());
        let start = std::sync::Barrier::new(8);
        let admitted = std::thread::scope(|scope| {
            let send = || {
                start.wait();
                message(&shared).is_ok()
            };
            let threads: Vec<_> = (0..8).map(|_| scope.spawn(send)).collect();
            let results = threads.into_iter().map(|t| t.join().unwrap());
            results.filter(|admitted| *admitted).count()
        });
        assert_eq!(admitted, 1);
        assert_eq!(lock(&shared.state).pending.len(), 1);
    }
}

#[test]
fn a_refused_first_message_can_be_corrected() {
    let shared = checked_after_input(Limits {
        frame_bytes: 256,
        ..Limits::default()
    });
    let send = |text: &str, by| {
        let user = json!({"type":"user","text":text});
        shared.enqueue(Action::Write, user, by, false)
    };
    assert!(send(&"x".repeat(256), deadline()).is_err());
    assert!(send("expired", Instant::now()).is_err());
    assert!(lock(&shared.state).pending.is_empty());
    send("corrected", deadline()).unwrap();
    assert!(matches!(message(&shared), Err(Error::InvalidInput(_))));
}

#[test]
fn a_result_needs_the_expected_id_only_when_checked_after_input() {
    let result = |id: Value| {
        json!({"type":"result","subtype":"success","is_error":false,"session_id":id}).to_string()
    };
    for (id, expected) in [
        (json!("wanted"), Ok(())),
        (json!("other"), Err(Failure::Protocol)),
        (json!(""), Err(Failure::Protocol)),
        (json!(7), Err(Failure::Protocol)),
        (Value::Null, Err(Failure::Protocol)),
    ] {
        // With or without a message, because a result must never look like a turn.
        for send in [false, true] {
            let shared = checked_after_input(Limits::default());
            if send {
                message(&shared).unwrap();
            }
            assert_eq!(route(&shared, 0, &result(id.clone())), expected, "{id}");
            let completed = lock(&shared.state).snapshot.last_result.is_some();
            assert_eq!(completed, expected.is_ok(), "{id}");
            shared.stop(Failure::Closed);
            let event = shared.events.recv_until(deadline());
            assert_eq!(event.is_some(), expected.is_ok(), "{id}");
        }
    }
    // Once the ID matches, results don't need to repeat it. Strict sessions and new ones
    // treat results as before.
    let checked = checked_after_input(Limits::default());
    message(&checked).unwrap();
    route(&checked, 0, r#"{"type":"system","session_id":"wanted"}"#).unwrap();
    let strict = shared(Limits::default(), Some("wanted"));
    let new = shared(Limits::default(), None);
    for shared in [checked, strict, new] {
        route(&shared, 1, &result(Value::Null)).unwrap();
        assert!(lock(&shared.state).snapshot.last_result.is_some());
    }
}

#[test]
fn an_id_after_the_first_messages_deadline_is_too_late() {
    let send_then_expire = || {
        let shared = checked_after_input(Limits::default());
        message(&shared).unwrap();
        let mut state = lock(&shared.state);
        assert!(state.unchecked_until.is_some());
        state.unchecked_until = Some(Instant::now());
        // Written, so its own deadline no longer applies.
        state.pending.clear();
        drop(state);
        shared
    };
    let late = send_then_expire();
    assert_eq!(
        route(&late, 0, r#"{"type":"system","session_id":"wanted"}"#),
        Err(Failure::Deadline)
    );
    assert!(lock(&late.state).snapshot.session_id.is_none());
    let wrong = send_then_expire();
    assert_eq!(
        route(&wrong, 0, r#"{"type":"system","session_id":"other"}"#),
        Err(Failure::Protocol)
    );

    // Silence ends the session too, even after stdin fails, and the message is sent once.
    for stdin_failed in [false, true] {
        let silent = checked_after_input(Limits::default());
        let ticket = message(&silent).unwrap();
        // It can't pass until this test says so, however slowly the loop runs.
        let later = Instant::now() + Duration::from_secs(60);
        lock(&silent.state).unchecked_until = Some(later);
        let (tx, rx) = crossbeam_channel::bounded(1);
        let sends = std::sync::atomic::AtomicUsize::new(0);
        let (written, event, failure, draining) = std::thread::scope(|scope| {
            scope.spawn(|| {
                run_loop(Arc::clone(&silent), rx, |_, _| {
                    sends.fetch_add(1, Ordering::AcqRel);
                    Ok(RpcWriteReceipt::finished_for_test(RpcWriteOutcome::Written))
                })
            });
            // Once it's written, the message's own deadline no longer applies.
            let written = ticket.wait_until(deadline());
            if stdin_failed {
                let _ = tx.send(RpcEvent::StdinError {
                    id: silent.generation,
                    kind: std::io::ErrorKind::BrokenPipe,
                });
                let by = deadline();
                while !lock(&silent.state).draining && Instant::now() < by {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            lock(&silent.state).unchecked_until = Some(Instant::now());
            let event = silent.events.recv_until(deadline());
            let (failure, draining) = {
                let state = lock(&silent.state);
                (state.snapshot.failure, state.draining)
            };
            // Ends the loop before anything is checked, so that this test can't hang.
            silent.stop(Failure::Closed);
            (written, event, failure, draining)
        });
        drop(tx);
        assert!(matches!(written.as_deref(), Some(Outcome::Written)));
        assert!(event.is_none());
        assert_eq!(failure, Some(Failure::Deadline));
        assert_eq!(draining, stdin_failed);
        assert_eq!(sends.load(Ordering::Acquire), 1);
    }

    // An ID in time ends the limit.
    let checked = checked_after_input(Limits::default());
    message(&checked).unwrap();
    route(&checked, 0, r#"{"type":"system","session_id":"wanted"}"#).unwrap();
    assert!(lock(&checked.state).unchecked_until.is_none());
}

#[test]
fn a_wrong_id_reports_whether_the_first_message_was_possibly_sent() {
    for dispatched in [false, true] {
        let shared = checked_after_input(Limits::default());
        let ticket = message(&shared).unwrap();
        let (tx, rx) = crossbeam_channel::bounded(1);
        let wrong = RpcEvent::Line {
            id: shared.generation,
            seq: 0,
            line: r#"{"type":"system","session_id":"other"}"#.into(),
        };
        let mut writes = 0;
        if dispatched {
            // After the write: a line that already waits is routed before the message.
            let mut wrong = Some(wrong);
            run_loop(Arc::clone(&shared), rx, |_, _| {
                writes += 1;
                tx.send(wrong.take().unwrap()).unwrap();
                Ok(RpcWriteReceipt::finished_for_test(
                    RpcWriteOutcome::PossiblyWritten(crate::rpc::RpcWriteFailure::Io(
                        std::io::ErrorKind::BrokenPipe,
                    )),
                ))
            });
        } else {
            let failure = route(&shared, 0, r#"{"type":"system","session_id":"other"}"#);
            shared.stop(failure.unwrap_err());
        }
        assert_eq!(writes, usize::from(dispatched));
        assert!(matches!(
            &*ticket.outcome().unwrap(),
            Outcome::Failed { failure: Failure::Protocol, may_have_been_written }
                if *may_have_been_written == dispatched
        ));
        assert!(lock(&shared.state).pending.is_empty());
        assert!(matches!(message(&shared), Err(Error::Closed)));
    }
}

/// The defaults fit a 32-bit target too. A byte budget may be as large as an allocation,
/// because nothing multiplies it; the frame, which is doubled, and the counts may not.
#[test]
fn default_limits_fit_a_32_bit_address_space() {
    assert!(limits_fit(Limits::default(), isize::MAX as usize));
    let address = i32::MAX as usize;
    assert!(limits_fit(Limits::default(), address));
    let all = Limits {
        pending_bytes: address,
        control_bytes: address,
        event_bytes: address,
        approval_bytes: address,
        task_bytes: address,
        ..Limits::default()
    };
    assert!(limits_fit(all, address));
    for limits in [
        Limits {
            event_bytes: address + 1,
            ..all
        },
        Limits {
            frame_bytes: address / 64 + 1,
            ..all
        },
        Limits {
            events: address / 64 + 1,
            ..all
        },
        Limits {
            pending_bytes: 0,
            ..all
        },
        Limits {
            control_bytes: all.frame_bytes * 2 - 1,
            ..all
        },
        Limits {
            approval_timeout: Duration::ZERO,
            ..all
        },
    ] {
        assert!(!limits_fit(limits, address));
    }
}

/// A result record whose fields are `names` beside the usual ones.
fn result_naming(names: Value) -> String {
    let mut record = json!({"type": "result", "subtype": "success", "is_error": false});
    let fields = names.as_object().cloned().unwrap_or_default();
    record.as_object_mut().unwrap().extend(fields);
    record.to_string()
}

/// Reads every queued event; how many there were.
fn unread(shared: &Shared) -> usize {
    std::iter::from_fn(|| shared.events.recv_until(Instant::now())).count()
}

/// Settles the only unwritten message as written, as the dispatcher does.
fn write_message(shared: &Shared) {
    let mut state = lock(&shared.state);
    let p = state.pending.iter_mut().find(|p| p.line.is_some()).unwrap();
    p.line = None;
    p.dispatched = true;
    p.receipt = Some(RpcWriteReceipt::finished_for_test(RpcWriteOutcome::Written));
}

#[test]
fn result_attribution_uses_both_uuid_fields() {
    for (record, matches) in [
        (json!({}), true),
        (
            json!({"user_message_uuid": "", "user_message_uuids": null}),
            true,
        ),
        (json!({"user_message_uuids": []}), false),
        (json!({"user_message_uuid": "other"}), false),
        (json!({"user_message_uuid": "n".repeat(129)}), false),
        (json!({"user_message_uuids": ["", 2, "other"]}), false),
        (
            json!({"user_message_uuid": "ABC", "user_message_uuids": ["other"]}),
            true,
        ),
        (
            json!({"user_message_uuid": "other", "user_message_uuids": ["ABC"]}),
            true,
        ),
    ] {
        assert_eq!(result_matches_message(&record, "abc"), matches, "{record}");
    }
}

#[test]
fn shutdown_honors_a_flushed_approval_before_dispatcher_maintenance() {
    let shared = shared(Limits::default(), None);
    let request = json!({"type":"control_request", "request_id":"r",
        "request":{"subtype":"can_use_tool","input":{}}});
    route(&shared, 0, &request.to_string()).unwrap();
    let approval = shared
        .events
        .recv_until(deadline())
        .unwrap()
        .approval
        .unwrap();
    let reply = approval.respond(None, None).unwrap();
    write_message(&shared);
    shared.stop(Failure::Closed);
    assert!(matches!(reply.outcome().as_deref(), Some(Outcome::Written)));
}

/// The dispatcher records the result that ends a message's turn as it routes it, before
/// anyone reads its event: the first one after the write that names the message, in any
/// case, or no message at all. A result that Claude sent before it could read the
/// message, one that names other messages or none of a list, and any other record never
/// is one, and a later result doesn't replace it. Nothing keeps an answered message
/// registered, and a message sent without being watched never has an answer.
#[test]
fn a_messages_answer_is_recorded_as_its_result_is_routed() {
    let shared = shared(Limits::default(), None);
    lock(&shared.state).snapshot.initialized = true;
    let watch = |uuid: Option<&str>| {
        let user = json!({"type":"user"});
        let bind = uuid.map_or(Bind::None, Bind::Watch);
        let (_, results) = shared
            .admit(Action::Write, user, deadline(), false, bind)
            .unwrap();
        results
    };
    let results = watch(Some("abc"));
    // Not written yet: Claude hasn't read it, whatever this names.
    route(
        &shared,
        0,
        &result_naming(json!({"user_message_uuid": "abc"})),
    )
    .unwrap();
    assert_eq!((results.last(), results.answer()), (Some(0), None));
    write_message(&shared);
    let other = json!({"user_message_uuid": "other", "user_message_uuids": ["other"]});
    route(&shared, 1, &result_naming(other)).unwrap();
    route(
        &shared,
        2,
        &result_naming(json!({"user_message_uuids": []})),
    )
    .unwrap();
    let assistant = json!({"type": "assistant", "user_message_uuids": ["abc"],
        "message": {"id": "m", "content": []}});
    route(&shared, 3, &assistant.to_string()).unwrap();
    assert_eq!(results.answer(), None);
    let own = json!({"user_message_uuids": ["other", "ABC"]});
    route(&shared, 4, &result_naming(own)).unwrap();
    assert_eq!(results.answer(), Some(4));
    assert_eq!(unread(&shared), 5, "recorded before any event was read");
    route(
        &shared,
        5,
        &result_naming(json!({"user_message_uuid": "abc"})),
    )
    .unwrap();
    assert_eq!(results.answer(), Some(4));
    assert!(lock(&shared.state).awaiting_answer.is_empty());

    // Without names, the next result after the write is the answer.
    let unnamed = watch(Some("def"));
    write_message(&shared);
    route(&shared, 6, &result_naming(json!({}))).unwrap();
    assert_eq!(unnamed.answer(), Some(6));
    let plain = watch(None);
    write_message(&shared);
    route(&shared, 7, &result_naming(json!({}))).unwrap();
    assert_eq!((plain.last(), plain.answer()), (Some(6), None));
    shared.stop(Failure::Closed);
}

/// Claude's interrupt names no turn. One for a message's turn is admitted only until the
/// dispatcher has routed that turn's result, even while the result's event is unread:
/// after that, Claude would stop whichever turn it runs next, such as a background
/// task's. A refusal queues nothing.
#[test]
fn an_interrupt_for_a_turn_is_refused_once_its_result_is_routed() {
    let shared = shared(Limits::default(), None);
    lock(&shared.state).snapshot.initialized = true;
    let user = json!({"type":"user"});
    let (_, results) = shared
        .admit(Action::Write, user, deadline(), false, Bind::Watch("abc"))
        .unwrap();
    write_message(&shared);
    let interrupt = || {
        let interrupt = json!({"subtype":"interrupt"});
        let bind = Bind::Turn(&results);
        shared.admit(Action::Control, interrupt, deadline(), true, bind)
    };
    interrupt().unwrap();
    // A background task's result isn't the turn's end.
    route(
        &shared,
        0,
        &result_naming(json!({"user_message_uuids": []})),
    )
    .unwrap();
    interrupt().unwrap();
    route(
        &shared,
        1,
        &result_naming(json!({"user_message_uuid": "abc"})),
    )
    .unwrap();
    let queued = lock(&shared.state).pending.len();
    assert!(matches!(interrupt(), Err(Error::InvalidInput(_))));
    assert_eq!(lock(&shared.state).pending.len(), queued, "nothing queued");
    assert_eq!(
        unread(&shared),
        2,
        "refused before the result's event was read"
    );
    shared.stop(Failure::Closed);
}

/// Claude's interrupt names no turn. One that waits behind another control frame must
/// still reach the transport before a message that the host sends afterwards: written
/// after that message, it would stop the message's turn. The message waits for it, even
/// though its own lane is free.
#[test]
fn a_later_message_waits_for_an_earlier_interrupt_to_enter_the_transport() {
    use crate::rpc::QueueForTest;

    let shared = shared(Limits::default(), None);
    lock(&shared.state).snapshot.initialized = true;
    message(&shared).unwrap();
    write_message(&shared);
    let request = json!({"type":"control_request", "request_id":"r",
        "request":{"subtype":"can_use_tool","input":{}}});
    route(&shared, 0, &request.to_string()).unwrap();
    let event = shared.events.recv_until(deadline()).unwrap();
    let reply = event.approval.unwrap().respond(None, None).unwrap();
    interrupt(&shared).unwrap();

    let queue = QueueForTest::new(2);
    let wire = Mutex::new(Vec::new());
    let (tx, rx) = crossbeam_channel::bounded(8);
    let (handed, reply_handed) = crossbeam_channel::bounded(1);
    std::thread::scope(|scope| {
        let dispatcher = scope.spawn(|| {
            run_loop(Arc::clone(&shared), rx, |line, deadline| {
                let frame: Value = serde_json::from_str(line).unwrap();
                let kind = frame["type"].as_str().unwrap().to_owned();
                let receipt = queue.send(line, deadline)?;
                match kind.as_str() {
                    // The transport's writer doesn't come to the reply yet: the control
                    // lane stays busy.
                    "control_response" => handed.send(()).unwrap(),
                    "control_request" => assert!(queue.write().is_some()),
                    _ => {
                        assert!(queue.write().is_some());
                        tx.send(RpcEvent::Exit {
                            id: shared.generation,
                            stderr_tail: String::new(),
                        })
                        .unwrap();
                    }
                }
                lock(&wire).push(kind);
                Ok(receipt)
            });
        });
        reply_handed
            .recv_timeout(Duration::from_secs(5))
            .expect("the reply reached the transport");
        // The first turn ends and the host sends the next message, whose lane is free.
        let later = message(&shared).unwrap();
        // One line at a time, each routed before the next is sent: by the third, the
        // dispatcher has chosen what to write with the message queued and nothing left
        // in the receiver for it to wait for.
        for seq in 1..4 {
            let line = if seq == 1 {
                result_line(&shared, seq)
            } else {
                let line = json!({"type":"system","subtype":"status"}).to_string();
                let id = shared.generation;
                RpcEvent::Line { id, seq, line }
            };
            tx.send(line).unwrap();
            let end = deadline();
            while lock(&shared.state).lines_routed <= seq {
                assert!(Instant::now() < end, "line {seq} was never routed");
                std::thread::yield_now();
            }
        }
        assert_eq!(*lock(&wire), ["control_response"], "the message waits");
        // The writer comes to the reply: the interrupt follows it, then the message.
        assert!(queue.write().is_some());
        dispatcher.join().unwrap();
        assert!(matches!(later.outcome().as_deref(), Some(Outcome::Written)));
    });
    assert_eq!(
        *lock(&wire),
        ["control_response", "control_request", "user"]
    );
    assert!(matches!(reply.outcome().as_deref(), Some(Outcome::Written)));
}

/// A second close returns only once every ticket is settled, as the first does: a host's
/// close can race the dispatcher's own failure, or another close, which is still
/// settling them.
#[test]
fn a_concurrent_close_returns_with_every_ticket_settled() {
    let shared = shared(Limits::default(), None);
    lock(&shared.state).snapshot.initialized = true;
    let first = message(&shared).unwrap();
    let second = interrupt(&shared).unwrap();
    let (entered, release) = first.0.pause_next_finish();
    let worker = {
        let shared = Arc::clone(&shared);
        std::thread::spawn(move || shared.stop(Failure::Eof))
    };
    entered
        .recv_timeout(Duration::from_secs(5))
        .expect("the first close is settling its tickets");
    shared.stop(Failure::Closed);
    for ticket in [&first, &second] {
        let outcome = ticket.outcome().expect("settled when close returns");
        assert!(matches!(
            &*outcome,
            Outcome::Failed {
                failure: Failure::Eof,
                may_have_been_written: false
            }
        ));
    }
    drop(release);
    worker.join().unwrap();
    let state = lock(&shared.state);
    assert_eq!(state.snapshot.failure, Some(Failure::Eof));
    assert!(state.pending.is_empty());
}

/// A close settles an unwritten frame as not written before it removes it. A dispatcher
/// that had already seen the session open must not write that frame afterwards: a host
/// that sends the message again would have Claude receive it twice. Nor is anything
/// recorded for it from a line that arrives then.
#[test]
fn a_frame_that_close_settled_as_unwritten_is_never_written() {
    let shared = shared(Limits::default(), None);
    lock(&shared.state).snapshot.initialized = true;
    let user = json!({"type":"user"});
    let (ticket, results) = shared
        .admit(Action::Write, user, deadline(), false, Bind::Watch("abc"))
        .unwrap();
    let (entered, release) = ticket.0.pause_next_finish();
    let closer = {
        let shared = Arc::clone(&shared);
        std::thread::spawn(move || shared.stop(Failure::Closed))
    };
    entered
        .recv_timeout(Duration::from_secs(5))
        .expect("the close is settling its tickets");
    // The close has classified the message and released the lock; the message is still
    // registered. This is the dispatcher's pass after it saw the session open.
    let (_tx, rx) = crossbeam_channel::bounded(1);
    run_loop(Arc::clone(&shared), rx, |_, _| {
        panic!("settled as unwritten")
    });
    route(&shared, 0, &result_naming(json!({}))).unwrap();
    assert_eq!((results.last(), results.answer()), (None, None));
    assert_eq!(unread(&shared), 0);
    drop(release);
    closer.join().unwrap();
    assert!(matches!(
        &*ticket.outcome().unwrap(),
        Outcome::Failed {
            failure: Failure::Closed,
            may_have_been_written: false
        }
    ));
}
