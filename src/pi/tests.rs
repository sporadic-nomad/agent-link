use super::*;

const FIXTURE: &str = include_str!("../../tests/fixtures/pi-rpc/records.json");

fn fixture() -> Value {
    serde_json::from_str(FIXTURE).unwrap()
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

fn shared_with(limits: Limits, native_events: NativeEvents, resume: Option<Resume>) -> Arc<Shared> {
    let (wake, _) = bounded(1);
    Arc::new(Shared {
        generation: SessionId::next(),
        limits,
        native_events,
        resume,
        next: AtomicU64::new(0),
        state: Mutex::new(State::default()),
        events: Queue::new(limits.events, limits.event_bytes),
        wake,
    })
}

fn shared() -> Arc<Shared> {
    shared_with(Limits::default(), NativeEvents::Retain, None)
}

fn feed(shared: &Arc<Shared>, seq: u64, record: &Value) -> Result<(), Failure> {
    ingress(shared, seq, &record.to_string())
}

fn recv(shared: &Shared) -> Event {
    shared.events.recv_until(deadline()).expect("an event")
}

fn none_left(shared: &Shared) -> bool {
    shared.events.recv_until(Instant::now()).is_none()
}

/// Marks every queued frame as written, as the dispatcher would, and returns them.
fn written(shared: &Shared) -> Vec<String> {
    let mut state = lock(&shared.state);
    let mut lines = Vec::new();
    for p in state.pending.iter_mut().filter(|p| !p.dispatched) {
        p.dispatched = true;
        lines.extend(p.line.take());
        let receipt = RpcWriteReceipt::finished_for_test(RpcWriteOutcome::Written);
        p.receipt = Some(receipt);
    }
    lines
}

/// The response record `name` from the fixture, for the request `id`.
fn answer(name: &str, id: &str) -> Value {
    let mut record = fixture()["responses"][name].clone();
    record["id"] = json!(id);
    record
}

fn kinds(shared: &Arc<Shared>, records: &Value) -> Vec<EventKind> {
    let records = records.as_array().unwrap();
    for (seq, record) in records.iter().enumerate() {
        feed(shared, seq as u64, record).unwrap();
    }
    records.iter().map(|_| recv(shared).portable.kind).collect()
}

fn text(kind: &EventKind) -> Option<(&str, TextUpdate)> {
    match kind {
        EventKind::Text {
            text,
            update,
            phase,
        } => {
            assert_eq!(*phase, TextPhase::Unknown);
            Some((text, *update))
        }
        _ => None,
    }
}

#[test]
fn a_run_projects_its_start_text_tools_and_settlement_only() {
    let shared = shared();
    let records = fixture()["run"].clone();
    let list = records.as_array().unwrap();
    for (seq, record) in list.iter().enumerate() {
        feed(&shared, seq as u64, record).unwrap();
    }
    let events: Vec<Event> = list.iter().map(|_| recv(&shared)).collect();
    assert!(none_left(&shared));
    for (event, record) in events.iter().zip(list) {
        assert_eq!(
            event.portable.native_method,
            record["type"].as_str().unwrap()
        );
        assert_eq!(event.native.as_deref(), Some(record));
        assert_eq!(event.portable.context.provider, Provider::Pi);
        assert!(event.portable.context.turn_id.is_none());
        assert!(event.response.is_none() && event.dialog.is_none());
    }
    let kind = |i: usize| &events[i].portable.kind;
    let item = |i: usize| events[i].portable.context.item_id.as_deref();
    assert!(matches!(kind(0), EventKind::TurnStarted));
    // Thinking stays unprojected; text is item `<message>:<contentIndex>`.
    for i in 5..=8 {
        assert!(matches!(kind(i), EventKind::Other), "{i}");
    }
    assert_eq!(text(kind(9)), Some(("Looking ", TextUpdate::Delta)));
    assert_eq!(text(kind(10)), Some(("first.", TextUpdate::Delta)));
    assert_eq!(
        text(kind(11)),
        Some(("Looking first.", TextUpdate::Replace))
    );
    assert_eq!((item(9), item(11)), (Some("1:1"), Some("1:1")));
    // Tool-call blocks in the message aren't tool executions.
    for i in 12..=15 {
        assert!(matches!(kind(i), EventKind::Other), "{i}");
    }
    let tool = |state| EventKind::Tool {
        tool: ToolKind::Command,
        state,
    };
    assert!(*kind(16) == tool(ItemState::Started));
    assert!(matches!(kind(17), EventKind::Other));
    assert!(*kind(18) == tool(ItemState::Completed));
    for i in 16..=18 {
        assert_eq!(item(i), Some("fixture-call-1"));
    }
    // The second assistant message is a new item, even at content index 0.
    assert_eq!(text(kind(24)), Some(("All done.", TextUpdate::Delta)));
    assert_eq!(item(24), Some("2:0"));
    assert!(matches!(kind(28), EventKind::Other), "agent_end");
    assert!(
        *kind(29)
            == EventKind::TurnCompleted {
                status: CompletionStatus::Completed
            }
    );
    let snapshot = lock(&shared.state).snapshot.clone();
    assert!(!snapshot.running);
    assert_eq!(snapshot.last_settled, Some(CompletionStatus::Completed));
}

#[test]
fn agent_end_and_more_work_before_agent_settled_is_one_turn() {
    let shared = shared();
    let kinds = kinds(&shared, &fixture()["retried_run"]);
    let ends: Vec<_> = kinds
        .iter()
        .enumerate()
        .filter(|(_, k)| matches!(k, EventKind::TurnCompleted { .. }))
        .collect();
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].0, kinds.len() - 1);
    assert!(
        *ends[0].1
            == EventKind::TurnCompleted {
                status: CompletionStatus::Completed
            },
        "a retry's success replaces the earlier error"
    );
    let starts = kinds.iter().filter(|k| matches!(k, EventKind::TurnStarted));
    assert_eq!(starts.count(), 1, "a retry's agent_start is no new turn");
}

#[test]
fn settlement_status_follows_aborted_and_the_last_stop_reason() {
    let fixture = fixture();
    let last = |shared: &Arc<Shared>, records: &Value| kinds(shared, records).pop().unwrap();
    let status = |status| EventKind::TurnCompleted { status };
    assert!(last(&shared(), &fixture["failed_run"]) == status(CompletionStatus::Failed));
    assert!(last(&shared(), &fixture["aborted_run"]) == status(CompletionStatus::Interrupted));
    let cases = [
        (json!("length"), json!(false), CompletionStatus::Completed),
        (
            json!("aborted"),
            json!(false),
            CompletionStatus::Interrupted,
        ),
        (json!("deferred"), json!(false), CompletionStatus::Unknown),
        // A final tool whose result says `terminate` ends the run on its tool call.
        (json!("toolUse"), json!(false), CompletionStatus::Completed),
        (json!("toolUse"), json!(true), CompletionStatus::Interrupted),
        (json!("pending"), json!(false), CompletionStatus::Unknown),
        (Value::Null, json!(false), CompletionStatus::Unknown),
        (json!("stop"), Value::Null, CompletionStatus::Unknown),
        (json!("stop"), json!("yes"), CompletionStatus::Unknown),
        (json!("error"), json!(true), CompletionStatus::Interrupted),
    ];
    for (reason, aborted, expected) in cases {
        let records = json!([
            {"type":"agent_start"},
            {"type":"message_start","message":{"role":"assistant"}},
            {"type":"message_end","message":{"role":"assistant","stopReason":reason}},
            {"type":"agent_settled","aborted":aborted},
        ]);
        assert!(
            last(&shared(), &records) == status(expected),
            "{reason} {aborted}"
        );
    }
    // A run that fails before `agent_start` still settles, without a stop reason.
    let shared = shared();
    let settled = json!([{"type":"agent_settled","aborted":false}]);
    assert!(last(&shared, &settled) == status(CompletionStatus::Unknown));
}

