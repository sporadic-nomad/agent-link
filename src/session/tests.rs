use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::approval::{
    Choice, acp_choice, acp_reply, claude_choice, claude_reply, codex_choice, codex_reply, pi_reply,
};
use super::handshake::{acp_restore, admit};
use super::*;
use crate::agent::{AgentProfile, ProfileRegistry, RpcLaunch, RpcLaunchOptions};
use crate::rpc::{RpcSpawnSpec, RpcTransportError};

fn profile(id: &str) -> Arc<dyn AgentProfile> {
    ProfileRegistry::builtin().get(id).unwrap()
}

#[test]
fn handles_can_move_between_threads() {
    fn check<T: Send + Sync>() {}
    check::<Session>();
    check::<SessionEvents>();
    check::<SessionEvent>();
    check::<SessionApproval>();
    check::<SessionDialog>();
    check::<ReadyTicket>();
    check::<ReplyTicket>();
    check::<SessionSpec>();
}

/// A multi-threaded runtime can spawn a task that awaits them.
#[cfg(feature = "tokio")]
#[test]
fn async_waits_can_move_between_threads() {
    fn check<T: Send>(_: &T) {}
    let _ = |events: &mut SessionEvents, ready: &ReadyTicket, reply: &ReplyTicket| {
        check(&ready.wait_async());
        check(&reply.wait_async());
        check(&events.recv());
    };
}

#[test]
fn adapter_failures_map_one_for_one() {
    let transport = RpcTransportError::InvalidUtf8;
    let codex = [
        (codex::Failure::Closed, SessionFailure::Closed),
        (codex::Failure::Eof, SessionFailure::Eof),
        (
            codex::Failure::Transport(transport.clone()),
            SessionFailure::Transport(Some(transport.clone())),
        ),
        (codex::Failure::WriteFailed, SessionFailure::WriteFailed),
        (
            codex::Failure::DeadlineExceeded,
            SessionFailure::DeadlineExceeded,
        ),
        (
            codex::Failure::ApprovalExpired,
            SessionFailure::ApprovalExpired,
        ),
        (
            codex::Failure::ConsumerLagged,
            SessionFailure::ConsumerLagged,
        ),
        (codex::Failure::Overloaded, SessionFailure::Overloaded),
        (codex::Failure::Protocol, SessionFailure::Protocol),
    ];
    for (native, expected) in codex {
        assert_eq!(SessionFailure::from(native), expected);
    }
    let acp = [
        (acp::Failure::Closed, SessionFailure::Closed),
        (acp::Failure::Eof, SessionFailure::Eof),
        (
            acp::Failure::Transport(transport.clone()),
            SessionFailure::Transport(Some(transport)),
        ),
        (acp::Failure::WriteFailed, SessionFailure::WriteFailed),
        (
            acp::Failure::DeadlineExceeded,
            SessionFailure::DeadlineExceeded,
        ),
        (
            acp::Failure::ApprovalExpired,
            SessionFailure::ApprovalExpired,
        ),
        (acp::Failure::ConsumerLagged, SessionFailure::ConsumerLagged),
        (acp::Failure::Overloaded, SessionFailure::Overloaded),
        (acp::Failure::Protocol, SessionFailure::Protocol),
    ];
    for (native, expected) in acp {
        assert_eq!(SessionFailure::from(native), expected);
    }
    let claude = [
        (claude::Failure::Closed, SessionFailure::Closed),
        (claude::Failure::Eof, SessionFailure::Eof),
        (claude::Failure::Protocol, SessionFailure::Protocol),
        (claude::Failure::Deadline, SessionFailure::DeadlineExceeded),
        (claude::Failure::Overload, SessionFailure::Overloaded),
        (claude::Failure::Transport, SessionFailure::Transport(None)),
    ];
    for (native, expected) in claude {
        assert_eq!(SessionFailure::from(native), expected);
    }
    let transport = RpcTransportError::InvalidUtf8;
    let pi = [
        (pi::Failure::Closed, SessionFailure::Closed),
        (pi::Failure::Eof, SessionFailure::Eof),
        (
            pi::Failure::Transport(transport.clone()),
            SessionFailure::Transport(Some(transport)),
        ),
        (pi::Failure::WriteFailed, SessionFailure::WriteFailed),
        (
            pi::Failure::DeadlineExceeded,
            SessionFailure::DeadlineExceeded,
        ),
        (pi::Failure::ConsumerLagged, SessionFailure::ConsumerLagged),
        (pi::Failure::Overloaded, SessionFailure::Overloaded),
        (pi::Failure::Protocol, SessionFailure::Protocol),
        // Another session's identity: the same as Codex's or ACP's.
        (pi::Failure::SessionMismatch, SessionFailure::Protocol),
    ];
    for (native, expected) in pi {
        assert_eq!(SessionFailure::from(native), expected);
    }
}

