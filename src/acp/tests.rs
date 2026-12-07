//! Controlled native state and resource-bound tests, without a provider process.
use super::*;
fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(10)
}
// These synthetic sessions validate the path but never access the filesystem.
fn cwd() -> &'static str {
    if cfg!(windows) {
        r"C:\workspace"
    } else {
        "/workspace"
    }
}
fn harness(limits: AcpLimits) -> (AcpClient, AcpEvents) {
    let (wake, _) = bounded(1);
    let shared = Arc::new(Shared {
        generation: SessionId::next(),
        limits,
        native_events: NativeEvents::Retain,
        state: Mutex::new(State::default()),
        events: Queue::new(limits.events, limits.event_bytes),
        wake,
        #[cfg(feature = "tools")]
        mcp_servers: json!([]),
    });
    (
        AcpClient {
            shared: Arc::clone(&shared),
        },
        AcpEvents(Arc::clone(&shared.events)),
    )
}
fn input(app: &AcpClient, value: Value) {
    if let Err(f) = ingress(&app.shared, 7, &value.to_string()) {
        app.shared.stop(f);
    }
}
fn mark_written(app: &AcpClient, ticket: &RequestTicket) {
    let mut state = lock(&app.shared.state);
    let p = state
        .pending
        .iter_mut()
        .find(|p| p.id.as_deref() == Some(ticket.id()))
        .unwrap();
    p.dispatched = true;
    p.receipt = Some(crate::rpc::RpcWriteReceipt::finished_for_test(
        RpcWriteOutcome::Written,
    ));
    p.line = None;
}
fn response(app: &AcpClient, ticket: &RequestTicket, value: Value) {
    mark_written(app, ticket);
    input(
        app,
        json!({"jsonrpc":"2.0","id":ticket.id(),"result":value}),
    );
    let _ = maintenance(&app.shared, &mut false);
}
fn initialized(limits: AcpLimits) -> (AcpClient, AcpEvents) {
    let (app, events) = harness(limits);
    let init = app.initialize("test", "1", deadline()).unwrap();
    response(
        &app,
        &init,
        json!({"protocolVersion":1,"agentCapabilities":{"loadSession":true,"sessionCapabilities":{"resume":{}}},"future":{"preserved":true}}),
    );
    assert!(matches!(
        &*init.outcome().unwrap(),
        RequestOutcome::Response(_)
    ));
    (app, events)
}
fn ready(limits: AcpLimits) -> (AcpClient, AcpEvents) {
    let (app, events) = initialized(limits);
    let new = app.session_new(cwd(), deadline()).unwrap();
    response(&app, &new, json!({"sessionId":"s"}));
    (app, events)
}

#[cfg(feature = "tools")]
#[test]
fn attached_mcp_connections_reach_new_load_and_resume() {
    use crate::tools::{AgentTools, McpBackend, McpServer};
    let launch = AgentTools::new()
        .with_mcp(
            McpServer::stdio("app", std::env::current_exe().unwrap())
                .arg("serve")
                .env("TOKEN", "synthetic"),
        )
        .with_mcp(
            McpServer::http("app_http", "http://localhost:9123/mcp")
                .header("Authorization", "synthetic"),
        )
        .configure_rpc(
            McpBackend::Acp,
            crate::agent::RpcLaunch::new("synthetic", &[]),
        )
        .unwrap();
    let servers = launch.tools.unwrap().acp_servers().unwrap().clone();
    for method in ["session/new", "session/load", "session/resume"] {
        let (mut app, _) = harness(AcpLimits::default());
        Arc::get_mut(&mut app.shared).unwrap().mcp_servers = servers.clone();
        let init = app.initialize("test", "1", deadline()).unwrap();
        response(
            &app,
            &init,
            json!({"protocolVersion":1,"agentCapabilities":{"loadSession":true,"sessionCapabilities":{"resume":{}},"mcpCapabilities":{"http":true}}}),
        );
        let ticket = match method {
            "session/new" => app.session_new(cwd(), deadline()),
            "session/load" => app.session_load("s", cwd(), deadline()),
            _ => app.session_resume("s", cwd(), deadline()),
        }
        .unwrap();
        {
            let state = lock(&app.shared.state);
            let pending = state
                .pending
                .iter()
                .find(|p| p.id.as_deref() == Some(ticket.id()))
                .unwrap();
            let request: Value = serde_json::from_str(pending.line.as_ref().unwrap()).unwrap();
            assert_eq!(request["method"], method);
            assert_eq!(request["params"]["mcpServers"], servers);
        }
        response(
            &app,
            &ticket,
            if method == "session/new" {
                json!({"sessionId":"s"})
            } else {
                json!({})
            },
        );
        assert!(matches!(
            &*ticket.outcome().unwrap(),
            RequestOutcome::Response(_)
        ));
    }
}

