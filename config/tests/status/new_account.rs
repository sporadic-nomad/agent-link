//! A new account's version check uses one of the three check slots. It goes before queued
//! checks, waits a limited time for a slot, and never runs for a caller that has gone.
use super::*;
use std::thread;

/// Long enough for a waiting thread to queue its request.
const SETTLE: Duration = Duration::from_millis(150);

/// Starts every listed instance, and returns the three checks that hold the slots.
fn three_held(f: &Fixture) -> Vec<StatusReply> {
    f.coordinator.start().unwrap();
    (0..3)
        .map(|_| match f.calls.recv_timeout(WAIT).unwrap() {
            Call::Status(_, _, reply) => reply,
            _ => panic!("expected a status check"),
        })
        .collect()
}

fn version_call(f: &Fixture) -> (String, mpsc::Sender<Option<String>>) {
    match f.calls.recv_timeout(WAIT).unwrap() {
        Call::Version(driver, reply) => (driver, reply),
        _ => panic!("expected the new account's version check"),
    }
}

/// Waits until `count` requests are queued, so that their order is known.
fn queued(f: &Fixture, count: usize) {
    let by = Instant::now() + WAIT;
    while f.coordinator.queued_new_accounts() < count {
        assert!(Instant::now() < by, "a request wasn't queued");
        thread::sleep(Duration::from_millis(5));
    }
}

fn ask(
    f: &Fixture,
    driver: &'static str,
    wait: Duration,
) -> thread::JoinHandle<Result<Option<String>, CheckFailure>> {
    let coordinator = f.coordinator.clone();
    thread::spawn(move || coordinator.new_account_version(driver, wait))
}

#[test]
fn two_new_accounts_take_the_next_free_slots_before_queued_checks() {
    let f = Fixture::new(&["claude", "codex", "opencode", "pi"]);
    let mut held = three_held(&f);
    let first = ask(&f, "claude", WAIT);
    queued(&f, 1);
    let second = ask(&f, "codex", WAIT);
    queued(&f, 2);
    thread::sleep(SETTLE);
    // All three slots are taken, so nothing more starts.
    assert!(f.calls.try_recv().is_err(), "a fourth process started");

    // The fourth instance's check was queued first, but a person is waiting for these.
    held.pop().unwrap().send(available()).unwrap();
    let (driver, reply) = version_call(&f);
    assert_eq!(driver, "claude");
    reply.send(Some("2.0.0".into())).unwrap();
    assert_eq!(first.join().unwrap(), Ok(Some("2.0.0".into())));

    let (driver, reply) = version_call(&f);
    assert_eq!(driver, "codex");
    reply.send(None).unwrap();
    assert_eq!(second.join().unwrap(), Ok(None));

    // Then the queued check, and nothing else started while the two slots were in use.
    let next = loop {
        match f.calls.recv_timeout(WAIT).unwrap() {
            Call::Status(_, _, reply) => break reply,
            Call::Models(_, _, answer) => answer.send(Err(ModelProbeError::NoModels)).unwrap(),
            Call::Version(..) => panic!("a version check ran twice"),
        }
    };
    next.send(available()).unwrap();
    for reply in held {
        reply.send(available()).unwrap();
    }
}

#[test]
fn a_request_that_waits_too_long_leaves_the_queue_and_never_runs() {
    let f = Fixture::new(&["claude", "codex", "pi"]);
    let held = three_held(&f);
    let wait = Duration::from_millis(300);
    let started = Instant::now();
    let result = f.coordinator.new_account_version("claude", wait);
    assert_eq!(result, Err(CheckFailure::Timeout));
    assert!(started.elapsed() >= wait);

    // Free every slot. The request is gone, so its check never runs later.
    for reply in held {
        reply.send(available()).unwrap();
    }
    loop {
        match f.calls.recv_timeout(SETTLE * 2) {
            Ok(Call::Models(_, _, answer)) => answer.send(Err(ModelProbeError::NoModels)).unwrap(),
            Ok(Call::Version(..)) => panic!("the check ran for a caller that has gone"),
            Ok(Call::Status(..)) => panic!("unexpected status check"),
            Err(_) => break,
        }
    }
    f.coordinator.wait_idle(WAIT).unwrap();
}

#[test]
fn the_wait_limit_covers_only_the_wait_for_a_slot() {
    let f = Fixture::new(&[]);
    let wait = Duration::from_millis(100);
    let request = ask(&f, "pi", wait);
    let (driver, reply) = version_call(&f);
    assert_eq!(driver, "pi");
    // The check has started, so it may take longer than the wait.
    thread::sleep(wait * 3);
    reply.send(Some("1.7.0".into())).unwrap();
    assert_eq!(request.join().unwrap(), Ok(Some("1.7.0".into())));
}

#[test]
fn shutdown_wakes_a_waiting_request_and_refuses_new_ones() {
    let f = Fixture::new(&["claude", "codex", "pi"]);
    let held = three_held(&f);
    let started = Instant::now();
    let request = ask(&f, "claude", WAIT);
    thread::sleep(SETTLE);
    f.coordinator.shutdown();
    assert_eq!(request.join().unwrap(), Err(CheckFailure::Stopped));
    assert!(started.elapsed() < WAIT);
    assert_eq!(
        f.coordinator.new_account_version("claude", WAIT),
        Err(CheckFailure::Stopped)
    );
    for reply in held {
        let _ = reply.send(available());
    }
    assert!(
        !matches!(f.calls.recv_timeout(SETTLE), Ok(Call::Version(..))),
        "a stopped coordinator ran a version check"
    );
}

#[test]
fn shutdown_wakes_a_request_whose_check_is_running() {
    let f = Fixture::new(&[]);
    let request = ask(&f, "pi", WAIT);
    let (_, reply) = version_call(&f);
    f.coordinator.shutdown();
    assert_eq!(request.join().unwrap(), Err(CheckFailure::Stopped));
    let _ = reply.send(Some("1.7.0".into()));
}

#[test]
fn a_panicking_version_check_frees_its_slot() {
    let f = Fixture::new(&[]);
    let request = ask(&f, "pi", WAIT);
    let (_, reply) = version_call(&f);
    // The runner panics when its reply is dropped.
    drop(reply);
    assert_eq!(request.join().unwrap(), Err(CheckFailure::Worker));
    let request = ask(&f, "pi", WAIT);
    let (_, reply) = version_call(&f);
    reply.send(Some("1.7.0".into())).unwrap();
    assert_eq!(request.join().unwrap(), Ok(Some("1.7.0".into())));
    f.coordinator.wait_idle(WAIT).unwrap();
}
