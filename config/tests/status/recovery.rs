//! Separate engines, paused actions and transient faults at publication boundaries.
use super::*;

fn second(f: &Fixture) -> (StatusCoordinator, mpsc::Receiver<Call>) {
    let (tx, calls) = mpsc::channel();
    (
        StatusCoordinator::with_runner(f.store.clone(), Arc::new(Runner(tx)), Instant::now, |_| {})
            .unwrap(),
        calls,
    )
}
fn answer_status(calls: &mpsc::Receiver<Call>, evidence: CheckEvidence) {
    let Call::Status(_, _, answer) = calls.recv_timeout(WAIT).unwrap() else {
        panic!("expected status")
    };
    answer.send(evidence).unwrap();
}

#[test]
fn explicit_lookup_saves_its_result_after_an_older_engine_writes() {
    for signin in [false, true] {
        let f = Fixture::new(&["pi"]);
        let pi = id("pi");
        let (old, calls) = second(&f);
        old.start().unwrap();
        answer_status(&calls, available());
        let stale = other_models(&calls);
        if signin {
            let ticket = f.coordinator.sign_in(&pi).unwrap();
            f.coordinator.sign_in_exited(ticket, Some(0)).unwrap();
        } else {
            f.coordinator.refresh(&pi).unwrap();
        }
        f.status().send(available()).unwrap();
        let fresh = f.models();
        stale.send(Err(ModelProbeError::Failed)).unwrap();
        old.wait_idle(WAIT).unwrap();
        fresh.send(Err(ModelProbeError::NoModels)).unwrap();
        f.coordinator.wait_idle(WAIT).unwrap();
        assert_eq!(
            f.repo.load_model_cache(&pi).unwrap().unwrap().result,
            Err(ModelProbeError::NoModels)
        );
    }
}