#[cfg(feature = "tools")]
#[test]
fn unadvertised_http_mcp_is_refused_without_consuming_admission() {
    for method in ["new", "load", "resume"] {
        let (mut app, _) = initialized(AcpLimits::default());
        Arc::get_mut(&mut app.shared).unwrap().mcp_servers =
            json!([{"name":"app","type":"http","url":"http://localhost:9123/mcp","headers":[]}]);
        let before = lock(&app.shared.state).next;
        let result = match method {
            "new" => app.session_new(cwd(), deadline()),
            "load" => app.session_load("s", cwd(), deadline()),
            _ => app.session_resume("s", cwd(), deadline()),
        };
        assert!(matches!(
            result,
            Err(AcpError::Transport(Error::Unsupported(_)))
        ));
        let state = lock(&app.shared.state);
        assert_eq!(state.next, before);
        assert!(state.pending.is_empty());
        assert!(!state.mutation);
        assert!(state.snapshot.session_id.is_none());
    }
}
fn permission(app: &AcpClient, events: &AcpEvents, id: Value) -> Permission {
    input(
        app,
        json!({"jsonrpc":"2.0","id":id,"method":"session/request_permission","params":{"sessionId":"s","toolCall":{"toolCallId":"tool","title":"Read"},"options":[{"optionId":"yes","name":"Allow once","kind":"allow_once"},{"optionId":"no","name":"Reject","kind":"reject_once"}]}}),
    );
    loop {
        if let Some(p) = events
            .recv_until(deadline())
            .expect("permission event")
            .permission
        {
            return p;
        }
    }
}
#[test]
fn handshake_restore_replay_and_exact_identity() {
    let (app, events) = initialized(AcpLimits::default());
    let load = app.session_load("s", cwd(), deadline()).unwrap();
    input(
        &app,
        json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"replay"}}}}),
    );
    assert_eq!(app.snapshot().session_id.as_deref(), Some("s"));
    assert!(matches!(
        app.prompt("too early", deadline()),
        Err(AcpError::Busy)
    ));
    response(&app, &load, json!({}));
    assert!(app.failure().is_none());
    assert!(events.recv_until(deadline()).is_some());
    let (other, _) = initialized(AcpLimits::default());
    let resume = other.session_resume("original", cwd(), deadline()).unwrap();
    response(&other, &resume, json!({"sessionId":"replacement"}));
    assert_eq!(other.failure(), Some(Failure::Protocol));
    assert_eq!(other.snapshot().session_id.as_deref(), Some("original"));
}
#[test]
fn incompatible_version_and_unadvertised_restore_are_refused() {
    let (app, _) = harness(AcpLimits::default());
    let init = app.initialize("test", "1", deadline()).unwrap();
    response(
        &app,
        &init,
        json!({"protocolVersion":2,"agentCapabilities":{}}),
    );
    assert_eq!(app.failure(), Some(Failure::Protocol));
    let (app, _) = harness(AcpLimits::default());
    let init = app.initialize("test", "1", deadline()).unwrap();
    response(
        &app,
        &init,
        json!({"protocolVersion":1,"agentCapabilities":{}}),
    );
    assert!(matches!(
        app.session_load("s", cwd(), deadline()),
        Err(AcpError::InvalidState)
    ));
    assert!(app.snapshot().session_id.is_none());
}
fn fixture_session() -> Value {
    let fixture = include_str!("../../tests/fixtures/acp/stable-v1.json");
    serde_json::from_str::<Value>(fixture).unwrap()["session"].clone()
}
/// A session that offers the fixture's modes and config options.
fn with_controls() -> (AcpClient, AcpEvents) {
    let (app, events) = initialized(AcpLimits::default());
    let new = app.session_new(cwd(), deadline()).unwrap();
    response(&app, &new, fixture_session());
    (app, events)
}
fn session_update(app: &AcpClient, update: Value) {
    input(
        app,
        json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":update}}),
    );
}
fn current_mode(app: &AcpClient) -> Option<Value> {
    let modes = app.snapshot().modes;
    modes.map(|modes| modes["currentModeId"].clone())
}
fn sent(app: &AcpClient, ticket: &RequestTicket) -> Value {
    let state = lock(&app.shared.state);
    let mut pending = state.pending.iter();
    let request = pending.find(|p| p.id.as_deref() == Some(ticket.id()));
    serde_json::from_str(request.unwrap().line.as_ref().unwrap()).unwrap()
}
#[test]
fn set_mode_stores_the_mode_after_success_and_follows_later_updates() {
    let (app, _events) = with_controls();
    let ticket = app.session_set_mode("code", deadline()).unwrap();
    let request = sent(&app, &ticket);
    assert_eq!(request["method"], "session/set_mode");
    assert_eq!(request["params"], json!({"sessionId":"s","modeId":"code"}));
    assert_eq!(current_mode(&app), Some("ask".into()));
    let before = app.snapshot().modes.unwrap();
    response(&app, &ticket, json!({}));
    assert_eq!(current_mode(&app), Some("code".into()));
    // Snapshots that the host already has don't change, and unknown fields are kept.
    assert_eq!(before["currentModeId"], "ask");
    let modes = app.snapshot().modes.unwrap();
    assert_eq!(modes["availableModes"], before["availableModes"]);
    session_update(
        &app,
        json!({"sessionUpdate":"current_mode_update","currentModeId":"ask"}),
    );
    assert_eq!(current_mode(&app), Some("ask".into()));
    assert_eq!(app.failure(), None);
}
#[test]
fn set_config_option_replaces_the_whole_list() {
    let (app, _events) = with_controls();
    // This choice is in a group.
    let ticket = app
        .session_set_config_option("effort", "high", deadline())
        .unwrap();
    let request = sent(&app, &ticket);
    assert_eq!(request["method"], "session/set_config_option");
    assert_eq!(
        request["params"],
        json!({"sessionId":"s","configId":"effort","value":"high"})
    );
    let replaced = json!([{"id":"llm","name":"Model","category":"model","type":"select","currentValue":"large","options":[{"value":"large","name":"Large"}],"future":1}]);
    response(&app, &ticket, json!({"configOptions":replaced}));
    let snapshot = app.snapshot();
    assert_eq!(snapshot.config_options.as_deref(), Some(&replaced));
    assert_eq!(snapshot.config_option("model"), Some(&replaced[0]));
    assert_eq!(snapshot.config_option("thought_level"), None);
    // Choices from the old list are no longer offered.
    for (option, value) in [("effort", "high"), ("llm", "small")] {
        assert!(matches!(
            app.session_set_config_option(option, value, deadline()),
            Err(AcpError::NotOffered)
        ));
    }
    let updated = json!([]);
    session_update(
        &app,
        json!({"sessionUpdate":"config_option_update","configOptions":updated}),
    );
    assert_eq!(app.snapshot().config_options.as_deref(), Some(&updated));
}
#[test]
fn unoffered_changes_are_refused_without_consuming_admission() {
    let (plain, _plain_events) = ready(AcpLimits::default());
    let (app, _events) = with_controls();
    let before = [&plain, &app].map(|app| lock(&app.shared.state).next);
    let refused = [
        plain.session_set_mode("ask", deadline()),
        plain.session_set_config_option("llm", "large", deadline()),
        app.session_set_mode("yolo", deadline()),
        app.session_set_mode("", deadline()),
        app.session_set_config_option("llm", "huge", deadline()),
        app.session_set_config_option("missing", "large", deadline()),
        // A choice of another option, a group's ID, and a boolean option.
        app.session_set_config_option("llm", "high", deadline()),
        app.session_set_config_option("effort", "slow", deadline()),
        app.session_set_config_option("web", "true", deadline()),
    ];
    for result in refused {
        assert!(matches!(result, Err(AcpError::NotOffered)));
    }
    for (app, before) in [&plain, &app].into_iter().zip(before) {
        let state = lock(&app.shared.state);
        assert_eq!(state.next, before);
        assert!(state.pending.is_empty() && !state.mutation);
    }
    let long = "x".repeat(AcpLimits::default().max_frame_bytes + 1);
    for result in [
        app.session_set_mode(&long, deadline()),
        app.session_set_config_option(&long, "large", deadline()),
        app.session_set_config_option("llm", &long, deadline()),
    ] {
        assert!(matches!(
            result,
            Err(AcpError::Transport(Error::InputTooLarge { .. }))
        ));
    }
}
#[test]
fn changes_need_a_session_and_hold_back_new_prompts_until_answered() {
    let (app, _events) = initialized(AcpLimits::default());
    assert!(matches!(
        app.session_set_mode("code", deadline()),
        Err(AcpError::InvalidState)
    ));
    let load = app.session_load("s", cwd(), deadline()).unwrap();
    assert!(matches!(
        app.session_set_mode("code", deadline()),
        Err(AcpError::Busy)
    ));
    response(&app, &load, fixture_session());

    // A running prompt doesn't block a change, and cancelling it still works.
    let prompt = app.prompt("first", deadline()).unwrap();
    let change = app
        .session_set_config_option("llm", "large", deadline())
        .unwrap();
    assert!(matches!(
        app.session_set_mode("code", deadline()),
        Err(AcpError::Busy)
    ));
    app.cancel(deadline()).unwrap();
    response(&app, &prompt, json!({"stopReason":"cancelled"}));
    assert!(matches!(
        app.prompt("too early", deadline()),
        Err(AcpError::Busy)
    ));

    // An error ends the wait too, but changes nothing.
    let options = app.snapshot().config_options;
    {
        let mut state = lock(&app.shared.state);
        let mut pending = state.pending.iter_mut();
        let pending = pending.find(|p| p.id.as_deref() == Some(change.id()));
        pending.unwrap().dispatched = true;
    }
    input(
        &app,
        json!({"jsonrpc":"2.0","id":change.id(),"error":{"code":-32602,"message":"refused"}}),
    );
    assert!(matches!(
        &*change.outcome().unwrap(),
        RequestOutcome::RemoteError(_)
    ));
    assert_eq!(app.snapshot().config_options, options);
    app.prompt("second", deadline()).unwrap();
}
#[test]
fn invalid_reports_make_current_values_unknown_without_ending_the_session() {
    for update in [
        json!({"sessionUpdate":"current_mode_update"}),
        json!({"sessionUpdate":"current_mode_update","currentModeId":7}),
    ] {
        let (app, _events) = with_controls();
        session_update(&app, update);
        assert_eq!(current_mode(&app), None);
        assert!(matches!(
            app.session_set_mode("code", deadline()),
            Err(AcpError::NotOffered)
        ));
        // A mode alone doesn't say which others there are.
        session_update(
            &app,
            json!({"sessionUpdate":"current_mode_update","currentModeId":"ask"}),
        );
        assert_eq!(current_mode(&app), None);
        assert!(app.snapshot().config_options.is_some());
        assert_eq!(app.failure(), None);
    }

    let (app, _events) = with_controls();
    session_update(
        &app,
        json!({"sessionUpdate":"config_option_update","configOptions":{}}),
    );
    assert_eq!(app.snapshot().config_options, None);
    assert_eq!(current_mode(&app), Some("ask".into()));

    let (app, _events) = with_controls();
    let change = app
        .session_set_config_option("llm", "large", deadline())
        .unwrap();
    response(&app, &change, json!({}));
    assert!(matches!(
        &*change.outcome().unwrap(),
        RequestOutcome::Response(_)
    ));
    assert_eq!(app.snapshot().config_options, None);
    assert_eq!(app.failure(), None);

    for (modes, options) in [
        (json!(null), json!(null)),
        (json!([]), json!("model")),
        (json!({"currentModeId":"ask"}), json!({})),
    ] {
        let (app, _events) = initialized(AcpLimits::default());
        let new = app.session_new(cwd(), deadline()).unwrap();
        response(
            &app,
            &new,
            json!({"sessionId":"s","modes":modes,"configOptions":options}),
        );
        let snapshot = app.snapshot();
        assert_eq!(snapshot.session_id.as_deref(), Some("s"));
        assert_eq!((snapshot.modes, snapshot.config_options), (None, None));
    }
}
#[test]
fn restores_keep_replayed_values_unless_the_response_replaces_them() {
    let replayed = json!([{"id":"replayed"}]);
    let replay = json!({"sessionUpdate":"config_option_update","configOptions":replayed});
    for load in [true, false] {
        let restore = || {
            let (app, events) = initialized(AcpLimits::default());
            let ticket = if load {
                app.session_load("s", cwd(), deadline())
            } else {
                app.session_resume("s", cwd(), deadline())
            }
            .unwrap();
            session_update(&app, replay.clone());
            (app, events, ticket)
        };
        let (app, _events, ticket) = restore();
        response(&app, &ticket, json!({}));
        assert_eq!(app.snapshot().config_options.as_deref(), Some(&replayed));

        let (app, _events, ticket) = restore();
        let mut reported = fixture_session();
        response(&app, &ticket, reported.clone());
        let snapshot = app.snapshot();
        let options = reported["configOptions"].take();
        assert_eq!(snapshot.config_options.as_deref(), Some(&options));
        assert_eq!(current_mode(&app), Some("ask".into()));

        // A failed restore leaves nothing for the next session.
        let (app, _events, ticket) = restore();
        {
            let mut state = lock(&app.shared.state);
            state.pending[0].dispatched = true;
        }
        input(
            &app,
            json!({"jsonrpc":"2.0","id":ticket.id(),"error":{"code":-32000,"message":"missing"}}),
        );
        let snapshot = app.snapshot();
        assert_eq!(snapshot.session_id, None);
        assert_eq!((snapshot.modes, snapshot.config_options), (None, None));
    }
}
#[test]
fn changed_values_are_stored_even_if_their_event_cannot_be_queued() {
    let (app, _events) = with_controls();
    let change = app.session_set_mode("code", deadline()).unwrap();
    app.shared.events.close();
    response(&app, &change, json!({}));
    assert!(matches!(
        &*change.outcome().unwrap(),
        RequestOutcome::Response(_)
    ));
    assert_eq!(current_mode(&app), Some("code".into()));
}
#[test]
fn permission_single_use_exact_options_cancel_and_connection_binding() {
    let (app, events) = ready(AcpLimits::default());
    let prompt = app.prompt("hello", deadline()).unwrap();
    let p = permission(&app, &events, json!(17));
    assert!(matches!(
        p.select("invented"),
        Err(AcpError::InvalidDecision)
    ));
    let clone = p.clone();
    p.select("yes").unwrap();
    assert!(matches!(clone.select("yes"), Err(AcpError::StaleApproval)));
    let p = permission(&app, &events, json!("17"));
    app.cancel(deadline()).unwrap();
    assert!(matches!(p.select("yes"), Err(AcpError::StaleApproval)));
    assert!(app.snapshot().prompting);
    response(&app, &prompt, json!({"stopReason":"cancelled"}));
    assert!(!app.snapshot().prompting);
    let (other, other_events) = ready(AcpLimits::default());
    let old = permission(&other, &other_events, json!(1));
    other.close();
    let (_replacement, _) = ready(AcpLimits::default());
    assert!(matches!(old.select("yes"), Err(AcpError::StaleApproval)));
}
#[test]
fn unknown_updates_preserve_native_fields_and_wrong_session_is_terminal() {
    let (app, events) = ready(AcpLimits::default());
    input(
        &app,
        json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"future_update","extension":[1,2]}}}),
    );
    let mut found = false;
    for _ in 0..3 {
        let e = events.recv_until(deadline()).unwrap();
        if e.native.as_ref().unwrap()["params"]["update"]["sessionUpdate"] == "future_update" {
            assert!(matches!(e.portable.kind, EventKind::Other));
            found = true;
        }
    }
    assert!(found);
    input(
        &app,
        json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"other","update":{"sessionUpdate":"future_update"}}}),
    );
    assert_eq!(app.failure(), Some(Failure::Protocol));
}
#[test]
fn unsupported_reverse_requests_use_reserved_control_lane() {
    let limits = AcpLimits {
        pending_requests: 1,
        ..AcpLimits::default()
    };
    let (app, _) = ready(limits);
    // Completed requests retain their capacity until their write receipt settles.
    input(
        &app,
        json!({"jsonrpc":"2.0","id":9,"method":"fs/read_text_file","params":{"sessionId":"s","path":"secret"}}),
    );
    assert!(app.failure().is_none());
    let state = lock(&app.shared.state);
    let line = state.pending.back().unwrap().line.as_ref().unwrap();
    let frame: Value = serde_json::from_str(line).unwrap();
    assert_eq!(frame["error"]["code"], -32601);
    assert!(state.permissions.is_empty());
}
#[test]
fn eof_settles_unwritten_and_dispatched_without_inventing_completion() {
    let (app, _) = ready(AcpLimits::default());
    let prompt = app.prompt("hello", deadline()).unwrap();
    {
        let mut s = lock(&app.shared.state);
        s.pending.back_mut().unwrap().dispatched = true;
    }
    app.shared.stop(Failure::Eof);
    assert!(matches!(
        &*prompt.outcome().unwrap(),
        RequestOutcome::OutcomeUnknown {
            failure: Failure::Eof,
            ..
        }
    ));
    let (app, _) = ready(AcpLimits::default());
    let prompt = app.prompt("hello", deadline()).unwrap();
    app.close();
    assert!(matches!(
        &*prompt.outcome().unwrap(),
        RequestOutcome::NotSent(Failure::Closed)
    ));
}
#[test]
fn saturation_is_terminal_but_native_response_is_authoritative() {
    let limits = AcpLimits {
        events: 2,
        ..AcpLimits::default()
    };
    let (app, _) = ready(limits);
    let prompt = app.prompt("hello", deadline()).unwrap();
    response(
        &app,
        &prompt,
        json!({"stopReason":"end_turn","future":true}),
    );
    assert_eq!(app.failure(), Some(Failure::ConsumerLagged));
    assert!(matches!(
        &*prompt.outcome().unwrap(),
        RequestOutcome::Response(_)
    ));
}
#[test]
fn failed_restore_does_not_create_a_session_and_late_ids_are_ignored() {
    let (app, _) = initialized(AcpLimits::default());
    let load = app.session_load("s", cwd(), deadline()).unwrap();
    {
        let mut s = lock(&app.shared.state);
        s.pending.back_mut().unwrap().dispatched = true;
    }
    input(
        &app,
        json!({"jsonrpc":"2.0","id":load.id(),"error":{"code":-32001,"message":"missing"}}),
    );
    assert!(matches!(
        &*load.outcome().unwrap(),
        RequestOutcome::RemoteError(_)
    ));
    assert!(app.snapshot().session_id.is_none());
    input(&app, json!({"jsonrpc":"2.0","id":"unknown","result":{}}));
    assert!(app.failure().is_none());
}
#[test]
fn expired_requests_and_permission_capacity_are_finite() {
    let (app, _) = ready(AcpLimits::default());
    let prompt = app.prompt("hello", deadline()).unwrap();
    {
        let mut s = lock(&app.shared.state);
        s.pending.back_mut().unwrap().deadline = Instant::now();
    }
    assert_eq!(
        maintenance(&app.shared, &mut false),
        Err(Failure::DeadlineExceeded)
    );
    app.shared.stop(Failure::DeadlineExceeded);
    assert!(prompt.outcome().is_some());
    let limits = AcpLimits {
        approvals: 1,
        ..AcpLimits::default()
    };
    let (app, events) = ready(limits);
    let p = permission(&app, &events, json!(1));
    input(
        &app,
        json!({"jsonrpc":"2.0","id":2,"method":"session/request_permission","params":{"sessionId":"s","toolCall":{},"options":[{"optionId":"yes"}]}}),
    );
    assert_eq!(app.failure(), Some(Failure::Overloaded));
    assert!(matches!(p.select("yes"), Err(AcpError::StaleApproval)));
}
#[test]
fn host_input_and_limits_are_validated_before_admission() {
    let (app, _) = ready(AcpLimits::default());
    assert!(
        app.prompt(
            &"x".repeat(app.shared.limits.max_frame_bytes + 1),
            deadline()
        )
        .is_err()
    );
    assert!(!app.snapshot().prompting);
    let limits = AcpLimits {
        max_frame_bytes: usize::MAX,
        ..AcpLimits::default()
    };
    assert!(validate_limits(limits).is_err());
    assert!(app.prompt("x", Instant::now()).is_err());
}

