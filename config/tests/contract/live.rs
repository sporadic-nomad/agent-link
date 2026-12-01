//! Snapshot versions, and reading the settings and checks together. Checks use a fake
//! runner, and every wait has a limit.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};
use std::time::{Duration, Instant};

use super::common::repository::MemoryRepository;
use super::examples::*;
use agent_link::probe::ModelList;
use agent_link_config::*;
use serde_json::json;

const WAIT: Duration = Duration::from_secs(8);

fn publish(
    publisher: &SnapshotPublisher,
    host: &Host,
    observed: ObservedSettings,
) -> SnapshotVersion {
    let read = || Ok::<_, Infallible>(observed);
    publisher.publish(host, read).unwrap().version().clone()
}

#[test]
fn only_a_different_snapshot_gets_a_new_seq() {
    let host = robot_host();
    let publisher = SnapshotPublisher::new().unwrap();
    let settings = || AgentSettings::new(host.drivers());
    let checked_robot = || checked(Ok(evidence("2.0.0")));
    let with = |check| ready(settings()).with_instance(id("robot"), check);
    let seq = |observed| publish(&publisher, &host, observed).seq;

    assert_eq!(seq(ready(settings())), 1);
    assert_eq!(seq(ready(settings())), 1);
    assert_eq!(seq(with(checked_robot())), 2);
    // It finished at another time, but says the same.
    assert_eq!(seq(with(checked_robot())), 2);
    let mut listed_robot = checked_robot();
    listed_robot.models = Some(models(Ok(listed())));
    assert_eq!(seq(with(listed_robot)), 3);
    let mut checking = checked_robot();
    checking.checking = true;
    assert_eq!(seq(with(checking)), 4);
    // Going back to an earlier one is also a change.
    assert_eq!(seq(with(checked_robot())), 5);
    // So is a save that changes nothing that's shown.
    let mut saved = with(checked_robot());
    let LoadedSettings::Ready { revision, .. } = &mut saved.loaded else {
        unreachable!()
    };
    *revision += 1;
    assert_eq!(seq(saved), 6);
    let locked = LockedSettings {
        schema_version: None,
        revision: 4,
        reason: LockReason::Invalid,
    };
    let locked = ObservedSettings::new(LoadedSettings::Locked(locked), true);
    assert_eq!(seq(locked), 7);
}

#[test]
fn each_publisher_has_its_own_random_epoch() {
    let host = robot_host();
    let epochs: BTreeSet<_> = (0..8)
        .map(|_| {
            let publisher = SnapshotPublisher::new().unwrap();
            let settings = || ready(AgentSettings::new(host.drivers()));
            let first = publish(&publisher, &host, settings());
            assert_eq!(publish(&publisher, &host, settings()), first);
            assert!(first.epoch.len() == 32);
            assert!(first.epoch.bytes().all(|b| b.is_ascii_hexdigit()));
            first.epoch
        })
        .collect();
    assert_eq!(epochs.len(), 8);
}

#[test]
fn a_failed_read_keeps_the_version() {
    let host = robot_host();
    let publisher = SnapshotPublisher::new().unwrap();
    let settings = || ready(AgentSettings::new(host.drivers()));
    let first = publish(&publisher, &host, settings());
    assert_eq!(
        publisher.publish(&host, || Err("failed")).unwrap_err(),
        "failed"
    );
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        publisher.publish(&host, || -> Result<_, ()> { panic!("a test panic") })
    }));
    assert!(panicked.is_err());
    assert_eq!(publish(&publisher, &host, settings()), first);
}

/// Otherwise, an older read could finish last and get the newest `seq`.
#[test]
fn a_read_waits_until_the_earlier_snapshot_has_its_version() {
    let host = robot_host();
    let publisher = SnapshotPublisher::new().unwrap();
    let (started, has_started) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let observed = |revision| {
        let settings = AgentSettings::new(host.drivers());
        let loaded = LoadedSettings::Ready {
            revision,
            settings,
            added: Default::default(),
        };
        ObservedSettings::new(loaded, true)
    };
    std::thread::scope(|scope| {
        let (publisher, host, observed) = (&publisher, &host, &observed);
        let first = {
            let started = started.clone();
            scope.spawn(move || {
                let read = || {
                    started.send("first").unwrap();
                    released.recv_timeout(WAIT).map_err(|_| "no release")?;
                    Ok::<_, &str>(observed(1))
                };
                publisher.publish(host, read).unwrap().version().seq
            })
        };
        assert_eq!(has_started.recv_timeout(WAIT).unwrap(), "first");
        let second = scope.spawn(move || {
            let read = || {
                started.send("second").unwrap();
                Ok::<_, Infallible>(observed(2))
            };
            publisher.publish(host, read).unwrap().version().seq
        });
        let early = has_started.recv_timeout(Duration::from_millis(100));
        release.send(()).unwrap();
        assert!(early.is_err(), "the second read started too early");
        assert_eq!(has_started.recv_timeout(WAIT).unwrap(), "second");
        assert_eq!((first.join().unwrap(), second.join().unwrap()), (1, 2));
    });
}

