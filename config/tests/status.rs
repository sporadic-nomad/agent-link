//! Coordinator contracts. The fake runner stops at action boundaries.
mod common;

use agent_link::probe::{ModelList, ModelProbeError, SignInMethod};
use agent_link_config::*;
use common::repository::MemoryRepository;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(8);
fn id(name: &str) -> InstanceId {
    InstanceId::new(name).unwrap()
}
fn available() -> CheckEvidence {
    CheckEvidence {
        program: ProgramState::Available,
        signed_in: None,
        method: SignInMethod::Unknown,
        cli_version: Some("2.0.0".into()),
        blocked: None,
        program_key: Some("fixture-path".into()),
        // Any file that stays the same during the test.
        checked_program: ProgramIdentity::of(&std::env::current_exe().unwrap()),
        ..Default::default()
    }
}
struct StatusReply(mpsc::Sender<Result<CheckEvidence, CheckFailure>>);
impl StatusReply {
    fn send(self, evidence: CheckEvidence) -> Result<(), ()> {
        self.0.send(Ok(evidence)).map_err(|_| ())
    }
}
enum Call {
    Status(InstanceId, bool, StatusReply),
    Models(
        InstanceId,
        Duration,
        mpsc::Sender<Result<ModelList, ModelProbeError>>,
    ),
    /// A new account's version check, for this driver.
    Version(String, mpsc::Sender<Option<String>>),
}
fn other_models(calls: &mpsc::Receiver<Call>) -> mpsc::Sender<Result<ModelList, ModelProbeError>> {
    let Call::Models(_, _, answer) = calls.recv_timeout(WAIT).unwrap() else {
        panic!("expected lookup")
    };
    answer
}

struct Runner(mpsc::Sender<Call>);
impl CheckRunner for Runner {
    fn status(
        &self,
        launch: &ResolvedLaunch,
        version_only: bool,
        _: &dyn Fn() -> bool,
    ) -> Result<CheckEvidence, CheckFailure> {
        let (tx, rx) = mpsc::channel();
        self.0
            .send(Call::Status(
                launch.record().instance_id.clone(),
                version_only,
                StatusReply(tx),
            ))
            .unwrap();
        rx.recv_timeout(WAIT).unwrap()
    }
    fn models(
        &self,
        launch: &ResolvedLaunch,
        _: &str,
        budget: Duration,
        _: &dyn Fn() -> bool,
    ) -> Result<ModelList, LookupFailure> {
        let (tx, rx) = mpsc::channel();
        assert!(
            !matches!(launch.account_decision(), Some(AccountDecision::Blocked(_))),
            "model action was given a blocked account"
        );
        // The version that admitted an extra account only counts for its own file.
        assert!(
            launch.account_decision().is_none() || launch.checked_program().is_some(),
            "model action was given an extra account without its checked program"
        );
        self.0
            .send(Call::Models(
                launch.record().instance_id.clone(),
                budget,
                tx,
            ))
            .unwrap();
        rx.recv_timeout(WAIT).unwrap().map_err(Into::into)
    }
    fn new_account_version(&self, driver_id: &str) -> Option<String> {
        let (tx, rx) = mpsc::channel();
        self.0.send(Call::Version(driver_id.into(), tx)).unwrap();
        // A dropped reply panics here, as a runner can.
        rx.recv_timeout(WAIT).unwrap()
    }
}
struct Fixture {
    repo: Arc<MemoryRepository>,
    store: SettingsStore,
    settings: AgentSettings,
    calls: mpsc::Receiver<Call>,
    notices: mpsc::Receiver<CheckChange>,
    clock: Arc<Mutex<Instant>>,
    coordinator: Arc<StatusCoordinator>,
}
impl Fixture {
    fn new(enabled: &[&str]) -> Self {
        let drivers = DriverRegistry::builtin();
        let host = Host::new(
            HostConfig::new(
                vec![],
                std::env::temp_dir().join("fixture-accounts"),
                SecretBackendConfig::OsKeychain {
                    service: "fixture".into(),
                },
            ),
            drivers,
        )
        .unwrap();
        let mut settings = AgentSettings::new(host.drivers());
        for (id, instance) in &mut settings.instances {
            instance.enabled = enabled.contains(&id.as_str());
        }
        let repo = MemoryRepository::with_row(1, serde_json::to_string(&settings).unwrap());
        let store = SettingsStore::new(host, repo.clone());
        let (tx, calls) = mpsc::channel();
        let (notify, notices) = mpsc::channel();
        let clock = Arc::new(Mutex::new(Instant::now()));
        let clock2 = clock.clone();
        let coordinator = Arc::new(
            StatusCoordinator::with_runner(
                store.clone(),
                Arc::new(Runner(tx)),
                move || *clock2.lock().unwrap(),
                move |change| {
                    let _ = notify.send(change);
                },
            )
            .unwrap(),
        );
        Self {
            repo,
            store,
            settings,
            calls,
            notices,
            clock,
            coordinator,
        }
    }
    fn status(&self) -> StatusReply {
        match self.calls.recv_timeout(WAIT).unwrap() {
            Call::Status(which, false, tx) => {
                assert_eq!(which, id("pi"));
                tx
            }
            _ => panic!("expected full status"),
        }
    }
    fn models(&self) -> mpsc::Sender<Result<ModelList, ModelProbeError>> {
        match self.calls.recv_timeout(WAIT).unwrap() {
            Call::Models(which, budget, tx) => {
                assert_eq!(which, id("pi"));
                assert_eq!(budget, Duration::from_secs(30));
                tx
            }
            _ => panic!("expected models"),
        }
    }
    fn notice(&self, expected: CheckChange) {
        assert_eq!(self.notices.recv_timeout(WAIT).unwrap(), expected)
    }
    fn save(&self, revision: u64) {
        self.repo
            .put(revision, serde_json::to_string(&self.settings).unwrap())
    }
}