#[test]
fn control_flush_is_transport_evidence_and_closed_admission_drains_native_response() {
    let (app, events) = ready(AcpLimits::default());
    let prompt = app.prompt("hello", deadline()).unwrap();
    let p = permission(&app, &events, json!(17));
    let reply = p.select("no").unwrap();
    {
        let mut state = lock(&app.shared.state);
        let ordinary = state
            .pending
            .iter_mut()
            .find(|p| p.id.as_deref() == Some(prompt.id()))
            .unwrap();
        ordinary.dispatched = true;
        ordinary.receipt = Some(crate::rpc::RpcWriteReceipt::finished_for_test(
            RpcWriteOutcome::Written,
        ));
    }
    let (tx, rx) = bounded(3);
    let (_wake, wakes) = bounded(1);
    tx.send(RpcEvent::Line {
        id: app.generation(),
        seq: 1,
        line: json!({"jsonrpc":"2.0","id":prompt.id(),"result":{"stopReason":"end_turn"}})
            .to_string(),
    })
    .unwrap();
    tx.send(RpcEvent::Exit {
        id: app.generation(),
        stderr_tail: String::new(),
    })
    .unwrap();
    run_loop(Arc::clone(&app.shared), rx, wakes, |_, _| {
        Err(Error::Closed)
    });
    assert!(matches!(
        &*prompt.outcome().unwrap(),
        RequestOutcome::Response(_)
    ));
    assert!(matches!(
        &*reply.outcome().unwrap(),
        RequestOutcome::NotSent(Failure::Eof)
    ));
}

