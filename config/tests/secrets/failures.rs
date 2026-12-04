//! Faults around reserve, durable write, commit, claim, delete and acknowledgement.
use super::*;
use common::repository::JournalFault;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};

type Hook = Box<dyn FnOnce() -> Result<(), SecretError> + Send>;
struct Controlled {
    inner: Arc<dyn SecretStore>,
    before_get: Mutex<Option<Hook>>,
    after_put: Mutex<Option<Hook>>,
    before_delete: Mutex<Option<Hook>>,
    puts: AtomicUsize,
    deletes: AtomicUsize,
}
impl Controlled {
    fn install(app: &mut App) -> Arc<Self> {
        let control = Arc::new(Self {
            inner: app.backend.clone(),
            before_get: Mutex::default(),
            after_put: Mutex::default(),
            before_delete: Mutex::default(),
            puts: 0.into(),
            deletes: 0.into(),
        });
        app.store = app
            .store
            .clone()
            .with_secret_store(control.clone(), app.clock.clone());
        control
    }
    fn fire(slot: &Mutex<Option<Hook>>) -> Result<(), SecretError> {
        let hook = slot.lock().unwrap().take();
        if let Some(hook) = hook {
            hook()?
        }
        Ok(())
    }
}
impl SecretStore for Controlled {
    fn get(&self, id: &SecretId) -> Result<SecretValue, SecretError> {
        Self::fire(&self.before_get)?;
        self.inner.get(id)
    }
    fn put(&self, id: &SecretId, v: &SecretValue) -> Result<(), SecretError> {
        self.puts.fetch_add(1, Ordering::SeqCst);
        self.inner.put(id, v)?;
        Self::fire(&self.after_put)
    }
    fn delete(&self, id: &SecretId) -> Result<SecretDeletion, SecretError> {
        self.deletes.fetch_add(1, Ordering::SeqCst);
        Self::fire(&self.before_delete)?;
        self.inner.delete(id)
    }
}
fn pause(
    slot: &Mutex<Option<Hook>>,
    result: Result<(), SecretError>,
) -> (Receiver<()>, Sender<()>) {
    let (enter, entered) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    *slot.lock().unwrap() = Some(Box::new(move || {
        enter.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(8))
            .expect("store operation was not released");
        result
    }));
    (entered, release)
}
fn replace(app: &App) -> Result<MutationOutcome, MutationError> {
    app.change(env("API", true, json!({"op":"set","value":"replace-me"})))
}
fn ordinary(app: &App) {
    app.change(json!({"type":"set_instance_display_name","instance_id":"claude","value":"Name"}))
        .unwrap();
}

#[test]
fn reserve_write_and_commit_failures_keep_the_old_secret_and_remove_only_owned_writes() {
    for file in [false, true] {
        let mut app = App::new(file);
        let old = app.set(MARKER);
        let row = app.repo.row();
        let other = app.reference("another-request");
        drop(app.repo.reserve_secret(&other, app.clock.now()).unwrap());
        app.backend
            .put(&other.id, &SecretValue::new("other"))
            .unwrap();
        let control = Controlled::install(&mut app);
        app.repo.next_journal_fault(JournalFault::Reserve);
        assert!(replace(&app).is_err());
        assert_eq!(control.puts.load(Ordering::SeqCst), 0);
        *control.after_put.lock().unwrap() = Some(Box::new(|| Err(SecretError::Unavailable)));
        assert_eq!(
            replace(&app).unwrap_err(),
            MutationError::SecretStoreUnavailable
        );
        app.drain();
        assert_eq!(control.deletes.load(Ordering::SeqCst), 1);
        assert_eq!(app.repo.journal_rows(), vec![other.clone()]);
        assert_eq!(app.repo.row(), row);
        assert_eq!(app.backend.get(&old.id).unwrap().expose(), MARKER);
        assert_eq!(app.backend.get(&other.id).unwrap().expose(), "other");
    }
}
#[test]
fn failed_claim_delete_or_finish_is_retried_by_recovery_without_reverting_the_save() {
    for file in [false, true] {
        for step in ["claim", "claim-lost", "delete", "finish"] {
            let mut app = App::new(file);
            let old = app.set(MARKER);
            let control = Controlled::install(&mut app);
            app.store.start_secret_recovery();
            app.drain();
            match step {
                "claim" => app.repo.next_journal_fault(JournalFault::Claim),
                "claim-lost" => app.repo.next_journal_fault(JournalFault::ClaimUnknown),
                "finish" => app.repo.next_journal_fault(JournalFault::Finish),
                _ => {
                    *control.before_delete.lock().unwrap() =
                        Some(Box::new(|| Err(SecretError::Unavailable)))
                }
            }
            let new = app.set("keep-me");
            app.drain();
            assert_eq!(app.repo.journal_rows(), vec![old.clone()]);
            assert_eq!(app.backend.get(&old.id).is_ok(), step != "finish");
            app.clock.advance(59);
            ordinary(&app);
            app.drain();
            assert_eq!(app.repo.journal_rows(), vec![old.clone()]);
            app.clock.advance(1);
            ordinary(&app);
            app.drain();
            assert!(app.repo.journal_rows().is_empty());
            assert_eq!(app.backend.get(&old.id).unwrap_err(), SecretError::Missing);
            assert_eq!(app.store.read_secret(&new).unwrap().expose(), "keep-me");
        }
    }
}

