//! Offline regressions for the actual event and recovery helpers used by examples.
#[allow(dead_code)]
#[path = "../examples/acp_prompt.rs"]
mod acp_prompt;
#[allow(dead_code)]
#[path = "../examples/claude_session.rs"]
mod claude_session;
mod common;
#[allow(dead_code)]
#[path = "../examples/pty_recovery_observers.rs"]
mod pty_recovery_observers;
#[cfg(feature = "session")]
#[allow(dead_code)]
#[path = "../examples/session_prompt.rs"]
mod session_prompt;
#[cfg(feature = "tokio")]
#[allow(dead_code)]
#[path = "../examples/tokio_shell.rs"]
mod tokio_shell;

use agent_link::acp::{AcpClient, AcpLimits, RequestOutcome};
use agent_link::agent::RpcLaunch;
use agent_link::claude::{ClaudeSession, Failure, Limits, Outcome};
use agent_link::portable::EventKind;
use agent_link::rpc::RpcSpawnSpec;
use std::time::Instant;

#[cfg(feature = "tokio")]
#[tokio::test]
async fn tokio_example_matches_output_split_across_chunks() {
    use agent_link::{Event, EventStream, SessionId};
    use std::time::Duration;

    let (sender, receiver) = crossbeam_channel::bounded(3);
    let mut noisy_prefix = vec![b'x'; 16 * 1024];
    noisy_prefix.extend_from_slice(b"he");
    for (seq, bytes) in [noisy_prefix, b"l".to_vec(), b"lo\r\n".to_vec()]
        .into_iter()
        .enumerate()
    {
        sender
            .send(Event::Output {
                id: SessionId(1),
                seq: seq as u64,
                bytes,
            })
            .unwrap();
    }
    let mut events = EventStream::new(receiver).unwrap();
    // Keep the sender alive: matching output must finish without EOF.
    tokio_shell::wait_for_hello(&mut events, Duration::from_secs(5))
        .await
        .unwrap();
    drop(sender);
}

#[cfg(feature = "tokio")]
#[tokio::test]
async fn tokio_example_reports_exit_disconnection_and_deadline() {
    use agent_link::{Event, EventStream, SessionId};
    use std::time::Duration;

    let (sender, receiver) = crossbeam_channel::bounded(1);
    sender
        .send(Event::Exit {
            id: SessionId(1),
            status: Some(0),
        })
        .unwrap();
    let mut events = EventStream::new(receiver).unwrap();
    let error = tokio_shell::wait_for_hello(&mut events, Duration::from_secs(5))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("shell exited before output"));

    let (sender, receiver) = crossbeam_channel::bounded(1);
    drop(sender);
    let mut events = EventStream::new(receiver).unwrap();
    let error = tokio_shell::wait_for_hello(&mut events, Duration::from_secs(5))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("stream ended before output"));

    let (_sender, receiver) = crossbeam_channel::bounded(1);
    let mut events = EventStream::new(receiver).unwrap();
    let error = tokio_shell::wait_for_hello(&mut events, Duration::ZERO)
        .await
        .unwrap_err();
    assert!(
        error
            .downcast_ref::<tokio::time::error::Elapsed>()
            .is_some()
    );
}

fn peer_spec(home: &std::path::Path, protocol: &str, scene: &str) -> RpcSpawnSpec {
    let launch = RpcLaunch::new(
        common::fake_agent_path().to_str().unwrap(),
        &[protocol, scene],
    );
    isolated_spec(launch, home)
}

/// `launch` in `home`, through `/bin/sh`, with only the variables that it needs.
fn isolated_spec(launch: RpcLaunch, home: &std::path::Path) -> RpcSpawnSpec {
    let mut spec = RpcSpawnSpec::new(launch, home);
    spec.shell = Some("/bin/sh".into());
    spec.env.inherit = false;
    spec.env
        .set("HOME", home)
        .set("USERPROFILE", home)
        .set("PATH", std::env::var_os("PATH").unwrap_or_default());
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        spec.env.set("SystemRoot", root);
    }
    spec
}