#[test]
fn text_needs_an_open_assistant_message_and_its_own_fields() {
    let shared = shared();
    let delta = json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"x"}});
    let records = json!([
        delta,
        {"type":"message_start","message":{"role":"user"}},
        delta,
        {"type":"message_start","message":{"role":"assistant"}},
        {"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"x"}},
        {"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0}},
        {"type":"message_update","assistantMessageEvent":{"type":"future_delta","contentIndex":0,"delta":"x"}},
        delta,
        {"type":"message_end","message":{"role":"assistant","stopReason":"stop"}},
        delta,
    ]);
    let kinds = kinds(&shared, &records);
    let projected: Vec<bool> = kinds.iter().map(|k| text(k).is_some()).collect();
    assert_eq!(
        projected,
        [
            false, false, false, false, false, false, false, true, false, false
        ]
    );
}

#[test]
fn other_records_stay_other_with_their_native_record() {
    for retention in [NativeEvents::Retain, NativeEvents::Omit] {
        let shared = shared_with(Limits::default(), retention, None);
        let records = fixture()["other"].clone();
        for (seq, record) in records.as_array().unwrap().iter().enumerate() {
            feed(&shared, seq as u64, record).unwrap();
            let event = recv(&shared);
            assert!(matches!(event.portable.kind, EventKind::Other));
            assert_eq!(
                event.portable.native_method,
                record["type"].as_str().unwrap()
            );
            let native = event.native.as_deref();
            assert_eq!(
                native,
                (retention == NativeEvents::Retain).then_some(record)
            );
        }
        let tool =
            json!({"type":"tool_execution_start","toolCallId":"t","toolName":"read","args":{}});
        feed(&shared, 99, &tool).unwrap();
        let event = recv(&shared);
        assert!(matches!(event.portable.kind, EventKind::Other));
        assert_eq!(event.portable.context.item_id.as_deref(), Some("t"));
        for (name, kind) in [
            ("edit", ToolKind::FileChange),
            ("powershell", ToolKind::Command),
        ] {
            let end = json!({"type":"tool_execution_end","toolCallId":"t","toolName":name});
            feed(&shared, 100, &end).unwrap();
            let expected = EventKind::Tool {
                tool: kind,
                state: ItemState::Completed,
            };
            assert!(recv(&shared).portable.kind == expected, "{name}");
        }
    }
}

#[test]
fn invalid_records_end_the_session() {
    for line in [
        "{broken",
        "[]",
        "42",
        r#"{"type":7}"#,
        r#"{"kind":"agent_start"}"#,
    ] {
        assert_eq!(
            ingress(&shared(), 0, line),
            Err(Failure::Protocol),
            "{line}"
        );
    }
    let small = Limits {
        max_frame_bytes: 128,
        ..Limits::default()
    };
    let shared = shared_with(small, NativeEvents::Retain, None);
    let long = json!({"type":"future","text":"x".repeat(127)}).to_string();
    assert_eq!(ingress(&shared, 0, &long), Err(Failure::Protocol));
}

fn command(shared: &Shared, command: Command) -> Result<Ticket, PiError> {
    let text = (command == Command::Prompt).then_some("fixture prompt");
    shared.command(command, text, deadline())
}

#[test]
fn responses_settle_by_id_in_any_order_before_they_are_published() {
    let shared = shared();
    let state = command(&shared, Command::GetState).unwrap();
    let prompt = command(&shared, Command::Prompt).unwrap();
    let lines = written(&shared);
    let sent: Vec<Value> = lines
        .iter()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(sent[0], json!({"id": state.id(), "type": "get_state"}));
    assert_eq!(
        sent[1],
        json!({"id": prompt.id(), "type": "prompt", "message": "fixture prompt"})
    );
    assert_ne!(state.id(), prompt.id());
    feed(&shared, 0, &answer("prompt_started", prompt.id())).unwrap();
    assert!(state.outcome().is_none());
    let outcome = prompt.outcome().unwrap();
    assert_eq!(outcome.disposition(), Some(PromptDisposition::Started));
    let event = recv(&shared);
    let response = event.response.unwrap();
    assert_eq!(response.id, prompt.id());
    assert_eq!(response.command, Command::Prompt);
    assert!(response.success);
    assert_eq!(response.disposition, Some(PromptDisposition::Started));
    let request_id = event.portable.context.request_id;
    assert!(request_id == Some(RequestId::String(prompt.id().into())));
    assert!(matches!(event.portable.kind, EventKind::Other));
    assert!(event.portable.context.session_id.is_none());

    feed(&shared, 1, &answer("get_state", state.id())).unwrap();
    let Outcome::Response(record) = &*state.outcome().unwrap() else {
        panic!("get_state response");
    };
    assert_eq!(record["data"]["future"]["kept"], true);
    let event = recv(&shared);
    assert_eq!(
        event.portable.context.session_id.as_deref(),
        Some("fixture-session")
    );
    let snapshot = lock(&shared.state).snapshot.clone();
    assert_eq!(snapshot.session_id.as_deref(), Some("fixture-session"));
    let file = "/fixture/sessions/2026-01-01T00-00-00-000Z_fixture-session.jsonl";
    assert_eq!(snapshot.session_file.as_deref(), Some(file));
    // A duplicate or unknown ID changes nothing.
    feed(&shared, 2, &answer("abort", state.id())).unwrap();
    feed(&shared, 3, &answer("abort", "not-sent-here")).unwrap();
    assert!(none_left(&shared));
    assert!(lock(&shared.state).snapshot.failure.is_none());
}

#[test]
fn responses_that_cannot_be_attributed_end_the_session() {
    let shared = shared();
    let ticket = command(&shared, Command::GetState).unwrap();
    // Pi's parse error names no request.
    let parse = fixture()["responses"]["parse_error"].clone();
    assert_eq!(feed(&shared, 0, &parse), Err(Failure::Protocol));
    // A response for a request that wasn't written yet.
    assert_eq!(
        feed(&shared, 0, &answer("get_state", ticket.id())),
        Err(Failure::Protocol)
    );
    written(&shared);
    let mut wrong = answer("abort", ticket.id());
    assert_eq!(feed(&shared, 1, &wrong), Err(Failure::Protocol));
    wrong = answer("get_state", ticket.id());
    wrong["success"] = json!("true");
    assert_eq!(feed(&shared, 1, &wrong), Err(Failure::Protocol));
    wrong = answer("get_state", ticket.id());
    wrong["id"] = json!(1);
    assert_eq!(feed(&shared, 1, &wrong), Err(Failure::Protocol));
    for data in [
        json!({}),
        json!({"sessionId": ""}),
        json!({"sessionId": "s", "sessionFile": 1}),
    ] {
        let mut record = answer("get_state", ticket.id());
        record["data"] = data;
        assert_eq!(feed(&shared, 1, &record), Err(Failure::Protocol));
    }
    assert!(ticket.outcome().is_none());
}

#[test]
fn prompt_dispositions_and_refusals_keep_the_record() {
    for (name, expected) in [
        ("prompt_started", Some(PromptDisposition::Started)),
        ("prompt_handled", Some(PromptDisposition::Handled)),
        ("prompt_queued", Some(PromptDisposition::Queued)),
        ("prompt_future", Some(PromptDisposition::Unknown)),
        ("prompt_refused", None),
    ] {
        let shared = shared();
        let ticket = command(&shared, Command::Prompt).unwrap();
        written(&shared);
        feed(&shared, 0, &answer(name, ticket.id())).unwrap();
        let outcome = ticket.outcome().unwrap();
        assert_eq!(outcome.disposition(), expected, "{name}");
        let response = recv(&shared).response.unwrap();
        assert_eq!(response.disposition, expected, "{name}");
        assert_eq!(response.success, expected.is_some(), "{name}");
        if let Outcome::CommandError(record) = &*outcome {
            assert_eq!(record["error"], "fixture refusal");
        } else {
            assert!(expected.is_some());
        }
        assert!(format!("{outcome:?}").contains("redacted"));
    }
    let mut missing = answer("prompt_started", "x");
    missing.as_object_mut().unwrap().remove("data");
    assert_eq!(
        Outcome::Response(Arc::new(missing)).disposition(),
        Some(PromptDisposition::Unknown)
    );
}

fn snapshot(shared: &Shared) -> Snapshot {
    lock(&shared.state).snapshot.clone()
}

/// Pi's abort names no run, so the snapshot says which prompt started the active one: the
/// one whose `started` response came before the run's `agent_start`.
#[test]
fn the_active_run_names_the_prompt_that_started_it() {
    let shared = shared();
    let start = json!({"type": "agent_start"});
    let settled = json!({"type": "agent_settled", "aborted": false});
    // A run that no prompt of this session started, such as an extension's.
    feed(&shared, 0, &start).unwrap();
    assert!(snapshot(&shared).running);
    assert_eq!(snapshot(&shared).run_prompt, None);
    feed(&shared, 1, &settled).unwrap();

    let prompt = command(&shared, Command::Prompt).unwrap();
    written(&shared);
    feed(&shared, 2, &answer("prompt_started", prompt.id())).unwrap();
    // Not before the run itself.
    assert_eq!(snapshot(&shared).run_prompt, None);
    feed(&shared, 3, &start).unwrap();
    assert_eq!(snapshot(&shared).run_prompt.as_deref(), Some(prompt.id()));
    // A retry's `agent_start` in the same run.
    feed(&shared, 4, &start).unwrap();
    assert_eq!(snapshot(&shared).run_prompt.as_deref(), Some(prompt.id()));
    feed(&shared, 5, &settled).unwrap();
    assert_eq!(snapshot(&shared).run_prompt, None);
    // The next run isn't that prompt's any more.
    feed(&shared, 6, &start).unwrap();
    assert!(snapshot(&shared).running);
    assert_eq!(snapshot(&shared).run_prompt, None);
    feed(&shared, 7, &settled).unwrap();

    // A started prompt whose run settled without an `agent_start` names no later run.
    let prompt = command(&shared, Command::Prompt).unwrap();
    written(&shared);
    feed(&shared, 8, &answer("prompt_started", prompt.id())).unwrap();
    feed(&shared, 9, &settled).unwrap();
    feed(&shared, 10, &start).unwrap();
    assert_eq!(snapshot(&shared).run_prompt, None);

    // Only a `started` response names a run.
    for name in [
        "prompt_handled",
        "prompt_queued",
        "prompt_future",
        "prompt_refused",
    ] {
        let shared = self::shared();
        let prompt = command(&shared, Command::Prompt).unwrap();
        written(&shared);
        feed(&shared, 0, &answer(name, prompt.id())).unwrap();
        feed(&shared, 1, &start).unwrap();
        assert_eq!(snapshot(&shared).run_prompt, None, "{name}");
    }
}

/// The fixture's `extension_error` record for `event`.
fn extension_error(event: &str) -> Value {
    let records = fixture()["other"].clone();
    let mut errors = records.as_array().unwrap().iter();
    let found = errors.find(|r| r["type"] == "extension_error" && r["event"] == event);
    found.expect("the fixture's error").clone()
}

/// Pi answers a prompt whose extension command threw as handled, after an
/// `extension_error` for `command`. Only that error, while the prompt is on the wire and
/// unanswered, marks the response.
#[test]
fn a_failed_extension_command_marks_its_handled_response() {
    let handled = |shared: &Arc<Shared>, before: &[&str], after: &[&str], answer_name: &str| {
        let mut seq = 0;
        let mut feed_all = |events: &[&str]| {
            for event in events {
                feed(shared, seq, &extension_error(event)).unwrap();
                assert!(matches!(recv(shared).portable.kind, EventKind::Other));
                seq += 1;
            }
        };
        feed_all(before);
        let prompt = command(shared, Command::Prompt).unwrap();
        written(shared);
        feed_all(after);
        feed(shared, 99, &answer(answer_name, prompt.id())).unwrap();
        recv(shared).response.unwrap().command_failure
    };
    let reported = CommandFailure::Reported;
    let none = CommandFailure::None;
    let run = |before: &[&str], after: &[&str]| handled(&shared(), before, after, "prompt_handled");
    assert_eq!(run(&[], &["command"]), reported);
    assert_eq!(run(&[], &["command", "tool_call"]), reported);
    // Another handler's error, or none.
    assert_eq!(run(&[], &["tool_call"]), none);
    assert_eq!(run(&[], &[]), none);
    // A command error before this prompt was admitted was another prompt's.
    assert_eq!(run(&["command"], &[]), none);
    // Only a handled prompt ran a command, and each error marks one response.
    for name in ["prompt_started", "prompt_queued", "prompt_future"] {
        let shared = shared();
        assert_eq!(handled(&shared, &[], &["command"], name), none, "{name}");
        let prompt = command(&shared, Command::Prompt);
        if let Ok(prompt) = prompt {
            written(&shared);
            feed(&shared, 100, &answer("prompt_handled", prompt.id())).unwrap();
            let response = recv(&shared).response.unwrap();
            assert_eq!(response.command_failure, none, "{name}");
        }
    }
    assert!(lock(&shared().state).run.command_errors.is_empty());
}

/// Pi's error record names no request, and prompts can overlap. A prompt that is admitted
/// later never clears or takes an earlier prompt's failure, another response never uses it
/// up, and a failure that can be either prompt's is reported as that.
#[test]
fn a_command_failure_is_attributed_only_among_the_prompts_on_the_wire() {
    let error = extension_error("command");
    let failure = |shared: &Arc<Shared>, name: &str, prompt: &Ticket| {
        feed(shared, 99, &answer(name, prompt.id())).unwrap();
        recv(shared).response.unwrap().command_failure
    };

    // The error arrives for the only prompt on the wire. Another one is admitted, and
    // written, before that prompt's response.
    let shared = self::shared();
    let first = command(&shared, Command::Prompt).unwrap();
    written(&shared);
    feed(&shared, 0, &error).unwrap();
    recv(&shared);
    let second = command(&shared, Command::Prompt).unwrap();
    let state = command(&shared, Command::GetState).unwrap();
    written(&shared);
    // Another request's response between the error and the prompt's.
    feed(&shared, 1, &answer("get_state", state.id())).unwrap();
    recv(&shared);
    assert_eq!(
        failure(&shared, "prompt_handled", &first),
        CommandFailure::Reported
    );
    assert_eq!(
        failure(&shared, "prompt_handled", &second),
        CommandFailure::None
    );

    // Two prompts on the wire: the error can be either's, in whichever order Pi answers.
    for first_answered in [0, 1] {
        let shared = self::shared();
        let prompts = [
            command(&shared, Command::Prompt).unwrap(),
            command(&shared, Command::Prompt).unwrap(),
        ];
        written(&shared);
        feed(&shared, 0, &error).unwrap();
        recv(&shared);
        for index in [first_answered, 1 - first_answered] {
            assert_eq!(
                failure(&shared, "prompt_handled", &prompts[index]),
                CommandFailure::Indeterminate
            );
        }
        assert!(lock(&shared.state).run.command_errors.is_empty());
    }

    // A second error while only one of them is still unanswered is that prompt's own. A
    // refused prompt reports nothing, and leaves nothing behind.
    let shared = self::shared();
    let refused = command(&shared, Command::Prompt).unwrap();
    let handled = command(&shared, Command::Prompt).unwrap();
    written(&shared);
    feed(&shared, 0, &error).unwrap();
    recv(&shared);
    assert_eq!(
        failure(&shared, "prompt_refused", &refused),
        CommandFailure::None
    );
    feed(&shared, 1, &error).unwrap();
    recv(&shared);
    assert_eq!(
        failure(&shared, "prompt_handled", &handled),
        CommandFailure::Reported
    );
    assert!(lock(&shared.state).run.command_errors.is_empty());

    // A prompt that is admitted but not written can't have run a command yet.
    let shared = self::shared();
    let queued = command(&shared, Command::Prompt).unwrap();
    feed(&shared, 0, &error).unwrap();
    recv(&shared);
    written(&shared);
    assert_eq!(
        failure(&shared, "prompt_handled", &queued),
        CommandFailure::None
    );
}

#[test]
fn a_provider_failure_after_acceptance_ends_the_turn_as_failed() {
    let shared = shared();
    let ticket = command(&shared, Command::Prompt).unwrap();
    written(&shared);
    feed(&shared, 0, &answer("prompt_started", ticket.id())).unwrap();
    recv(&shared);
    let kinds = kinds(&shared, &fixture()["failed_run"]);
    assert!(matches!(kinds[0], EventKind::TurnStarted));
    assert!(
        *kinds.last().unwrap()
            == EventKind::TurnCompleted {
                status: CompletionStatus::Failed
            }
    );
    assert!(matches!(&*ticket.outcome().unwrap(), Outcome::Response(_)));
    assert!(lock(&shared.state).snapshot.failure.is_none());
}

fn get_state(
    shared: &Arc<Shared>,
    seq: u64,
    id: &str,
    file: Option<&str>,
) -> (Ticket, Result<(), Failure>) {
    let ticket = command(shared, Command::GetState).unwrap();
    written(shared);
    let mut record = answer("get_state", ticket.id());
    record["data"]["sessionId"] = json!(id);
    record["data"]["sessionFile"] = json!(file);
    let result = feed(shared, seq, &record);
    (ticket, result)
}

#[test]
fn the_first_identity_binds_and_another_fails_after_settling_its_ticket() {
    for (id, file) in [
        ("other", Some("/a.jsonl")),
        ("bound", Some("/b.jsonl")),
        ("bound", None),
    ] {
        let shared = shared();
        let (_, first) = get_state(&shared, 0, "bound", Some("/a.jsonl"));
        first.unwrap();
        recv(&shared);
        let (again, same) = get_state(&shared, 1, "bound", Some("/a.jsonl"));
        same.unwrap();
        assert!(matches!(&*again.outcome().unwrap(), Outcome::Response(_)));
        recv(&shared);
        let (ticket, result) = get_state(&shared, 2, id, file);
        assert_eq!(result, Err(Failure::SessionMismatch));
        assert!(ticket.outcome().is_none());
        shared.stop(Failure::SessionMismatch);
        // Pi did answer: the ticket keeps its response, and the failure came first.
        assert!(matches!(&*ticket.outcome().unwrap(), Outcome::Response(_)));
        let snapshot = lock(&shared.state).snapshot.clone();
        assert_eq!(snapshot.failure, Some(Failure::SessionMismatch));
        assert_eq!(snapshot.session_id.as_deref(), Some("bound"));
        assert!(none_left(&shared));
    }
    // A session without a file binds without one.
    let shared = shared();
    let ticket = command(&shared, Command::GetState).unwrap();
    written(&shared);
    feed(&shared, 0, &answer("get_state_in_memory", ticket.id())).unwrap();
    let snapshot = lock(&shared.state).snapshot.clone();
    assert_eq!(snapshot.session_id.as_deref(), Some("fixture-memory"));
    assert!(snapshot.session_file.is_none());
}

/// The session that the event of `record` names.
fn named(shared: &Arc<Shared>, seq: u64, record: &Value) -> Option<String> {
    feed(shared, seq, record).unwrap();
    recv(shared).portable.context.session_id
}

fn text_delta() -> Value {
    json!({"type": "message_update",
        "assistantMessageEvent": {"type": "text_delta", "contentIndex": 0, "delta": "x"}})
}

/// An extension command can switch sessions and write text before Pi answers its prompt
/// as handled. From the prompt's write until a `get_state` that was written after that
/// response matches, no event names the bound session, text least of all.
#[test]
fn events_name_no_session_while_a_command_can_have_switched_it() {
    let shared = shared();
    let (_, bound) = get_state(&shared, 0, "bound", None);
    bound.unwrap();
    assert_eq!(
        recv(&shared).portable.context.session_id.as_deref(),
        Some("bound")
    );
    let start = json!({"type": "message_start", "message": {"role": "assistant"}});
    assert_eq!(named(&shared, 1, &start).as_deref(), Some("bound"));
    // A prompt that isn't written yet can't have reached Pi.
    let prompt = command(&shared, Command::Prompt).unwrap();
    assert_eq!(named(&shared, 2, &text_delta()).as_deref(), Some("bound"));
    // On its way: Pi can be running its command already.
    written(&shared);
    let event = {
        feed(&shared, 3, &text_delta()).unwrap();
        recv(&shared)
    };
    assert!(text(&event.portable.kind).is_some());
    assert_eq!(event.portable.context.session_id, None);
    // A `get_state` that is on its way when Pi answers the prompt as handled.
    let early = command(&shared, Command::GetState).unwrap();
    written(&shared);
    let handled = answer("prompt_handled", prompt.id());
    assert_eq!(named(&shared, 4, &handled), None);
    assert_eq!(named(&shared, 5, &text_delta()), None);
    // Pi can have answered it before the command switched: its match settles nothing.
    let mut same = answer("get_state", early.id());
    same["data"]["sessionId"] = json!("bound");
    same["data"]["sessionFile"] = Value::Null;
    assert_eq!(named(&shared, 6, &same), None);
    assert_eq!(named(&shared, 7, &text_delta()), None);
    assert_eq!(snapshot(&shared).session_id.as_deref(), Some("bound"));
    // One that was written after the handled response does, from its own event on.
    let (_, later) = get_state(&shared, 8, "bound", None);
    later.unwrap();
    assert_eq!(
        recv(&shared).portable.context.session_id.as_deref(),
        Some("bound")
    );
    assert_eq!(named(&shared, 9, &text_delta()).as_deref(), Some("bound"));
    assert!(none_left(&shared));
    assert!(snapshot(&shared).failure.is_none());
}

/// Another session after a handled prompt ends the session, and nothing that arrived
/// since the prompt was written named the bound one.
#[test]
fn a_switched_session_is_never_named_as_the_bound_one() {
    let shared = shared();
    let (_, bound) = get_state(&shared, 0, "bound", None);
    bound.unwrap();
    recv(&shared);
    let prompt = command(&shared, Command::Prompt).unwrap();
    written(&shared);
    let start = json!({"type": "message_start", "message": {"role": "assistant"}});
    assert_eq!(named(&shared, 1, &start), None);
    assert_eq!(named(&shared, 2, &text_delta()), None);
    assert_eq!(
        named(&shared, 3, &answer("prompt_handled", prompt.id())),
        None
    );
    assert_eq!(named(&shared, 4, &text_delta()), None);
    let (_, other) = get_state(&shared, 5, "other", None);
    assert_eq!(other, Err(Failure::SessionMismatch));
    assert!(none_left(&shared));
}

/// A response that says that a run started, that the prompt was queued or that Pi refused
/// it shows that no command ran, so the events after it name the session again.
#[test]
fn a_prompt_that_ran_no_command_leaves_the_session_named() {
    for name in ["prompt_started", "prompt_queued", "prompt_refused"] {
        let shared = shared();
        let (_, bound) = get_state(&shared, 0, "bound", None);
        bound.unwrap();
        recv(&shared);
        let prompt = command(&shared, Command::Prompt).unwrap();
        written(&shared);
        let other = json!({"type": "queue_update"});
        assert_eq!(named(&shared, 1, &other), None, "{name}");
        let response = answer(name, prompt.id());
        assert_eq!(
            named(&shared, 2, &response).as_deref(),
            Some("bound"),
            "{name}"
        );
        assert_eq!(
            named(&shared, 3, &other).as_deref(),
            Some("bound"),
            "{name}"
        );
        // A second prompt beside an unanswered one keeps the doubt until both are answered.
        let first = command(&shared, Command::Prompt).unwrap();
        let second = command(&shared, Command::Prompt).unwrap();
        written(&shared);
        let response = answer(name, first.id());
        assert_eq!(named(&shared, 4, &response), None, "{name}");
        let response = answer(name, second.id());
        assert_eq!(
            named(&shared, 5, &response).as_deref(),
            Some("bound"),
            "{name}"
        );
    }
}

/// A successful prompt without a disposition that this adapter knows, or with none, shows
/// nothing about what ran: it can be a handled prompt's from a Pi that names it otherwise.
/// So it leaves the same doubt as a handled one. The events after it name no session until
/// a `get_state` that was written after it matches, and another session ends the session.
#[test]
fn a_prompt_without_a_known_disposition_leaves_the_doubt() {
    let mut missing = answer("prompt_started", "");
    missing.as_object_mut().unwrap().remove("data");
    let mut empty = answer("prompt_started", "");
    empty["data"] = json!({});
    let future = answer("prompt_future", "");
    for (case, response) in [("future", future), ("missing", missing), ("empty", empty)] {
        for switched in [false, true] {
            let shared = shared();
            let (_, bound) = get_state(&shared, 0, "bound", None);
            bound.unwrap();
            recv(&shared);
            let prompt = command(&shared, Command::Prompt).unwrap();
            written(&shared);
            let mut response = response.clone();
            response["id"] = json!(prompt.id());
            let disposition = prompt_disposition(&shared, 1, &response);
            assert_eq!(disposition, Some(PromptDisposition::Unknown), "{case}");
            assert_eq!(named(&shared, 2, &text_delta()), None, "{case}");
            assert_eq!(snapshot(&shared).session_id.as_deref(), Some("bound"));
            if switched {
                let (_, other) = get_state(&shared, 3, "other", None);
                assert_eq!(other, Err(Failure::SessionMismatch), "{case}");
                assert!(none_left(&shared), "{case}");
                continue;
            }
            let (_, same) = get_state(&shared, 3, "bound", None);
            same.unwrap();
            let event = recv(&shared);
            assert_eq!(event.portable.context.session_id.as_deref(), Some("bound"));
            assert_eq!(named(&shared, 4, &text_delta()).as_deref(), Some("bound"));
            assert!(snapshot(&shared).failure.is_none(), "{case}");
        }
    }
}

/// Feeds a prompt's response, and returns its event's disposition after checking that the
/// event names no session.
fn prompt_disposition(shared: &Arc<Shared>, seq: u64, record: &Value) -> Option<PromptDisposition> {
    feed(shared, seq, record).unwrap();
    let event = recv(shared);
    assert_eq!(event.portable.context.session_id, None);
    event.response.unwrap().disposition
}

#[test]
fn a_resumed_session_takes_input_only_after_its_exact_identity() {
    let by_id = Resume::id("wanted");
    let by_file = Resume::file("wanted", "/sessions/wanted.jsonl");
    let cases = [
        (by_id.clone(), "wanted", Some("/anywhere.jsonl"), true),
        (
            by_id.clone(),
            "wanted-longer",
            Some("/anywhere.jsonl"),
            false,
        ),
        (by_id, "other", None, false),
        (
            by_file.clone(),
            "wanted",
            Some("/sessions/wanted.jsonl"),
            true,
        ),
        (
            by_file.clone(),
            "wanted",
            Some("/sessions/./wanted.jsonl"),
            false,
        ),
        (by_file.clone(), "wanted", None, false),
        (
            by_file,
            "new-session",
            Some("/sessions/wanted.jsonl"),
            false,
        ),
    ];
    for (resume, id, file, accepted) in cases {
        let shared = shared_with(Limits::default(), NativeEvents::Retain, Some(resume));
        for refused in [Command::Prompt, Command::Abort] {
            let result = command(&shared, refused);
            assert!(matches!(result, Err(PiError::InvalidState)));
        }
        assert!(lock(&shared.state).pending.is_empty());
        let (_, result) = get_state(&shared, 0, id, file);
        if accepted {
            result.unwrap();
            command(&shared, Command::Prompt).unwrap();
            command(&shared, Command::Abort).unwrap();
        } else {
            assert_eq!(result, Err(Failure::SessionMismatch), "{id} {file:?}");
            assert!(lock(&shared.state).snapshot.session_id.is_none());
        }
    }
}

#[test]
fn launch_arguments_that_choose_a_session_are_refused_without_their_value() {
    let limits = Limits::default();
    let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<_>>();
    let new = None;
    let resume = Resume::id("wanted");
    let resumed = Some(&resume);
    for flag in SESSION_OPTIONS {
        for arg in [flag.to_string(), format!("{flag}=s3cret")] {
            for target in [new, resumed] {
                let error = check_launch(&args(&["--mode", "rpc", arg.as_str()]), target, limits);
                let Err(Error::InvalidInput(message)) = error else {
                    panic!("{arg}");
                };
                assert!(!message.contains("s3cret"));
            }
        }
    }
    let allowed = args(&[
        "--mode",
        "rpc",
        "--session-dir",
        "/d",
        "--sessionless",
        "--no-session",
    ]);
    check_launch(&allowed, new, limits).unwrap();
    assert!(check_launch(&allowed, resumed, limits).is_err());
    let marker = args(&["--mode", "rpc", "--", "x"]);
    check_launch(&marker, new, limits).unwrap();
    assert!(check_launch(&marker, resumed, limits).is_err());
    let plain = args(&["--mode", "rpc"]);
    for id in ["abc", "a", "A1.b_c-9", "1234abcd"] {
        check_launch(&plain, Some(&Resume::id(id)), limits).unwrap();
    }
    for id in [
        "",
        "-a",
        "a-",
        ".a",
        "a/b",
        "a b",
        "s3cret.jsonl",
        "é",
        "a\\b",
    ] {
        let error = check_launch(&plain, Some(&Resume::id(id)), limits);
        assert!(
            matches!(&error, Err(Error::InvalidInput(m)) if !m.contains("s3cret")),
            "{id}"
        );
    }
    let absolute = if cfg!(windows) {
        r"C:\abs\s.jsonl"
    } else {
        "/abs/s.jsonl"
    };
    let file = Resume::file("any id/with slash", absolute);
    check_launch(&plain, Some(&file), limits).unwrap();
    for bad in [
        Resume::file("", absolute),
        Resume::file("x", "s3cret/s.jsonl"),
    ] {
        assert!(check_launch(&plain, Some(&bad), limits).is_err());
    }
    // Both are launch arguments: `Debug` keeps neither.
    for resume in [
        Resume::file("s3cret-id", "/home/s3cret/s.jsonl"),
        Resume::id("s3cret-id"),
    ] {
        let debug = format!("{resume:?}");
        assert!(!debug.contains("s3cret"), "{debug}");
        assert!(debug.contains("by_file"), "{debug}");
    }
}

#[test]
fn limits_are_checked_before_anything_starts() {
    validate_limits(Limits::default()).unwrap();
    let frame = Limits::default().max_frame_bytes;
    // The defaults fit a 32-bit target too. A byte budget may be as large as an
    // allocation, because nothing multiplies it; the frame, which is doubled, may not.
    let address = i32::MAX as usize;
    assert!(limits_fit(Limits::default(), address));
    let all = Limits {
        pending_bytes: address,
        control_bytes: address,
        dialog_bytes: address,
        event_bytes: address,
        ..Limits::default()
    };
    assert!(limits_fit(all, address));
    for limits in [
        Limits {
            event_bytes: address + 1,
            ..all
        },
        Limits {
            pending_bytes: address + 1,
            ..all
        },
        Limits {
            max_frame_bytes: address / 32 + 1,
            ..all
        },
    ] {
        assert!(!limits_fit(limits, address), "{limits:?}");
    }
    let invalid = [
        Limits {
            max_frame_bytes: 0,
            ..Limits::default()
        },
        Limits {
            max_frame_bytes: 127,
            ..Limits::default()
        },
        Limits {
            pending_requests: 0,
            ..Limits::default()
        },
        Limits {
            pending_bytes: frame - 1,
            ..Limits::default()
        },
        Limits {
            control_capacity: 1,
            ..Limits::default()
        },
        Limits {
            control_bytes: frame * 2 - 1,
            ..Limits::default()
        },
        Limits {
            dialogs: 0,
            ..Limits::default()
        },
        Limits {
            dialog_bytes: 0,
            ..Limits::default()
        },
        Limits {
            events: 0,
            ..Limits::default()
        },
        Limits {
            events: usize::MAX,
            ..Limits::default()
        },
        Limits {
            event_bytes: usize::MAX,
            ..Limits::default()
        },
        Limits {
            max_frame_bytes: isize::MAX as usize / 32 + 1,
            pending_bytes: isize::MAX as usize,
            control_bytes: isize::MAX as usize,
            event_bytes: isize::MAX as usize,
            ..Limits::default()
        },
        Limits {
            event_bytes: frame - 1,
            ..Limits::default()
        },
        Limits {
            dialog_timeout: Duration::ZERO,
            ..Limits::default()
        },
        Limits {
            control_timeout: Duration::ZERO,
            ..Limits::default()
        },
        Limits {
            dialog_timeout: Duration::MAX,
            ..Limits::default()
        },
    ];
    for limits in invalid {
        assert!(
            matches!(validate_limits(limits), Err(Error::InvalidInput(_))),
            "{limits:?}"
        );
    }
}

#[test]
fn budgets_bound_requests_and_frames() {
    let limits = Limits {
        max_frame_bytes: 256,
        pending_requests: 1,
        control_capacity: 2,
        control_bytes: 512,
        pending_bytes: 256,
        event_bytes: 256,
        ..Limits::default()
    };
    let shared = shared_with(limits, NativeEvents::Retain, None);
    for len in [255, 256] {
        let large = "x".repeat(len);
        assert!(matches!(
            shared.command(Command::Prompt, Some(&large), deadline()),
            Err(PiError::Transport(Error::InputTooLarge { limit: 256, .. }))
        ));
    }
    let nested = (0..65).fold(Value::Null, |v, _| Value::Array(vec![v]));
    assert!(matches!(encode(&nested, 256), Err(Error::InvalidInput(_))));
    let escaped = "\n".repeat(200);
    assert!(matches!(
        shared.command(Command::Prompt, Some(&escaped), deadline()),
        Err(PiError::Transport(Error::InputTooLarge { .. }))
    ));
    assert!(matches!(
        shared.command(Command::GetState, None, Instant::now()),
        Err(PiError::Transport(Error::InvalidInput(_)))
    ));
    command(&shared, Command::Prompt).unwrap();
    assert!(matches!(
        command(&shared, Command::GetState),
        Err(PiError::Transport(Error::QueueFull))
    ));
    // Aborts have their own lane.
    command(&shared, Command::Abort).unwrap();
    command(&shared, Command::Abort).unwrap();
    assert!(matches!(
        command(&shared, Command::Abort),
        Err(PiError::Transport(Error::QueueFull))
    ));
    assert_eq!(lock(&shared.state).pending.len(), 3);
}

#[test]
fn aborts_and_replies_are_written_before_queued_prompts() {
    let shared = shared();
    command(&shared, Command::Prompt).unwrap();
    command(&shared, Command::GetState).unwrap();
    let abort = command(&shared, Command::Abort).unwrap();
    let (tx, rx) = crossbeam_channel::bounded(1);
    let (_wake, wakes) = bounded(1);
    let mut sent = Vec::new();
    let mut lines = 0;
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            run_loop(Arc::clone(&shared), rx, wakes, |line, _| {
                lines += 1;
                let value: Value = serde_json::from_str(line).unwrap();
                sent.push(value["type"].as_str().unwrap().to_owned());
                Ok(RpcWriteReceipt::finished_for_test(RpcWriteOutcome::Written))
            })
        });
        let by = deadline();
        while lock(&shared.state).pending.iter().any(|p| !p.dispatched) && Instant::now() < by {
            std::thread::sleep(Duration::from_millis(1));
        }
        let exit = RpcEvent::Exit {
            id: shared.generation,
            stderr_tail: String::new(),
        };
        tx.send(exit).unwrap();
        worker.join().unwrap();
    });
    assert_eq!(lines, 3);
    assert_eq!(sent[0], "abort");
    assert_eq!(sent[1..], ["prompt", "get_state"]);
    assert!(matches!(
        &*abort.outcome().unwrap(),
        Outcome::OutcomeUnknown {
            failure: Failure::Eof,
            write: Some(RpcWriteOutcome::Written)
        }
    ));
}