/// The transport's deadline worker and the adapter's own check report the same expired
/// write, in either order: the facade's failure is the same either way.
#[test]
fn a_missed_write_deadline_is_a_deadline_on_every_protocol() {
    let late = RpcTransportError::WriteDeadlineExceeded;
    let failures = [
        SessionFailure::from(codex::Failure::Transport(late.clone())),
        SessionFailure::from(codex::Failure::DeadlineExceeded),
        SessionFailure::from(acp::Failure::Transport(late.clone())),
        SessionFailure::from(acp::Failure::DeadlineExceeded),
        SessionFailure::from(pi::Failure::Transport(late.clone())),
        SessionFailure::from(pi::Failure::DeadlineExceeded),
        error::claude_failure(claude::Failure::Transport, Some(late.clone())),
        error::claude_failure(claude::Failure::Deadline, None),
    ];
    for failure in failures {
        assert_eq!(failure, SessionFailure::DeadlineExceeded);
    }
    // As a refusal's reason, and a reply ticket's.
    assert!(matches!(
        SessionError::from(codex::CodexError::Closed(codex::Failure::Transport(
            late.clone()
        ))),
        SessionError::Closed(SessionFailure::DeadlineExceeded)
    ));
    assert_eq!(
        acp_reply(&acp::RequestOutcome::OutcomeUnknown {
            failure: acp::Failure::Transport(late.clone()),
            write: None
        }),
        ReplyOutcome::Unknown(SessionFailure::DeadlineExceeded)
    );
    assert_eq!(
        claude_reply(
            &claude::Outcome::Failed {
                failure: claude::Failure::Transport,
                may_have_been_written: true
            },
            Some(&late)
        ),
        ReplyOutcome::Unknown(SessionFailure::DeadlineExceeded)
    );
    // Claude's other transport failures keep their detail, if its adapter kept it.
    let other = RpcTransportError::InvalidUtf8;
    assert_eq!(
        error::claude_failure(claude::Failure::Transport, Some(other.clone())),
        SessionFailure::Transport(Some(other))
    );
    assert_eq!(
        error::claude_failure(claude::Failure::Transport, None),
        SessionFailure::Transport(None)
    );
}

type Check = fn(&SessionError) -> bool;

#[test]
fn adapter_refusals_map_to_session_errors() {
    use codex::CodexError as C;
    let codex: [(C, Check); 7] = [
        (C::Transport(crate::Error::QueueFull), |e| {
            matches!(e, SessionError::Transport(crate::Error::QueueFull))
        }),
        (C::Closed(codex::Failure::Eof), |e| {
            matches!(e, SessionError::Closed(SessionFailure::Eof))
        }),
        (C::InvalidState, |e| matches!(e, SessionError::NotReady)),
        (C::Busy, |e| matches!(e, SessionError::Busy)),
        (C::TurnMismatch, |e| matches!(e, SessionError::NoActiveTurn)),
        (C::StaleApproval, |e| {
            matches!(e, SessionError::StaleApproval)
        }),
        (C::InvalidDecision, |e| {
            matches!(e, SessionError::DecisionNotOffered)
        }),
    ];
    for (native, check) in codex {
        assert!(check(&native.into()));
    }
    use acp::AcpError as A;
    let acp: [(A, Check); 7] = [
        (A::Transport(crate::Error::Closed), |e| {
            matches!(e, SessionError::Transport(crate::Error::Closed))
        }),
        (A::Closed(acp::Failure::Protocol), |e| {
            matches!(e, SessionError::Closed(SessionFailure::Protocol))
        }),
        (A::InvalidState, |e| matches!(e, SessionError::NotReady)),
        (A::Busy, |e| matches!(e, SessionError::Busy)),
        (A::StaleApproval, |e| {
            matches!(e, SessionError::StaleApproval)
        }),
        (A::InvalidDecision, |e| {
            matches!(e, SessionError::DecisionNotOffered)
        }),
        (A::NotOffered, |e| matches!(e, SessionError::Unsupported)),
    ];
    for (native, check) in acp {
        assert!(check(&native.into()));
    }
    use pi::PiError as P;
    let pi: [(P, Check); 5] = [
        (P::Transport(crate::Error::QueueFull), |e| {
            matches!(e, SessionError::Transport(crate::Error::QueueFull))
        }),
        (P::Closed(pi::Failure::SessionMismatch), |e| {
            matches!(e, SessionError::Closed(SessionFailure::Protocol))
        }),
        (P::InvalidState, |e| matches!(e, SessionError::NotReady)),
        // A dialog's token, as an approval's.
        (P::StaleDialog, |e| matches!(e, SessionError::StaleApproval)),
        (P::InvalidAnswer, |e| {
            matches!(e, SessionError::DecisionNotOffered)
        }),
    ];
    for (native, check) in pi {
        assert!(check(&native.into()));
    }
}