#[test]
fn the_next_prompt_waits_for_an_earlier_prompts_cancel_to_enter_the_transport() {
    let (app, events) = ready(AcpLimits::default());
    let first = app.prompt("first", deadline()).unwrap();
    mark_written(&app, &first);
    let reply = permission(&app, &events, json!(17)).select("no").unwrap();
    let cancel = app.shared.cancel(Some(first.id()), deadline()).unwrap();
    let (tx, rx) = bounded(1);
    let (_wake, wakes) = bounded(1);
    let mut wire = Vec::new();
    run_loop(Arc::clone(&app.shared), rx, wakes, |line, _| {
        let frame: Value = serde_json::from_str(line).unwrap();
        let method = frame["method"].as_str().unwrap_or("permission reply");
        wire.push(method.to_owned());
        if method == "permission reply" {
            // The first control write still occupies this dispatch pass. The peer
            // finishes the first prompt and the host admits another before it returns.
            response(&app, &first, json!({"stopReason":"end_turn"}));
            app.prompt("second", deadline()).unwrap();
            assert!(matches!(
                app.shared.cancel(Some(first.id()), deadline()),
                Err(AcpError::InvalidState)
            ));
        }
        if wire.len() == 3 {
            tx.send(RpcEvent::Exit {
                id: app.generation(),
                stderr_tail: String::new(),
            })
            .unwrap();
        }
        Ok(crate::rpc::RpcWriteReceipt::finished_for_test(
            RpcWriteOutcome::Written,
        ))
    });
    assert_eq!(
        wire,
        ["permission reply", "session/cancel", "session/prompt"]
    );
    for ticket in [reply, cancel] {
        assert!(matches!(
            ticket.outcome().as_deref(),
            Some(RequestOutcome::Written)
        ));
    }
}

