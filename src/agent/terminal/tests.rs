//! Admission limits, ticket order and unwind safety on a terminal without controller
//! threads.

use std::sync::{Arc, Mutex};

use crossbeam_channel::{Receiver, bounded};

use super::{AgentSpec, AgentState, AgentTerminal};
use crate::agent::controller::{Job, MessageJob};
use crate::agent::state::{Config, Controller};
use crate::agent::{
    AbortReason, AgentLimits, AgentProfile, DeliveryOutcome, Dialog, ForegroundPolicy, SendOptions,
    ShellKind, Timing, TrustPolicy,
};
use crate::{Error, Event, PtySize, SpawnSpec, Terminal};

struct Profile;
impl AgentProfile for Profile {
    fn id(&self) -> &str {
        "agent-link-limit-test"
    }
    fn dialog(&self, _: &str) -> Option<Dialog> {
        None
    }
    fn input_ready(&self, _: &str) -> bool {
        false
    }
    fn reset_command(&self) -> Option<&'static str> {
        Some("/new")
    }
}

// No controller threads: jobs remain queued until the test disposes the terminal.
fn paused(limits: AgentLimits) -> (AgentTerminal, Receiver<Event>) {
    let _lock = crate::pty::test_spawn_lock();
    let (term, events) = Terminal::spawn(SpawnSpec::direct(
        "/bin/sleep",
        ["60"],
        std::env::temp_dir(),
        PtySize { rows: 24, cols: 80 },
    ))
    .unwrap();
    let (tx, _rx) = bounded(1);
    let cfg = Config {
        id: term.id(),
        profile: Some(Arc::new(Profile)),
        profile_id: "limit-test".into(),
        launch_line: Some("echo should-not-launch\n".into()),
        has_model_choice: false,
        reset_command: Some("/new"),
        shell: ShellKind::Posix,
        trust: TrustPolicy::default(),
        timing: Timing::default(),
        limits,
        foreground_policy: ForegroundPolicy::default(),
        trace: false,
        identity: crate::TerminalIdentity::default(),
    };
    let ctl = Arc::new(Controller::new(cfg, term.handle(), tx));
    (
        AgentTerminal {
            term,
            ctl,
            turns: None,
            #[cfg(feature = "turns")]
            ambient: Arc::new(crate::agent::turns::ambient::Base {
                cwd: std::env::temp_dir(),
                env: crate::env::EnvPolicy::default(),
                direct: false,
                child: None,
                spawned_at: std::time::SystemTime::now(),
                endpoint: None,
            }),
            queueing: Mutex::new(()),
            #[cfg(feature = "tools")]
            _tools: None,
        },
        events,
    )
}

#[test]
fn raw_size_refusal_precedes_sanitizing_and_launch_and_has_no_event() {
    let (term, events) = paused(AgentLimits {
        max_message_bytes: 3,
        max_pending_bytes: 8,
        max_pending_jobs: 2,
    });
    // Sanitizing the send first would make it empty. The profile's /new command
    // exceeds the per-message cap on its own, including as the first leg.
    for ticket in [
        term.send("\x03\x03\x03\x03\x03", SendOptions::default()),
        term.reset(),
        term.reset_and_send("x", SendOptions::default()),
    ] {
        assert_eq!(
            ticket.try_outcome(),
            Some(DeliveryOutcome::Aborted(AbortReason::InputTooLarge))
        );
    }
    assert_eq!(term.state(), AgentState::ShellOnly);
    assert!(term.ctl.read(|st| st.jobs.is_empty()));
    assert!(events.is_empty());
}

#[test]
fn composite_bytes_and_job_count_are_reserved_before_queueing() {
    let (term, _events) = paused(AgentLimits {
        max_message_bytes: 4,
        max_pending_bytes: 8,
        max_pending_jobs: 2,
    });
    let accepted = term.reset_and_send("text", SendOptions::default());
    assert!(accepted.try_outcome().is_none());
    assert_eq!(term.ctl.read(|st| st.jobs.len()), 1);
    for _ in 0..10_000 {
        let rejected = term.send("x", SendOptions::default());
        assert_eq!(
            rejected.try_outcome(),
            Some(DeliveryOutcome::Aborted(AbortReason::QueueFull))
        );
    }
    // Empty jobs consume a slot too, despite having no bytes.
    let empty = term.send("", SendOptions::default());
    assert!(empty.try_outcome().is_none());
    assert_eq!(
        term.send("", SendOptions::default()).try_outcome(),
        Some(DeliveryOutcome::Aborted(AbortReason::QueueFull))
    );
    assert_eq!(term.ctl.read(|st| st.jobs.len()), 2);
    drop(term);
    assert_eq!(
        accepted.try_outcome(),
        Some(DeliveryOutcome::Aborted(AbortReason::Disposed))
    );
    assert_eq!(
        empty.try_outcome(),
        Some(DeliveryOutcome::Aborted(AbortReason::Disposed))
    );
}