#[test]
fn messages_hold_no_native_text() {
    let failure = SessionFailure::Transport(Some(RpcTransportError::InvalidUtf8));
    assert!(failure.to_string().starts_with("agent transport failed: "));
    assert_eq!(
        SessionFailure::Transport(None).to_string(),
        "agent transport failed"
    );
    assert_eq!(
        SessionError::Closed(SessionFailure::Rejected).to_string(),
        "session is closed: agent refused the session handshake"
    );
}

#[test]
fn codex_decisions_never_widen() {
    let all = ["accept", "acceptForSession", "decline", "cancel"].map(Value::from);
    assert_eq!(codex_choice(&all, Decision::Allow), Some(json!("accept")));
    assert_eq!(codex_choice(&all, Decision::Deny), Some(json!("decline")));
    // Cancel is a deny when decline isn't offered.
    let some = [json!("acceptForSession"), json!("cancel")];
    assert_eq!(codex_choice(&some, Decision::Allow), None);
    assert_eq!(codex_choice(&some, Decision::Deny), Some(json!("cancel")));
    let amendment = [json!({"acceptWithExecpolicyAmendment": {}})];
    assert_eq!(codex_choice(&amendment, Decision::Allow), None);
    assert_eq!(codex_choice(&amendment, Decision::Deny), None);
}

#[test]
fn acp_decisions_follow_option_kinds_only() {
    let params = json!({"options": [
        {"optionId": "always", "name": "Allow once", "kind": "allow_always"},
        {"optionId": "once", "name": "Yes", "kind": "allow_once"},
        {"optionId": "never", "name": "Reject once", "kind": "reject_always"},
        {"optionId": "no", "name": "No", "kind": "reject_once"},
    ]});
    let id = |choice| match choice {
        Some(Choice::AcpSelect(id)) => Some(id),
        _ => None,
    };
    assert_eq!(
        id(acp_choice(&params, Decision::Allow)).as_deref(),
        Some("once")
    );
    assert_eq!(
        id(acp_choice(&params, Decision::Deny)).as_deref(),
        Some("no")
    );
    // Only always-options: allow isn't offered; deny falls back to the native cancel.
    let always = json!({"options": [
        {"optionId": "a", "name": "Allow", "kind": "allow_always"},
        {"optionId": "r", "name": "Reject", "kind": "reject_always"},
    ]});
    assert!(acp_choice(&always, Decision::Allow).is_none());
    assert!(matches!(
        acp_choice(&always, Decision::Deny),
        Some(Choice::AcpCancel)
    ));
    assert!(matches!(
        acp_choice(&json!({}), Decision::Deny),
        Some(Choice::AcpCancel)
    ));
    // The reply carries only the ID. One that a persistent option shares could mean
    // that option, so it's never sent: allow isn't offered, and deny cancels.
    let shared = json!({"options": [
        {"optionId": "yes", "name": "Once", "kind": "allow_once"},
        {"optionId": "yes", "name": "Always", "kind": "allow_always"},
        {"optionId": "no", "name": "Once", "kind": "reject_once"},
        {"optionId": "no", "name": "Always", "kind": "reject_always"},
    ]});
    assert!(acp_choice(&shared, Decision::Allow).is_none());
    assert!(matches!(
        acp_choice(&shared, Decision::Deny),
        Some(Choice::AcpCancel)
    ));
    // A shared ID rules out only the options that have it: a later one of the same kind
    // with an ID of its own is still the choice.
    let later = json!({"options": [
        {"optionId": "yes", "name": "Once", "kind": "allow_once"},
        {"optionId": "yes", "name": "Always", "kind": "allow_always"},
        {"optionId": "once", "name": "Just this", "kind": "allow_once"},
        {"optionId": "no", "name": "Once", "kind": "reject_once"},
        {"optionId": "no", "name": "Always", "kind": "reject_always"},
        {"optionId": "not-now", "name": "Not now", "kind": "reject_once"},
    ]});
    assert_eq!(
        id(acp_choice(&later, Decision::Allow)).as_deref(),
        Some("once")
    );
    assert_eq!(
        id(acp_choice(&later, Decision::Deny)).as_deref(),
        Some("not-now")
    );
}