#[test]
fn an_expired_admission_deadline_queues_no_prompt_even_with_time_to_finish() {
    let (app, _) = ready(AcpLimits::default());
    assert!(matches!(
        app.prompt_before("late", Instant::now(), deadline()),
        Err(AcpError::Transport(Error::InvalidInput(_)))
    ));
    assert!(!app.snapshot().prompting);
    assert!(lock(&app.shared.state).pending.is_empty());
    app.prompt("on time", deadline()).unwrap();
}

#[test]
fn written_cancels_and_permission_replies_survive_a_late_maintenance_pass() {
    let (app, events) = ready(AcpLimits::default());
    let _prompt = app.prompt("hello", deadline()).unwrap();
    let reply = permission(&app, &events, json!(17)).select("no").unwrap();
    let cancel = app.cancel(deadline()).unwrap();
    for p in lock(&app.shared.state)
        .pending
        .iter_mut()
        .filter(|p| p.control)
    {
        p.dispatched = true;
        p.line = None;
        p.receipt = Some(crate::rpc::RpcWriteReceipt::finished_for_test(
            RpcWriteOutcome::Written,
        ));
        p.deadline = Instant::now();
    }
    maintenance(&app.shared, &mut false).unwrap();
    for ticket in [reply, cancel] {
        assert!(matches!(
            &*ticket.outcome().unwrap(),
            RequestOutcome::Written
        ));
    }
    assert!(app.snapshot().prompting);
}

#[test]
fn permission_expiry_and_control_saturation_never_grant() {
    let (app, events) = ready(AcpLimits::default());
    let p = permission(&app, &events, json!(17));
    {
        let mut s = lock(&app.shared.state);
        s.permissions.values_mut().next().unwrap().deadline = Instant::now();
    }
    assert!(matches!(p.select("yes"), Err(AcpError::StaleApproval)));
    assert_eq!(
        maintenance(&app.shared, &mut false),
        Err(Failure::ApprovalExpired)
    );
    let limits = AcpLimits {
        control_capacity: 2,
        ..AcpLimits::default()
    };
    let (app, events) = ready(limits);
    let _prompt = app.prompt("hello", deadline()).unwrap();
    let _p = permission(&app, &events, json!(17));
    app.cancel(deadline()).unwrap();
    assert!(matches!(
        app.cancel(deadline()),
        Err(AcpError::Transport(Error::QueueFull))
    ));
    assert!(app.failure().is_none());
}

#[test]
fn uncertain_write_preserves_native_response_until_ordered_eof() {
    let (app, _) = ready(AcpLimits::default());
    let prompt = app.prompt("hello", deadline()).unwrap();
    {
        let mut s = lock(&app.shared.state);
        let p = s.pending.back_mut().unwrap();
        p.dispatched = true;
        p.receipt = Some(crate::rpc::RpcWriteReceipt::finished_for_test(
            RpcWriteOutcome::PossiblyWritten(crate::rpc::RpcWriteFailure::Io(
                std::io::ErrorKind::BrokenPipe,
            )),
        ));
    }
    let (tx, incoming) = bounded(3);
    tx.send(RpcEvent::StdinError {
        id: app.generation(),
        kind: std::io::ErrorKind::BrokenPipe,
    })
    .unwrap();
    tx.send(RpcEvent::Line {
        id: app.generation(),
        seq: 7,
        line: json!({"jsonrpc":"2.0","id":prompt.id(),"result":{"stopReason":"end_turn"}})
            .to_string(),
    })
    .unwrap();
    tx.send(RpcEvent::Exit {
        id: app.generation(),
        stderr_tail: String::new(),
    })
    .unwrap();
    run_loop(
        Arc::clone(&app.shared),
        incoming,
        crossbeam_channel::never(),
        |_, _| panic!("failed stdin must not dispatch again"),
    );
    assert_eq!(app.failure(), Some(Failure::Eof));
    assert!(matches!(
        &*prompt.outcome().unwrap(),
        RequestOutcome::Response(_)
    ));
}

#[test]
fn omitted_native_events_keep_permission_details_and_latest_terminal_evidence() {
    let (mut app, events) = ready(AcpLimits::default());
    Arc::get_mut(&mut app.shared).unwrap().native_events = NativeEvents::Omit;
    let prompt = app.prompt("hello", deadline()).unwrap();
    input(
        &app,
        json!({"jsonrpc":"2.0","id":17,"method":"session/request_permission","params":{"sessionId":"s","toolCall":{"title":"private tool"},"options":[{"optionId":"yes"}]}}),
    );
    let permission = loop {
        let e = events.recv_until(deadline()).unwrap();
        if let Some(p) = e.permission {
            assert!(e.native.is_none());
            break p;
        }
    };
    assert_eq!(permission.request()["toolCall"]["title"], "private tool");
    response(
        &app,
        &prompt,
        json!({"stopReason":"end_turn","usage":{"inputTokens":3,"future":true}}),
    );
    assert!(matches!(
        permission.select("yes"),
        Err(AcpError::StaleApproval)
    ));
    let terminal = app.snapshot().last_prompt.unwrap();
    assert!(terminal.context.request_id == Some(RequestId::String(prompt.id().into())));
    if let RequestOutcome::Response(value) = terminal.outcome {
        assert_eq!(value["usage"]["inputTokens"], 3);
    } else {
        panic!("native terminal result");
    }
    let event = events.recv_until(deadline()).unwrap();
    assert!(event.native.is_none());
    assert!(matches!(
        event.portable.kind,
        EventKind::TurnCompleted { .. }
    ));
    let next = app.prompt("again", deadline()).unwrap();
    response(&app, &next, json!({"stopReason":"future_reason"}));
    assert!(
        app.snapshot().last_prompt.unwrap().context.request_id
            == Some(RequestId::String(next.id().into()))
    );
}

#[test]
fn response_publication_retains_admission_and_close_preserves_observed_result() {
    let limits = AcpLimits {
        pending_requests: 1,
        ..AcpLimits::default()
    };
    let (app, _) = ready(limits);
    let prompt = app.prompt("hello", deadline()).unwrap();
    {
        let mut state = lock(&app.shared.state);
        let p = state.pending.back_mut().unwrap();
        p.dispatched = true;
        p.receipt = Some(crate::rpc::RpcWriteReceipt::finished_for_test(
            RpcWriteOutcome::Written,
        ));
    }
    let (entered, release) = prompt.completion.pause_next_finish();
    let shared = Arc::clone(&app.shared);
    let line =
        json!({"jsonrpc":"2.0","id":prompt.id(),"result":{"stopReason":"end_turn"}}).to_string();
    let worker = std::thread::spawn(move || ingress(&shared, 1, &line));
    entered
        .recv_timeout(Duration::from_secs(5))
        .expect("publication reached");
    assert!(matches!(
        app.prompt("rejected", deadline()),
        Err(AcpError::Transport(Error::QueueFull))
    ));
    app.close();
    assert!(matches!(
        &*prompt.outcome().unwrap(),
        RequestOutcome::Response(_)
    ));
    drop(release);
    let _ = worker.join().unwrap();
    assert!(app.snapshot().last_prompt.is_some());
}