/// One dispatcher pass: the `type` of each frame that it wrote.
fn dispatch_once(shared: &Shared) -> Vec<String> {
    let mut sent = Vec::new();
    let mut send = |line: &str, _: Instant| {
        let value: Value = serde_json::from_str(line).unwrap();
        sent.push(value["type"].as_str().unwrap().to_owned());
        Ok(RpcWriteReceipt::finished_for_test(RpcWriteOutcome::Written))
    };
    dispatch(shared, &mut false, &mut send);
    sent
}

/// Pi's abort names no run. An abort for a prompt's run is admitted only while that run is
/// active, and is never written once the run has ended: the active run could then be one
/// that an extension started.
#[test]
fn an_abort_for_a_run_is_never_written_after_that_run() {
    let start = json!({"type": "agent_start"});
    let settled = json!({"type": "agent_settled", "aborted": false});
    let abort_run = |shared: &Shared, prompt: &Ticket| {
        shared.request(
            Command::Abort,
            None,
            Some(prompt.id()),
            deadline(),
            deadline(),
        )
    };
    // A prompt whose run is active, after the stages at which it isn't yet.
    let running = || {
        let shared = shared();
        let prompt = command(&shared, Command::Prompt).unwrap();
        let not_yet = |shared: &Shared| {
            assert!(matches!(
                abort_run(shared, &prompt),
                Err(PiError::InvalidState)
            ));
        };
        not_yet(&shared);
        assert_eq!(dispatch_once(&shared), ["prompt"]);
        not_yet(&shared);
        feed(&shared, 0, &answer("prompt_started", prompt.id())).unwrap();
        not_yet(&shared);
        feed(&shared, 1, &start).unwrap();
        (shared, prompt)
    };

    // The run is still active when the abort's turn comes: written, and answered.
    let (shared, prompt) = running();
    assert!(matches!(
        shared.request(
            Command::Abort,
            None,
            Some(prompt.id()),
            Instant::now(),
            deadline()
        ),
        Err(PiError::Transport(Error::InvalidInput(_)))
    ));
    assert!(dispatch_once(&shared).is_empty());
    let abort = abort_run(&shared, &prompt).unwrap();
    assert_eq!(dispatch_once(&shared), ["abort"]);
    assert!(abort.outcome().is_none());
    feed(&shared, 2, &settled).unwrap();
    feed(&shared, 3, &answer("abort", abort.id())).unwrap();
    assert!(matches!(&*abort.outcome().unwrap(), Outcome::Response(_)));

    // The run ended before the abort was written, and another run may have started.
    for next_run in [false, true] {
        let (shared, prompt) = running();
        let stale = abort_run(&shared, &prompt).unwrap();
        // An abort that names no run is still written, in its turn.
        let plain = command(&shared, Command::Abort).unwrap();
        feed(&shared, 2, &settled).unwrap();
        // Settled with the run's end, without waiting for the dispatcher's next pass.
        assert!(matches!(&*stale.outcome().unwrap(), Outcome::RunEnded));
        if next_run {
            feed(&shared, 3, &start).unwrap();
            assert_eq!(snapshot(&shared).run_prompt, None);
        }
        assert_eq!(dispatch_once(&shared), ["abort"]);
        assert!(plain.outcome().is_none());
        let state = lock(&shared.state);
        let left: Vec<_> = state.pending.iter().filter(|p| p.control).collect();
        assert_eq!(left.len(), 1, "only the plain abort");
        assert_eq!(left[0].id.as_deref(), Some(plain.id()));
        assert_eq!(state.snapshot.failure, None);
        drop(state);
        // And none is admitted for that run any more.
        assert!(matches!(
            abort_run(&shared, &prompt),
            Err(PiError::InvalidState)
        ));
        assert_eq!(dispatch_once(&shared), Vec::<String>::new());
    }

    // Another prompt's run, or no prompt's, isn't this prompt's.
    let (shared, prompt) = running();
    let other = Ticket {
        id: format!("{}-other", prompt.id()),
        completion: Completion::new(),
    };
    assert!(matches!(
        abort_run(&shared, &other),
        Err(PiError::InvalidState)
    ));
    // A close before the abort's turn settles it as any unwritten request.
    let unwritten = abort_run(&shared, &prompt).unwrap();
    shared.stop(Failure::Closed);
    assert!(matches!(
        &*unwritten.outcome().unwrap(),
        Outcome::NotSent(Failure::Closed)
    ));
}