struct ShortWait(AtomicUsize);
impl SecretClock for ShortWait {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH
    }
    fn wait_limit(&self) -> Duration {
        Duration::from_millis(self.0.load(Ordering::SeqCst) as u64)
    }
}
#[test]
fn timed_out_success_and_failure_remain_owned_until_the_call_returns() {
    assert_eq!(SystemSecretClock.wait_limit(), Duration::from_secs(30));
    for file in [false, true] {
        for late in [Ok(()), Err(SecretError::Unavailable)] {
            let mut app = App::new(file);
            let old = app.set(MARKER);
            let row = app.repo.row();
            let control = Controlled::install(&mut app);
            let clock = Arc::new(ShortWait(1_000.into()));
            app.store = app
                .store
                .clone()
                .with_secret_store(control.clone(), clock.clone());
            let (entered, release) = pause(&control.after_put, late);
            std::thread::scope(|scope| {
                let (done, result) = mpsc::channel();
                let app = &app;
                scope.spawn(move || done.send(replace(app)).unwrap());
                entered.recv_timeout(Duration::from_secs(3)).unwrap();
                assert_eq!(
                    result
                        .recv_timeout(Duration::from_secs(3))
                        .unwrap()
                        .unwrap_err(),
                    MutationError::SecretStoreUnavailable
                );
                assert_eq!(app.repo.row(), row);
                ordinary(app); // Same repository and store while the backend is paused.
                let pending = app.repo.journal_rows();
                assert_eq!(pending.len(), 1);
                app.clock.advance(3600);
                let second = SettingsStore::new(app.store.host().clone(), app.repo.clone())
                    .with_secret_store(control.clone(), app.clock.clone());
                second.start_secret_recovery();
                assert_eq!(second.read_secret(&old).unwrap().expose(), MARKER);
                assert_eq!(control.deletes.load(Ordering::SeqCst), 0);
                clock.0.store(200, Ordering::SeqCst);
                // The first worker cannot run a second store call while still blocked.
                assert_eq!(
                    app.store.read_secret(&old).unwrap_err(),
                    SecretError::Unavailable
                );
                clock.0.store(30_000, Ordering::SeqCst);
                release.send(()).unwrap();
                app.drain();
                assert!(app.repo.journal_rows().is_empty());
                assert_eq!(
                    app.backend.get(&pending[0].id).unwrap_err(),
                    SecretError::Missing
                );
                assert_eq!(app.backend.get(&old.id).unwrap().expose(), MARKER);
                assert_eq!(app.repo.row().unwrap().0, row.as_ref().unwrap().0 + 1);
            });
        }
    }
}
/// A save's secret writes share one limit. The second runs out, so nothing is saved
/// and the third is never reserved or written.
#[test]
fn a_saves_secret_writes_share_one_wait_limit() {
    struct SharedWait(AtomicUsize);
    impl SecretClock for SharedWait {
        fn now(&self) -> SystemTime {
            SystemTime::UNIX_EPOCH
        }
        fn wait_limit(&self) -> Duration {
            // The save gets one deadline. No individual put's wait limit can cause
            // the failure, even if a future save stops sharing its deadline.
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                Duration::from_secs(3)
            } else {
                Duration::from_secs(30)
            }
        }
    }

    struct PauseSecondPut {
        inner: Arc<dyn SecretStore>,
        after_second: Mutex<Option<Hook>>,
        puts: AtomicUsize,
    }
    impl SecretStore for PauseSecondPut {
        fn get(&self, id: &SecretId) -> Result<SecretValue, SecretError> {
            self.inner.get(id)
        }
        fn put(&self, id: &SecretId, v: &SecretValue) -> Result<(), SecretError> {
            let previous = self.puts.fetch_add(1, Ordering::SeqCst);
            self.inner.put(id, v)?;
            if previous == 1 {
                Controlled::fire(&self.after_second)?;
            }
            Ok(())
        }
        fn delete(&self, id: &SecretId) -> Result<SecretDeletion, SecretError> {
            self.inner.delete(id)
        }
    }

    let executable = if cfg!(windows) {
        r"C:\tools\server.exe"
    } else {
        "/opt/tools/server"
    };
    let value = |name| json!({"name":name,"secret":true,"value":{"op":"set","value":MARKER}});
    let server = json!({
        "type": "upsert_mcp_server", "display_name": "server", "enabled": true,
        "transport": {
            "type": "stdio", "executable": executable, "args": [],
            "environment": [value("KEY_A"), value("KEY_B"), value("KEY_C")],
        },
    });
    for file in [false, true] {
        let mut app = App::new(file);
        let row = app.repo.row();
        let backend = Arc::new(PauseSecondPut {
            inner: app.backend.clone(),
            after_second: Mutex::default(),
            puts: 0.into(),
        });
        app.store = app
            .store
            .clone()
            .with_secret_store(backend.clone(), Arc::new(SharedWait(0.into())));
        let pending = std::thread::scope(|scope| {
            let (entered, release) = pause(&backend.after_second, Ok(()));
            let (resolved, result) = mpsc::channel();
            let app = &app;
            let request = server.clone();
            scope.spawn(move || {
                let _ = resolved.send(app.change(request));
            });
            entered
                .recv_timeout(Duration::from_secs(3))
                .expect("second put did not reach the backend");
            let result = result.recv_timeout(Duration::from_secs(6));
            let pending = app.repo.journal_rows();
            release.send(()).unwrap();
            assert_eq!(
                result
                    .expect("save did not honor its shared deadline")
                    .unwrap_err(),
                MutationError::SecretStoreUnavailable
            );
            assert_eq!(pending.len(), 2);
            assert_eq!(app.repo.row(), row);
            pending
        });

        // Both writes are removed once the second put releases its guard.
        app.drain();
        assert_eq!(backend.puts.load(Ordering::SeqCst), 2);
        assert!(app.repo.journal_rows().is_empty());
        for reference in pending {
            assert_eq!(
                app.backend.get(&reference.id).unwrap_err(),
                SecretError::Missing
            );
        }
        // With room for all three, the same change is saved.
        app.change(server.clone()).unwrap();
        assert_eq!(backend.puts.load(Ordering::SeqCst), 5);
        assert_eq!(app.repo.row().unwrap().0, row.as_ref().unwrap().0 + 1);
    }
}
#[test]
fn two_cleanup_engines_and_a_late_commit_cannot_take_a_claimed_version() {
    for file in [false, true] {
        let mut app = App::new(file);
        let control = Controlled::install(&mut app);
        let key = app.reference("orphan");
        let (revision, json) = app.repo.row().unwrap();
        drop(app.repo.reserve_secret(&key, app.clock.now()).unwrap());
        app.backend.put(&key.id, &SecretValue::new(MARKER)).unwrap();
        app.clock.advance(600);
        let (entered, release) = pause(&control.before_delete, Ok(()));
        app.store.start_secret_recovery();
        entered.recv_timeout(Duration::from_secs(3)).unwrap();
        let second = SettingsStore::new(app.store.host().clone(), app.repo.clone())
            .with_secret_store(control.clone(), app.clock.clone());
        second.start_secret_recovery();
        assert_eq!(second.read_secret(&key).unwrap().expose(), MARKER);
        assert_eq!(control.deletes.load(Ordering::SeqCst), 1);
        assert_eq!(
            app.repo
                .commit_secrets(
                    SettingsCommit::new(revision, &json),
                    std::slice::from_ref(&key),
                    &[]
                )
                .unwrap(),
            CommitOutcome::Conflict
        );
        release.send(()).unwrap();
        app.drain();
        assert!(app.repo.journal_rows().is_empty());
        assert_eq!(
            app.repo
                .commit_secrets(
                    SettingsCommit::new(revision, &json),
                    std::slice::from_ref(&key),
                    &[]
                )
                .unwrap(),
            CommitOutcome::Conflict
        );
        assert_eq!(app.repo.row(), Some((revision, json)));
    }
}