/// A second close returns only once every ticket is settled, as the first does: a host's
/// close can race the dispatcher's own failure, or another close, which is still
/// settling them.
#[test]
fn a_concurrent_close_returns_with_every_ticket_settled() {
    let (app, _events) = ready(AcpLimits::default());
    let first = app.prompt("hello", deadline()).unwrap();
    let second = app.cancel(deadline()).unwrap();
    let (entered, release) = first.completion.pause_next_finish();
    let worker = {
        let shared = Arc::clone(&app.shared);
        std::thread::spawn(move || shared.stop(Failure::Eof))
    };
    entered
        .recv_timeout(Duration::from_secs(5))
        .expect("the first close is settling its tickets");
    app.close();
    for ticket in [&first, &second] {
        let outcome = ticket.outcome().expect("settled when close returns");
        assert!(matches!(&*outcome, RequestOutcome::NotSent(Failure::Eof)));
    }
    drop(release);
    worker.join().unwrap();
    let state = lock(&app.shared.state);
    assert!(matches!(state.snapshot.failure, Some(Failure::Eof)));
    assert!(state.pending.is_empty());
}

/// A close settles an unwritten request as never sent before it removes it. A dispatcher
/// that had already seen the connection open must not write that request afterwards: a
/// host that sends it again on `NotSent` would have the agent receive it twice. Nor does
/// a response that arrives then replace what the close decided.
#[test]
fn a_request_that_close_settled_as_not_sent_is_never_written() {
    let (app, _events) = ready(AcpLimits::default());
    let prompt = app.prompt("hello", deadline()).unwrap();
    let (entered, release) = prompt.completion.pause_next_finish();
    let closer = {
        let shared = Arc::clone(&app.shared);
        std::thread::spawn(move || shared.stop(Failure::Closed))
    };
    entered
        .recv_timeout(Duration::from_secs(5))
        .expect("the close is settling its tickets");
    // The close has classified the prompt and released the lock; the prompt is still
    // registered. This is the dispatcher's pass after its own check of the failure.
    assert!(take_write(&app.shared, false).is_none());
    let line =
        json!({"jsonrpc":"2.0","id":prompt.id(),"result":{"stopReason":"end_turn"}}).to_string();
    assert!(ingress(&app.shared, 1, &line).is_ok());
    drop(release);
    closer.join().unwrap();
    assert!(matches!(
        &*prompt.outcome().unwrap(),
        RequestOutcome::NotSent(Failure::Closed)
    ));
    assert!(app.snapshot().last_prompt.is_none());
}

/// The session facade tells a refused turn from a failed one by whether the agent sent
/// anything of its own while the prompt was outstanding. That is recorded as the agent's
/// records are read, so it never depends on when their events are.
#[cfg(feature = "session")]
#[test]
fn prompt_activity_counts_only_the_agents_records_while_the_prompt_is_outstanding() {
    let chunk =
        || json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"x"}});
    let written = |app: &AcpClient, ticket: &RequestTicket| {
        let mut state = lock(&app.shared.state);
        let mut pending = state.pending.iter_mut();
        let p = pending.find(|p| p.id.as_deref() == Some(ticket.id()));
        p.unwrap().dispatched = true;
    };
    let refuse = |app: &AcpClient, ticket: &RequestTicket| {
        let error = json!({"code":-32602,"message":"synthetic refusal"});
        input(app, json!({"jsonrpc":"2.0","id":ticket.id(),"error":error}));
        assert!(matches!(
            &*ticket.outcome().unwrap(),
            RequestOutcome::RemoteError(_)
        ));
    };
    // (the agent's own record while the prompt is outstanding, whether it counts)
    let own: [(Value, bool); 3] = [
        (Value::Null, false),
        (
            json!({"jsonrpc":"2.0","method":"session/update",
                "params":{"sessionId":"s","update":chunk()}}),
            true,
        ),
        // A request of the agent's own, here one that this client doesn't support.
        (
            json!({"jsonrpc":"2.0","id":9,"method":"fs/read_text_file","params":{}}),
            true,
        ),
    ];
    for (record, active) in own {
        let (app, _events) = ready(AcpLimits::default());
        // Nothing is known about a request that isn't the last prompt.
        assert!(app.prompt_was_active("unknown"));
        // An update while the session is idle, and one while the prompt is only queued:
        // the agent can't have seen the prompt yet.
        session_update(&app, chunk());
        let prompt = app.prompt("hello", deadline()).unwrap();
        session_update(&app, chunk());
        assert!(!app.prompt_was_active(prompt.id()));
        written(&app, &prompt);
        if !record.is_null() {
            input(&app, record);
        }
        assert_eq!(app.prompt_was_active(prompt.id()), active);
        refuse(&app, &prompt);
        // What follows the response isn't the prompt's any more.
        session_update(&app, chunk());
        assert_eq!(app.prompt_was_active(prompt.id()), active);
        assert_eq!(app.failure(), None);
        // The next prompt starts from nothing.
        let next = app.prompt("again", deadline()).unwrap();
        assert!(!app.prompt_was_active(next.id()));
        assert!(app.prompt_was_active(prompt.id()));
    }
}

/// The transport's reader can be ahead of the dispatcher: an update that the agent sent
/// while idle can be routed only once the prompt has been handed to the writer. The
/// agent sent it before any byte of the prompt was written, so it isn't the prompt's, and
/// a refusal that follows is still a refusal. The write's receipt tells: the prompt still
/// waits for the writer, or the reader had the line when the writer took the prompt.
#[cfg(feature = "session")]
#[test]
fn a_record_read_before_the_prompt_was_written_is_not_prompt_activity() {
    use crate::rpc::QueueForTest;

    let update = |app: &AcpClient, seq: u64| {
        let chunk =
            json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"x"}});
        let line = json!({"jsonrpc":"2.0","method":"session/update",
            "params":{"sessionId":"s","update":chunk}});
        ingress(&app.shared, seq, &line.to_string()).unwrap();
    };
    // (the sequence of an update routed after the write, whether it is the prompt's)
    for (after_write, active) in [(1, false), (2, true)] {
        let (app, _events) = ready(AcpLimits::default());
        let prompt = app.prompt("hello", deadline()).unwrap();
        // The reader has read two lines that the dispatcher hasn't routed yet.
        let queue = QueueForTest::new(2);
        queue.read_lines(2);
        // Handed to the transport, as the dispatcher does.
        {
            let mut state = lock(&app.shared.state);
            let mut pending = state.pending.iter_mut();
            let p = pending.find(|p| p.id.as_deref() == Some(prompt.id()));
            let p = p.unwrap();
            let line = p.line.take().unwrap();
            p.dispatched = true;
            p.receipt = Some(queue.send(&line, deadline()).unwrap());
        }
        // The writer hasn't come to the prompt.
        update(&app, 0);
        assert!(!app.prompt_was_active(prompt.id()));
        // It takes the prompt after the reader's two lines, and writes it.
        assert!(queue.write().is_some());
        update(&app, after_write);
        assert_eq!(app.prompt_was_active(prompt.id()), active);
        let error = json!({"code":-32602,"message":"synthetic refusal"});
        input(
            &app,
            json!({"jsonrpc":"2.0","id":prompt.id(),"error":error}),
        );
        assert_eq!(app.prompt_was_active(prompt.id()), active);
        assert_eq!(app.failure(), None);
    }
}