#[test]
fn explicit_start_coalesces_status_and_launch_does_not_wait_for_models() {
    let f = Fixture::new(&["pi"]);
    f.coordinator.settings_changed().unwrap();
    assert!(f.calls.try_recv().is_err());
    f.coordinator.start().unwrap();
    let status = f.status();
    for _ in 0..250 {
        f.coordinator.refresh(&id("pi")).unwrap();
    }
    status.send(available()).unwrap();
    f.notice(CheckChange::Status(id("pi")));
    let models = f.models();
    assert!(f.coordinator.before_launch(&id("pi")).is_ok());
    models.send(Err(ModelProbeError::NoModels)).unwrap();
    f.notice(CheckChange::Models(id("pi")));
    assert_eq!(
        f.repo.load_model_cache(&id("pi")).unwrap().unwrap().result,
        Err(ModelProbeError::NoModels)
    );
    assert!(f.calls.try_recv().is_err());
}

#[test]
fn old_results_and_manual_refresh_while_lookup_runs() {
    let mut f = Fixture::new(&["pi"]);
    f.coordinator.refresh(&id("pi")).unwrap();
    let stale = f.status();
    f.settings.instances.get_mut(&id("pi")).unwrap().program = Some("replacement".into());
    f.save(2);
    stale.send(available()).unwrap();
    f.status().send(available()).unwrap();
    f.notice(CheckChange::Status(id("pi")));
    let models = f.models();
    f.coordinator.refresh(&id("pi")).unwrap();
    let manual = f.status();
    models.send(Err(ModelProbeError::Failed)).unwrap();
    f.notice(CheckChange::Models(id("pi")));
    manual.send(available()).unwrap();
    f.notice(CheckChange::Status(id("pi")));
    f.coordinator.wait_idle(WAIT).unwrap();
    assert!(f.calls.try_recv().is_err());
    f.settings
        .instances
        .get_mut(&id("pi"))
        .unwrap()
        .display_name = Some("renamed".into());
    f.save(3);
    f.coordinator.settings_changed().unwrap();
    assert!(f.coordinator.before_launch(&id("pi")).is_ok());
    assert!(f.calls.try_recv().is_err());
}