// Reading from the coordinator

/// Answers at once, with the same models. Only the program `other` has another version.
struct Runner;

impl CheckRunner for Runner {
    fn status(
        &self,
        launch: &ResolvedLaunch,
        _: bool,
        _: &dyn Fn() -> bool,
    ) -> Result<CheckEvidence, CheckFailure> {
        let is_other = launch.launchers() == ["other"];
        Ok(evidence(if is_other { "9.0.0" } else { "2.0.0" }))
    }

    fn models(
        &self,
        _: &ResolvedLaunch,
        _: &str,
        _: Duration,
        _: &dyn Fn() -> bool,
    ) -> Result<ModelList, LookupFailure> {
        Ok(serde_json::from_value(listed()).unwrap())
    }
}

struct Live {
    repository: Arc<MemoryRepository>,
    coordinator: StatusCoordinator,
    host: Host,
    settings: AgentSettings,
    publisher: SnapshotPublisher,
}

impl Live {
    fn new() -> Self {
        Self::with(robot_host(), "robot", Arc::new(Runner), |_| {})
    }

    /// Only this instance is on.
    fn with(
        host: Host,
        enabled: &str,
        runner: Arc<dyn CheckRunner>,
        edit: impl FnOnce(&mut AgentInstanceConfig),
    ) -> Self {
        let mut settings = AgentSettings::new(host.drivers());
        for (name, instance) in &mut settings.instances {
            instance.enabled = name.as_str() == enabled;
        }
        edit(settings.instances.get_mut(&id(enabled)).unwrap());
        let text = serde_json::to_string(&settings).unwrap();
        let repository = MemoryRepository::with_row(1, text);
        let store = SettingsStore::new(host.clone(), repository.clone());
        let coordinator =
            StatusCoordinator::with_runner(store, runner, Instant::now, |_| {}).unwrap();
        Self {
            repository,
            coordinator,
            host,
            settings,
            publisher: SnapshotPublisher::new().unwrap(),
        }
    }

    fn save(&self, revision: u64) {
        let text = serde_json::to_string(&self.settings).unwrap();
        self.repository.put(revision, text);
    }

    fn snapshot(&self) -> AgentSettingsSnapshot {
        let read = || self.coordinator.observe();
        self.publisher.publish(&self.host, read).unwrap()
    }
}

#[test]
fn a_snapshot_uses_only_current_checks_and_starts_none() {
    let mut live = Live::new();
    let first = live.snapshot();
    assert_eq!(first.version().seq, 1);
    let robot = row(first, "robot");
    assert_eq!(robot.state, InstanceState::Checking);
    assert!(!robot.checking && !robot.models.checking);
    live.coordinator.wait_idle(WAIT).unwrap();
    assert_eq!(live.snapshot().version().seq, 1);

    live.coordinator.refresh(&id("robot")).unwrap();
    live.coordinator.wait_idle(WAIT).unwrap();
    let checked = live.snapshot();
    assert_eq!(checked.version().seq, 2);
    let robot = row(checked, "robot");
    assert_eq!(robot.state, InstanceState::Ready);
    assert_eq!(robot.cli_version.as_deref(), Some("2.0.0"));
    assert_eq!(robot.models.status, ModelsStatus::Listed);

    // Another engine changes the program, so the old result no longer counts.
    let edited = live.settings.instances.get_mut(&id("robot")).unwrap();
    edited.program = Some("other".into());
    live.save(2);
    let changed = live.snapshot();
    assert_eq!(changed.version().seq, 3);
    assert_eq!(settings_of(changed.clone()).revision, 2);
    let robot = row(changed, "robot");
    assert_eq!(robot.program.as_deref(), Some("other"));
    // The new check can already have finished, but it's never the old program's result.
    let expected = (robot.state == InstanceState::Ready).then_some("9.0.0");
    assert_eq!(robot.cli_version.as_deref(), expected);
    live.coordinator.wait_idle(WAIT).unwrap();
    let robot = row(live.snapshot(), "robot");
    assert_eq!(robot.state, InstanceState::Ready);
    assert_eq!(robot.cli_version.as_deref(), Some("9.0.0"));
}