/// An abort can already wait in the transport's queue, behind a write that the pipe holds
/// up, when its run ends. It's withdrawn there, because the writer could otherwise write it
/// into a later run. Only an abort that the writer has claimed is past recall.
#[test]
fn an_abort_queued_in_the_transport_is_withdrawn_when_its_run_ends() {
    use crate::rpc::QueueForTest;

    let start = json!({"type": "agent_start"});
    let settled = json!({"type": "agent_settled", "aborted": false});
    for claimed in [false, true] {
        let shared = shared();
        // As the adapter sets the transport up: one slot per lane.
        let queue = QueueForTest::new(2);
        let mut send = |line: &str, deadline: Instant| queue.send(line, deadline);
        let prompt = command(&shared, Command::Prompt).unwrap();
        dispatch(&shared, &mut false, &mut send);
        assert!(queue.write().is_some_and(|line| line.contains("prompt")));
        feed(&shared, 0, &answer("prompt_started", prompt.id())).unwrap();
        feed(&shared, 1, &start).unwrap();
        // The pipe holds up an ordinary write, so the abort waits behind it.
        let blocked = command(&shared, Command::GetState).unwrap();
        dispatch(&shared, &mut false, &mut send);
        assert!(queue.claim().is_some_and(|line| line.contains("get_state")));
        let abort = shared
            .request(
                Command::Abort,
                None,
                Some(prompt.id()),
                deadline(),
                deadline(),
            )
            .unwrap();
        dispatch(&shared, &mut false, &mut send);
        assert_eq!(queue.queued(), 1, "the abort is in the transport's queue");
        if claimed {
            assert!(queue.claim().is_some_and(|line| line.contains("abort")));
        }
        // The run ends, and an extension's run starts, before the pipe moves again.
        while !none_left(&shared) {}
        feed(&shared, 2, &settled).unwrap();
        // The writer runs beside the dispatcher: once the run's end can be seen, in the
        // snapshot or as its event, there's nothing left for it to claim. No dispatcher
        // pass comes first.
        assert!(!snapshot(&shared).running);
        assert!(matches!(
            recv(&shared).portable.kind,
            EventKind::TurnCompleted { .. }
        ));
        if !claimed {
            assert_eq!(queue.queued(), 0, "withdrawn with the run's end");
            assert!(matches!(&*abort.outcome().unwrap(), Outcome::RunEnded));
        }
        dispatch(&shared, &mut false, &mut send);
        feed(&shared, 3, &start).unwrap();
        dispatch(&shared, &mut false, &mut send);
        assert_eq!(queue.queued(), 0);
        assert_eq!(queue.claim(), None, "nothing is left to write");
        let state = lock(&shared.state);
        let controls = state.pending.iter().filter(|p| p.control).count();
        assert_eq!(state.snapshot.failure, None);
        assert!(!state.input_closed, "a withdrawn write isn't a failed one");
        if claimed {
            // Past recall: Pi answers it once it has read it.
            assert!(abort.outcome().is_none());
            assert_eq!(controls, 1);
        } else {
            assert!(matches!(&*abort.outcome().unwrap(), Outcome::RunEnded));
            assert_eq!(controls, 0);
        }
        drop(state);
        maintenance(&shared, &mut false).unwrap();
        assert!(!lock(&shared.state).input_closed);
        assert!(blocked.outcome().is_none());
        // The control lane is free again for the next abort.
        if !claimed {
            command(&shared, Command::Abort).unwrap();
            dispatch(&shared, &mut false, &mut send);
            assert_eq!(queue.queued(), 1);
            assert_eq!(lock(&shared.state).snapshot.failure, None);
        }
    }
}