#[test]
fn rechecks_after_claim_and_keeps_referenced_values_and_unreadable_documents() {
    for file in [false, true] {
        for fault in ["used", "locked", "unreadable"] {
            let app = App::new(file);
            let key = if fault == "used" {
                app.set(MARKER)
            } else {
                let key = app.reference("unreferenced");
                app.backend.put(&key.id, &SecretValue::new(MARKER)).unwrap();
                key
            };
            // Only the first case simulates an inconsistent journal naming an active ID.
            drop(app.repo.reserve_secret(&key, app.clock.now()).unwrap());
            app.clock.advance(600);
            let repo = app.repo.clone();
            app.repo.before_load(2, move || match fault {
                "locked" => repo.put(12, "{}"),
                "unreadable" => repo.next_load(Some(RepositoryError::Unreadable)),
                _ => {}
            });
            app.store.start_secret_recovery();
            app.drain();
            assert_eq!(app.repo.journal_rows(), vec![key.clone()]);
            assert_eq!(app.backend.get(&key.id).unwrap().expose(), MARKER);
        }
    }
}

#[test]
fn lost_reservation_and_cleanup_acknowledgement_are_idempotent() {
    for file in [false, true] {
        let mut app = App::new(file);
        let control = Controlled::install(&mut app);
        let old = app.set(MARKER);
        app.repo.next_journal_fault(JournalFault::ReserveUnknown);
        assert!(replace(&app).is_err());
        app.drain();
        assert_eq!(control.puts.load(Ordering::SeqCst), 1);
        assert!(app.repo.journal_rows().is_empty());
        app.repo.next_journal_fault(JournalFault::FinishUnknown);
        let new = app.set("keep-me");
        app.drain();
        app.store.start_secret_recovery();
        app.drain();
        assert!(app.repo.journal_rows().is_empty());
        assert_eq!(app.backend.get(&old.id).unwrap_err(), SecretError::Missing);
        assert_eq!(app.backend.get(&new.id).unwrap().expose(), "keep-me");
    }
}

