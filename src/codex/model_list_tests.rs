//! `model/list`: when it's allowed, what it sends, which pages it accepts, and that it never
//! gets in the way of a thread or turn.
use super::*;

/// The sample's pages. Every name in it is made up.
fn pages() -> Vec<Value> {
    let sample = include_str!("../../tests/fixtures/model-lookup/codex-0.172.0.json");
    serde_json::from_str(sample).unwrap()
}

/// What the last request sends.
fn sent(app: &CodexAppServer) -> Value {
    let state = lock(&app.shared.state);
    let line = state.pending.back().unwrap().line.as_deref();
    serde_json::from_str(line.expect("not sent yet")).unwrap()
}

fn initialized() -> (CodexAppServer, CodexEvents) {
    let (app, events) = harness(CodexLimits::default());
    let ticket = app.initialize("test", "1", deadline()).unwrap();
    response(&app, &ticket, json!({"userAgent":"fixture"}));
    (app, events)
}

#[test]
fn it_needs_initialization_but_no_thread() {
    let (app, _events) = harness(CodexLimits::default());
    let list = || app.model_list(None, 100, deadline());
    assert!(matches!(list(), Err(CodexError::InvalidState)));
    let ticket = app.initialize("test", "1", deadline()).unwrap();
    assert!(matches!(list(), Err(CodexError::InvalidState)));
    response(&app, &ticket, json!({"userAgent":"fixture"}));

    let ticket = list().unwrap();
    let request = sent(&app);
    assert_eq!(request["id"], ticket.id());
    assert_eq!(request["method"], "model/list");
    assert_eq!(request["params"], json!({"cursor": null, "limit": 100}));
    response(&app, &ticket, pages()[0].clone());
    assert!(app.snapshot().thread_id.is_none());
    assert!(app.snapshot().thread.is_none());

    // The cursor is sent exactly as it was given.
    let cursor = " \"made-up\" cursor/ü== ";
    app.model_list(Some(cursor), 1, deadline()).unwrap();
    assert_eq!(sent(&app)["params"], json!({"cursor": cursor, "limit": 1}));
}

#[test]
fn invalid_requests_are_refused_before_anything_is_sent() {
    let (app, _events) = initialized();
    let long = "x".repeat(CodexLimits::default().max_frame_bytes);
    let before = lock(&app.shared.state).pending.len();
    for (cursor, size) in [(None, 0), (Some(""), 10), (Some(&*long), 10)] {
        let result = app.model_list(cursor, size, deadline());
        assert!(matches!(result, Err(CodexError::Transport(_))));
    }
    let expired = app.model_list(None, 10, Instant::now());
    assert!(matches!(expired, Err(CodexError::Transport(_))));
    assert_eq!(lock(&app.shared.state).pending.len(), before);
    assert_eq!(app.failure(), None);
}

#[test]
fn it_never_blocks_a_thread_or_turn_and_neither_blocks_it() {
    let (app, _events) = initialized();
    let before_thread = app.model_list(None, 10, deadline()).unwrap();
    let thread = app.thread_start(json!({}), deadline()).unwrap();
    let during_start = app.model_list(None, 10, deadline()).unwrap();
    response(&app, &thread, json!({"thread":{"id":"t","turns":[]}}));

    // A list that hasn't been answered doesn't stop a turn.
    let start = app.turn_start("x", deadline()).unwrap();
    let during_turn = app.model_list(None, 10, deadline()).unwrap();
    let started = json!({"turn":{"id":"a","status":"inProgress"}});
    response(&app, &start, started);
    for ticket in [&before_thread, &during_start, &during_turn] {
        response(&app, ticket, pages()[1].clone());
    }
    let snapshot = app.snapshot();
    assert_eq!(snapshot.thread_id.as_deref(), Some("t"));
    assert_eq!(snapshot.active_turn.as_deref(), Some("a"));
    assert!(snapshot.failure.is_none());

    // Nor does one that failed.
    let refused = app.model_list(None, 10, deadline()).unwrap();
    let steer = app.turn_steer("a", "more", deadline()).unwrap();
    publish(&app, &refused);
    let error = json!({"code":-1,"message":"refused"});
    ingress(&app, json!({"id": refused.id(), "error": error}));
    assert!(matches!(
        &*refused.outcome().unwrap(),
        RequestOutcome::RemoteError(_)
    ));
    // It didn't settle the steer, which is still the only change allowed at once.
    assert!(matches!(
        app.turn_steer("a", "again", deadline()),
        Err(CodexError::Busy)
    ));
    response(&app, &steer, json!({"turnId":"a"}));
    app.turn_steer("a", "again", deadline()).unwrap();
    assert_eq!(app.failure(), None);
}

/// The result of a request that gets `page`, or the connection's failure.
fn answer(page: Value) -> Result<Value, Failure> {
    let (app, _events) = initialized();
    let ticket = app.model_list(None, 10, deadline()).unwrap();
    publish(&app, &ticket);
    ingress(&app, json!({"id": ticket.id(), "result": page}));
    match &*ticket.outcome().expect("settled") {
        RequestOutcome::Response(result) => Ok((**result).clone()),
        RequestOutcome::OutcomeUnknown { failure, .. } => {
            assert_eq!(app.failure(), Some(failure.clone()));
            Err(failure.clone())
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn valid_pages_are_returned_with_unknown_fields() {
    let mut page = pages()[0].clone();
    page["future"] = json!({"kept": true});
    page["data"][0]["future"] = json!([1]);
    page["data"][0]["supportedReasoningEfforts"][0]["future"] = json!(null);
    for page in [
        page,
        pages()[1].clone(),
        json!({"data": [], "nextCursor": null}),
        json!({"data": []}),
        json!({"data": [{"model": "made-up"}], "nextCursor": "made-up"}),
        json!({"data": [{
            "model": "made-up",
            "displayName": null,
            "supportedReasoningEfforts": null,
            "defaultReasoningEffort": null,
            "isDefault": null,
        }]}),
    ] {
        assert_eq!(answer(page.clone()), Ok(page));
    }
}

#[test]
fn an_invalid_page_is_never_returned() {
    let model = |field: &str, value: Value| {
        let mut model = json!({"model": "made-up"});
        model[field] = value;
        json!({"data": [{"model": "made-up-first"}, model], "nextCursor": null})
    };
    for page in [
        json!({}),
        json!([]),
        json!(null),
        json!({"nextCursor": null}),
        json!({"data": null}),
        json!({"data": {}}),
        json!({"data": ["made-up"]}),
        json!({"data": [{}]}),
        json!({"data": [], "nextCursor": ""}),
        json!({"data": [], "nextCursor": 1}),
        json!({"data": [], "nextCursor": {}}),
        model("model", json!(null)),
        model("model", json!("")),
        model("model", json!(5.1)),
        model("displayName", json!(1)),
        model("isDefault", json!("true")),
        model("defaultReasoningEffort", json!(["low"])),
        model("defaultReasoningEffort", json!("")),
        model("supportedReasoningEfforts", json!("low")),
        model("supportedReasoningEfforts", json!(["low"])),
        model("supportedReasoningEfforts", json!([{}])),
        model(
            "supportedReasoningEfforts",
            json!([{"reasoningEffort": ""}]),
        ),
        model("supportedReasoningEfforts", json!([{"reasoningEffort": 1}])),
    ] {
        assert_eq!(answer(page.clone()), Err(Failure::Protocol), "{page}");
    }
}