/// An appearance-only save keeps the finished check.
#[test]
fn the_revision_and_checks_are_read_together() {
    let mut live = Live::new();
    live.coordinator.refresh(&id("robot")).unwrap();
    live.coordinator.wait_idle(WAIT).unwrap();
    for revision in 2..6 {
        let robot = live.settings.instances.get_mut(&id("robot")).unwrap();
        robot.display_name = Some(format!("Revision {revision}"));
        live.save(revision);
        let snapshot = settings_of(live.snapshot());
        assert_eq!(snapshot.revision, revision);
        let robot = snapshot.instances.iter().find(|it| it.id == id("robot"));
        let robot = robot.unwrap();
        assert_eq!(robot.label, format!("Revision {revision}"));
        assert_eq!(robot.state, InstanceState::Ready);
    }
}

#[test]
fn locked_and_unreadable_settings_give_no_settings() {
    let live = Live::new();
    live.coordinator.refresh(&id("robot")).unwrap();
    live.coordinator.wait_idle(WAIT).unwrap();
    let before = live.snapshot().version().clone();
    live.repository
        .put(9, r#"{"schema_version":99,"private":1}"#);
    let locked = live.snapshot();
    assert_eq!(
        serde_json::to_value(&locked).unwrap(),
        json!({
            "version": { "epoch": before.epoch, "seq": before.seq + 1 },
            "revision": 9,
            "lock": "newer_schema",
        })
    );
    live.repository.remove();
    live.repository.next_load(Some(RepositoryError::Unreadable));
    let error = live.coordinator.observe().unwrap_err();
    assert_eq!(
        error,
        ObserveError::Load(LoadError::Repository(RepositoryError::Unreadable))
    );
    live.coordinator.shutdown();
    assert_eq!(
        live.coordinator.observe().unwrap_err(),
        ObserveError::Stopped
    );
}

/// A save during the read must wait, or its checks could be shown with the old settings.
#[test]
fn a_save_cannot_come_between_the_settings_and_their_checks() {
    let mut live = Live::new();
    live.coordinator.refresh(&id("robot")).unwrap();
    live.coordinator.wait_idle(WAIT).unwrap();
    let (has_read, was_read) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    live.repository.after_load(move || {
        has_read.send(()).unwrap();
        let _ = released.recv_timeout(WAIT);
    });
    let robot = live.settings.instances.get_mut(&id("robot")).unwrap();
    robot.program = Some("other".into());
    let live = &live;
    std::thread::scope(|scope| {
        let observed = scope.spawn(|| live.coordinator.observe().unwrap());
        was_read.recv_timeout(WAIT).unwrap();
        live.save(2);
        let (synced, has_synced) = mpsc::channel();
        scope.spawn(move || synced.send(live.coordinator.settings_changed()).unwrap());
        let early = has_synced.recv_timeout(Duration::from_millis(100));
        release.send(()).unwrap();
        assert!(early.is_err(), "the save was used during the read");
        assert_eq!(has_synced.recv_timeout(WAIT).unwrap(), Ok(()));

        let observed = observed.join().unwrap();
        let LoadedSettings::Ready { revision, .. } = &observed.loaded else {
            panic!("expected settings");
        };
        assert_eq!(*revision, 1);
        let status = observed.instances[&id("robot")].status.as_ref().unwrap();
        let found = status.result.as_ref().unwrap();
        assert_eq!(found.cli_version.as_deref(), Some("2.0.0"));
    });
}

/// Reusing a saved result doesn't change it, but a snapshot may already have shown that
/// the lookup was queued.
#[test]
fn a_reused_model_result_ends_the_lookup_that_was_shown() {
    let host = robot_host();
    let mut settings = AgentSettings::new(host.drivers());
    for (name, instance) in &mut settings.instances {
        instance.enabled = name.as_str() == "robot";
    }
    let text = serde_json::to_string(&settings).unwrap();
    let store = SettingsStore::new(host.clone(), MemoryRepository::with_row(1, text));
    let clock = Arc::new(Mutex::new(Instant::now()));
    let (send, notices) = mpsc::channel();
    let target = Arc::new(OnceLock::<Weak<StatusCoordinator>>::new());
    let publisher = SnapshotPublisher::new().unwrap();
    let (now, callback_target) = (clock.clone(), target.clone());
    let coordinator = StatusCoordinator::with_runner(
        store,
        Arc::new(Runner),
        move || *now.lock().unwrap(),
        // Hosts can publish in the callback.
        move |change| {
            let coordinator = callback_target.get().and_then(Weak::upgrade);
            if let Some(coordinator) = coordinator {
                let snapshot = publisher.publish(&host, || coordinator.observe());
                let checking = settings_of(snapshot.unwrap()).checking;
                let _ = send.send((change, checking));
            }
        },
    );
    let coordinator = Arc::new(coordinator.unwrap());
    target.set(Arc::downgrade(&coordinator)).unwrap();
    let next = || notices.recv_timeout(WAIT).unwrap();
    let robot = id("robot");

    coordinator.before_launch(&robot).unwrap();
    assert_eq!(next(), (CheckChange::Status(robot.clone()), true));
    assert_eq!(next(), (CheckChange::Models(robot.clone()), false));
    coordinator.wait_idle(WAIT).unwrap();
    *clock.lock().unwrap() += Duration::from_secs(31);
    coordinator.before_launch(&robot).unwrap();
    assert_eq!(next(), (CheckChange::Status(robot.clone()), true));
    assert_eq!(next(), (CheckChange::Models(robot), false));
    coordinator.wait_idle(WAIT).unwrap();
    assert!(notices.try_recv().is_err());
}

/// Nothing announces that reads work again, so a failed read must not hide a list that
/// this engine already used.
#[test]
fn a_failed_cache_read_keeps_the_last_current_list() {
    let live = Live::new();
    live.coordinator.refresh(&id("robot")).unwrap();
    live.coordinator.wait_idle(WAIT).unwrap();
    let before = live.snapshot();
    live.repository.fail_next_cache_read();
    assert_eq!(live.snapshot(), before);
    assert_eq!(live.snapshot(), before);
}

/// A status check whose folder failed, and whose display hook panics.
struct PanickingHook;

impl CheckRunner for PanickingHook {
    fn status(
        &self,
        _: &ResolvedLaunch,
        _: bool,
        _: &dyn Fn() -> bool,
    ) -> Result<CheckEvidence, CheckFailure> {
        Err(CheckFailure::MissingFolder)
    }

    fn folder_problem(&self, _: &ResolvedLaunch) -> Option<FolderProblem> {
        panic!("a test panic")
    }

    fn models(
        &self,
        _: &ResolvedLaunch,
        _: &str,
        _: Duration,
        _: &dyn Fn() -> bool,
    ) -> Result<ModelList, LookupFailure> {
        panic!("a blocked instance has no lookup")
    }
}

#[test]
fn a_panic_while_finding_the_folders_problem_keeps_the_block() {
    let live = Live::with(robot_host(), "robot", Arc::new(PanickingHook), |_| {});
    let error = live.coordinator.before_launch(&id("robot")).unwrap_err();
    assert_eq!(error, CheckFailure::MissingFolder);
    let status = live.coordinator.status(&id("robot")).unwrap().unwrap();
    assert_eq!(status.launch_block, Some(CheckFailure::MissingFolder));
    assert_eq!(status.folder_problem, None);
}

/// Checks don't depend on which transport the saved settings work with.
#[test]
fn a_check_uses_an_available_transport_that_accepts_the_settings() {
    let edit = |split: &mut AgentInstanceConfig| split.model = Some("app-only".into());
    let live = Live::with(split_host(), "split", Arc::new(Runner), edit);
    live.coordinator.before_launch(&id("split")).unwrap();
    live.coordinator.wait_idle(WAIT).unwrap();
    let split = row(live.snapshot(), "split");
    assert_eq!(split.state, InstanceState::Warning);
    assert_eq!(split.cli_version.as_deref(), Some("2.0.0"));
    assert!(split.errors.is_empty());
    assert_eq!(split.models.status, ModelsStatus::Listed);
}