#[test]
fn a_concurrent_document_save_wins_and_the_stale_writer_reclaims_its_new_id() {
    for file in [false, true] {
        let mut app = App::new(file);
        let old = app.set(MARKER);
        let control = Controlled::install(&mut app);
        let repo = app.repo.clone();
        let row = repo.row().unwrap();
        let expected = row.0 + 1;
        app.repo.before_write(move || repo.put(expected, row.1));
        assert_eq!(
            replace(&app).unwrap_err(),
            MutationError::Conflict {
                current_revision: expected
            }
        );
        app.drain();
        assert_eq!(control.puts.load(Ordering::SeqCst), 1);
        assert_eq!(control.deletes.load(Ordering::SeqCst), 1);
        assert_eq!(app.store.read_secret(&old).unwrap().expose(), MARKER);
        assert!(app.repo.journal_rows().is_empty());
    }
}
#[test]
fn an_unknown_commit_can_be_identified_by_its_secret_in_a_newer_revision() {
    for file in [false, true] {
        let app = App::new(file);
        let old = app.set(MARKER);
        let repo = app.repo.clone();
        let original = repo.revision().unwrap().unwrap();
        app.repo.before_load(3, move || {
            let (revision, json) = repo.row().unwrap();
            assert_eq!(revision, original + 1);
            repo.put(revision + 1, json);
        });
        app.repo.next_write(Some(Fault::UnknownSaved));
        assert_eq!(replace(&app).unwrap().revision, original + 2);
        app.drain();
        assert_eq!(app.backend.get(&old.id).unwrap_err(), SecretError::Missing);
    }
}