#[test]
fn sign_in_fences_late_checks_and_failed_exit_only_checks_status() {
    let f = Fixture::new(&["pi"]);
    f.coordinator.start().unwrap();
    let older = f.status();
    let login = f.coordinator.sign_in(&id("pi")).unwrap();
    f.coordinator.sign_in_exited(login, Some(0)).unwrap();
    let newer = f.status();
    older.send(available()).unwrap();
    newer
        .send(CheckEvidence {
            signed_in: None,
            ..available()
        })
        .unwrap();
    f.notice(CheckChange::Status(id("pi")));
    f.models().send(Err(ModelProbeError::Unreadable)).unwrap();
    f.notice(CheckChange::Models(id("pi")));
    let login = f.coordinator.sign_in(&id("pi")).unwrap();
    f.coordinator.sign_in_exited(login, None).unwrap();
    f.status().send(available()).unwrap();
    f.notice(CheckChange::Status(id("pi")));
    f.coordinator.wait_idle(WAIT).unwrap();
    assert!(f.calls.try_recv().is_err());
}

fn launch_async(
    c: &Arc<StatusCoordinator>,
    which: InstanceId,
) -> mpsc::Receiver<Result<CheckedStatus, CheckFailure>> {
    let (tx, rx) = mpsc::channel();
    let c = c.clone();
    std::thread::spawn(move || {
        let _ = tx.send(c.before_launch(&which));
    });
    rx
}