#[test]
fn extension_notifications_without_params_remain_unscoped_other_events() {
    let (app, events) = ready(AcpLimits::default());
    input(
        &app,
        json!({"jsonrpc":"2.0","method":"_vendor/pulse","future":true}),
    );
    for _ in 0..2 {
        events.recv_until(deadline()).unwrap();
    }
    let event = events.recv_until(deadline()).unwrap();
    assert_eq!(event.portable.native_method, "_vendor/pulse");
    assert!(event.portable.context.session_id.is_none());
    assert!(matches!(event.portable.kind, EventKind::Other));
    assert_eq!(event.native.unwrap()["future"], true);
}

#[test]
fn old_generation_response_cannot_settle_replacement_and_tool_ids_are_observed() {
    let (old, _) = harness(AcpLimits::default());
    let stale = old.initialize("test", "1", deadline()).unwrap();
    let (replacement, _) = harness(AcpLimits::default());
    let current = replacement.initialize("test", "1", deadline()).unwrap();
    assert_ne!(stale.id(), current.id());
    input(
        &replacement,
        json!({"jsonrpc":"2.0","id":stale.id(),"result":{"protocolVersion":1,"agentCapabilities":{}}}),
    );
    assert!(current.outcome().is_none());
    assert!(replacement.snapshot().initialized.is_none());
    response(
        &replacement,
        &current,
        json!({"protocolVersion":1,"agentCapabilities":{}}),
    );
    let (app, events) = ready(AcpLimits::default());
    input(
        &app,
        json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"tool_call","toolCallId":"native-tool","status":"pending"}}}),
    );
    for _ in 0..2 {
        events.recv_until(deadline()).unwrap();
    }
    assert_eq!(
        events
            .recv_until(deadline())
            .unwrap()
            .portable
            .context
            .item_id
            .as_deref(),
        Some("native-tool")
    );
}

#[cfg(feature = "approvals")]
#[test]
fn approval_callback_invalid_choice_and_panic_cancel_native_permission() {
    use crate::approvals::{AcpDecision, Executor, Limits, Outcome, Reply};
    let executor = Executor::new(Limits::default()).unwrap();
    for panic in [false, true] {
        let (app, events) = ready(AcpLimits::default());
        let token = permission(&app, &events, json!(17));
        let clone = token.clone();
        let ticket = executor
            .acp(token, deadline(), move |request| {
                assert_eq!(request.id, &json!(17));
                assert_eq!(request.params["toolCall"]["title"], "Read");
                if panic {
                    panic!("synthetic callback panic");
                }
                AcpDecision::Select("invented".into())
            })
            .unwrap();
        assert!(matches!(
            &*ticket.wait_until(deadline()).unwrap(),
            Outcome::Replied(Reply::Acp(Ok(_)))
        ));
        assert!(matches!(clone.select("yes"), Err(AcpError::StaleApproval)));
        let state = lock(&app.shared.state);
        let reply = state
            .pending
            .iter()
            .find(|p| matches!(p.action, Action::Control))
            .unwrap();
        let frame: Value = serde_json::from_str(reply.line.as_ref().unwrap()).unwrap();
        assert_eq!(frame["result"]["outcome"]["outcome"], "cancelled");
    }
}

#[cfg(feature = "approvals")]
#[test]
fn approval_callback_late_allow_cannot_authorize_reused_id_after_cancel() {
    use crate::approvals::{AcpDecision, Executor, Limits, Outcome, Reply};
    let executor = Executor::new(Limits::default()).unwrap();
    let (app, events) = ready(AcpLimits::default());
    app.prompt("hello", deadline()).unwrap();
    let token = permission(&app, &events, json!(17));
    let (entered, started) = bounded(1);
    let (release, resume) = bounded::<()>(1);
    let ticket = executor
        .acp(token, deadline(), move |_| {
            entered.send(()).unwrap();
            let _ = resume.recv_deadline(deadline());
            AcpDecision::Select("yes".into())
        })
        .unwrap();
    started.recv_deadline(deadline()).unwrap();
    app.cancel(deadline()).unwrap();
    let replacement = permission(&app, &events, json!(17));
    drop(release);
    assert!(matches!(
        &*ticket.wait_until(deadline()).unwrap(),
        Outcome::Replied(Reply::Acp(Err(AcpError::StaleApproval)))
    ));
    assert!(replacement.select("no").is_ok());
}

#[cfg(feature = "approvals")]
#[test]
fn approval_callback_ticket_cancellation_discards_late_allow_without_consuming_token() {
    use crate::approvals::{AcpDecision, Executor, Limits, Outcome};
    let executor = Executor::new(Limits {
        workers: 1,
        ..Limits::default()
    })
    .unwrap();
    let (app, events) = ready(AcpLimits::default());
    let token = permission(&app, &events, json!(17));
    let clone = token.clone();
    let (entered, started) = bounded(1);
    let (release, resume) = bounded::<()>(1);
    let ticket = executor
        .acp(token, deadline(), move |_| {
            entered.send(()).unwrap();
            let _ = resume.recv_deadline(deadline());
            AcpDecision::Select("yes".into())
        })
        .unwrap();
    started.recv_deadline(deadline()).unwrap();
    ticket.clone().cancel();
    drop(release);
    // Single worker FIFO makes this marker prove the earlier callback returned.
    let marker = permission(&app, &events, json!(18));
    let marker_ticket = executor
        .acp(marker, deadline(), |_| AcpDecision::Delegate)
        .unwrap();
    assert!(matches!(
        &*marker_ticket.wait_until(deadline()).unwrap(),
        Outcome::Delegated
    ));
    assert!(matches!(&*ticket.outcome().unwrap(), Outcome::Cancelled));
    assert!(
        !lock(&app.shared.state)
            .pending
            .iter()
            .any(|p| matches!(p.action, Action::Control))
    );
    assert!(clone.select("no").is_ok());
}