/// A close settles an unwritten request as never sent before it removes it. A dispatcher
/// that had already seen the session open must not write that request afterwards: a host
/// that sends it again on `NotSent` would have Pi receive it twice.
#[test]
fn a_request_that_close_settled_as_not_sent_is_never_written() {
    let shared = shared();
    let prompt = command(&shared, Command::Prompt).unwrap();
    let (entered, release) = prompt.completion.pause_next_finish();
    let closer = {
        let shared = Arc::clone(&shared);
        std::thread::spawn(move || shared.stop(Failure::Closed))
    };
    entered
        .recv_timeout(Duration::from_secs(5))
        .expect("the close is settling its tickets");
    // The close has classified the prompt and released the lock; the prompt is still
    // registered. This is the dispatcher's pass after its own check of the failure.
    assert_eq!(dispatch_once(&shared), Vec::<String>::new());
    drop(release);
    closer.join().unwrap();
    assert!(matches!(
        &*prompt.outcome().unwrap(),
        Outcome::NotSent(Failure::Closed)
    ));
}

/// A second close returns only once every ticket is settled, as the first does: a host's
/// close can race the dispatcher's own failure, which is still settling them.
#[test]
fn a_concurrent_close_returns_with_every_ticket_settled() {
    let shared = shared();
    let first = command(&shared, Command::Prompt).unwrap();
    let second = command(&shared, Command::GetState).unwrap();
    let (entered, release) = first.completion.pause_next_finish();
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
        assert!(matches!(&*outcome, Outcome::NotSent(Failure::Eof)));
    }
    drop(release);
    worker.join().unwrap();
    let state = lock(&shared.state);
    assert_eq!(state.snapshot.failure, Some(Failure::Eof));
    assert!(state.pending.is_empty());
}