#[test]
fn acp_example_drains_queued_text_even_when_ticket_is_already_complete() {
    let home = tempfile::tempdir().unwrap();
    let (client, events) = AcpClient::spawn(
        peer_spec(home.path(), "--acp-peer", "normal"),
        AcpLimits::default(),
    )
    .unwrap();
    let initialized = client
        .initialize("example-test", "1", common::deadline())
        .unwrap();
    assert!(matches!(
        initialized.wait_until(common::deadline()).as_deref(),
        Some(RequestOutcome::Response(_))
    ));
    let session = client
        .session_new(home.path().to_str().unwrap(), common::deadline())
        .unwrap();
    assert!(matches!(
        session.wait_until(common::deadline()).as_deref(),
        Some(RequestOutcome::Response(_))
    ));
    let prompt = client.prompt("hello", common::deadline()).unwrap();
    assert!(matches!(
        prompt.wait_until(common::deadline()).as_deref(),
        Some(RequestOutcome::Response(_))
    ));
    // Initialization and session events are still ahead of the answer in the queue.
    let mut output = Vec::new();
    acp_prompt::write_prompt(&events, &prompt, common::deadline(), &mut output).unwrap();
    assert_eq!(String::from_utf8(output).unwrap(), "hello");
    // A later update is outside this prompt's terminal boundary and is not consumed.
    let late = events.recv_until(common::deadline()).unwrap();
    assert!(matches!(&late.portable.kind, EventKind::Text { text, .. } if text == "late"));
}

#[test]
fn acp_example_reports_remote_error_without_waiting_for_turn_completed() {
    let home = tempfile::tempdir().unwrap();
    let (client, events) = AcpClient::spawn(
        peer_spec(home.path(), "--acp-peer", "remote-error"),
        AcpLimits::default(),
    )
    .unwrap();
    client
        .initialize("example-test", "1", common::deadline())
        .unwrap()
        .wait_until(common::deadline())
        .unwrap();
    client
        .session_new(home.path().to_str().unwrap(), common::deadline())
        .unwrap()
        .wait_until(common::deadline())
        .unwrap();
    let prompt = client.prompt("hello", common::deadline()).unwrap();
    let error = acp_prompt::write_prompt(&events, &prompt, common::deadline(), &mut Vec::new())
        .unwrap_err();
    assert!(error.to_string().contains("ACP prompt failed"));
    assert!(matches!(
        prompt.outcome().as_deref(),
        Some(RequestOutcome::RemoteError(_))
    ));
    assert!(
        client.failure().is_none(),
        "a remote error does not close the session"
    );
}

#[test]
fn claude_example_requires_a_successful_result() {
    for (scene, expected) in [
        ("silent", "timed out"),
        ("before-result-eof", "ended before a successful result"),
        ("failed-result", "did not succeed: Failed"),
        ("unknown-result", "did not succeed: Unknown"),
    ] {
        let home = tempfile::tempdir().unwrap();
        let (session, events) = ClaudeSession::spawn(
            peer_spec(home.path(), "--claude-peer", scene),
            Limits::default(),
            None,
        )
        .unwrap();
        assert!(matches!(
            session
                .initialize(common::deadline())
                .unwrap()
                .wait_until(common::deadline())
                .as_deref(),
            Some(Outcome::Response(_))
        ));
        let sent = session.send("hello", None, common::deadline()).unwrap();
        assert!(sent.wait_until(common::deadline()).is_some());
        let end = if scene == "silent" {
            Instant::now()
        } else {
            common::deadline()
        };
        let error =
            claude_session::write_turn(&session, &events, end, &mut Vec::new()).unwrap_err();
        assert!(error.to_string().contains(expected), "{scene}: {error}");
        if scene == "silent" {
            assert!(matches!(sent.outcome().as_deref(), Some(Outcome::Written)));
            assert!(session.snapshot().last_result.is_none());
        }
    }
}

#[test]
fn claude_example_keeps_successful_result_before_late_eof() {
    let home = tempfile::tempdir().unwrap();
    let (session, events) = ClaudeSession::spawn(
        peer_spec(home.path(), "--claude-peer", "eof"),
        Limits::default(),
        None,
    )
    .unwrap();
    session
        .initialize(common::deadline())
        .unwrap()
        .wait_until(common::deadline())
        .unwrap();
    session.send("hello", None, common::deadline()).unwrap();
    common::wait_until("EOF after the native result", || {
        session.failure() == Some(Failure::Eof)
    });
    let mut output = Vec::new();
    claude_session::write_turn(&session, &events, common::deadline(), &mut output).unwrap();
    assert!(
        String::from_utf8(output)
            .unwrap()
            .contains("Turn completed: Completed")
    );
    assert!(session.snapshot().last_result.is_some());
}