#[test]
fn panicking_put_releases_its_guard_and_later_writes_still_work() {
    let mut app = App::new(false);
    let old = app.set(MARKER);
    let control = Controlled::install(&mut app);
    *control.after_put.lock().unwrap() = Some(Box::new(|| panic!("put fault")));
    assert_eq!(
        replace(&app).unwrap_err(),
        MutationError::SecretStoreUnavailable
    );
    app.drain();
    assert!(app.repo.journal_rows().is_empty());
    assert_eq!(app.store.read_secret(&old).unwrap().expose(), MARKER);
    let new = app.set("replacement");
    assert_eq!(app.store.read_secret(&new).unwrap().expose(), "replacement");
}

#[test]
fn a_panicking_recovery_job_can_be_scheduled_again() {
    let app = App::new(false);
    let orphan = app.reference("abandoned");
    drop(app.repo.reserve_secret(&orphan, app.clock.now()).unwrap());
    app.clock.advance(600);
    app.repo.before_load(1, || panic!("load fault"));
    app.store.start_secret_recovery();
    app.drain();
    assert_eq!(app.repo.journal_rows(), vec![orphan]);
    app.clock.advance(60);
    ordinary(&app);
    app.drain();
    assert!(app.repo.journal_rows().is_empty());
}

#[test]
fn full_worker_rejects_writes_before_reserving_and_still_cleans_up_removals() {
    struct Admitted(Sender<()>);
    impl SecretClock for Admitted {
        fn now(&self) -> SystemTime {
            SystemTime::UNIX_EPOCH
        }
        fn wait_limit(&self) -> Duration {
            self.0.send(()).unwrap();
            Duration::from_secs(30)
        }
    }

    let mut app = App::new(false);
    let old = app.set(MARKER);
    let control = Controlled::install(&mut app);
    let (notify, admits) = mpsc::channel();
    app.store = app
        .store
        .clone()
        .with_secret_store(control.clone(), Arc::new(Admitted(notify)));
    let (entered, release) = pause(&control.before_get, Ok(()));
    std::thread::scope(|scope| {
        for _ in 0..32 {
            scope.spawn(|| {
                let _ = app.store.read_secret(&old);
            });
        }
        entered.recv_timeout(Duration::from_secs(3)).unwrap();
        for _ in 0..32 {
            admits.recv_timeout(Duration::from_secs(3)).unwrap();
        }
        assert_eq!(
            replace(&app).unwrap_err(),
            MutationError::SecretStoreUnavailable
        );
        assert!(app.repo.journal_rows().is_empty());
        assert_eq!(control.puts.load(Ordering::SeqCst), 0);
        app.change(json!({"type":"remove_instance_env","instance_id":"claude","name":"API"}))
            .unwrap();
        assert_eq!(app.repo.journal_rows(), vec![old.clone()]);
        release.send(()).unwrap();
    });
    app.drain();
    assert!(app.repo.journal_rows().is_empty());
    assert_eq!(app.backend.get(&old.id).unwrap_err(), SecretError::Missing);
    assert_eq!(app.repo.sweeps(), 0);
}