#[test]
fn eof_mid_run_settles_written_and_queued_requests_differently() {
    let shared = shared();
    let prompt = command(&shared, Command::Prompt).unwrap();
    written(&shared);
    let state = command(&shared, Command::GetState).unwrap();
    let (tx, rx) = crossbeam_channel::bounded(4);
    let (_wake, wakes) = bounded(1);
    let line = |seq: u64, record: Value| RpcEvent::Line {
        id: shared.generation,
        seq,
        line: record.to_string(),
    };
    tx.send(line(0, answer("prompt_started", prompt.id())))
        .unwrap();
    tx.send(line(1, json!({"type":"agent_start"}))).unwrap();
    tx.send(RpcEvent::Exit {
        id: shared.generation,
        stderr_tail: String::new(),
    })
    .unwrap();
    // The ordinary lane is busy with nothing, so the state request could be written: make
    // the transport refuse it, as a closed input does.
    run_loop(Arc::clone(&shared), rx, wakes, |_, _| Err(Error::Closed));
    assert!(matches!(&*prompt.outcome().unwrap(), Outcome::Response(_)));
    assert!(matches!(
        &*state.outcome().unwrap(),
        Outcome::NotSent(Failure::Eof)
    ));
    assert!(recv(&shared).response.is_some());
    assert!(matches!(
        recv(&shared).portable.kind,
        EventKind::TurnStarted
    ));
    assert!(
        shared.events.recv_until(deadline()).is_none(),
        "closed after EOF"
    );
    assert_eq!(lock(&shared.state).snapshot.failure, Some(Failure::Eof));
}

#[test]
fn a_missed_deadline_is_terminal_and_reports_what_was_written() {
    for dispatched in [false, true] {
        let shared = shared();
        let ticket = command(&shared, Command::GetState).unwrap();
        if dispatched {
            written(&shared);
        }
        lock(&shared.state).pending[0].deadline = Instant::now();
        let (_tx, rx) = crossbeam_channel::bounded(1);
        let (_wake, wakes) = bounded(1);
        run_loop(Arc::clone(&shared), rx, wakes, |_, _| {
            panic!("an expired request is never written")
        });
        let outcome = ticket.outcome().unwrap();
        let failure = Failure::DeadlineExceeded;
        if dispatched {
            assert!(
                matches!(&*outcome, Outcome::OutcomeUnknown { failure: f, .. } if *f == failure)
            );
        } else {
            assert!(matches!(&*outcome, Outcome::NotSent(f) if *f == failure));
        }
        // A late response changes nothing.
        let late = answer("get_state", ticket.id());
        let _ = feed(&shared, 0, &late);
        assert!(lock(&shared.state).snapshot.session_id.is_none());
    }
}