#[test]
fn claude_allow_replays_the_requests_own_input() {
    let request = json!({"type": "control_request", "request_id": "r",
        "request": {"subtype": "can_use_tool", "tool_name": "Write", "input": {"file_path": "x"}}});
    assert!(matches!(
        claude_choice(&request, Decision::Allow),
        Some(Choice::ClaudeAllow(input)) if input == json!({"file_path": "x"})
    ));
    assert!(matches!(
        claude_choice(&request, Decision::Deny),
        Some(Choice::ClaudeDeny)
    ));
    let without = json!({"request": {"subtype": "can_use_tool", "input": "text"}});
    assert!(claude_choice(&without, Decision::Allow).is_none());
}

#[test]
fn reply_outcomes_keep_uncertainty() {
    assert_eq!(
        codex_reply(&codex::ReplyOutcome::Written),
        ReplyOutcome::Written
    );
    assert_eq!(
        codex_reply(&codex::ReplyOutcome::Unknown(codex::Failure::Eof)),
        ReplyOutcome::Unknown(SessionFailure::Eof)
    );
    assert_eq!(
        acp_reply(&acp::RequestOutcome::Written),
        ReplyOutcome::Written
    );
    assert_eq!(
        acp_reply(&acp::RequestOutcome::NotSent(acp::Failure::Closed)),
        ReplyOutcome::NotWritten(SessionFailure::Closed)
    );
    assert_eq!(
        acp_reply(&acp::RequestOutcome::OutcomeUnknown {
            failure: acp::Failure::Eof,
            write: None
        }),
        ReplyOutcome::Unknown(SessionFailure::Eof)
    );
    assert_eq!(
        claude_reply(&claude::Outcome::Written, None),
        ReplyOutcome::Written
    );
    assert_eq!(
        claude_reply(
            &claude::Outcome::Failed {
                failure: claude::Failure::Closed,
                may_have_been_written: false
            },
            None
        ),
        ReplyOutcome::NotWritten(SessionFailure::Closed)
    );
    assert_eq!(
        claude_reply(
            &claude::Outcome::Failed {
                failure: claude::Failure::Transport,
                may_have_been_written: true
            },
            None
        ),
        ReplyOutcome::Unknown(SessionFailure::Transport(None))
    );
    assert_eq!(pi_reply(&pi::Outcome::Written), ReplyOutcome::Written);
    assert_eq!(
        pi_reply(&pi::Outcome::NotSent(pi::Failure::Closed)),
        ReplyOutcome::NotWritten(SessionFailure::Closed)
    );
    assert_eq!(
        pi_reply(&pi::Outcome::OutcomeUnknown {
            failure: pi::Failure::Eof,
            write: None
        }),
        ReplyOutcome::Unknown(SessionFailure::Eof)
    );
}

#[test]
fn approval_policies_choose_one_time_decisions() {
    assert_eq!(ApprovalPolicy::default(), ApprovalPolicy::Surface);
    assert_eq!(ApprovalPolicy::Surface.decision(), None);
    assert_eq!(ApprovalPolicy::AutoDeny.decision(), Some(Decision::Deny));
    assert_eq!(ApprovalPolicy::AutoAllow.decision(), Some(Decision::Allow));
}

