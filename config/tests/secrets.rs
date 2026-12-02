//! Exercise the public save path against both stores with an isolated repository and clock.
mod common;
#[path = "secrets/failures.rs"]
mod failures;
#[path = "secrets/files.rs"]
mod files;
use agent_link_config::*;
use common::repository::{Fault, MemoryRepository};
use common::secret_store::memory;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tempfile::TempDir;

const MARKER: &str = "private-test-value";
struct Clock(Mutex<Duration>, Instant);
impl Default for Clock {
    fn default() -> Self {
        Self(Mutex::default(), Instant::now())
    }
}
impl SecretClock for Clock {
    fn instant(&self) -> Instant {
        self.1 + *self.0.lock().unwrap()
    }
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + *self.0.lock().unwrap()
    }
}
impl Clock {
    fn advance(&self, seconds: u64) {
        *self.0.lock().unwrap() += Duration::from_secs(seconds);
    }
}
struct App {
    _dir: TempDir,
    repo: Arc<MemoryRepository>,
    store: SettingsStore,
    ctx: MutationContext,
    clock: Arc<Clock>,
    backend: Arc<dyn SecretStore>,
}
impl App {
    fn new(file: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let config = SecretBackendConfig::PlaintextFile {
            folder: root.join("secrets"),
        };
        let backend = if file { config.store() } else { memory() };
        let drivers = DriverRegistry::builtin();
        let ctx = MutationContext::new(&drivers, None, |_| None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let role = RoleDescriptor::new(
            RoleId::new("author").unwrap(),
            "Author",
            RoleDefault::Instance(InstanceId::new("claude").unwrap()),
        );
        let host = Host::new(
            HostConfig::new(vec![role], root.join("accounts"), config),
            drivers,
        )
        .unwrap();
        let repo = MemoryRepository::empty();
        let clock = Arc::new(Clock::default());
        let store = SettingsStore::new(host, repo.clone())
            .with_secret_store(backend.clone(), clock.clone());
        store.load().unwrap();
        Self {
            _dir: dir,
            repo,
            store,
            ctx,
            clock,
            backend,
        }
    }
    fn change(&self, mutation: Value) -> Result<MutationOutcome, MutationError> {
        let revision = self.repo.revision().unwrap().unwrap();
        let req =
            MutationRequest::from_json(json!({"expected_revision":revision,"mutation":mutation}))
                .unwrap();
        self.store.mutate(req, &self.ctx)
    }
    fn set(&self, text: &str) -> SecretRef {
        let result = self
            .change(env("API", true, json!({"op":"set","value":text})))
            .unwrap();
        assert!(!format!("{result:?}").contains(text));
        let (_, row) = self.repo.row().unwrap();
        assert!(!row.contains(text));
        let row: Value = serde_json::from_str(&row).unwrap();
        serde_json::from_value(
            row["instances"]["claude"]["environment"][0]["value"]["reference"].clone(),
        )
        .unwrap()
    }
    /// A reference in this app's own store, as a new secret gets.
    fn reference(&self, id: &str) -> SecretRef {
        let store = &self.store.host().config().secret_backend;
        SecretRef {
            id: SecretId::new(id).unwrap(),
            backend: store.kind(),
            store: Some(store.store_id()),
        }
    }
    fn drain(&self) {
        // The read joins the same FIFO as already scheduled cleanup.
        assert_eq!(
            self.store
                .read_secret(&self.reference("absent"))
                .unwrap_err(),
            SecretError::Missing
        );
    }
}
/// A reference saved before schema version 3, which any plaintext store holds.
fn legacy(id: &str) -> SecretRef {
    SecretRef {
        id: SecretId::new(id).unwrap(),
        backend: SecretBackendKind::PlaintextFile,
        store: None,
    }
}
fn env(name: &str, secret: bool, value: Value) -> Value {
    json!({"type":"set_instance_env","instance_id":"claude","name":name,"secret":secret,"value":value})
}
#[test]
fn saves_replace_and_delete_each_version_even_within_one_minute() {
    for file in [false, true] {
        let app = App::new(file);
        let a = app.set(MARKER);
        assert_eq!(app.store.read_secret(&a).unwrap().expose(), MARKER);
        let b = app.set(MARKER);
        let c = app.set("another-private-value");
        assert_ne!(a, b);
        assert_ne!(b, c);
        app.drain();
        for old in [a, b] {
            assert_eq!(app.backend.get(&old.id).unwrap_err(), SecretError::Missing);
        }
        assert_eq!(
            app.store.read_secret(&c).unwrap().expose(),
            "another-private-value"
        );
        assert!(app.repo.journal_rows().is_empty());
    }
}
#[test]
fn failed_and_unknown_commits_clean_only_unreferenced_versions() {
    for file in [false, true] {
        let app = App::new(file);
        let old = app.set(MARKER);
        for fault in [
            Fault::Fails(RepositoryError::Unavailable),
            Fault::UnknownNotSaved,
        ] {
            app.repo.next_write(Some(fault));
            let result = app.change(env("API", true, json!({"op":"set","value":"discard-me"})));
            assert!(result.is_err());
            app.drain();
            assert!(app.repo.journal_rows().is_empty());
            assert_eq!(app.backend.get(&old.id).unwrap().expose(), MARKER);
        }
        app.repo.next_write(Some(Fault::UnknownSaved));
        let new = app.set("survivor");
        app.drain();
        assert_eq!(app.backend.get(&old.id).unwrap_err(), SecretError::Missing);
        assert_eq!(app.backend.get(&new.id).unwrap().expose(), "survivor");
    }
}
#[test]
fn crash_recovery_observes_age_and_sweep_limits_and_excludes_live_writes() {
    for file in [false, true] {
        let app = App::new(file);
        let lost = app.reference("lost");
        let live = app.reference("live");
        let reserve = |r: &SecretRef| app.repo.reserve_secret(r, app.clock.now()).unwrap();
        drop(reserve(&lost)); // Crash after reserve.
        let writing = reserve(&live);
        app.backend
            .put(&live.id, &SecretValue::new(MARKER))
            .unwrap();
        app.clock.advance(599);
        app.store.start_secret_recovery();
        app.drain();
        assert_eq!(app.repo.journal_rows().len(), 2);
        let save = || {
            app.change(
                json!({"type":"set_instance_display_name","instance_id":"claude","value":"Writer"}),
            )
            .unwrap();
            app.drain();
        };
        app.clock.advance(1);
        save();
        assert_eq!(app.repo.journal_rows().len(), 2);
        app.clock.advance(59);
        save();
        assert_eq!(app.repo.journal_rows(), vec![live.clone()]);
        drop(writing); // Crash after put.
        app.clock.advance(60);
        save();
        assert!(app.repo.journal_rows().is_empty());
        assert_eq!(app.backend.get(&live.id).unwrap_err(), SecretError::Missing);
    }
}
#[test]
fn corrupt_or_unreadable_settings_suspend_all_cleanup() {
    for file in [false, true] {
        let app = App::new(file);
        let key = app.reference("pending");
        drop(app.repo.reserve_secret(&key, app.clock.now()).unwrap());
        app.backend.put(&key.id, &SecretValue::new(MARKER)).unwrap();
        app.clock.advance(601);
        app.repo.put(8, "{");
        app.store.start_secret_recovery();
        app.drain();
        assert_eq!(app.repo.journal_rows(), vec![key.clone()]);
        assert_eq!(app.backend.get(&key.id).unwrap().expose(), MARKER);
    }
}
#[test]
fn stores_are_explicit_and_debug_hides_values() {
    let app = App::new(true);
    let mut r = app.set(MARKER);
    assert!(!format!("{:?}", app.store.read_secret(&r).unwrap()).contains(MARKER));
    r.backend = SecretBackendKind::OsKeychain;
    assert_eq!(
        app.store.read_secret(&r).unwrap_err(),
        SecretError::WrongBackend(SecretBackendKind::OsKeychain)
    );
}

#[test]
fn plain_and_secret_transitions_keep_the_value_and_do_not_reuse_an_id() {
    for file in [false, true] {
        let app = App::new(file);
        app.change(env("API", false, json!({"op":"set","value":MARKER})))
            .unwrap();
        app.change(env("API", true, json!({"op":"keep"}))).unwrap();
        let entry = || {
            let row = app.repo.row().unwrap().1;
            let json: Value = serde_json::from_str(&row).unwrap();
            json["instances"]["claude"]["environment"][0].clone()
        };
        let r: SecretRef = serde_json::from_value(entry()["value"]["reference"].clone()).unwrap();
        assert_eq!(app.store.read_secret(&r).unwrap().expose(), MARKER);
        assert!(!app.repo.row().unwrap().1.contains(MARKER));
        let mut rename = env("API", true, json!({"op":"keep"}));
        rename["new_name"] = json!("ALIAS");
        app.change(rename).unwrap();
        assert_eq!(
            entry(),
            json!({"name":"ALIAS","value":{"kind":"secret","reference":r}})
        );
        assert!(
            app.change(env("ALIAS", false, json!({"op":"keep"})))
                .is_err()
        );
        app.change(env("ALIAS", false, json!({"op":"set","value":"public"})))
            .unwrap();
        app.drain();
        assert_eq!(entry()["value"], json!({"kind":"plain","value":"public"}));
        assert_eq!(app.backend.get(&r.id).unwrap_err(), SecretError::Missing);
        app.change(json!({"type":"remove_instance_env","instance_id":"claude","name":"ALIAS"}))
            .unwrap();
        assert!(entry().is_null());
    }
}

#[test]
fn switching_backends_preserves_references_and_retries_deletion_only_in_their_store() {
    let app = App::new(true);
    let original = app.set(MARKER);
    let mut config = app.store.host().config().clone();
    config.secret_backend = SecretBackendConfig::OsKeychain {
        service: "offline".into(),
    };
    let host = Host::new(config, DriverRegistry::builtin()).unwrap();
    let alternate = memory();
    // A second host process uses the same repository but a different backend.
    let second = SettingsStore::new(host, app.repo.clone())
        .with_secret_store(alternate.clone(), app.clock.clone());
    let mutate = |mutation| {
        let req = MutationRequest::from_json(
            json!({"expected_revision":app.repo.revision().unwrap().unwrap(),"mutation":mutation}),
        )
        .unwrap();
        second.mutate(req, &app.ctx).unwrap()
    };
    mutate(env("API", true, json!({"op":"keep"})));
    assert_eq!(
        second.read_secret(&original).unwrap_err(),
        SecretError::WrongBackend(SecretBackendKind::PlaintextFile)
    );
    let out = mutate(env(
        "API",
        true,
        json!({"op":"set","value":"second-private-value"}),
    ));
    let instance = &out.settings.instances[&InstanceId::new("claude").unwrap()];
    let StoredValue::Secret { reference: new } = &instance.environment[0].value else {
        panic!("missing reference")
    };
    assert_eq!(new.backend, SecretBackendKind::OsKeychain);
    assert_eq!(
        second.read_secret(new).unwrap().expose(),
        "second-private-value"
    );
    assert_eq!(app.backend.get(&original.id).unwrap().expose(), MARKER);
    assert_eq!(app.repo.journal_rows(), vec![original.clone()]);
    app.store.start_secret_recovery();
    app.drain();
    assert_eq!(
        app.backend.get(&original.id).unwrap_err(),
        SecretError::Missing
    );
    assert_eq!(
        alternate.get(&new.id).unwrap().expose(),
        "second-private-value"
    );
    assert!(app.repo.journal_rows().is_empty());
}

/// Another engine that shares `repo` and the app's host, but uses `store` with `backend`.
fn engine(
    app: &App,
    repo: &Arc<MemoryRepository>,
    store: SecretBackendConfig,
    backend: &Arc<dyn SecretStore>,
) -> SettingsStore {
    let mut config = app.store.host().config().clone();
    config.secret_backend = store;
    let host = Host::new(config, DriverRegistry::builtin()).unwrap();
    SettingsStore::new(host, repo.clone()).with_secret_store(backend.clone(), app.clock.clone())
}

/// What the first variable of the `claude` instance refers to.
fn first_variable(settings: &AgentSettings) -> SecretRef {
    let instance = &settings.instances[&InstanceId::new("claude").unwrap()];
    let StoredValue::Secret { reference } = &instance.environment[0].value else {
        panic!("missing reference")
    };
    reference.clone()
}

/// Deleting an entry that isn't there succeeds. So if an engine with another folder or
/// service of the same kind took the first engine's cleanup, it would only seem to delete
/// the values, and drop the rows that keep them deletable.
#[test]
fn another_store_of_the_same_kind_never_takes_the_first_ones_cleanup() {
    let app = App::new(true);
    let root = app._dir.path().canonicalize().unwrap();
    let files = |name: &str| SecretBackendConfig::PlaintextFile {
        folder: root.join(name),
    };
    let keychain = |service: &str| SecretBackendConfig::OsKeychain {
        service: service.into(),
    };
    for (first, second) in [
        (files("first"), files("second")),
        (keychain("first"), keychain("second")),
    ] {
        let kind = first.kind();
        // Real files, but never the real keychain.
        let backend = |store: &SecretBackendConfig| match store.kind() {
            SecretBackendKind::PlaintextFile => store.store(),
            SecretBackendKind::OsKeychain => memory(),
        };
        let (first_backend, second_backend) = (backend(&first), backend(&second));
        let repo = MemoryRepository::empty();
        let one = engine(&app, &repo, first, &first_backend);
        let two = engine(&app, &repo, second, &second_backend);
        one.load().unwrap();
        let set = |engine: &SettingsStore, text: &str| {
            let revision = repo.revision().unwrap().unwrap();
            let mutation = env("API", true, json!({"op":"set","value":text}));
            let request = json!({"expected_revision":revision,"mutation":mutation});
            let request = MutationRequest::from_json(request).unwrap();
            first_variable(&engine.mutate(request, &app.ctx).unwrap().settings)
        };
        // The read joins the same FIFO as already scheduled cleanup.
        let drain = |engine: &SettingsStore| {
            let absent = SecretRef {
                id: SecretId::new("absent").unwrap(),
                backend: kind,
                store: None,
            };
            assert_eq!(
                engine.read_secret(&absent).unwrap_err(),
                SecretError::Missing
            );
        };

        let original = set(&one, MARKER);
        // And a write that stopped before its save.
        let orphan = SecretRef {
            id: SecretId::new("orphan").unwrap(),
            ..original.clone()
        };
        drop(repo.reserve_secret(&orphan, app.clock.now()).unwrap());
        first_backend
            .put(&orphan.id, &SecretValue::new(MARKER))
            .unwrap();
        // The second engine can't read the first one's secret, but it can replace it.
        assert_eq!(
            two.read_secret(&original).unwrap_err(),
            SecretError::WrongBackend(kind)
        );
        let new = set(&two, "second-private-value");
        app.clock.advance(601);
        two.start_secret_recovery();
        drain(&two);
        let mut journal = vec![original.clone(), orphan.clone()];
        journal.sort();
        assert_eq!(repo.journal_rows(), journal, "{kind:?}");
        for kept in [&original, &orphan] {
            assert_eq!(first_backend.get(&kept.id).unwrap().expose(), MARKER);
        }

        // Only the first engine deletes them.
        one.start_secret_recovery();
        drain(&one);
        assert!(repo.journal_rows().is_empty());
        for gone in [&original, &orphan] {
            let deleted = first_backend.get(&gone.id).unwrap_err();
            assert_eq!(deleted, SecretError::Missing);
        }
        let kept = two.read_secret(&new).unwrap();
        assert_eq!(kept.expose(), "second-private-value");
        assert_eq!(
            one.read_secret(&new).unwrap_err(),
            SecretError::WrongBackend(kind)
        );
    }
}

#[test]
fn a_secret_saved_before_version_3_belongs_to_any_store_of_its_kind() {
    let app = App::new(true);
    let saved = app.set(MARKER);
    // Version 2 saved no store, and its upgrade can't know it.
    let (revision, json) = app.repo.row().unwrap();
    let store = saved.store.as_ref().unwrap().as_str();
    let json = json.replace(&format!(r#""store":"{store}""#), r#""store":null"#);
    app.repo.put(revision + 1, json);
    let old = SecretRef {
        store: None,
        ..saved
    };
    assert_eq!(app.store.read_secret(&old).unwrap().expose(), MARKER);
    let new = app.set("replacement");
    app.drain();
    assert!(app.repo.journal_rows().is_empty());
    assert_eq!(app.backend.get(&old.id).unwrap_err(), SecretError::Missing);
    assert_eq!(
        new.store,
        Some(app.store.host().config().secret_backend.store_id())
    );
}

/// A reference saved before version 3 doesn't know its store, so any store of its kind can
/// read and delete it. Deleting it from a store that doesn't have it only seems to work, so
/// only a store that removed it may drop its row. Otherwise the value would stay for good.
#[test]
fn a_secret_saved_before_version_3_stays_journaled_until_a_store_that_had_it_deletes_it() {
    let app = App::new(true);
    let root = app._dir.path().canonicalize().unwrap();
    let files = |name: &str| SecretBackendConfig::PlaintextFile {
        folder: root.join(name),
    };
    let keychain = |service: &str| SecretBackendConfig::OsKeychain {
        service: service.into(),
    };
    for (first, second) in [
        (files("first"), files("second")),
        (keychain("first"), keychain("second")),
    ] {
        let kind = first.kind();
        // Real files, but never the real keychain.
        let backend = |store: &SecretBackendConfig| match store.kind() {
            SecretBackendKind::PlaintextFile => store.store(),
            SecretBackendKind::OsKeychain => memory(),
        };
        let (first_backend, second_backend) = (backend(&first), backend(&second));
        let repo = MemoryRepository::empty();
        let one = engine(&app, &repo, first, &first_backend);
        let two = engine(&app, &repo, second, &second_backend);
        one.load().unwrap();
        let set = |engine: &SettingsStore, text: &str| {
            let revision = repo.revision().unwrap().unwrap();
            let mutation = env("API", true, json!({"op":"set","value":text}));
            let request = json!({"expected_revision":revision,"mutation":mutation});
            let request = MutationRequest::from_json(request).unwrap();
            first_variable(&engine.mutate(request, &app.ctx).unwrap().settings)
        };
        // The read joins the same FIFO as already scheduled cleanup.
        let drain = |engine: &SettingsStore| {
            let absent = SecretRef {
                id: SecretId::new("absent").unwrap(),
                backend: kind,
                store: None,
            };
            let missing = engine.read_secret(&absent).unwrap_err();
            assert_eq!(missing, SecretError::Missing);
        };

        let saved = set(&one, MARKER);
        // Version 2 saved no store, and its upgrade can't know it.
        let (revision, json) = repo.row().unwrap();
        let store = saved.store.as_ref().unwrap().as_str();
        let json = json.replace(&format!(r#""store":"{store}""#), r#""store":null"#);
        repo.put(revision + 1, json);
        let old = SecretRef {
            store: None,
            ..saved
        };
        // Either store may read it, but only the first one has it.
        assert_eq!(one.read_secret(&old).unwrap().expose(), MARKER);
        assert_eq!(two.read_secret(&old).unwrap_err(), SecretError::Missing);

        // The second engine retires it, and neither its cleanup nor its sweep drops the row.
        let new = set(&two, "second-private-value");
        drain(&two);
        two.start_secret_recovery();
        drain(&two);
        assert_eq!(repo.journal_rows(), vec![old.clone()], "{kind:?}");
        assert_eq!(first_backend.get(&old.id).unwrap().expose(), MARKER);

        // The first engine's sweep deletes the value, and only then the row.
        one.start_secret_recovery();
        drain(&one);
        assert!(repo.journal_rows().is_empty(), "{kind:?}");
        let deleted = first_backend.get(&old.id).unwrap_err();
        assert_eq!(deleted, SecretError::Missing);
        let kept = two.read_secret(&new).unwrap();
        assert_eq!(kept.expose(), "second-private-value");
    }
}

#[test]
fn a_store_id_names_the_exact_store_and_never_its_text() {
    let keychain = |service: &str| SecretBackendConfig::OsKeychain {
        service: service.into(),
    };
    let files = |folder: &str| SecretBackendConfig::PlaintextFile {
        folder: folder.into(),
    };
    // It's saved, so it can never change.
    assert_eq!(
        keychain("example-service").store_id().as_str(),
        "st_76a1685f3c12903be15971f0f5920e97"
    );
    assert_eq!(
        files("/example/secrets").store_id().as_str(),
        "st_be8670f8a2faffba774f86f58453d7a5"
    );
    let stores = [
        keychain("private-service"),
        keychain("private-service "),
        keychain("/private-service"),
        files("/private-service"),
        files("/private-service/"),
    ];
    let ids: std::collections::BTreeSet<_> = stores.iter().map(|s| s.store_id()).collect();
    assert_eq!(ids.len(), stores.len());
    assert!(ids.iter().all(|id| !id.as_str().contains("private")));

    let store = keychain("private-service");
    let reference = |backend, store| SecretRef {
        id: SecretId::new("key").unwrap(),
        backend,
        store,
    };
    let own = Some(store.store_id());
    let other = Some(keychain("other").store_id());
    assert!(store.holds(&reference(SecretBackendKind::OsKeychain, own.clone())));
    assert!(store.holds(&reference(SecretBackendKind::OsKeychain, None)));
    assert!(!store.holds(&reference(SecretBackendKind::OsKeychain, other)));
    assert!(!store.holds(&reference(SecretBackendKind::PlaintextFile, own)));
    assert!(!store.holds(&reference(SecretBackendKind::PlaintextFile, None)));
}

#[test]
fn recovery_with_a_pre_epoch_cutoff_only_retries_deletions() {
    let app = App::new(false);
    let old = app.set(MARKER);
    let orphan = app.reference("abandoned");
    let before_epoch = SystemTime::UNIX_EPOCH - Duration::from_secs(1_000);
    drop(app.repo.reserve_secret(&orphan, before_epoch).unwrap());
    app.repo
        .next_journal_fault(common::repository::JournalFault::Claim);
    let new = app.set("replacement");
    app.drain();
    app.store.start_secret_recovery();
    app.drain();
    assert_eq!(app.repo.journal_rows(), vec![orphan]);
    assert_eq!(app.backend.get(&old.id).unwrap_err(), SecretError::Missing);
    assert_eq!(app.backend.get(&new.id).unwrap().expose(), "replacement");
}