/// The built-in profile's own launch, with `extra` arguments, and the fake agent's session
/// peer as its program, playing `scene` (`tests/support/fake_agent/session_peer.rs`).
#[cfg(feature = "session")]
fn session_spec(
    home: &std::path::Path,
    profile: &str,
    scene: &str,
    extra: &[&str],
) -> agent_link::session::SessionSpec {
    use agent_link::agent::{ProfileRegistry, RpcLaunchOptions};
    use agent_link::session::{SessionSpec, profile_launch};

    let profile = ProfileRegistry::builtin().get(profile).unwrap();
    let options = RpcLaunchOptions::default()
        .with_launcher_override(common::fake_agent_path().to_str().unwrap());
    let (mut launch, protocol) = profile_launch(profile.as_ref(), &options).unwrap();
    launch.args.extend(extra.iter().map(|arg| arg.to_string()));
    let mut spec = isolated_spec(launch, home);
    spec.env.set("AGENT_LINK_TEST_SESSION", scene);
    SessionSpec::from_spawn(spec, protocol)
}

/// One built-in profile per native protocol, and the session that the peer reports.
#[cfg(feature = "session")]
const SESSION_PROFILES: [(&str, &str); 4] = [
    ("codex", "t"),
    ("opencode", "s"),
    ("claude", "provider-session"),
    ("pi", "pi-session"),
];

/// Runs the session example's whole turn against the peer: its output, or its error.
#[cfg(feature = "session")]
fn session_example(profile: &str, prompt: &str) -> Result<(String, Option<String>), String> {
    session_example_with(profile, prompt, &[])
}

/// [`session_example`] with `extra` arguments on the profile's launch.
#[cfg(feature = "session")]
fn session_example_with(
    profile: &str,
    prompt: &str,
    extra: &[&str],
) -> Result<(String, Option<String>), String> {
    let home = tempfile::tempdir().unwrap();
    let mut output = Vec::new();
    let spec = session_spec(home.path(), profile, "session", extra);
    let result = session_prompt::run(spec, prompt, &mut output);
    let output = String::from_utf8(output).unwrap();
    result
        .map(|id| (output, id))
        .map_err(|error| error.to_string())
}

/// Claude with partial messages, which the facade's own launch doesn't ask for.
#[cfg(feature = "session")]
const PARTIAL: &[&str] = &["--include-partial-messages"];

#[cfg(feature = "session")]
#[test]
fn session_example_prints_each_protocols_reply_through_one_code_path() {
    for (profile, known) in SESSION_PROFILES {
        let (output, id) = session_example(profile, "hello").unwrap();
        // Codex streams deltas then a snapshot, ACP deltas, Claude each message whole,
        // Pi each block's deltas then the block whole: each reply's text is printed once.
        let reply = output.split_once('\n').unwrap().1;
        assert_eq!(reply, "hi\nTurn completed\n", "{profile}: {output}");
        // A new Claude session reports its ID with its first turn.
        assert_eq!(id.as_deref(), Some(known), "{profile}");
    }
    let (output, _) = session_example_with("claude", "hello", PARTIAL).unwrap();
    assert_eq!(output, "Ready: ClaudeStreamJson\nhi\nTurn completed\n");
}

#[cfg(feature = "session")]
#[test]
fn session_example_prints_each_reply_item_once_on_its_own_line() {
    // Two items, streamed in pieces, with a tool call between them.
    for (profile, _) in SESSION_PROFILES {
        let (output, _) = session_example(profile, "story").unwrap();
        let reply = output.split_once('\n').unwrap().1;
        assert_eq!(
            reply, "Hello\nWorld\nTurn completed\n",
            "{profile}: {output}"
        );
    }
    for prompt in ["story", "blocks"] {
        let (output, _) = session_example_with("claude", prompt, PARTIAL).unwrap();
        assert_eq!(
            output, "Ready: ClaudeStreamJson\nHello\nWorld\nTurn completed\n",
            "{prompt}"
        );
    }
    // A snapshot that its deltas didn't lead up to starts the item again on a new line.
    let (output, _) = session_example("codex", "rewrite").unwrap();
    assert_eq!(
        output,
        "Ready: CodexAppServer\ndraft\nfinal\nTurn completed\n"
    );
}

#[cfg(feature = "session")]
#[test]
fn session_example_denies_approval_requests_visibly() {
    for (profile, _) in SESSION_PROFILES {
        let (output, _) = session_example(profile, "approve").unwrap();
        // The peer's text says which one-time decision it received. Pi asks with an
        // extension dialog instead, which the example cancels: never an approval.
        let expected = match profile {
            "pi" => "[cancelled an extension dialog]\ncancelled\nTurn completed\n",
            _ => "[denied an approval request]\ndenied\nTurn completed\n",
        };
        assert!(output.ends_with(expected), "{profile}: {output}");
    }
}