#[test]
fn freshness_missing_unknown_and_blocking_rechecks_observe_only_the_new_answer() {
    let f = Fixture::new(&["pi"]);
    f.coordinator.start().unwrap();
    f.status().send(available()).unwrap();
    f.models().send(Err(ModelProbeError::Failed)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    *f.clock.lock().unwrap() += Duration::from_secs(30);
    assert!(f.coordinator.before_launch(&id("pi")).is_ok());
    *f.clock.lock().unwrap() += Duration::from_millis(1);
    let launch = launch_async(&f.coordinator, id("pi"));
    f.status()
        .send(CheckEvidence {
            program: ProgramState::Missing,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        launch.recv_timeout(WAIT).unwrap().unwrap_err(),
        CheckFailure::MissingProgram
    );
    for failure in [
        ProgramState::CannotStart,
        ProgramState::Unknown,
        ProgramState::LookupFailed,
    ] {
        let launch = launch_async(&f.coordinator, id("pi"));
        f.status()
            .send(CheckEvidence {
                program: failure,
                ..Default::default()
            })
            .unwrap();
        let reply = launch.recv_timeout(WAIT).unwrap();
        if failure == ProgramState::CannotStart {
            assert_eq!(reply.unwrap_err(), CheckFailure::CannotStart)
        } else {
            assert!(reply.is_ok())
        }
    }
    let launch = launch_async(&f.coordinator, id("pi"));
    f.status()
        .send(CheckEvidence {
            signed_in: Some(false),
            ..available()
        })
        .unwrap();
    assert!(
        launch.recv_timeout(WAIT).unwrap().is_ok(),
        "main account can use other credentials"
    );
    f.coordinator.wait_idle(WAIT).unwrap();
    assert!(f.calls.try_recv().is_err());
}

#[test]
fn timeout_is_measured_after_admission_and_another_engine_reuses_the_saved_failure() {
    let f = Fixture::new(&["pi"]);
    let (tx, calls) = mpsc::channel();
    let second =
        StatusCoordinator::with_runner(f.store.clone(), Arc::new(Runner(tx)), Instant::now, |_| {})
            .unwrap();
    second.start().unwrap();
    let Call::Status(_, _, second_status) = calls.recv_timeout(WAIT).unwrap() else {
        panic!("expected status")
    };
    f.coordinator.start().unwrap();
    *f.clock.lock().unwrap() += Duration::from_secs(90);
    f.status().send(available()).unwrap();
    let models = f.models();
    *f.clock.lock().unwrap() += Duration::from_secs(31);
    models.send(Err(ModelProbeError::Unreadable)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    let row = f.repo.load_model_cache(&id("pi")).unwrap().unwrap();
    assert_eq!(row.result, Err(ModelProbeError::TimedOut));
    second_status.send(available()).unwrap();
    second.wait_idle(WAIT).unwrap();
    assert!(calls.try_recv().is_err());
    // Age alone triggers a status check. A new version triggers another lookup.
    let launch = launch_async(&f.coordinator, id("pi"));
    f.status()
        .send(CheckEvidence {
            cli_version: Some("3.0.0".into()),
            ..available()
        })
        .unwrap();
    assert!(launch.recv_timeout(WAIT).unwrap().is_ok());
    f.models().send(Err(ModelProbeError::Failed)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    let new = f.repo.load_model_cache(&id("pi")).unwrap().unwrap();
    assert_ne!(row.fingerprint, new.fingerprint);
    assert_eq!(new.result, Err(ModelProbeError::Failed));
}

#[test]
fn settings_change_during_lookup_replaces_the_work_and_locking_discards_it() {
    let mut f = Fixture::new(&["pi"]);
    f.coordinator.start().unwrap();
    f.status().send(available()).unwrap();
    let old = f.models();
    f.settings.instances.get_mut(&id("pi")).unwrap().extra_args = Some("--fixture".into());
    f.save(2);
    old.send(Err(ModelProbeError::Failed)).unwrap();
    f.status().send(available()).unwrap();
    let latest = f.models();
    assert!(f.repo.load_model_cache(&id("pi")).unwrap().is_none());
    f.repo.put(3, "{}");
    latest.send(Err(ModelProbeError::NoModels)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    assert!(f.repo.load_model_cache(&id("pi")).unwrap().is_none());
    assert_eq!(
        f.coordinator.refresh(&id("pi")),
        Err(CheckFailure::Settings)
    );
    assert_eq!(
        f.notices.try_iter().collect::<Vec<_>>(),
        vec![CheckChange::Status(id("pi")), CheckChange::Status(id("pi"))]
    );
}

#[test]
fn cancelled_exit_replaces_status_and_preserves_a_pending_lookup() {
    let f = Fixture::new(&["pi"]);
    let first = f.coordinator.sign_in(&id("pi")).unwrap();
    let second = f.coordinator.sign_in(&id("pi")).unwrap();
    f.coordinator.refresh(&id("pi")).unwrap();
    let initial = f.status();
    f.coordinator.sign_in_exited(first, Some(0)).unwrap();
    let older = f.status();
    f.coordinator.sign_in_exited(second, Some(2)).unwrap();
    let latest = f.status();
    latest.send(available()).unwrap();
    older.send(available()).unwrap();
    initial.send(available()).unwrap();
    f.models().send(Err(ModelProbeError::NoModels)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    assert_eq!(
        f.notices.try_iter().collect::<Vec<_>>(),
        vec![CheckChange::Status(id("pi")), CheckChange::Models(id("pi"))]
    );
    assert!(f.calls.try_recv().is_err());
}

#[test]
fn status_and_models_share_three_workers_and_shutdown_releases_launch_waiters() {
    let f = Fixture::new(&["pi", "claude", "codex", "opencode", "cursor", "antigravity"]);
    f.coordinator.refresh(&id("pi")).unwrap();
    f.status().send(available()).unwrap();
    let lookup = f.models();
    f.coordinator.start().unwrap();
    let mut checks = vec![];
    for _ in 0..2 {
        let Call::Status(which, _, tx) = f.calls.recv_timeout(WAIT).unwrap() else {
            panic!("expected check")
        };
        checks.push((which, tx));
    }
    // More admissions than the document limit cannot create more queues for this ID.
    for _ in 0..120 {
        f.coordinator.refresh(&id("pi")).unwrap();
    }
    let launch = launch_async(&f.coordinator, checks[0].0.clone());
    assert!(matches!(
        f.calls.recv_timeout(Duration::from_millis(50)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    f.coordinator.shutdown();
    assert_eq!(
        launch.recv_timeout(WAIT).unwrap().unwrap_err(),
        CheckFailure::Stopped
    );
    lookup.send(Err(ModelProbeError::Failed)).unwrap();
    for (_, tx) in checks {
        tx.send(available()).unwrap();
    }
    assert!(f.repo.load_model_cache(&id("pi")).unwrap().is_none());
    assert_eq!(
        f.notices.try_iter().collect::<Vec<_>>(),
        vec![CheckChange::Status(id("pi"))]
    );
}

#[test]
fn disabled_and_removed_instances_retire_work_and_presentation_changes_do_not_schedule_it() {
    let mut f = Fixture::new(&["pi"]);
    f.coordinator.refresh(&id("pi")).unwrap();
    let old = f.status();
    let initial = f.settings.clone();
    f.settings.instances.get_mut(&id("pi")).unwrap().enabled = false;
    f.save(2);
    let diff = reconcile_with_drivers(&initial, &f.settings, f.store.host().drivers());
    assert!(diff.launches.contains(&id("pi")) && diff.checks.is_empty());
    assert_eq!(
        f.coordinator.refresh(&id("pi")),
        Err(CheckFailure::Unavailable)
    );
    old.send(available()).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    assert!(f.notices.try_recv().is_err() && f.calls.try_recv().is_err());
    let mut renamed = initial.clone();
    renamed.instances.get_mut(&id("pi")).unwrap().accent_color = Some("#123456".into());
    let diff = reconcile_with_drivers(&initial, &renamed, f.store.host().drivers());
    assert!(
        diff.presentation.contains(&id("pi")) && diff.launches.is_empty() && diff.checks.is_empty()
    );
}

#[cfg(unix)]
#[path = "status/production.rs"]
mod production;

#[test]
fn racing_model_writes_preserve_the_other_engines_completed_result() {
    let f = Fixture::new(&["pi"]);
    f.coordinator.start().unwrap();
    f.status().send(available()).unwrap();
    let older = f.models();
    let (tx, calls) = mpsc::channel();
    let other =
        StatusCoordinator::with_runner(f.store.clone(), Arc::new(Runner(tx)), Instant::now, |_| {})
            .unwrap();
    other.refresh(&id("pi")).unwrap();
    let Call::Status(_, _, answer) = calls.recv_timeout(WAIT).unwrap() else {
        panic!("expected status")
    };
    answer.send(available()).unwrap();
    let Call::Models(_, _, list) = calls.recv_timeout(WAIT).unwrap() else {
        panic!("expected lookup")
    };
    list.send(Err(ModelProbeError::NoModels)).unwrap();
    other.wait_idle(WAIT).unwrap();
    older.send(Err(ModelProbeError::TimedOut)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    assert_eq!(
        f.repo.load_model_cache(&id("pi")).unwrap().unwrap().result,
        Err(ModelProbeError::NoModels)
    );
    assert!(f.calls.try_recv().is_err() && calls.try_recv().is_err());
}

#[test]
fn a_new_manual_request_after_completion_replaces_a_saved_failure() {
    let f = Fixture::new(&["pi"]);
    for error in [ModelProbeError::Unreadable, ModelProbeError::NoModels] {
        f.coordinator.refresh(&id("pi")).unwrap();
        f.status().send(available()).unwrap();
        f.models().send(Err(error)).unwrap();
        f.coordinator.wait_idle(WAIT).unwrap();
        assert_eq!(
            f.repo.load_model_cache(&id("pi")).unwrap().unwrap().result,
            Err(error)
        );
        assert_eq!(
            f.notices.try_iter().collect::<Vec<_>>(),
            vec![CheckChange::Status(id("pi")), CheckChange::Models(id("pi"))]
        );
    }
}

#[test]
fn notification_can_read_the_published_status_on_the_same_coordinator() {
    let f = Fixture::new(&["pi"]);
    let owner = Arc::new(std::sync::OnceLock::<std::sync::Weak<StatusCoordinator>>::new());
    let weak = owner.clone();
    let (tx, calls) = mpsc::channel();
    let (done, read) = mpsc::channel();
    let coordinator = Arc::new(
        StatusCoordinator::with_runner(
            f.store.clone(),
            Arc::new(Runner(tx)),
            Instant::now,
            move |change| {
                if let CheckChange::Status(which) = change {
                    let c = weak.get().unwrap().upgrade().unwrap();
                    let status = c.status(&which).unwrap().unwrap();
                    done.send(status.launch_block).unwrap();
                }
            },
        )
        .unwrap(),
    );
    owner.set(Arc::downgrade(&coordinator)).unwrap();
    coordinator.start().unwrap();
    let Call::Status(_, _, answer) = calls.recv_timeout(WAIT).unwrap() else {
        panic!("expected status")
    };
    answer
        .send(CheckEvidence {
            program: ProgramState::Missing,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        read.recv_timeout(WAIT).unwrap(),
        Some(CheckFailure::MissingProgram)
    );
    coordinator.wait_idle(WAIT).unwrap();
    assert!(calls.try_recv().is_err());
}

#[test]
fn queued_lookup_reads_the_other_engines_result_immediately_before_starting() {
    let f = Fixture::new(&["pi"]);
    let (entered, waiting) = mpsc::channel();
    let (resume, release) = mpsc::channel();
    f.repo.before_cache_read(move || {
        entered.send(()).unwrap();
        release.recv_timeout(WAIT).unwrap();
    });
    f.coordinator.start().unwrap();
    f.status().send(available()).unwrap();
    waiting.recv_timeout(WAIT).unwrap();
    let (tx, calls) = mpsc::channel();
    let other =
        StatusCoordinator::with_runner(f.store.clone(), Arc::new(Runner(tx)), Instant::now, |_| {})
            .unwrap();
    other.start().unwrap();
    let Call::Status(_, _, answer) = calls.recv_timeout(WAIT).unwrap() else {
        panic!("expected status")
    };
    answer.send(available()).unwrap();
    let Call::Models(_, _, list) = calls.recv_timeout(WAIT).unwrap() else {
        panic!("expected models")
    };
    list.send(Err(ModelProbeError::Failed)).unwrap();
    other.wait_idle(WAIT).unwrap();
    resume.send(()).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    assert!(f.calls.try_recv().is_err());
    assert_eq!(
        f.notices.try_iter().collect::<Vec<_>>(),
        vec![CheckChange::Status(id("pi")), CheckChange::Models(id("pi"))]
    );
    assert_eq!(
        f.repo.load_model_cache(&id("pi")).unwrap().unwrap().result,
        Err(ModelProbeError::Failed)
    );
}

#[test]
fn settings_saved_inside_the_model_commit_fence_out_the_old_result() {
    let mut f = Fixture::new(&["pi"]);
    f.coordinator.start().unwrap();
    f.status().send(available()).unwrap();
    let models = f.models();
    let repo = f.repo.clone();
    f.settings.instances.get_mut(&id("pi")).unwrap().enabled = false;
    let disabled = serde_json::to_string(&f.settings).unwrap();
    f.repo.before_cache_write(move || repo.put(2, disabled));
    models.send(Err(ModelProbeError::Failed)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    assert!(f.repo.load_model_cache(&id("pi")).unwrap().is_none());
    assert_eq!(
        f.notices.try_iter().collect::<Vec<_>>(),
        vec![CheckChange::Status(id("pi"))]
    );
    assert_eq!(
        f.coordinator.before_launch(&id("pi")).unwrap_err(),
        CheckFailure::Unavailable
    );
}

#[path = "status/recovery.rs"]
mod recovery;

#[path = "status/new_account.rs"]
mod new_account;
