//! Snapshot versions, and reading the settings and checks together. Checks use a fake
//! runner, and every wait has a limit.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::sync::{Arc, mpsc};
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

/// Answers at once, with one model.
struct Runner;

impl CheckRunner for Runner {
    fn status(
        &self,
        _: &ResolvedLaunch,
        _: bool,
        _: &dyn Fn() -> bool,
    ) -> Result<CheckEvidence, CheckFailure> {
        Ok(evidence("2.0.0"))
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
        let host = robot_host();
        let mut settings = AgentSettings::new(host.drivers());
        for (name, instance) in &mut settings.instances {
            instance.enabled = name.as_str() == "robot";
        }
        let text = serde_json::to_string(&settings).unwrap();
        let repository = MemoryRepository::with_row(1, text);
        let store = SettingsStore::new(host.clone(), repository.clone());
        let coordinator =
            StatusCoordinator::with_runner(store, Arc::new(Runner), Instant::now, |_| {}).unwrap();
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
    assert!(robot.state == InstanceState::Checking || robot.state == InstanceState::Ready);
    live.coordinator.wait_idle(WAIT).unwrap();
    assert_eq!(row(live.snapshot(), "robot").state, InstanceState::Ready);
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