/// A request's deadline also bounds its write, and the transport's own deadline worker
/// can expire the line before the adapter's pass sees the deadline. Whichever thread is
/// first, the session ends with the same failure; only another write failure is
/// `WriteFailed`.
#[test]
fn a_write_that_missed_the_deadline_fails_the_same_whoever_sees_it_first() {
    let timeout = RpcWriteFailure::DeadlineExceeded;
    let broken = RpcWriteFailure::Io(std::io::ErrorKind::BrokenPipe);
    let cases = [
        (None, Failure::DeadlineExceeded),
        (
            Some(RpcWriteOutcome::NotWritten(timeout)),
            Failure::DeadlineExceeded,
        ),
        (
            Some(RpcWriteOutcome::PossiblyWritten(timeout)),
            Failure::DeadlineExceeded,
        ),
        (
            Some(RpcWriteOutcome::NotWritten(RpcWriteFailure::Closed)),
            Failure::WriteFailed,
        ),
        (
            Some(RpcWriteOutcome::PossiblyWritten(broken)),
            Failure::WriteFailed,
        ),
    ];
    for (write, failure) in cases {
        let shared = shared();
        let ticket = command(&shared, Command::GetState).unwrap();
        {
            let mut state = lock(&shared.state);
            let p = &mut state.pending[0];
            p.dispatched = true;
            p.line = None;
            // `None`: still in the transport's queue when the adapter's pass comes.
            p.receipt = write.map(RpcWriteReceipt::finished_for_test);
            p.deadline = Instant::now();
        }
        assert_eq!(maintenance(&shared, &mut false), Err(failure.clone()));
        shared.stop(failure.clone());
        match (&*ticket.outcome().unwrap(), write) {
            (Outcome::NotSent(seen), Some(RpcWriteOutcome::NotWritten(_))) => {
                assert_eq!(*seen, failure);
            }
            (Outcome::OutcomeUnknown { failure: seen, .. }, _) => assert_eq!(*seen, failure),
            _ => panic!("unexpected outcome for {write:?}"),
        }
    }

    // The transport's deadline worker gives up on the line that its writer holds, and
    // its terminal error reaches the dispatcher before the next pass reads the receipt.
    // Any other transport error keeps its own reason.
    let invalid = RpcTransportError::InvalidUtf8;
    let cases = [
        (
            RpcTransportError::WriteDeadlineExceeded,
            Failure::DeadlineExceeded,
        ),
        (invalid.clone(), Failure::Transport(invalid)),
    ];
    for (error, failure) in cases {
        let shared = shared();
        let ticket = command(&shared, Command::GetState).unwrap();
        let (tx, rx) = crossbeam_channel::bounded(1);
        let (_wake, wakes) = bounded(1);
        let id = shared.generation;
        run_loop(Arc::clone(&shared), rx, wakes, |_, _| {
            let error = error.clone();
            tx.send(RpcEvent::Error { id, error }).unwrap();
            let write = RpcWriteOutcome::PossiblyWritten(timeout);
            Ok(RpcWriteReceipt::finished_for_test(write))
        });
        assert_eq!(lock(&shared.state).snapshot.failure, Some(failure.clone()));
        assert!(matches!(
            &*ticket.outcome().unwrap(),
            Outcome::OutcomeUnknown { failure: seen, .. } if *seen == failure
        ));
    }

    // The deadline passes after the pass's check and before the transport admits the line.
    let shared = shared();
    let ticket = command(&shared, Command::GetState).unwrap();
    let mut refuse = |_: &str, deadline: Instant| {
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        Err(Error::InvalidInput("elapsed".into()))
    };
    lock(&shared.state).pending[0].deadline = Instant::now() + Duration::from_millis(20);
    dispatch(&shared, &mut false, &mut refuse);
    assert!(matches!(
        &*ticket.outcome().unwrap(),
        Outcome::NotSent(Failure::DeadlineExceeded)
    ));
    // Any other refusal of an unexpired line is still a failed write.
    let other = self::shared();
    let ticket = command(&other, Command::GetState).unwrap();
    dispatch(&other, &mut false, &mut |_: &str, _: Instant| {
        Err(Error::QueueFull)
    });
    assert!(matches!(
        &*ticket.outcome().unwrap(),
        Outcome::NotSent(Failure::WriteFailed)
    ));
}

#[test]
fn a_failed_write_closes_input_but_drains_the_output() {
    let shared = shared();
    let ticket = command(&shared, Command::GetState).unwrap();
    let (tx, rx) = crossbeam_channel::bounded(4);
    let (_wake, wakes) = bounded(1);
    let id = ticket.id().to_owned();
    tx.send(RpcEvent::Line {
        id: shared.generation,
        seq: 0,
        line: answer("get_state", &id).to_string(),
    })
    .unwrap();
    tx.send(RpcEvent::Exit {
        id: shared.generation,
        stderr_tail: String::new(),
    })
    .unwrap();
    let mut writes = 0;
    run_loop(Arc::clone(&shared), rx, wakes, |_, _| {
        writes += 1;
        let failure = RpcWriteFailure::Io(std::io::ErrorKind::BrokenPipe);
        Ok(RpcWriteReceipt::finished_for_test(
            RpcWriteOutcome::PossiblyWritten(failure),
        ))
    });
    assert_eq!(writes, 1);
    // The response that Pi sent anyway is authoritative.
    assert!(matches!(&*ticket.outcome().unwrap(), Outcome::Response(_)));
    let state = lock(&shared.state);
    assert!(state.input_closed);
    assert_eq!(state.snapshot.failure, Some(Failure::Eof));
}

#[test]
fn closed_input_refuses_new_requests_and_replies_but_keeps_tokens() {
    let shared = shared();
    feed(&shared, 0, &fixture()["dialogs"]["confirm"]).unwrap();
    let dialog = recv(&shared).dialog.unwrap();
    lock(&shared.state).input_closed = true;
    assert!(matches!(
        command(&shared, Command::GetState),
        Err(PiError::Transport(Error::Closed))
    ));
    assert!(matches!(dialog.confirm(true), Err(PiError::StaleDialog)));
    assert_eq!(lock(&shared.state).dialogs.len(), 1);
}

fn dialog(shared: &Arc<Shared>, name: &str) -> Dialog {
    feed(shared, 0, &fixture()["dialogs"][name]).unwrap();
    let event = recv(shared);
    assert!(matches!(event.portable.kind, EventKind::Other));
    assert_eq!(event.portable.native_method, "extension_ui_request");
    let id = format!("fixture-dialog-{name}");
    assert!(event.portable.context.request_id == Some(RequestId::String(id.clone())));
    let dialog = event.dialog.unwrap();
    assert_eq!(dialog.request_id(), id);
    assert_eq!(dialog.origin(), (shared.generation, 0));
    dialog
}

fn queued_reply(shared: &Shared) -> Value {
    let lines = written(shared);
    assert_eq!(lines.len(), 1);
    serde_json::from_str(&lines[0]).unwrap()
}

#[test]
fn each_dialog_takes_its_own_answers_once() {
    let shared = shared();
    let select = dialog(&shared, "select");
    assert_eq!(select.kind(), DialogKind::Select);
    assert_eq!(select.request()["options"], json!(["First", "Second"]));
    for wrong in [
        select.select("Third"),
        select.confirm(true),
        select.answer("First"),
    ] {
        assert!(matches!(wrong, Err(PiError::InvalidAnswer)));
    }
    let clone = select.clone();
    let ticket = select.select("Second").unwrap();
    assert_eq!(ticket.id(), "fixture-dialog-select");
    assert!(matches!(clone.cancel(), Err(PiError::StaleDialog)));
    let expected =
        json!({"type":"extension_ui_response","id":"fixture-dialog-select","value":"Second"});
    assert_eq!(queued_reply(&shared), expected);

    let confirm = dialog(&shared, "confirm");
    assert!(matches!(confirm.answer("yes"), Err(PiError::InvalidAnswer)));
    confirm.confirm(false).unwrap();
    let expected =
        json!({"type":"extension_ui_response","id":"fixture-dialog-confirm","confirmed":false});
    assert_eq!(queued_reply(&shared), expected);

    for name in ["input", "editor"] {
        let text = dialog(&shared, name);
        assert!(matches!(text.select("x"), Err(PiError::InvalidAnswer)));
        // Refused on its length alone, before any copy, and the dialog stays usable.
        let oversized = "x".repeat(shared.limits.max_frame_bytes);
        assert!(matches!(
            text.answer(&oversized),
            Err(PiError::Transport(Error::InputTooLarge { size, .. })) if size == oversized.len()
        ));
        text.answer("line\nanswer").unwrap();
        let id = format!("fixture-dialog-{name}");
        let expected = json!({"type":"extension_ui_response","id":id,"value":"line\nanswer"});
        assert_eq!(queued_reply(&shared), expected);
    }

    let cancelled = dialog(&shared, "select");
    let ticket = cancelled.cancel().unwrap();
    let expected =
        json!({"type":"extension_ui_response","id":"fixture-dialog-select","cancelled":true});
    assert_eq!(queued_reply(&shared), expected);
    // The dialog's ID is Pi's: `Debug` shows the kind and the outcome without it.
    let debug = format!("{cancelled:?}");
    assert!(
        debug.contains("Select") && !debug.contains("fixture-dialog"),
        "{debug}"
    );
    let debug = format!("{ticket:?}");
    assert!(
        debug.contains("outcome") && !debug.contains("fixture-dialog"),
        "{debug}"
    );
}

#[test]
fn written_replies_settle_as_written_only() {
    let shared = shared();
    let reply = dialog(&shared, "confirm").confirm(true).unwrap();
    written(&shared);
    let mut draining = false;
    maintenance(&shared, &mut draining).unwrap();
    assert!(matches!(&*reply.outcome().unwrap(), Outcome::Written));
    assert!(lock(&shared.state).pending.is_empty());
}

#[test]
fn fire_and_forget_requests_carry_no_capability() {
    let shared = shared();
    for record in fixture()["fire_and_forget"].as_array().unwrap() {
        feed(&shared, 0, record).unwrap();
        let event = recv(&shared);
        assert!(event.dialog.is_none());
        assert!(matches!(event.portable.kind, EventKind::Other));
        let id = record["id"].as_str().unwrap();
        assert!(event.portable.context.request_id == Some(RequestId::String(id.into())));
    }
    assert!(lock(&shared.state).dialogs.is_empty());
}