#[test]
fn acp_restore_prefers_resume_and_never_falls_back_to_new() {
    let caps = |caps: Value| json!({"protocolVersion": 1, "agentCapabilities": caps});
    let both = caps(json!({"loadSession": true, "sessionCapabilities": {"resume": {}}}));
    assert_eq!(acp_restore(&both), Some("session/resume"));
    let load = caps(json!({"loadSession": true, "sessionCapabilities": {}}));
    assert_eq!(acp_restore(&load), Some("session/load"));
    // A non-object resume capability isn't advertised.
    let neither = caps(json!({"loadSession": false, "sessionCapabilities": {"resume": true}}));
    assert_eq!(acp_restore(&neither), None);
    assert_eq!(acp_restore(&caps(json!({}))), None);
}

#[test]
fn builtin_profiles_declare_their_protocols() {
    let expected = [
        ("claude", Some(RpcProtocol::ClaudeStreamJson)),
        ("opencode", Some(RpcProtocol::Acp)),
        ("pi", Some(RpcProtocol::PiRpc)),
        ("codex", Some(RpcProtocol::CodexAppServer)),
        ("cursor", None),
        ("antigravity", Some(RpcProtocol::Acp)),
    ];
    for (id, protocol) in expected {
        assert_eq!(profile(id).rpc_protocol(), protocol, "{id}");
    }
}

#[test]
fn profile_launch_uses_adapter_launches_and_refuses_before_spawn() {
    let options = RpcLaunchOptions::default();
    assert!(matches!(
        profile_launch(profile("cursor").as_ref(), &options),
        Err(SessionError::Unsupported)
    ));
    for options in [
        RpcLaunchOptions::default().with_resume(true),
        RpcLaunchOptions::default().with_probe(true),
    ] {
        assert!(matches!(
            profile_launch(profile("codex").as_ref(), &options),
            Err(SessionError::Transport(crate::Error::InvalidInput(_)))
        ));
    }
    let (launch, protocol) = profile_launch(profile("claude").as_ref(), &options).unwrap();
    assert_eq!(protocol, RpcProtocol::ClaudeStreamJson);
    assert_eq!(launch, claude::launch_with_options(&options, true).unwrap());
    assert!(!launch.args.iter().any(|a| a == "--print" || a == "-p"));
    assert!(
        launch
            .args
            .windows(2)
            .any(|w| w == ["--permission-prompt-tool", "stdio"])
    );
    let (launch, protocol) = profile_launch(profile("codex").as_ref(), &options).unwrap();
    assert_eq!(protocol, RpcProtocol::CodexAppServer);
    assert_eq!(
        launch,
        RpcLaunch::for_profile(profile("codex").as_ref(), &options).unwrap()
    );
    for id in ["opencode", "antigravity"] {
        let (_, protocol) = profile_launch(profile(id).as_ref(), &options).unwrap();
        assert_eq!(protocol, RpcProtocol::Acp);
    }
    // Pi's adapter launch, which chooses no session: a resume is `with_resume`'s.
    let (launch, protocol) = profile_launch(profile("pi").as_ref(), &options).unwrap();
    assert_eq!(protocol, RpcProtocol::PiRpc);
    assert_eq!(launch, pi::launch_with_options(&options).unwrap());
    assert!(launch.args.starts_with(&["--mode".into(), "rpc".into()]));
    assert!(!launch.args.iter().any(|a| a == "--continue" || a == "-c"));
    assert!(matches!(
        profile_launch(profile("pi").as_ref(), &options.clone().with_resume(true)),
        Err(SessionError::Transport(crate::Error::InvalidInput(_)))
    ));
    // Options that the launch builder refuses are its errors, for every protocol.
    let refused = RpcLaunchOptions::default().with_extra_args(["--"]);
    for id in ["claude", "codex", "opencode", "antigravity", "pi"] {
        assert!(matches!(
            profile_launch(profile(id).as_ref(), &refused),
            Err(SessionError::Transport(_))
        ));
    }
}

/// Each Claude message gets a new random version 4 UUID, in lowercase as Claude writes
/// them. A resumed conversation already has its earlier messages' UUIDs, so a counter
/// wouldn't do.
#[test]
fn claude_message_uuids_are_random_version_4() {
    let uuids: Vec<String> = (0..64).map(|_| message_uuid().unwrap()).collect();
    for uuid in &uuids {
        let parts: Vec<&str> = uuid.split('-').collect();
        let lengths: Vec<usize> = parts.iter().map(|part| part.len()).collect();
        assert_eq!(lengths, [8, 4, 4, 4, 12], "{uuid}");
        let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        assert!(uuid.bytes().all(|b| b == b'-' || hex(b)), "{uuid}");
        assert!(parts[2].starts_with('4'), "{uuid}");
        assert!(
            matches!(parts[3].as_bytes()[0], b'8' | b'9' | b'a' | b'b'),
            "{uuid}"
        );
    }
    let distinct: std::collections::HashSet<&String> = uuids.iter().collect();
    assert_eq!(distinct.len(), uuids.len());
}