#[cfg(feature = "session")]
#[test]
fn session_example_times_out_with_a_completed_turn_still_in_the_queue() {
    use agent_link::session::{NativeSession, Session};
    let home = tempfile::tempdir().unwrap();
    let spec = session_spec(home.path(), "claude", "session", &[]);
    let (session, mut events) = Session::spawn(spec).unwrap();
    session
        .ready()
        .wait_until(common::deadline())
        .unwrap()
        .unwrap();
    session.send("hello", common::deadline()).unwrap();
    let NativeSession::Claude(claude) = session.native() else {
        unreachable!()
    };
    common::wait_until("the buffered turn result", || {
        claude.snapshot().last_result.is_some()
    });
    let mut output = Vec::new();
    let error = session_prompt::print_turn(
        &session,
        &mut events,
        std::time::Instant::now(),
        &mut output,
    )
    .unwrap_err();
    assert!(error.to_string().contains("turn timed out"), "{error}");
    assert!(output.is_empty());
}

#[cfg(feature = "session")]
#[test]
fn session_example_reports_unsuccessful_and_unfinished_turns() {
    for (profile, _) in SESSION_PROFILES {
        let error = session_example(profile, "reject").unwrap_err();
        // Codex and ACP refuse the turn; Claude ends it with an error result, and a Pi
        // refusal never shows that nothing happened.
        let expected = match profile {
            "claude" | "pi" => "status: Failed, rejected: false",
            _ => "status: Failed, rejected: true",
        };
        assert!(error.contains(expected), "{profile}: {error}");
        assert!(error.contains("do not automatically resend"), "{error}");

        // The agent exits mid-turn: no turn end, and the failure is reported.
        let error = session_example(profile, "exit").unwrap_err();
        assert!(
            error.contains("session ended before the turn did: agent connection reached EOF"),
            "{profile}: {error}"
        );
    }
    // A profile without a native protocol is refused before anything starts.
    let home = tempfile::tempdir().unwrap();
    let profile = agent_link::agent::ProfileRegistry::builtin()
        .get("cursor")
        .unwrap();
    let spec = agent_link::session::SessionSpec::from_profile(profile, home.path());
    let mut output = Vec::new();
    let error = session_prompt::run(spec, "hello", &mut output).unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<agent_link::session::SessionError>(),
            Some(agent_link::session::SessionError::Unsupported)
        ),
        "{error}"
    );
    assert!(output.is_empty());
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
}

#[cfg(feature = "session")]
#[test]
fn session_example_prints_only_the_root_threads_reply() {
    // The peer's Codex subagent says `child` on another thread, then the root says `root`.
    let (output, _) = session_example("codex", "subagent").unwrap();
    assert_eq!(output, "Ready: CodexAppServer\nroot\nTurn completed\n");
}

#[cfg(feature = "session")]
#[test]
fn session_example_prints_a_snapshot_only_where_its_deltas_left_off() {
    // Codex repeats the streamed `hi` as its item's snapshot, then sends an item `whole`
    // only as a snapshot. Each text is printed once, each item on its own line.
    let (output, _) = session_example("codex", "snapshot").unwrap();
    assert_eq!(output, "Ready: CodexAppServer\nhi\nwhole\nTurn completed\n");
}

#[cfg(unix)]
#[test]
fn recovery_example_uses_the_captured_display_fence_and_preserves_loss() {
    use agent_link::SessionLogConfig;
    use agent_link::transcript::Origin;

    for log in [SessionLogConfig::default(), SessionLogConfig::Off] {
        let home = tempfile::tempdir().unwrap();
        let mut spec = common::sh_spec(home.path());
        spec.log = log;
        let (term, events) = common::spawn(spec).unwrap();
        drop(events);
        term.write(b"echo before-$((40+2))\n").unwrap();
        common::screen_contains(&term, "before-42", common::SHELL_START_WAIT);
        let (recovery, receiver) = term.attach_recovery(None).unwrap();
        drop(receiver);
        term.write(b"echo after-$((40+3))\n").unwrap();
        common::screen_contains(&term, "after-43", common::SHELL_START_WAIT);

        let projected = pty_recovery_observers::project_recovery(&recovery).unwrap();
        assert_eq!(projected.incomplete, !recovery.gaps.is_empty());
        let message = projected.messages.first().unwrap();
        assert!(message.text.contains("before-42"));
        assert!(
            !message.text.contains("after-43"),
            "later output cannot move a captured display"
        );
        let Origin::Screen(span) = &message.origin else {
            panic!("screen provenance")
        };
        assert_eq!(span.generation, recovery.boundary.session);
        assert_eq!(span.start, 0);
        assert_eq!(span.end, recovery.boundary.offset);
        assert_eq!(span.first_seq, 0);
        assert_eq!(span.last_seq + 1, recovery.next_output_seq);
    }
}