#[test]
fn invalid_duplicate_and_excess_dialogs_end_the_session() {
    let select = fixture()["dialogs"]["select"].clone();
    let edit = |change: fn(&mut Value)| {
        let mut record = select.clone();
        change(&mut record);
        record
    };
    let invalid = [
        edit(|r| r["id"] = json!("")),
        edit(|r| r["id"] = json!(3)),
        edit(|r| r["method"] = json!(null)),
        edit(|r| r["title"] = json!(null)),
        edit(|r| r["options"] = json!(["a", 1])),
        edit(|r| r["options"] = json!("a")),
        edit(|r| r["timeout"] = json!("soon")),
    ];
    for record in invalid {
        assert_eq!(
            feed(&shared(), 0, &record),
            Err(Failure::Protocol),
            "{record}"
        );
    }
    let shared = shared();
    feed(&shared, 0, &select).unwrap();
    assert_eq!(feed(&shared, 1, &select), Err(Failure::Protocol));

    let one = Limits {
        dialogs: 1,
        ..Limits::default()
    };
    let shared = shared_with(one, NativeEvents::Retain, None);
    feed(&shared, 0, &select).unwrap();
    let other = edit(|r| r["id"] = json!("another"));
    assert_eq!(feed(&shared, 1, &other), Err(Failure::Overloaded));
    let small = Limits {
        dialog_bytes: 16,
        ..Limits::default()
    };
    let shared = shared_with(small, NativeEvents::Retain, None);
    assert_eq!(feed(&shared, 0, &select), Err(Failure::Overloaded));
}

/// An ID is kept more than once: a dialog's as the registry's key beside its request,
/// and in an event's projection and its token; a response's in the projection and the
/// response. Every copy is charged, so a long ID can't take a queue past its byte budget.
#[test]
fn an_id_is_charged_wherever_it_is_kept() {
    let mut select = fixture()["dialogs"]["select"].clone();
    let id = "d".repeat(64);
    select["id"] = json!(id);
    let record = select.to_string().len();
    let registered = record + id.len();
    let event = record + "extension_ui_request".len() + 2 * id.len();
    let cases = [
        (registered - 1, event, Err(Failure::Overloaded)),
        (registered, event - 1, Err(Failure::ConsumerLagged)),
        (registered, event, Ok(())),
    ];
    for (dialog_bytes, event_bytes, expected) in cases {
        let limits = Limits {
            dialog_bytes,
            event_bytes,
            ..Limits::default()
        };
        let shared = shared_with(limits, NativeEvents::Retain, None);
        assert_eq!(feed(&shared, 0, &select), expected);
    }

    for spare in [0, 1] {
        let limits = Limits {
            event_bytes: 1,
            ..Limits::default()
        };
        let mut shared = shared_with(limits, NativeEvents::Omit, None);
        let ticket = command(&shared, Command::GetState).unwrap();
        written(&shared);
        let state = answer("get_state", ticket.id());
        let session = state["data"]["sessionId"].as_str().unwrap().len();
        let event = "response".len() + session + 2 * ticket.id().len();
        Arc::get_mut(&mut shared).unwrap().events = Queue::new(4, event - 1 + spare);
        let expected = if spare == 0 {
            Err(Failure::ConsumerLagged)
        } else {
            Ok(())
        };
        assert_eq!(feed(&shared, 0, &state), expected);
    }
}

#[test]
fn dialogs_expire_on_pis_timeout_quietly_and_on_ours_with_a_cancellation() {
    let limits = Limits {
        dialog_timeout: Duration::from_millis(20),
        ..Limits::default()
    };
    let shared = shared_with(limits, NativeEvents::Retain, None);
    let mut quick = fixture()["dialogs"]["select"].clone();
    quick["timeout"] = json!(1);
    feed(&shared, 0, &quick).unwrap();
    let pis = recv(&shared).dialog.unwrap();
    let ours = dialog(&shared, "editor");
    assert!(pis.deadline() < ours.deadline());
    std::thread::sleep(Duration::from_millis(30));
    let mut draining = false;
    maintenance(&shared, &mut draining).unwrap();
    for token in [&pis, &ours] {
        assert!(matches!(token.cancel(), Err(PiError::StaleDialog)));
    }
    // Only the dialog that Pi still waits for is cancelled.
    let expected =
        json!({"type":"extension_ui_response","id":"fixture-dialog-editor","cancelled":true});
    assert_eq!(queued_reply(&shared), expected);
    let snapshot = lock(&shared.state).snapshot.clone();
    assert_eq!(snapshot.expired_dialogs, 2);
    assert!(snapshot.failure.is_none());
    assert!(lock(&shared.state).dialogs.is_empty());

    // Pi's 0 means no timeout; a negative one ends at once.
    for (timeout, cancelled) in [(0, true), (-5, false)] {
        let shared = shared_with(limits, NativeEvents::Retain, None);
        let mut record = fixture()["dialogs"]["confirm"].clone();
        record["timeout"] = json!(timeout);
        feed(&shared, 0, &record).unwrap();
        std::thread::sleep(Duration::from_millis(30));
        maintenance(&shared, &mut draining).unwrap();
        assert_eq!(written(&shared).len(), usize::from(cancelled), "{timeout}");
    }
}

#[test]
fn expired_dialogs_are_cancelled_even_while_aborts_hold_every_control_slot() {
    let limits = Limits {
        dialogs: 3,
        control_capacity: 2,
        ..Limits::default()
    };
    let shared = shared_with(limits, NativeEvents::Retain, None);
    let aborts = [
        command(&shared, Command::Abort).unwrap(),
        command(&shared, Command::Abort).unwrap(),
    ];
    assert_eq!(written(&shared).len(), 2);
    let dialogs = ["confirm", "input", "editor"].map(|kind| dialog(&shared, kind));
    let now = dialogs.iter().map(Dialog::deadline).max().unwrap();
    expire_dialogs(&shared, &mut lock(&shared.state), now).unwrap();
    let mut replies = Vec::new();
    for _ in &dialogs {
        dispatch(&shared, &mut false, &mut |line, _| {
            replies.push(serde_json::from_str::<Value>(line).unwrap());
            Ok(RpcWriteReceipt::finished_for_test(RpcWriteOutcome::Written))
        });
        maintenance(&shared, &mut false).unwrap();
    }
    for token in &dialogs {
        assert!(matches!(token.cancel(), Err(PiError::StaleDialog)));
        let expected =
            json!({"type":"extension_ui_response","id":token.request_id(),"cancelled":true});
        assert!(replies.contains(&expected));
    }
    assert_eq!(replies.len(), dialogs.len());
    assert_eq!(lock(&shared.state).snapshot.expired_dialogs, 3);
    assert!(aborts.iter().all(|abort| abort.outcome().is_none()));
    dialog(&shared, "select");
}

#[test]
fn queued_expiry_writes_stay_within_the_dialog_count_and_byte_budgets() {
    let first = fixture()["dialogs"]["input"].clone();
    let mut second = first.clone();
    second["id"] = json!("fixture-dialog-other");
    let bytes = second.to_string().len() + second["id"].as_str().unwrap().len();
    for (dialogs, dialog_bytes) in [(1, usize::MAX / 2), (2, bytes)] {
        let limits = Limits {
            dialogs,
            dialog_bytes,
            ..Limits::default()
        };
        let shared = shared_with(limits, NativeEvents::Omit, None);
        feed(&shared, 0, &first).unwrap();
        let token = recv(&shared).dialog.unwrap();
        expire_dialogs(&shared, &mut lock(&shared.state), token.deadline()).unwrap();
        // The live token has expired, but its cancellation still needs to be written.
        assert_eq!(feed(&shared, 1, &second), Err(Failure::Overloaded));
    }
}

#[test]
fn close_revokes_dialogs_and_settles_tickets_after_queued_events() {
    let shared = shared();
    let dialog = dialog(&shared, "confirm");
    let prompt = command(&shared, Command::Prompt).unwrap();
    written(&shared);
    feed(&shared, 0, &json!({"type":"agent_start"})).unwrap();
    shared.stop(Failure::Closed);
    assert!(matches!(dialog.confirm(true), Err(PiError::StaleDialog)));
    assert!(matches!(
        &*prompt.outcome().unwrap(),
        Outcome::OutcomeUnknown {
            failure: Failure::Closed,
            ..
        }
    ));
    assert!(matches!(
        recv(&shared).portable.kind,
        EventKind::TurnStarted
    ));
    assert!(shared.events.recv_until(deadline()).is_none());
    assert!(matches!(
        command(&shared, Command::GetState),
        Err(PiError::Closed(Failure::Closed))
    ));
    drop(shared);
    assert!(matches!(dialog.cancel(), Err(PiError::StaleDialog)));
}

#[test]
fn unread_or_dropped_events_fail_the_session() {
    let one = Limits {
        events: 1,
        ..Limits::default()
    };
    let shared = shared_with(one, NativeEvents::Retain, None);
    let start = json!({"type":"agent_start"});
    feed(&shared, 0, &start).unwrap();
    assert_eq!(feed(&shared, 1, &start), Err(Failure::ConsumerLagged));

    let shared = self::shared();
    drop(Events(Arc::clone(&shared.events)));
    assert_eq!(feed(&shared, 0, &start), Err(Failure::ConsumerLagged));
}

#[test]
fn omitted_native_records_keep_projections_responses_and_dialog_requests() {
    let shared = shared_with(Limits::default(), NativeEvents::Omit, None);
    let ticket = command(&shared, Command::Prompt).unwrap();
    written(&shared);
    feed(&shared, 0, &answer("prompt_handled", ticket.id())).unwrap();
    let event = recv(&shared);
    assert!(event.native.is_none());
    assert_eq!(
        event.response.unwrap().disposition,
        Some(PromptDisposition::Handled)
    );
    let select = dialog(&shared, "select");
    assert_eq!(select.request()["title"], "Fixture choice");
}