fn refused(spec: SessionSpec) -> SessionError {
    match Session::spawn(spec) {
        Ok(_) => panic!("spawned"),
        Err(error) => error,
    }
}

fn invalid_input(error: &SessionError) -> bool {
    matches!(
        error,
        SessionError::Transport(crate::Error::InvalidInput(_))
    )
}

#[test]
fn spawn_refuses_invalid_specs_before_starting_anything() {
    // A launcher that would fail to start if anything were spawned.
    let missing = RpcLaunch::new("/nonexistent/agent-link-session-test", &[]);
    let spawn = || RpcSpawnSpec::new(missing.clone(), std::env::temp_dir());
    let spec = SessionSpec::from_profile(profile("cursor"), std::env::temp_dir());
    assert_eq!(spec.protocol(), None);
    assert!(matches!(refused(spec), SessionError::Unsupported));
    let with_options = SessionSpec::from_spawn(spawn(), RpcProtocol::CodexAppServer)
        .with_launch_options(RpcLaunchOptions::default());
    assert!(invalid_input(&refused(with_options)));
    let relative = RpcSpawnSpec::new(missing.clone(), "relative");
    assert!(invalid_input(&refused(SessionSpec::from_spawn(
        relative,
        RpcProtocol::Acp
    ))));
    let zero = SessionSpec::from_spawn(spawn(), RpcProtocol::ClaudeStreamJson)
        .with_startup_timeout(Duration::ZERO);
    assert!(invalid_input(&refused(zero)));
    // The turn timeout bounds only ACP turns and Pi aborts, but a zero or unrepresentable
    // one is refused for every protocol.
    for protocol in [
        RpcProtocol::CodexAppServer,
        RpcProtocol::Acp,
        RpcProtocol::ClaudeStreamJson,
        RpcProtocol::PiRpc,
    ] {
        for timeout in [Duration::ZERO, Duration::MAX] {
            let spec = SessionSpec::from_spawn(spawn(), protocol).with_turn_timeout(timeout);
            assert!(invalid_input(&refused(spec)), "{protocol:?} {timeout:?}");
        }
    }
    let empty = SessionSpec::from_spawn(spawn(), RpcProtocol::ClaudeStreamJson).with_resume("");
    assert!(invalid_input(&refused(empty)));
    let client = SessionSpec::from_spawn(spawn(), RpcProtocol::Acp).with_client("", "1");
    assert!(invalid_input(&refused(client)));
    let resume = SessionSpec::from_profile(profile("claude"), std::env::temp_dir())
        .with_launch_options(RpcLaunchOptions::default().with_resume(true));
    assert!(invalid_input(&refused(resume)));
    // Pi's own checks: an ID that Pi wouldn't read as one, a launch that chooses a session,
    // and invalid budgets.
    let id = SessionSpec::from_spawn(spawn(), RpcProtocol::PiRpc).with_resume("a/b");
    assert!(invalid_input(&refused(id)));
    let chooses = RpcLaunch::new("/nonexistent/agent-link-session-test", &["--continue"]);
    let chooses = RpcSpawnSpec::new(chooses, std::env::temp_dir());
    assert!(invalid_input(&refused(SessionSpec::from_spawn(
        chooses,
        RpcProtocol::PiRpc
    ))));
    let limits = crate::pi::Limits {
        events: 0,
        ..Default::default()
    };
    let budgets = SessionSpec::from_spawn(spawn(), RpcProtocol::PiRpc).with_pi_limits(limits);
    assert!(invalid_input(&refused(budgets)));
}