#[test]
fn sign_in_survives_read_failure_and_recovery_reuses_an_older_revision() {
    let mut f = Fixture::new(&["pi"]);
    let pi = id("pi");
    f.coordinator.start().unwrap();
    f.status().send(available()).unwrap();
    f.models().send(Err(ModelProbeError::Failed)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    let ticket = f.coordinator.sign_in(&pi).unwrap();
    f.repo.next_load(Some(RepositoryError::Unavailable));
    assert_eq!(
        f.coordinator.sign_in_exited(ticket, Some(0)),
        Err(CheckFailure::Settings)
    );
    f.coordinator.settings_changed().unwrap();
    f.status().send(available()).unwrap();
    f.models().send(Err(ModelProbeError::NoModels)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    f.settings.instances.get_mut(&pi).unwrap().display_name = Some("new name".into());
    f.save(2);
    f.repo.next_load(Some(RepositoryError::Unavailable));
    assert_eq!(
        f.coordinator.settings_changed(),
        Err(CheckFailure::Settings)
    );
    f.coordinator.settings_changed().unwrap();
    f.status().send(available()).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    assert!(f.calls.try_recv().is_err());
    assert_eq!(f.repo.load_model_cache(&pi).unwrap().unwrap().revision, 1);
}

#[test]
fn late_engine_accepts_a_row_between_the_old_inputs_and_the_latest_revision() {
    let mut f = Fixture::new(&["pi"]);
    let (late, calls) = second(&f);
    late.start().unwrap();
    answer_status(&calls, available());
    other_models(&calls)
        .send(Err(ModelProbeError::NoModels))
        .unwrap();
    late.wait_idle(WAIT).unwrap();
    let pi = id("pi");
    f.settings.instances.get_mut(&pi).unwrap().program = Some("new-program".into());
    f.save(2);
    f.coordinator.start().unwrap();
    f.status().send(available()).unwrap();
    f.models().send(Err(ModelProbeError::Failed)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    f.settings.instances.get_mut(&pi).unwrap().display_name = Some("new name".into());
    f.save(3);
    late.settings_changed().unwrap();
    answer_status(&calls, available());
    late.wait_idle(WAIT).unwrap();
    assert!(calls.try_recv().is_err());
    assert_eq!(f.repo.load_model_cache(&pi).unwrap().unwrap().revision, 2);
}

#[test]
fn refresh_shared_with_a_discarded_lookup_is_still_owed() {
    let mut f = Fixture::new(&["pi"]);
    let pi = id("pi");
    f.coordinator.start().unwrap();
    f.status().send(available()).unwrap();
    f.models().send(Err(ModelProbeError::NoModels)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    let ticket = f.coordinator.sign_in(&pi).unwrap();
    f.coordinator.sign_in_exited(ticket, Some(0)).unwrap();
    f.status().send(available()).unwrap();
    let stale = f.models();
    f.coordinator.refresh(&pi).unwrap();
    let old_status = f.status();
    f.settings.instances.get_mut(&pi).unwrap().display_name = Some("renamed".into());
    f.save(2);
    f.coordinator.settings_changed().unwrap();
    old_status.send(available()).unwrap();
    f.status().send(available()).unwrap();
    stale.send(Err(ModelProbeError::TimedOut)).unwrap();
    f.models().send(Err(ModelProbeError::Failed)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    let row = f.repo.load_model_cache(&pi).unwrap().unwrap();
    assert_eq!(
        (row.revision, row.result),
        (2, Err(ModelProbeError::Failed))
    );
}

#[test]
fn unreadable_version_preserves_the_lookup_and_the_saved_key_across_restart() {
    let f = Fixture::new(&["pi"]);
    let pi = id("pi");
    f.coordinator.start().unwrap();
    f.status().send(available()).unwrap();
    let models = f.models();
    *f.clock.lock().unwrap() += Duration::from_secs(31);
    let unknown = CheckEvidence {
        program: ProgramState::Unknown,
        cli_version: None,
        ..available()
    };
    let launch = launch_async(&f.coordinator, pi.clone());
    f.status().send(unknown.clone()).unwrap();
    assert!(
        launch
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap()
            .result
            .unwrap()
            .cli_version
            .is_none()
    );
    models.send(Err(ModelProbeError::NoModels)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    let row = f.repo.load_model_cache(&pi).unwrap().unwrap();
    let (other, calls) = second(&f);
    other.start().unwrap();
    answer_status(&calls, unknown.clone());
    other.wait_idle(WAIT).unwrap();
    assert_eq!(
        other
            .status(&pi)
            .unwrap()
            .unwrap()
            .model_fingerprint
            .as_ref(),
        Some(&row.fingerprint)
    );
    assert!(calls.try_recv().is_err());
    for signin in [false, true] {
        if signin {
            let ticket = other.sign_in(&pi).unwrap();
            other.sign_in_exited(ticket, Some(0)).unwrap();
        } else {
            other.refresh(&pi).unwrap();
        }
        answer_status(&calls, unknown.clone());
        other_models(&calls)
            .send(Err(ModelProbeError::Failed))
            .unwrap();
        other.wait_idle(WAIT).unwrap();
        assert_eq!(
            f.repo.load_model_cache(&pi).unwrap().unwrap().fingerprint,
            row.fingerprint
        );
    }
    let fresh = launch_async(&f.coordinator, pi);
    f.status().send(available()).unwrap();
    fresh.recv_timeout(WAIT).unwrap().unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    assert!(f.calls.try_recv().is_err());
}

#[test]
fn refresh_during_an_automatic_lookup_survives_a_different_cache_winner() {
    let f = Fixture::new(&["pi"]);
    let pi = id("pi");
    f.coordinator.start().unwrap();
    f.status().send(available()).unwrap();
    let older = f.models();
    f.coordinator.refresh(&pi).unwrap();
    f.status().send(available()).unwrap();
    f.notice(CheckChange::Status(pi.clone()));
    f.notice(CheckChange::Status(pi.clone()));

    let newer = CheckEvidence {
        cli_version: Some("3.0.0".into()),
        ..available()
    };
    let (other, calls) = second(&f);
    other.start().unwrap();
    answer_status(&calls, newer.clone());
    other_models(&calls)
        .send(Err(ModelProbeError::Failed))
        .unwrap();
    other.wait_idle(WAIT).unwrap();

    older.send(Err(ModelProbeError::TimedOut)).unwrap();
    f.status().send(newer).unwrap();
    f.models().send(Err(ModelProbeError::NoModels)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    assert_eq!(
        f.repo.load_model_cache(&pi).unwrap().unwrap().result,
        Err(ModelProbeError::NoModels)
    );
}

#[test]
fn an_inconclusive_program_search_keeps_the_current_model_process() {
    let f = Fixture::new(&["pi"]);
    let pi = id("pi");
    f.coordinator.start().unwrap();
    f.status().send(available()).unwrap();
    let running = f.models();
    f.coordinator.refresh(&pi).unwrap();
    f.status()
        .send(CheckEvidence {
            program: ProgramState::LookupFailed,
            ..Default::default()
        })
        .unwrap();
    f.notice(CheckChange::Status(pi.clone()));
    f.notice(CheckChange::Status(pi.clone()));
    running.send(Err(ModelProbeError::Unreadable)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    let row = f.repo.load_model_cache(&pi).unwrap().unwrap();
    assert_eq!(row.result, Err(ModelProbeError::Unreadable));
    assert_eq!(
        f.coordinator
            .status(&pi)
            .unwrap()
            .unwrap()
            .model_fingerprint,
        Some(row.fingerprint)
    );
    assert!(f.calls.try_recv().is_err());
}

#[test]
fn runner_panics_publish_each_failure_and_release_the_worker() {
    let f = Fixture::new(&["pi"]);
    f.coordinator.start().unwrap();
    drop(f.status());
    f.notice(CheckChange::Status(id("pi")));
    assert_eq!(
        f.coordinator.status(&id("pi")).unwrap().unwrap().result,
        Err(CheckFailure::Worker)
    );
    f.coordinator.refresh(&id("pi")).unwrap();
    f.status().send(available()).unwrap();
    drop(f.models());
    f.notice(CheckChange::Status(id("pi")));
    f.notice(CheckChange::Models(id("pi")));
    f.coordinator.wait_idle(WAIT).unwrap();
    assert_eq!(
        f.coordinator.model_error(&id("pi")),
        Some(CheckFailure::Worker)
    );
}

/// The host's repository can panic while a model row is published. The worker publishes
/// the failure, and every later call works, including a refresh that replaces whatever
/// the panicking write left in the repository.
#[test]
fn a_repository_panic_while_saving_models_leaves_the_coordinator_usable() {
    let f = Fixture::new(&["pi"]);
    let pi = id("pi");
    f.coordinator.start().unwrap();
    f.status().send(available()).unwrap();
    f.notice(CheckChange::Status(pi.clone()));
    let (repo, which) = (f.repo.clone(), pi.clone());
    f.repo.before_cache_write(move || {
        // Whether the write happened can't be known. Here, it did.
        let row = StoredModelCache {
            fingerprint: "left-behind".into(),
            revision: 1,
            result: Err(ModelProbeError::NoModels),
        };
        repo.put_models(&which, Some(row));
        panic!("the repository failed");
    });
    f.models().send(Err(ModelProbeError::Failed)).unwrap();
    f.notice(CheckChange::Models(pi.clone()));
    f.coordinator.wait_idle(WAIT).unwrap();
    assert_eq!(f.coordinator.model_error(&pi), Some(CheckFailure::Worker));

    f.coordinator.observe().unwrap();
    f.coordinator.refresh(&pi).unwrap();
    f.status().send(available()).unwrap();
    f.models().send(Err(ModelProbeError::NoModels)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    assert_eq!(f.coordinator.model_error(&pi), None);
    let status = f.coordinator.status(&pi).unwrap().unwrap();
    let row = f.repo.load_model_cache(&pi).unwrap().unwrap();
    assert_eq!(Some(row.fingerprint), status.model_fingerprint);
    assert_eq!(row.result, Err(ModelProbeError::NoModels));
    f.coordinator.shutdown();
}

struct FaultRunner(Result<CheckEvidence, CheckFailure>);
impl CheckRunner for FaultRunner {
    fn status(
        &self,
        _: &ResolvedLaunch,
        _: bool,
        _: &dyn Fn() -> bool,
    ) -> Result<CheckEvidence, CheckFailure> {
        self.0.clone()
    }
    fn models(
        &self,
        _: &ResolvedLaunch,
        _: &str,
        _: Duration,
        _: &dyn Fn() -> bool,
    ) -> Result<ModelList, LookupFailure> {
        Err(LookupFailure::Changed)
    }
}

#[test]
fn changing_program_rechecks_once_then_caches_a_typed_failure() {
    let f = Fixture::new(&["pi"]);
    let (notify, notices) = mpsc::channel();
    let c = StatusCoordinator::with_runner(
        f.store.clone(),
        Arc::new(FaultRunner(Ok(available()))),
        Instant::now,
        move |n| notify.send(n).unwrap(),
    )
    .unwrap();
    let pi = id("pi");
    c.start().unwrap();
    c.wait_idle(WAIT).unwrap();
    assert_eq!(
        notices.try_iter().collect::<Vec<_>>(),
        [
            CheckChange::Status(pi.clone()),
            CheckChange::Status(pi.clone()),
            CheckChange::Models(pi.clone())
        ]
    );
    assert_eq!(
        f.repo.load_model_cache(&pi).unwrap().unwrap().result,
        Err(ModelProbeError::ProgramLookupFailed)
    );
}

#[test]
fn transient_secret_and_settings_errors_are_evidence_for_launch() {
    let f = Fixture::new(&["pi"]);
    for error in [
        CheckFailure::Secret(SecretError::Unavailable),
        CheckFailure::Settings,
    ] {
        let c = StatusCoordinator::with_runner(
            f.store.clone(),
            Arc::new(FaultRunner(Err(error))),
            Instant::now,
            |_| {},
        )
        .unwrap();
        let evidence = c.before_launch(&id("pi")).unwrap();
        assert_eq!(evidence.result, Err(error));
        assert_eq!(evidence.launch_block, None);
    }
}

#[test]
fn peer_folders_only_change_checks_and_servers_only_change_agents_with_mcp() {
    let f = Fixture::new(&["pi"]);
    let mut old = f.settings.clone();
    let first = id("pi_0123456789abcdef");
    let mut account = old.instances[&id("pi")].clone();
    account.config_dir = Some("/fixture/first".into());
    old.instances.insert(first.clone(), account.clone());
    let mut new = old.clone();
    let second = id("pi_fedcba9876543210");
    account.config_dir = Some("/fixture/second".into());
    new.instances.insert(second.clone(), account);
    let changes = reconcile(&old, &new);
    assert_eq!(changes.launches, [second.clone()].into());
    assert_eq!(changes.checks, [first.clone(), second.clone()].into());
    let before = new.clone();
    new.mcp_servers.insert(
        McpServerId::new("one").unwrap(),
        McpServerConfig {
            display_name: "one".into(),
            enabled: true,
            transport: McpTransport::Http {
                url: "https://fixture.invalid".into(),
                headers: vec![],
            },
        },
    );
    // Cursor and Antigravity have no MCP, so their launches stay.
    let with_mcp: std::collections::BTreeSet<_> =
        ["claude", "codex", "opencode", "pi"].map(id).into();
    let with_mcp: std::collections::BTreeSet<_> =
        with_mcp.into_iter().chain([first, second]).collect();
    assert_eq!(reconcile(&before, &new).launches, with_mcp);
    // Agents see the name, so renaming it changes their launches too.
    let before = new.clone();
    let server = new.mcp_servers.values_mut().next().unwrap();
    server.display_name = "two".into();
    assert_eq!(reconcile(&before, &new).launches, with_mcp);
    // A server that's off has no effect.
    let before = new.clone();
    new.mcp_servers.values_mut().next().unwrap().enabled = false;
    let off = new.clone();
    new.mcp_servers.values_mut().next().unwrap().display_name = "three".into();
    assert_eq!(reconcile(&off, &new), InstanceChanges::default());
    assert_eq!(reconcile(&before, &off).launches, with_mcp);
}

#[test]
fn finishing_a_shared_refresh_does_not_fulfill_a_later_sign_in() {
    let f = Fixture::new(&["pi"]);
    let pi = id("pi");
    f.coordinator.start().unwrap();
    f.status().send(available()).unwrap();
    f.notice(CheckChange::Status(pi.clone()));
    let old = f.models();
    f.coordinator.refresh(&pi).unwrap();
    let paused = f.status();
    old.send(Err(ModelProbeError::Failed)).unwrap();
    f.notice(CheckChange::Models(pi.clone()));
    let ticket = f.coordinator.sign_in(&pi).unwrap();
    f.coordinator.sign_in_exited(ticket, Some(0)).unwrap();
    paused.send(available()).unwrap();
    f.status().send(available()).unwrap();
    f.models().send(Err(ModelProbeError::NoModels)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    assert_eq!(
        f.repo.load_model_cache(&pi).unwrap().unwrap().result,
        Err(ModelProbeError::NoModels)
    );
}

#[test]
fn a_signed_out_main_account_still_finishes_the_initial_lookup() {
    let f = Fixture::new(&["pi"]);
    let pi = id("pi");
    f.coordinator.start().unwrap();
    f.status().send(available()).unwrap();
    let old = f.models();
    let ticket = f.coordinator.sign_in(&pi).unwrap();
    f.coordinator.sign_in_exited(ticket, Some(0)).unwrap();
    f.status()
        .send(CheckEvidence {
            signed_in: Some(false),
            ..available()
        })
        .unwrap();
    old.send(Err(ModelProbeError::Failed)).unwrap();
    f.models().send(Err(ModelProbeError::NoModels)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    assert_eq!(
        f.repo.load_model_cache(&pi).unwrap().unwrap().result,
        Err(ModelProbeError::NoModels)
    );
}

#[test]
fn a_transient_secret_error_during_refresh_preserves_the_sign_in_lookup() {
    let f = Fixture::new(&["pi"]);
    let pi = id("pi");
    let ticket = f.coordinator.sign_in(&pi).unwrap();
    f.coordinator.sign_in_exited(ticket, Some(0)).unwrap();
    f.status().send(available()).unwrap();
    f.notice(CheckChange::Status(pi.clone()));
    let running = f.models();
    f.coordinator.refresh(&pi).unwrap();
    f.status()
        .0
        .send(Err(CheckFailure::Secret(SecretError::Unavailable)))
        .unwrap();
    f.notice(CheckChange::Status(pi.clone()));
    running.send(Err(ModelProbeError::NoModels)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    f.notice(CheckChange::Models(pi.clone()));
    assert_eq!(
        f.repo.load_model_cache(&pi).unwrap().unwrap().result,
        Err(ModelProbeError::NoModels)
    );
    assert!(f.calls.try_recv().is_err());
}

#[test]
fn an_inconclusive_sign_in_check_defers_models_until_the_next_launch_check() {
    for fault in [
        Some(Ok(CheckEvidence {
            program: ProgramState::LookupFailed,
            ..Default::default()
        })),
        Some(Err(CheckFailure::Secret(SecretError::Unavailable))),
        Some(Err(CheckFailure::Settings)),
        None, // Dropping the runner response panics this status action.
    ] {
        let mut f = Fixture::new(&["pi"]);
        let pi = id("pi");
        f.coordinator.start().unwrap();
        f.status().send(available()).unwrap();
        f.models().send(Err(ModelProbeError::Failed)).unwrap();
        f.coordinator.wait_idle(WAIT).unwrap();
        let ticket = f.coordinator.sign_in(&pi).unwrap();
        f.coordinator.sign_in_exited(ticket, Some(0)).unwrap();
        let status = f.status();
        if let Some(result) = fault {
            status.0.send(result).unwrap();
        } else {
            drop(status);
        }
        f.coordinator.wait_idle(WAIT).unwrap();
        assert!(f.calls.try_recv().is_err());
        f.settings.instances.get_mut(&pi).unwrap().display_name = Some("new name".into());
        f.save(2);
        f.coordinator.settings_changed().unwrap();
        f.coordinator.wait_idle(WAIT).unwrap();
        assert!(f.calls.try_recv().is_err());
        let launch = launch_async(&f.coordinator, pi.clone());
        f.status().send(available()).unwrap();
        launch.recv_timeout(WAIT).unwrap().unwrap();
        f.models().send(Err(ModelProbeError::NoModels)).unwrap();
        f.coordinator.wait_idle(WAIT).unwrap();
        assert_eq!(
            f.repo.load_model_cache(&pi).unwrap().unwrap().result,
            Err(ModelProbeError::NoModels)
        );
    }
}

#[test]
fn unchanged_cache_conflicts_publish_one_error_and_stop() {
    for version in ["2.0.0", "3.0.0"] {
        let f = Fixture::new(&["pi"]);
        let pi = id("pi");
        f.coordinator.start().unwrap();
        f.status().send(available()).unwrap();
        f.models().send(Err(ModelProbeError::Failed)).unwrap();
        f.coordinator.wait_idle(WAIT).unwrap();
        f.notice(CheckChange::Status(pi.clone()));
        f.notice(CheckChange::Models(pi.clone()));
        let original = f.repo.load_model_cache(&pi).unwrap();
        f.repo.reject_cache_writes();
        f.coordinator.refresh(&pi).unwrap();
        f.status()
            .send(CheckEvidence {
                cli_version: Some(version.into()),
                ..available()
            })
            .unwrap();
        f.models().send(Err(ModelProbeError::NoModels)).unwrap();
        f.coordinator.wait_idle(WAIT).unwrap();
        assert_eq!(f.coordinator.model_error(&pi), Some(CheckFailure::Cache));
        assert_eq!(f.repo.load_model_cache(&pi).unwrap(), original);
        assert_eq!(
            f.notices.try_iter().collect::<Vec<_>>(),
            [CheckChange::Status(pi.clone()), CheckChange::Models(pi)]
        );
        assert!(f.calls.try_recv().is_err());
    }
}

#[test]
fn an_unreadable_check_adopts_a_newer_shared_version_after_local_work_finished() {
    let f = Fixture::new(&["pi"]);
    let pi = id("pi");
    f.coordinator.start().unwrap();
    f.status().send(available()).unwrap();
    f.models().send(Err(ModelProbeError::Failed)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    f.notice(CheckChange::Status(pi.clone()));
    f.notice(CheckChange::Models(pi.clone()));

    let (other, calls) = second(&f);
    other.start().unwrap();
    answer_status(
        &calls,
        CheckEvidence {
            cli_version: Some("3.0.0".into()),
            ..available()
        },
    );
    other_models(&calls)
        .send(Err(ModelProbeError::NoModels))
        .unwrap();
    other.wait_idle(WAIT).unwrap();
    let newer = f.repo.load_model_cache(&pi).unwrap().unwrap();

    *f.clock.lock().unwrap() += Duration::from_secs(31);
    let launch = launch_async(&f.coordinator, pi.clone());
    f.status()
        .send(CheckEvidence {
            program: ProgramState::Unknown,
            cli_version: None,
            ..available()
        })
        .unwrap();
    launch.recv_timeout(WAIT).unwrap().unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    assert_eq!(
        f.coordinator
            .status(&pi)
            .unwrap()
            .unwrap()
            .model_fingerprint,
        Some(newer.fingerprint)
    );
    assert_eq!(
        f.notices.try_iter().collect::<Vec<_>>(),
        [CheckChange::Status(pi.clone()), CheckChange::Models(pi)]
    );
    assert!(f.calls.try_recv().is_err());
}

#[test]
fn unreadable_check_after_a_rename_preserves_the_unpublished_version() {
    let mut f = Fixture::new(&["pi"]);
    let pi = id("pi");
    f.coordinator.start().unwrap();
    f.status().send(available()).unwrap();
    f.models().send(Err(ModelProbeError::Failed)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    let old_key = f.repo.load_model_cache(&pi).unwrap().unwrap().fingerprint;
    *f.clock.lock().unwrap() += Duration::from_secs(31);
    let launch = launch_async(&f.coordinator, pi.clone());
    f.status()
        .send(CheckEvidence {
            cli_version: Some("3.0.0".into()),
            ..available()
        })
        .unwrap();
    let observed = launch
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap()
        .model_fingerprint
        .unwrap();
    assert_ne!(observed, old_key);
    let stale = f.models();
    f.settings.instances.get_mut(&pi).unwrap().display_name = Some("renamed".into());
    f.save(2);
    f.coordinator.settings_changed().unwrap();
    f.status()
        .send(CheckEvidence {
            program: ProgramState::Unknown,
            cli_version: None,
            ..available()
        })
        .unwrap();
    stale.send(Err(ModelProbeError::TimedOut)).unwrap();
    f.models().send(Err(ModelProbeError::NoModels)).unwrap();
    f.coordinator.wait_idle(WAIT).unwrap();
    let row = f.repo.load_model_cache(&pi).unwrap().unwrap();
    assert_eq!(
        (row.fingerprint, row.revision, row.result),
        (observed, 2, Err(ModelProbeError::NoModels))
    );
}

/// Reads fail and work again while a lookup reads its saved row. Neither a row nor an error
/// from that read may restart the withdrawn work.
#[test]
fn a_lookup_withdrawn_while_it_reads_its_row_restarts_nothing() {
    for read_fails in [false, true] {
        let f = Fixture::new(&["pi"]);
        let pi = id("pi");
        f.coordinator.refresh(&pi).unwrap();
        let (repo, coordinator) = (f.repo.clone(), Arc::downgrade(&f.coordinator));
        f.repo.before_cache_read(move || {
            repo.next_load(Some(RepositoryError::Unavailable));
            let synced = coordinator.upgrade().unwrap().settings_changed();
            assert_eq!(synced, Err(CheckFailure::Settings));
            if read_fails {
                repo.fail_next_cache_read();
            }
        });
        f.status().send(available()).unwrap();
        f.coordinator.wait_idle(WAIT).unwrap();
        assert!(f.calls.try_recv().is_err(), "it was restarted");
        assert!(f.repo.load_model_cache(&pi).unwrap().is_none());

        // The host's own read does restart it, with the same request for new models.
        f.coordinator.settings_changed().unwrap();
        f.status().send(available()).unwrap();
        f.models().send(Err(ModelProbeError::NoModels)).unwrap();
        f.coordinator.wait_idle(WAIT).unwrap();
        assert!(f.repo.load_model_cache(&pi).unwrap().is_some());
    }
}

/// A worker takes the fourth check while a failing load still has the gate. That load then
/// withdraws it before it can start.
#[test]
fn a_check_withdrawn_before_it_starts_restarts_nothing() {
    let f = Fixture::new(&["claude", "codex", "opencode", "pi"]);
    f.coordinator.start().unwrap();
    let mut held: Vec<_> = (0..3)
        .map(|_| match f.calls.recv_timeout(WAIT).unwrap() {
            Call::Status(_, _, reply) => reply,
            _ => panic!("expected status"),
        })
        .collect();

    let (reached, is_reached) = mpsc::channel();
    let (go_on, may_go_on) = mpsc::channel();
    f.repo.next_load(Some(RepositoryError::Unavailable));
    f.repo.after_load(move || {
        reached.send(()).unwrap();
        may_go_on.recv_timeout(WAIT).unwrap();
    });
    let coordinator = f.coordinator.clone();
    let failing = std::thread::spawn(move || coordinator.settings_changed());
    is_reached.recv_timeout(WAIT).unwrap();
    // Without its reply, the runner panics. That frees its worker without a read. If the
    // worker needs longer than this to take the check, the test still passes.
    drop(held.pop());
    std::thread::sleep(Duration::from_millis(200));
    go_on.send(()).unwrap();
    assert_eq!(failing.join().unwrap(), Err(CheckFailure::Settings));

    for reply in held {
        reply.send(available()).unwrap();
    }
    f.coordinator.wait_idle(WAIT).unwrap();
    assert!(f.calls.try_recv().is_err(), "it was restarted");
}