#[test]
fn aged_reservation_reclaimed_between_put_and_commit_rejects_the_mutation() {
    for file in [false, true] {
        let app = App::new(file);
        let old = app.set(MARKER);
        let original = app.repo.row().unwrap();
        let second = SettingsStore::new(app.store.host().clone(), app.repo.clone())
            .with_secret_store(app.backend.clone(), app.clock.clone());
        let clock = app.clock.clone();
        let repo = app.repo.clone();
        let (send, received) = mpsc::channel();
        app.repo.before_write(move || {
            let new = repo.journal_rows().pop().unwrap();
            assert_eq!(second.read_secret(&new).unwrap().expose(), "replace-me");
            // The mutation holds its guard until here, so only a lost owner lets this happen.
            repo.lose_owners();
            clock.advance(600);
            second.start_secret_recovery();
            assert_eq!(second.read_secret(&new).unwrap_err(), SecretError::Missing);
            send.send(new).unwrap();
        });
        assert_eq!(
            replace(&app).unwrap_err(),
            MutationError::Conflict {
                current_revision: original.0
            }
        );
        app.drain();
        assert_eq!(app.repo.row(), Some(original));
        assert_eq!(app.store.read_secret(&old).unwrap().expose(), MARKER);
        let new = received.try_recv().unwrap();
        assert_eq!(app.backend.get(&new.id).unwrap_err(), SecretError::Missing);
        assert!(app.repo.journal_rows().is_empty());
    }
}

#[test]
fn unknown_commit_after_reload_is_decided_by_which_side_claims_first() {
    for file in [false, true] {
        for commit_first in [false, true] {
            let mut app = App::new(file);
            let old = app.set(MARKER);
            let original = app.repo.row().unwrap();
            let control = Controlled::install(&mut app);
            app.repo.next_write(Some(Fault::Deferred));
            let (send, received) = mpsc::channel();
            let repo = app.repo.clone();
            app.repo.before_claim(move || {
                let fresh = repo.journal_rows().pop().unwrap();
                send.send(fresh).unwrap();
                if commit_first {
                    assert_eq!(repo.finish_deferred(), CommitOutcome::Saved);
                }
            });
            if !commit_first {
                let repo = app.repo.clone();
                *control.before_delete.lock().unwrap() = Some(Box::new(move || {
                    assert_eq!(repo.finish_deferred(), CommitOutcome::Conflict);
                    Ok(())
                }));
            }
            assert_eq!(replace(&app).unwrap_err(), MutationError::UnknownResult);
            app.drain();
            let new = received.try_recv().unwrap();
            if commit_first {
                let (rev, json) = app.repo.row().unwrap();
                assert_eq!(rev, original.0 + 1);
                assert!(json.contains(new.id.as_str()));
                assert_eq!(app.backend.get(&new.id).unwrap().expose(), "replace-me");
                assert_eq!(app.backend.get(&old.id).unwrap_err(), SecretError::Missing);
            } else {
                assert_eq!(app.repo.row(), Some(original));
                assert_eq!(app.backend.get(&old.id).unwrap().expose(), MARKER);
                assert_eq!(app.backend.get(&new.id).unwrap_err(), SecretError::Missing);
            }
            assert!(app.repo.journal_rows().is_empty());
        }
    }
}

#[test]
fn per_save_cleanup_retries_a_claim_after_an_intervening_revision() {
    for file in [false, true] {
        let app = App::new(file);
        let old = app.set(MARKER);
        let repo = app.repo.clone();
        app.repo.before_claim(move || {
            let (rev, json) = repo.row().unwrap();
            assert_eq!(
                repo.commit(SettingsCommit::new(rev, &json)).unwrap(),
                CommitOutcome::Saved
            );
        });
        let new = app.set("replacement");
        app.drain();
        assert_eq!(app.backend.get(&old.id).unwrap_err(), SecretError::Missing);
        assert_eq!(app.backend.get(&new.id).unwrap().expose(), "replacement");
        assert!(app.repo.journal_rows().is_empty());
        assert_eq!(app.repo.sweeps(), 0);
    }
}