#[test]
fn the_facade_gives_claude_approvals_five_minutes_and_turns_an_hour() {
    let spec = SessionSpec::from_profile(profile("claude"), std::env::temp_dir());
    assert_eq!(spec.turn_timeout, Duration::from_secs(60 * 60));
    let five_minutes = Duration::from_secs(5 * 60);
    assert_eq!(spec.claude_limits.approval_timeout, five_minutes);
    // As Codex's and ACP's defaults, and only the facade's: the adapter's stays its own.
    assert_eq!(spec.codex_limits.approval_timeout, five_minutes);
    assert_eq!(spec.acp_limits.approval_timeout, five_minutes);
    assert_eq!(
        crate::claude::Limits::default().approval_timeout,
        Duration::from_secs(60)
    );
    let limits = crate::claude::Limits {
        events: 7,
        ..Default::default()
    };
    let spec = spec.with_claude_limits(limits);
    // A host's limits replace the default whole.
    assert_eq!(spec.claude_limits.events, 7);
    assert_eq!(spec.claude_limits.approval_timeout, Duration::from_secs(60));
}

#[test]
fn debug_output_hides_arguments_and_identities() {
    let launch = RpcLaunch::new("agent", &["--token=private-argument"]);
    let spec = SessionSpec::from_spawn(
        RpcSpawnSpec::new(launch, std::env::temp_dir()),
        RpcProtocol::Acp,
    )
    .with_resume("private-session")
    .with_client("private-client", "1")
    .with_launch_options(RpcLaunchOptions::default().with_extra_args(["--private-extra"]));
    let text = format!("{spec:?}");
    assert!(text.contains("has_resume: true"), "{text}");
    for private in [
        "private-argument",
        "private-session",
        "private-client",
        "private-extra",
    ] {
        assert!(!text.contains(private), "{text}");
    }
    // Custom permission arguments can carry credentials on the command line.
    let custom = crate::agent::Permissions::Custom {
        args: vec!["--api-key=private-permission".into()],
        env: vec![("PRIVATE_NAME".into(), "private-value".into())],
    };
    let spec = SessionSpec::from_profile(profile("codex"), std::env::temp_dir())
        .with_launch_options(RpcLaunchOptions::default().with_permissions(custom));
    let text = format!("{spec:?}");
    assert!(text.contains("has_launch_options: true"), "{text}");
    for private in ["private-permission", "private-value"] {
        assert!(!text.contains(private), "{text}");
    }
    let info = SessionInfo {
        protocol: RpcProtocol::Acp,
        session_id: Some("private-session".into()),
    };
    assert!(!format!("{info:?}").contains("private-session"));
}

/// The facade's own follow-up requests wait for a slot in the adapter's request budget:
/// the request before can still hold the only one when its ticket's waiter wakes.
#[test]
fn follow_up_requests_wait_for_a_request_slot_within_their_deadline() {
    let full = || SessionError::Transport(crate::Error::QueueFull);
    let later = || Instant::now() + Duration::from_secs(30);
    // Asked again until admitted.
    let mut calls = 0;
    let admitted = admit(
        later(),
        || false,
        || {
            calls += 1;
            if calls < 3 { Err(full()) } else { Ok(calls) }
        },
    );
    assert!(matches!(admitted, Ok(3)));
    // Any other refusal is final at once.
    let mut calls = 0;
    let refused: Result<(), _> = admit(
        later(),
        || false,
        || {
            calls += 1;
            Err(SessionError::Busy)
        },
    );
    assert!(matches!(refused, Err(SessionError::Busy)));
    assert_eq!(calls, 1);
    // A closed session and a passed deadline end the wait with the refusal.
    let mut calls = 0;
    let closed: Result<(), _> = admit(
        later(),
        || true,
        || {
            calls += 1;
            Err(full())
        },
    );
    assert!(
        matches!(&closed, Err(e) if matches!(e, SessionError::Transport(crate::Error::QueueFull)))
    );
    assert_eq!(calls, 1);
    let soon = Instant::now() + Duration::from_millis(30);
    let mut calls = 0;
    let expired: Result<(), _> = admit(
        soon,
        || false,
        || {
            calls += 1;
            Err(full())
        },
    );
    assert!(expired.is_err() && calls > 1);
    assert!(Instant::now() >= soon);
}