#[test]
fn input_closure_refuses_host_admissions_without_truncating_native_output() {
    use crate::rpc::{RpcWriteFailure, RpcWriteReceipt};
    // Event notification, immediate failed receipt, refused send, later receipt observation.
    for source in 0..4 {
        let (app, events) = ready(AcpLimits::default());
        let ticket = app.prompt("x", deadline()).unwrap();
        let token = permission(&app, &events, json!(77));
        if source == 2 {
            {
                let mut state = lock(&app.shared.state);
                let pending = state.pending.back_mut().unwrap();
                pending.dispatched = true;
                pending.receipt =
                    Some(RpcWriteReceipt::finished_for_test(RpcWriteOutcome::Written));
            }
            input(
                &app,
                json!({"jsonrpc":"2.0","id":66,"method":"unsupported/earlier","params":{}}),
            );
            events.recv_until(deadline()).unwrap();
        }
        if source == 3 {
            let mut state = lock(&app.shared.state);
            let pending = state.pending.back_mut().unwrap();
            pending.dispatched = true;
            pending.receipt = Some(RpcWriteReceipt::finished_for_test(
                RpcWriteOutcome::PossiblyWritten(RpcWriteFailure::Closed),
            ));
        }
        let (tx, incoming) = bounded(8);
        if source == 0 {
            tx.send(RpcEvent::StdinError {
                id: app.generation(),
                kind: std::io::ErrorKind::BrokenPipe,
            })
            .unwrap();
        }
        tx.send(RpcEvent::Line { id: app.generation(), seq: 100,
            line: json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"future_update"}}}).to_string() }).unwrap();
        std::thread::scope(|scope| {
            let app = &app;
            let ticket = &ticket;
            scope.spawn(move || {
                assert_eq!(
                    events.recv_until(deadline()).unwrap().portable.context.seq,
                    100
                );
                assert!(app.failure().is_none());
                let before = {
                    let state = lock(&app.shared.state);
                    (state.next, state.pending.iter().map(|p| (p.deadline, p.bytes)).collect::<Vec<_>>(), state.permissions.len())
                };
                assert!(matches!(
                    app.cancel(deadline()),
                    Err(AcpError::Transport(Error::Closed))
                ));
                assert!(matches!(
                    app.prompt("later", deadline()),
                    Err(AcpError::Transport(Error::Closed))
                ));
                assert!(matches!(token.select("yes"), Err(AcpError::StaleApproval)));
                assert!(matches!(token.cancel(), Err(AcpError::StaleApproval)));
                {
                    let state = lock(&app.shared.state);
                    assert_eq!(
                        (state.next, state.pending.iter().map(|p| (p.deadline, p.bytes)).collect::<Vec<_>>(), state.permissions.len()),
                        before
                    );
                }
                tx.send(RpcEvent::Line { id: app.generation(), seq: 101,
                    line: json!({"jsonrpc":"2.0","id":78,"method":"session/request_permission","params":{"sessionId":"s","toolCall":{"toolCallId":"late"},"options":[{"optionId":"yes"}]}}).to_string() }).unwrap();
                let late = events.recv_until(deadline()).unwrap().permission.unwrap();
                let retained = lock(&app.shared.state).permissions.len();
                assert!(matches!(late.select("yes"), Err(AcpError::StaleApproval)));
                assert_eq!(lock(&app.shared.state).permissions.len(), retained);
                tx.send(RpcEvent::Line {
                    id: app.generation(),
                    seq: 102,
                    line:
                        json!({"jsonrpc":"2.0","id":88,"method":"unsupported/reverse","params":{}})
                            .to_string(),
                })
                .unwrap();
                tx.send(RpcEvent::Line {
                    id: app.generation(),
                    seq: 103,
                    line:
                        json!({"jsonrpc":"2.0","id":ticket.id(),"result":{"stopReason":"end_turn"}})
                            .to_string(),
                })
                .unwrap();
                let outcome = ticket.wait_until(deadline()).unwrap();
                assert!(
                    matches!(&*outcome, RequestOutcome::Response(_)),
                    "source {source}: {outcome:?}"
                );
                assert!(app.failure().is_none());
                assert!(matches!(app.prompt("after completion", deadline()), Err(AcpError::Transport(Error::Closed))));
                assert!(lock(&app.shared.state).pending.iter().filter(|p| p.control).count() <= usize::from(source == 2), "draining must not enqueue automatic controls");
                assert!(
                    lock(&app.shared.state).permissions.is_empty(),
                    "prompt completion revokes permission without unsendable cancellation"
                );
                tx.send(RpcEvent::Exit {
                    id: app.generation(),
                    stderr_tail: String::new(),
                })
                .unwrap();
            });
            run_loop(
                Arc::clone(&app.shared),
                incoming,
                crossbeam_channel::never(),
                |_, _| match source {
                    0 => Ok(RpcWriteReceipt::finished_for_test(RpcWriteOutcome::Written)),
                    1 => Ok(RpcWriteReceipt::finished_for_test(
                        RpcWriteOutcome::PossiblyWritten(RpcWriteFailure::Closed),
                    )),
                    2 => Err(Error::Closed),
                    _ => panic!("maintenance must stop dispatch"),
                },
            );
        });
        assert_eq!(app.failure(), Some(Failure::Eof));
    }
}

#[test]
fn input_closure_keeps_original_request_deadline() {
    let (app, _) = ready(AcpLimits::default());
    let ticket = app.prompt("x", deadline()).unwrap();
    {
        let mut state = lock(&app.shared.state);
        let pending = state.pending.back_mut().unwrap();
        pending.dispatched = true;
        pending.receipt = Some(crate::rpc::RpcWriteReceipt::finished_for_test(
            RpcWriteOutcome::PossiblyWritten(crate::rpc::RpcWriteFailure::Closed),
        ));
    }
    let mut draining = false;
    maintenance(&app.shared, &mut draining).unwrap();
    assert!(draining);
    assert!(app.failure().is_none());
    assert!(matches!(
        app.cancel(deadline()),
        Err(AcpError::Transport(Error::Closed))
    ));
    lock(&app.shared.state).pending.back_mut().unwrap().deadline = Instant::now();
    assert_eq!(
        maintenance(&app.shared, &mut draining),
        Err(Failure::DeadlineExceeded)
    );
    app.shared.stop(Failure::DeadlineExceeded);
    assert!(matches!(
        &*ticket.outcome().unwrap(),
        RequestOutcome::OutcomeUnknown {
            failure: Failure::DeadlineExceeded,
            ..
        }
    ));
}

/// The transport refuses a line whose deadline passed after the dispatcher's maintenance
/// and before the admission. That is the request's missed deadline, as when maintenance
/// sees it, and nothing was sent. Any other refusal of an unexpired line is a failed write.
#[test]
fn a_deadline_that_passes_before_admission_is_a_missed_deadline() {
    for (expire, failure) in [
        (true, Failure::DeadlineExceeded),
        (false, Failure::WriteFailed),
    ] {
        let (app, _events) = ready(AcpLimits::default());
        let soon = Instant::now() + Duration::from_millis(20);
        let prompt = app
            .prompt("hello", if expire { soon } else { deadline() })
            .unwrap();
        let (_wake, wakes) = bounded(1);
        let mut writes = 0;
        run_loop(
            Arc::clone(&app.shared),
            crossbeam_channel::never(),
            wakes,
            |_, deadline| {
                writes += 1;
                if expire {
                    std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                }
                Err(Error::InvalidInput("refused".into()))
            },
        );
        assert_eq!(writes, 1, "{failure:?}");
        assert_eq!(app.failure(), Some(failure.clone()));
        assert!(matches!(
            &*prompt.outcome().unwrap(),
            RequestOutcome::NotSent(seen) if *seen == failure
        ));
    }
}
