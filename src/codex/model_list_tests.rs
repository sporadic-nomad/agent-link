//! `model/list`: when it's allowed, what it sends, which pages it accepts, and that neither
//! it nor its failures get in the way of a thread or turn.
use super::*;
use crate::rpc::{RpcWriteFailure, RpcWriteOutcome};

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

/// The result of a request that gets `page`, or that request's failure.
fn answer(page: Value) -> Result<Value, Failure> {
    let (app, _events) = initialized();
    let ticket = app.model_list(None, 10, deadline()).unwrap();
    publish(&app, &ticket);
    ingress(&app, json!({"id": ticket.id(), "result": page}));
    match &*ticket.outcome().expect("settled") {
        RequestOutcome::Response(result) => Ok((**result).clone()),
        RequestOutcome::OutcomeUnknown { failure, .. } => {
            assert_eq!(app.failure(), None);
            // The connection still works.
            let thread = app.thread_start(json!({}), deadline()).unwrap();
            response(&app, &thread, json!({"thread":{"id":"t","turns":[]}}));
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

/// Changes the request's own record.
fn change(app: &CodexAppServer, ticket: &RequestTicket, change: impl FnOnce(&mut Pending)) {
    let mut state = lock(&app.shared.state);
    let mut pending = state.pending.iter_mut();
    change(
        pending
            .find(|p| p.id.as_deref() == Some(ticket.id()))
            .unwrap(),
    );
}

/// Sends it, with this result of the write. `None` means that it hasn't finished.
fn write(app: &CodexAppServer, ticket: &RequestTicket, outcome: Option<RpcWriteOutcome>) {
    publish(app, ticket);
    let receipt = outcome.map(RpcWriteReceipt::finished_for_test);
    change(app, ticket, |p| p.receipt = receipt);
}

fn expire(app: &CodexAppServer, ticket: &RequestTicket) {
    change(app, ticket, |p| p.deadline = Instant::now());
}

/// One pass of the dispatcher, without any input.
fn maintain(app: &CodexAppServer) {
    if let Err(failure) = driver::maintenance(&app.shared) {
        app.shared.stop(failure);
    }
}

/// A connection with an active turn `a`, and a list that hasn't been sent.
fn list_during_a_turn() -> (CodexAppServer, CodexEvents, RequestTicket) {
    let (app, events) = ready(CodexLimits::default());
    let start = app.turn_start("x", deadline()).unwrap();
    let started = json!({"turn":{"id":"a","status":"inProgress"}});
    response(&app, &start, started);
    lock(&app.shared.state).pending.clear(); // completed setup writes
    let ticket = app.model_list(None, 10, deadline()).unwrap();
    (app, events, ticket)
}

const WRITTEN: Option<RpcWriteOutcome> = Some(RpcWriteOutcome::Written);

#[test]
fn a_list_that_fails_only_ends_its_own_ticket_even_during_a_turn() {
    let invalid = || json!({"data": "made-up"});
    type Fail = fn(&CodexAppServer, &RequestTicket, Value);
    let reply: Fail = |app, ticket, page| ingress(app, json!({"id": ticket.id(), "result": page}));
    let missed: Fail = |app, ticket, _| {
        expire(app, ticket);
        maintain(app);
    };
    // The answer comes after the deadline, but before the dispatcher notices.
    let late: Fail = |app, ticket, _| {
        expire(app, ticket);
        ingress(app, json!({"id": ticket.id(), "result": pages()[0]}));
    };
    for (fail, receipt, expected) in [
        (missed, WRITTEN, Failure::DeadlineExceeded),
        (late, WRITTEN, Failure::DeadlineExceeded),
        (reply, WRITTEN, Failure::Protocol),
        // An answer shows that Codex got the request, even if the receipt is behind.
        (late, None, Failure::DeadlineExceeded),
        (reply, None, Failure::Protocol),
    ] {
        let (app, _events, ticket) = list_during_a_turn();
        write(&app, &ticket, receipt);
        fail(&app, &ticket, invalid());
        let outcome = ticket.outcome().expect("settled");
        let RequestOutcome::OutcomeUnknown { failure, write } = &*outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!((failure, *write), (&expected, receipt));
        assert_eq!(app.failure(), None);

        // Answers that come even later change nothing.
        for page in [pages()[0].clone(), invalid()] {
            ingress(&app, json!({"id": ticket.id(), "result": page}));
        }
        assert!(Arc::ptr_eq(&outcome, &ticket.outcome().unwrap()));
        assert_eq!(app.snapshot().active_turn.as_deref(), Some("a"));
        assert_eq!(app.failure(), None);

        // Once the write has finished, it no longer takes up any room.
        change(&app, &ticket, |p| {
            p.deadline = deadline();
            p.receipt = WRITTEN.map(RpcWriteReceipt::finished_for_test);
        });
        maintain(&app);
        assert!(lock(&app.shared.state).pending.is_empty());

        // The turn and later lists still work.
        let steer = app.turn_steer("a", "more", deadline()).unwrap();
        response(&app, &steer, json!({"turnId":"a"}));
        let again = app.model_list(None, 10, deadline()).unwrap();
        response(&app, &again, pages()[0].clone());
        let stop = app.turn_interrupt("a", deadline()).unwrap();
        response(&app, &stop, json!({}));
        assert_eq!(app.failure(), None);
    }
}

/// Part of it could have been written, or could still be.
#[test]
fn a_missed_deadline_still_ends_the_connection_unless_the_list_was_written() {
    let closed = RpcWriteFailure::Closed;
    for receipt in [
        None,
        Some(RpcWriteOutcome::PossiblyWritten(closed)),
        Some(RpcWriteOutcome::NotWritten(closed)),
    ] {
        let (app, _events, ticket) = list_during_a_turn();
        write(&app, &ticket, receipt);
        expire(&app, &ticket);
        maintain(&app);
        assert_eq!(
            app.failure(),
            Some(Failure::DeadlineExceeded),
            "{receipt:?}"
        );
        assert!(ticket.outcome().is_some(), "{receipt:?}");
    }
    let (app, _events, ticket) = list_during_a_turn();
    expire(&app, &ticket);
    maintain(&app);
    assert_eq!(app.failure(), Some(Failure::DeadlineExceeded));
    assert!(matches!(
        &*ticket.outcome().unwrap(),
        RequestOutcome::NotSent(Failure::DeadlineExceeded)
    ));
}

/// Its write was only answered, and never finished. Every other request has the same rule.
#[test]
fn an_answered_list_still_needs_its_write_to_finish_in_time() {
    let (app, _events, ticket) = list_during_a_turn();
    write(&app, &ticket, None);
    ingress(
        &app,
        json!({"id": ticket.id(), "result": {"data": "made-up"}}),
    );
    assert_eq!(app.failure(), None);
    expire(&app, &ticket);
    maintain(&app);
    assert_eq!(app.failure(), Some(Failure::DeadlineExceeded));
}

/// A failed request of any other kind still ends the connection.
#[test]
fn other_requests_still_end_the_connection() {
    let (app, _events, _) = list_during_a_turn();
    let steer = app.turn_steer("a", "more", deadline()).unwrap();
    write(&app, &steer, WRITTEN);
    expire(&app, &steer);
    maintain(&app);
    assert_eq!(app.failure(), Some(Failure::DeadlineExceeded));

    for (late, expected) in [
        (true, Failure::DeadlineExceeded),
        (false, Failure::Protocol),
    ] {
        let (app, _events, _) = list_during_a_turn();
        let steer = app.turn_steer("a", "more", deadline()).unwrap();
        write(&app, &steer, WRITTEN);
        if late {
            expire(&app, &steer);
        }
        ingress(&app, json!({"id": steer.id(), "result": {}}));
        assert_eq!(app.failure(), Some(expected));
    }
}

#[test]
fn close_settles_a_failed_list_while_its_publication_is_paused() {
    for missed in [false, true] {
        let (app, _events, ticket) = list_during_a_turn();
        write(&app, &ticket, WRITTEN);
        let expected = if missed {
            expire(&app, &ticket);
            Failure::DeadlineExceeded
        } else {
            Failure::Protocol
        };
        std::thread::scope(|scope| {
            let (paused, resume) = ticket.completion.pause_next_finish();
            let worker = scope.spawn(|| {
                if missed {
                    maintain(&app);
                } else {
                    ingress(&app, json!({"id": ticket.id(), "result": {}}));
                }
            });
            paused
                .recv_deadline(deadline())
                .expect("publication paused");
            app.close();
            let outcome = ticket.outcome().expect("close must settle every ticket");
            assert_eq!(app.failure(), Some(Failure::Closed));
            assert!(matches!(
                &*outcome,
                RequestOutcome::OutcomeUnknown { failure, .. } if *failure == expected
            ));
            drop(resume);
            worker.join().unwrap();
            assert!(Arc::ptr_eq(&outcome, &ticket.outcome().unwrap()));
        });
    }
}

/// Otherwise, lists that Codex never answers would fill the queue.
#[test]
fn a_list_that_is_never_answered_takes_up_no_room() {
    let (app, _events, ticket) = list_during_a_turn();
    write(&app, &ticket, WRITTEN);
    expire(&app, &ticket);
    maintain(&app);
    let outcome = ticket.outcome().expect("settled");
    maintain(&app);
    assert!(lock(&app.shared.state).pending.is_empty());
    assert!(Arc::ptr_eq(&outcome, &ticket.outcome().unwrap()));
    assert_eq!(app.failure(), None);
}