/// Answering a Codex approval can end its connection, as an expired one does. That
/// settles tickets and closes the event stream, which wakes the host's tasks, and a waker
/// may call back into the session: it must find the facade's lock free.
#[cfg(feature = "tokio")]
#[test]
fn an_answer_that_ends_the_connection_wakes_the_host_without_the_facades_lock() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Wake, Waker};

    /// Takes the facade's lock when woken, as `Session::failure` does.
    struct Reenters {
        core: Arc<Core>,
        woken: AtomicUsize,
        locked: AtomicUsize,
    }
    impl Wake for Reenters {
        fn wake(self: Arc<Self>) {
            self.woken.fetch_add(1, Ordering::SeqCst);
            if self.core.state.try_lock().is_ok() {
                self.locked.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    let (app, events, token, pending) = codex::tests::with_expired_approval();
    let core = Arc::new(Core {
        state: Mutex::new(State {
            phase: Phase::Ready,
            failure: None,
            root: None,
            turn: None,
            interrupted: false,
            epoch: 0,
            acp_load: None,
            replies: Replies::new(Mode::Items),
        }),
        ready: Completion::new(),
        protocol: RpcProtocol::CodexAppServer,
        approvals: ApprovalPolicy::Surface,
        resume: None,
        turn_timeout: Duration::from_secs(60),
    });
    let host = Arc::new(Reenters {
        core: Arc::clone(&core),
        woken: AtomicUsize::new(0),
        locked: AtomicUsize::new(0),
    });
    let waker = Waker::from(Arc::clone(&host));
    assert!(
        events
            .queue()
            .poll_recv(&mut Context::from_waker(&waker))
            .is_pending()
    );

    let mut approval = SessionApproval::new(NativeApproval::Codex(token));
    approval.bind(Arc::clone(&core), 0);
    assert!(matches!(approval.deny(), Err(SessionError::StaleApproval)));
    assert_eq!(app.failure(), Some(codex::Failure::ApprovalExpired));
    assert!(pending.outcome().is_some(), "published before returning");
    assert_eq!(host.woken.load(Ordering::SeqCst), 1);
    assert_eq!(
        host.locked.load(Ordering::SeqCst),
        1,
        "woken under the lock"
    );
    // The turn check still comes first: a stale token claims nothing.
    lock(&core.state).epoch = 1;
    assert!(matches!(approval.deny(), Err(SessionError::StaleApproval)));
}

fn core(phase: Phase) -> Arc<Core> {
    Arc::new(Core {
        state: Mutex::new(State {
            phase,
            failure: None,
            root: None,
            turn: None,
            interrupted: false,
            epoch: 0,
            acp_load: None,
            replies: Replies::new(Mode::Blocks),
        }),
        ready: Completion::new(),
        protocol: RpcProtocol::ClaudeStreamJson,
        approvals: ApprovalPolicy::Surface,
        resume: None,
        turn_timeout: Duration::from_secs(60),
    })
}

/// `send` is admitted from the moment the phase is `Ready`. If readiness were settled
/// only after that lock is released, a turn could be admitted and a close could then
/// settle readiness first, as failed. So nothing may see the phase before readiness is
/// settled with it.
#[test]
fn readiness_is_settled_under_the_lock_that_admits_turns() {
    let wait = Duration::from_secs(10);
    let info = || SessionInfo {
        protocol: RpcProtocol::ClaudeStreamJson,
        session_id: None,
    };
    let core = core(Phase::Starting);
    // The handshake stops right before it settles readiness.
    let (paused, resume) = core.ready.pause_next_finish();
    let worker = Arc::clone(&core);
    let handshake = std::thread::spawn(move || worker.make_ready(info()));
    paused.recv_timeout(wait).unwrap();
    // What `send` and `close` see as soon as they get the facade's lock.
    let (seen_tx, seen) = std::sync::mpsc::channel();
    let worker = Arc::clone(&core);
    let observer = std::thread::spawn(move || {
        let state = lock(&worker.state);
        let _ = seen_tx.send((state.phase, worker.ready.get().is_some()));
    });
    assert!(
        seen.recv_timeout(Duration::from_millis(200)).is_err(),
        "the phase was visible before readiness was settled"
    );
    resume.send(()).unwrap();
    assert_eq!(seen.recv_timeout(wait).unwrap(), (Phase::Ready, true));
    handshake.join().unwrap();
    observer.join().unwrap();
    // A close that follows an admitted turn can't change the handshake's outcome.
    core.ready.finish(Err(SessionFailure::Closed));
    assert!(matches!(core.ready.get().as_deref(), Some(Ok(_))));

    // A close that came first settles readiness itself: the handshake changes nothing.
    let closed = self::core(Phase::Closed);
    lock(&closed.state).failure = Some(SessionFailure::Closed);
    closed.make_ready(info());
    assert_eq!(lock(&closed.state).phase, Phase::Closed);
    assert!(closed.ready.get().is_none());
}