#[test]
fn concurrent_sends_keep_ticket_and_queue_order_through_construction() {
    let (term, _events) = paused(AgentLimits::default());
    let (entered_tx, entered_rx) = bounded(1);
    let (release_tx, release_rx) = bounded(1);
    let (second_tx, second_rx) = bounded(1);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            term.queue(1, 1, |id, resolver| {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                (
                    Job::Message {
                        job: MessageJob::new(id, "a", SendOptions::default()),
                        resolver,
                    },
                    false,
                )
            })
        });
        entered_rx.recv().unwrap();
        let second = scope.spawn(|| {
            let ticket = term.send("b", SendOptions::default());
            second_tx.send(()).unwrap();
            ticket
        });
        let overtook = second_rx
            .recv_timeout(std::time::Duration::from_millis(30))
            .is_ok();
        release_tx.send(()).unwrap();
        let first = first.join().unwrap();
        let second = second.join().unwrap();
        assert!(
            !overtook,
            "later send overtook construction of the earlier ticket"
        );
        assert!(first.id() < second.id());
        assert_eq!(
            term.ctl
                .read(|st| st.jobs.iter().filter_map(Job::ticket).collect::<Vec<_>>()),
            vec![first.id(), second.id()]
        );
    });
}

#[test]
fn construction_unwind_releases_admission_and_shutdown_resolves_it() {
    let (term, _events) = paused(AgentLimits {
        max_pending_jobs: 1,
        ..AgentLimits::default()
    });
    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        term.queue(1, 1, |_, _| panic!("construction failed"))
    }));
    assert!(unwind.is_err());
    // A cancellation during construction resolves the registered ticket; it cannot
    // enqueue a job after disposal. Public kill_async consumes self, but internal
    // controller shutdown is safe at this boundary too.
    let ticket = term.queue(1, 1, |id, resolver| {
        term.ctl.dispose();
        (
            Job::Message {
                job: MessageJob::new(id, "a", SendOptions::default()),
                resolver,
            },
            false,
        )
    });
    assert_eq!(
        ticket.try_outcome(),
        Some(DeliveryOutcome::Aborted(AbortReason::Disposed))
    );
    assert!(term.ctl.read(|st| st.jobs.is_empty()));
}

#[test]
fn invalid_limits_are_refused_before_profile_or_child_launch() {
    for limits in [
        AgentLimits {
            max_pending_jobs: usize::MAX,
            ..AgentLimits::default()
        },
        AgentLimits {
            max_message_bytes: usize::MAX,
            max_pending_bytes: usize::MAX,
            ..AgentLimits::default()
        },
        AgentLimits {
            max_pending_bytes: 1,
            ..AgentLimits::default()
        },
        AgentLimits {
            max_pending_jobs: 0,
            ..AgentLimits::default()
        },
    ] {
        let spec = SpawnSpec::direct(
            "/nonexistent-agent-link-limit-test",
            [] as [&str; 0],
            std::env::temp_dir(),
            PtySize { rows: 24, cols: 80 },
        );
        assert!(matches!(
            AgentTerminal::spawn(
                spec,
                AgentSpec {
                    limits,
                    ..AgentSpec::default()
                }
            ),
            Err(Error::InvalidInput(_))
        ));
    }
}

#[cfg(any(feature = "tools", feature = "turns"))]
#[test]
fn direct_launch_plan_inherits_env_and_rejects_non_utf8_argv() {
    use std::ffi::{OsStr, OsString};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use crate::agent::{LaunchPlan, Permissions};

    struct EnvProfile;
    impl AgentProfile for EnvProfile {
        fn id(&self) -> &str {
            "direct-plan-test"
        }
        fn dialog(&self, _: &str) -> Option<Dialog> {
            None
        }
        fn input_ready(&self, _: &str) -> bool {
            false
        }
        fn launch(&self, _: &Permissions, _: &TrustPolicy, _: &Path, _: ShellKind) -> LaunchPlan {
            let mut plan = LaunchPlan::new("profile-prog");
            plan.args = vec!["--profile-flag".into()];
            plan.env = vec![("FORCED".into(), "1".into())];
            plan.env_defaults = vec![("DEFAULTED".into(), "2".into())];
            plan
        }
    }

    let profile = EnvProfile;
    let agent = AgentSpec::default();
    let cwd = std::env::temp_dir();

    let plan = agent
        .direct_launch_plan(
            &profile,
            Path::new("/usr/bin/custom"),
            &[OsString::from("--host-arg")],
            &cwd,
            ShellKind::Posix,
        )
        .unwrap();
    assert_eq!(plan.program, "/usr/bin/custom");
    assert_eq!(plan.args, vec!["--host-arg"]);
    assert_eq!(plan.env, vec![("FORCED".into(), "1".into())]);
    assert_eq!(plan.env_defaults, vec![("DEFAULTED".into(), "2".into())]);

    let bad = OsStr::from_bytes(b"bad\xff");
    assert!(matches!(
        agent.direct_launch_plan(&profile, Path::new(bad), &[], &cwd, ShellKind::Posix),
        Err(Error::InvalidInput(_))
    ));
    assert!(matches!(
        agent.direct_launch_plan(
            &profile,
            Path::new("/usr/bin/custom"),
            &[bad.to_os_string()],
            &cwd,
            ShellKind::Posix,
        ),
        Err(Error::InvalidInput(_))
    ));
}
