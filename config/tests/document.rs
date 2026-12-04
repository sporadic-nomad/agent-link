//! What the saved document looks like, and how it's loaded, created, locked and upgraded.
//! `document/rules.rs` has the rules for its contents, and `document/driver_rules.rs` has
//! the ones that loads never use.

mod common;

#[path = "document/driver_rules.rs"]
mod driver_rules;
#[path = "document/rules.rs"]
mod rules;

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

use agent_link_config::{
    AgentInstanceConfig, AgentSettings, CommitOutcome, DriverRegistry, Host, HostConfig,
    InstanceId, LoadError, LoadedSettings, LockReason, LockedSettings, MAX_DOCUMENT_BYTES,
    MAX_INSTANCES, NamedValue, RepositoryError, RoleDefault, RoleDescriptor, RoleId,
    SCHEMA_VERSION, SecretBackendConfig, SecretBackendKind, SecretId, SecretRef, SecretStoreId,
    SettingsCommit, SettingsPlace, SettingsProblem, SettingsRepository, SettingsStore,
    StoredSettings, StoredValue, UpgradeStep,
};
use common::repository::{Fault, MemoryRepository};
use common::{TestProfile, wrong_choices};
use serde_json::{Map, Value, json};

const BUILTINS: [&str; 6] = ["antigravity", "claude", "codex", "cursor", "opencode", "pi"];

/// An extra account's ID.
const ACCOUNT: &str = "claude_0123456789abcdef";

fn id(id: &str) -> InstanceId {
    InstanceId::new(id).unwrap()
}

fn role(id: &str) -> RoleId {
    RoleId::new(id).unwrap()
}

/// An absolute path on every platform. Nothing is created there.
fn folder(name: &str) -> String {
    let folder = std::env::temp_dir().join(name);
    folder.to_str().unwrap().to_owned()
}

/// The built-in drivers, then a terminal-only host driver for each ID.
fn drivers(extra: &[&str]) -> DriverRegistry {
    let mut drivers = DriverRegistry::builtin();
    for id in extra {
        drivers.register(TestProfile::new(id).driver()).unwrap();
    }
    drivers
}

/// Three roles. `writer` uses `claude`, and `reviewer` follows `editor`, which follows it.
fn host(drivers: DriverRegistry) -> Host {
    let follows = |other| RoleDefault::FollowRole(role(other));
    let roles = vec![
        RoleDescriptor::new(role("reviewer"), "Reviewer", follows("editor")),
        RoleDescriptor::new(role("editor"), "Editor", follows("writer")),
        RoleDescriptor::new(
            role("writer"),
            "Writer",
            RoleDefault::Instance(id("claude")),
        ),
    ];
    let secrets = SecretBackendConfig::OsKeychain {
        service: "test-service".into(),
    };
    let config = HostConfig::new(roles, folder("accounts").into(), secrets);
    Host::new(config, drivers).unwrap()
}

fn store(repository: &Arc<MemoryRepository>) -> SettingsStore {
    store_with(repository, &[])
}

/// One engine. Its host also registers these drivers.
fn store_with(repository: &Arc<MemoryRepository>, extra: &[&str]) -> SettingsStore {
    SettingsStore::new(host(drivers(extra)), repository.clone())
}

/// The revision and settings, which must not be locked.
fn ready(store: &SettingsStore) -> (u64, AgentSettings) {
    match store.load().unwrap() {
        LoadedSettings::Ready {
            revision, settings, ..
        } => (revision, settings),
        LoadedSettings::Locked(locked) => panic!("{locked:?}"),
    }
}

/// The settings, and the instances that the load added.
fn ready_with_added(store: &SettingsStore) -> (AgentSettings, BTreeSet<InstanceId>) {
    match store.load().unwrap() {
        LoadedSettings::Ready {
            settings, added, ..
        } => (settings, added),
        LoadedSettings::Locked(locked) => panic!("{locked:?}"),
    }
}

/// A locked result, which has no other fields.
fn locked(schema_version: Option<u32>, revision: u64, reason: LockReason) -> LoadedSettings {
    LoadedSettings::Locked(LockedSettings {
        schema_version,
        revision,
        reason,
    })
}

/// How a new instance is saved: it's turned on, and nothing else is chosen.
fn new_instance(driver_id: &str) -> Value {
    json!({
        "driver_id": driver_id,
        "display_name": null,
        "accent_color": null,
        "enabled": true,
        "program": null,
        "config_dir": null,
        "model_choice": null,
        "custom_models": [],
        "extra_args": null,
        "inherit_credentials": null,
        "environment": [],
        "driver_fields": {},
        "disabled_mcp_servers": [],
    })
}

/// A new document with the built-in instance of each of these drivers.
fn new_document<'a>(drivers: impl IntoIterator<Item = &'a str>) -> Value {
    let instances: Map<_, _> = drivers
        .into_iter()
        .map(|driver| (driver.to_owned(), new_instance(driver)))
        .collect();
    json!({
        "schema_version": 4,
        "roles": {},
        "instances": instances,
        "mcp_servers": {},
    })
}

/// Version 4 with every kind of value, two unknown drivers, and an unknown role and field.
/// It has a secret reference in each place that can save one, with and without a store.
/// **If this has to change, the schema version must too, with a step to upgrade the old one.**
fn full_document() -> Value {
    let mut document = new_document(BUILTINS);
    document["roles"] = json!({ "writer": ACCOUNT, "unknown_role": "codex" });
    document["instances"][ACCOUNT] = json!({
        "driver_id": "claude",
        "display_name": "Second account",
        "accent_color": "#3366fF",
        "enabled": false,
        "program": folder("my agent"),
        "config_dir": folder("account"),
        "model_choice": { "model": "opus", "effort": "high" },
        "custom_models": ["my-model", "other/model"],
        "extra_args": "--add-dir 'a b'",
        "inherit_credentials": true,
        "environment": [
            { "name": "REGION", "value": { "kind": "plain", "value": "north" } },
            { "name": "EMPTY", "value": { "kind": "plain", "value": "" } },
            { "name": "TOKEN", "value": {
                "kind": "secret",
                "reference": {
                    "id": "s0123456789abcdef",
                    "backend": "os_keychain",
                    "store": "st_00112233445566778899aabbccddeeff",
                },
            } },
        ],
        "driver_fields": {
            "auto_compact_window": { "kind": "plain", "value": "300000" },
            "from_a_newer_release": { "kind": "plain", "value": true },
        },
        "disabled_mcp_servers": ["files"],
    });
    document["instances"]["cursor"]["driver_fields"] = json!({
        "api_key": {
            "kind": "secret",
            "reference": { "id": "cursor-key", "backend": "plaintext_file", "store": null },
        },
    });
    document["instances"]["robot"] = new_instance("robot");
    document["instances"]["robot"]["enabled"] = json!(false);
    document["instances"]["robot"]["driver_fields"] = json!({
        "key": {
            "kind": "secret",
            "reference": { "id": "robot-key", "backend": "os_keychain", "store": null },
        },
        "options": { "kind": "plain", "value": {
            "list": [1, -2, 18446744073709551615_u64, 0.5, true, null, "text", {}],
            "nested": { "": [], "kind": "secret", "value": "not really a secret" },
        } },
        "nothing": { "kind": "plain", "value": null },
        // Many numbers like this one change if they aren't read exactly.
        "number": { "kind": "plain", "value": 0.48210128166007077 },
    });
    document["instances"]["gone_fedcba9876543210"] = new_instance("gone");
    document["instances"]["gone_fedcba9876543210"]["config_dir"] = json!(folder("gone"));
    document["mcp_servers"] = json!({
        "files": {
            "display_name": "Files",
            "enabled": true,
            "transport": {
                "type": "stdio",
                "executable": folder("server"),
                "args": ["--root", ""],
                "environment": [
                    { "name": "MODE", "value": { "kind": "plain", "value": "fast" } },
                    { "name": "FILES_TOKEN", "value": {
                        "kind": "secret",
                        "reference": { "id": "files-token", "backend": "plaintext_file", "store": null },
                    } },
                ],
            },
        },
        "search": {
            "display_name": "Search",
            "enabled": false,
            "transport": {
                "type": "http",
                "url": "https://example.com/mcp",
                "headers": [
                    { "name": "Authorization", "value": {
                        "kind": "secret",
                        "reference": {
                            "id": "search-token",
                            "backend": "os_keychain",
                            "store": "st_ffeeddccbbaa99887766554433221100",
                        },
                    } },
                ],
            },
        },
    });
    document
}

/// Where `full_document` has its secret references.
fn references() -> [String; 5] {
    [
        format!("/instances/{ACCOUNT}/environment/2/value/reference"),
        "/instances/cursor/driver_fields/api_key/reference".into(),
        "/instances/robot/driver_fields/key/reference".into(),
        "/mcp_servers/files/transport/environment/1/value/reference".into(),
        "/mcp_servers/search/transport/headers/0/value/reference".into(),
    ]
}

/// Its references as versions before 3 saved them, without a store.
fn without_stores(document: &mut Value) {
    for pointer in references() {
        let reference = document.pointer_mut(&pointer).unwrap();
        reference.as_object_mut().unwrap().remove("store").unwrap();
    }
}

/// Its references after an upgrade from an earlier version, which didn't save their store.
fn with_unknown_stores(document: &mut Value) {
    for pointer in references() {
        document.pointer_mut(&pointer).unwrap()["store"] = Value::Null;
    }
}

fn parse(json: &str) -> Value {
    serde_json::from_str(json).unwrap()
}

// First start

#[test]
fn a_first_start_saves_the_defaults_as_revision_1() {
    assert_eq!(SCHEMA_VERSION, 4);
    let repository = MemoryRepository::empty();
    let store = store_with(&repository, &["robot"]);
    let (revision, settings) = ready(&store);
    assert_eq!(revision, 1);

    let expected = new_document(BUILTINS.into_iter().chain(["robot"]));
    let (revision, saved) = repository.row().unwrap();
    assert_eq!((revision, parse(&saved)), (1, expected));
    assert_eq!(serde_json::to_string(&settings).unwrap(), saved);
    assert_eq!(repository.writes(), [(None, saved.clone())]);
    assert_eq!(settings, AgentSettings::new(store.host().drivers()));
    for (instance_id, instance) in &settings.instances {
        let driver = instance.driver(store.host().drivers()).unwrap();
        assert_eq!(driver.id, instance_id.as_str());
        assert_eq!(*instance, AgentInstanceConfig::new(&driver.id));
    }

    // Later loads only read it.
    assert_eq!(ready(&store), (1, settings));
    assert_eq!(repository.writes().len(), 1);
    assert_eq!(repository.row(), Some((1, saved)));
}

#[test]
fn defaults_that_break_a_limit_are_never_saved() {
    let robots: Vec<_> = (0..MAX_INSTANCES).map(|n| format!("robot{n}")).collect();
    let fits = MAX_INSTANCES - BUILTINS.len();
    let names: Vec<_> = robots.iter().map(String::as_str).collect();

    let repository = MemoryRepository::empty();
    let (_, settings) = ready(&store_with(&repository, &names[..fits]));
    assert_eq!(settings.instances.len(), MAX_INSTANCES);

    let repository = MemoryRepository::empty();
    let error = store_with(&repository, &names[..=fits]).load().unwrap_err();
    let LoadError::Defaults(error) = error else {
        panic!("{error:?}");
    };
    assert_eq!(error.place, SettingsPlace::Document);
    assert_eq!(error.problem, SettingsProblem::TooMany);
    assert_eq!((repository.row(), repository.writes()), (None, vec![]));
}

#[test]
fn roles_use_the_hosts_defaults_until_they_are_assigned() {
    let host = host(drivers(&[]));
    let mut settings = AgentSettings::new(host.drivers());
    let uses = |settings: &AgentSettings| {
        ["writer", "editor", "reviewer"].map(|name| {
            let instance = settings.instance_for(&role(name), &host).unwrap();
            instance.to_string()
        })
    };
    assert!(settings.roles.is_empty());
    assert_eq!(uses(&settings), ["claude", "claude", "claude"]);

    // The roles that follow it use its current instance, not only its default.
    settings.roles.insert(role("writer"), id("pi"));
    assert_eq!(uses(&settings), ["pi", "pi", "pi"]);
    settings.roles.insert(role("editor"), id("codex"));
    assert_eq!(uses(&settings), ["pi", "codex", "codex"]);
    settings.roles.insert(role("reviewer"), id("claude"));
    assert_eq!(uses(&settings), ["pi", "codex", "claude"]);

    // The host doesn't have this role, even if it's saved.
    settings.roles.insert(role("unknown"), id("codex"));
    assert_eq!(settings.instance_for(&role("unknown"), &host), None);
}

// Two engines

/// The defaults, as another engine saved them with a name for one instance.
fn another_engines_document() -> Value {
    let mut document = new_document(BUILTINS);
    document["instances"]["codex"]["display_name"] = json!("From the other engine");
    document
}

#[test]
fn if_another_engine_starts_first_its_row_is_used() {
    let repository = MemoryRepository::empty();
    let theirs = another_engines_document().to_string();
    repository.before_write({
        let (repository, theirs) = (repository.clone(), theirs.clone());
        move || repository.put(7, theirs)
    });
    let (revision, settings) = ready(&store(&repository));
    let name = settings.instances[&id("codex")].display_name.as_deref();
    assert_eq!((revision, name), (7, Some("From the other engine")));
    assert_eq!(repository.row(), Some((7, theirs)));
    assert_eq!((repository.loads(), repository.writes().len()), (2, 1));
}

#[test]
fn two_engines_that_start_together_load_the_same_row() {
    let repository = MemoryRepository::empty();
    // Both have found no row when they reach this point.
    let both = Arc::new(Barrier::new(2));
    for _ in 0..2 {
        let both = both.clone();
        repository.before_write(move || {
            both.wait();
        });
    }
    let engines = [(); 2].map(|()| {
        let repository = repository.clone();
        std::thread::spawn(move || ready(&store(&repository)))
    });
    let [first, second] = engines.map(|engine| engine.join().unwrap());
    assert_eq!(first, second);
    assert_eq!(first.0, 1);
    assert_eq!(repository.writes().len(), 2);
    let (revision, saved) = repository.row().unwrap();
    assert_eq!((revision, parse(&saved)), (1, new_document(BUILTINS)));
}

// Keeping data

#[test]
fn every_value_is_read_and_written_back_unchanged() {
    let document = full_document();
    let repository = MemoryRepository::with_row(4, document.to_string());
    let store = store(&repository);
    let (revision, settings) = ready(&store);
    assert_eq!(revision, 4);
    assert_eq!(serde_json::to_value(&settings).unwrap(), document);
    let saved = serde_json::to_string(&settings).unwrap();
    assert_eq!(parse(&saved), document);
    assert!(saved.contains("0.48210128166007077"));
    repository.put(5, saved);
    assert_eq!(ready(&store), (5, settings.clone()));
    assert_eq!(repository.writes(), []);

    // Check the types too, and not only the JSON.
    let account = &settings.instances[&id(ACCOUNT)];
    assert_eq!(account.driver_id, "claude");
    assert_eq!(account.display_name.as_deref(), Some("Second account"));
    assert_eq!(account.accent_color.as_deref(), Some("#3366fF"));
    assert!(!account.enabled);
    assert_eq!(account.program, Some(folder("my agent")));
    assert_eq!(account.config_dir, Some(folder("account")));
    let choice = account.model_choice.as_ref().unwrap();
    assert_eq!(
        (choice.model.as_str(), choice.effort.as_deref()),
        ("opus", Some("high"))
    );
    assert_eq!(account.custom_models, ["my-model", "other/model"]);
    assert_eq!(account.extra_args.as_deref(), Some("--add-dir 'a b'"));
    assert_eq!(account.inherit_credentials, Some(true));
    let reference = SecretRef {
        id: SecretId::new("s0123456789abcdef").unwrap(),
        backend: SecretBackendKind::OsKeychain,
        store: Some(SecretStoreId::new("st_00112233445566778899aabbccddeeff").unwrap()),
    };
    let expected = [
        NamedValue::new("REGION", StoredValue::plain("north")),
        NamedValue::new("EMPTY", StoredValue::plain("")),
        NamedValue::new("TOKEN", StoredValue::Secret { reference }),
    ];
    assert_eq!(account.environment, expected);
    let newer = &account.driver_fields["from_a_newer_release"];
    assert_eq!(*newer, StoredValue::plain(true));
    let disabled: Vec<_> = account.disabled_mcp_servers.iter().collect();
    assert_eq!(disabled[0].as_str(), "files");
    assert_eq!((disabled.len(), settings.mcp_servers.len()), (1, 2));
}

#[test]
fn an_unknown_driver_is_unavailable_until_it_is_registered() {
    let document = full_document();
    let repository = MemoryRepository::with_row(4, document.to_string());
    let (_, settings) = ready(&store(&repository));
    let known = drivers(&[]);
    for instance in ["robot", "gone_fedcba9876543210"] {
        assert_eq!(settings.instances[&id(instance)].driver(&known), None);
    }
    let account = &settings.instances[&id(ACCOUNT)];
    assert_eq!(account.driver(&known).unwrap().id, "claude");

    // It keeps its own settings, such as being turned off.
    let (_, registered) = ready(&store_with(&repository, &["robot"]));
    assert_eq!(registered, settings);
    let robot = &registered.instances[&id("robot")];
    assert_eq!(robot.driver(&drivers(&["robot"])).unwrap().id, "robot");
}

#[test]
fn a_newly_registered_driver_gets_its_instance_and_nothing_else_changes() {
    let document = full_document().to_string();
    let repository = MemoryRepository::with_row(4, document.clone());
    let (_, before) = ready(&store(&repository));
    let (revision, mut after) = ready(&store_with(&repository, &["newcomer"]));
    assert_eq!(revision, 4);
    let added = after.instances.remove(&id("newcomer"));
    assert_eq!(added, Some(AgentInstanceConfig::new("newcomer")));
    assert_eq!(after, before);
    // Loading doesn't save it, so engines with different drivers never compete.
    assert_eq!(repository.row(), Some((4, document)));
    assert_eq!(repository.writes(), []);
}

/// A document with 100 instances, most of them extra accounts for Pi.
fn document_with_100_instances() -> Value {
    let mut document = new_document(BUILTINS);
    for n in 0..MAX_INSTANCES - BUILTINS.len() {
        let account = format!("pi_{n:016x}");
        let mut instance = new_instance("pi");
        instance["config_dir"] = json!(folder(&account));
        document["instances"][&account] = instance;
    }
    document
}

#[test]
fn a_newly_registered_driver_never_locks_settings_that_are_full() {
    let document = document_with_100_instances();
    let repository = MemoryRepository::with_row(4, document.to_string());
    let (_, settings) = ready(&store(&repository));
    assert_eq!(settings.instances.len(), MAX_INSTANCES);
    let (_, mut settings) = ready(&store_with(&repository, &["newcomer"]));
    assert_eq!(settings.instances.len(), MAX_INSTANCES + 1);
    // It can be saved again once an account is removed.
    let error = settings.check().unwrap_err();
    assert_eq!(error.problem, SettingsProblem::TooMany);
    settings.instances.remove(&id("pi_0000000000000000"));
    assert_eq!(settings.check(), Ok(()));
}

#[test]
fn new_drivers_never_stop_other_changes_from_being_saved() {
    let document = document_with_100_instances();
    let repository = MemoryRepository::with_row(4, document.to_string());
    let store = store_with(&repository, &["new1", "new2"]);
    let (mut settings, added) = ready_with_added(&store);
    assert_eq!(settings.instances.len(), MAX_INSTANCES + 2);
    assert_eq!(added, BTreeSet::from([id("new1"), id("new2")]));
    let save = |settings: &AgentSettings| {
        let json = store.json_to_save(settings, &added);
        json.map(|json| parse(&json)).map_err(|error| error.problem)
    };

    // Only the saved instances are in the text, and the next load adds the others again.
    let codex = settings.instances.get_mut(&id("codex")).unwrap();
    codex.display_name = Some("Renamed".into());
    let mut expected = document.clone();
    expected["instances"]["codex"]["display_name"] = json!("Renamed");
    assert_eq!(save(&settings), Ok(expected.clone()));
    repository.put(5, expected.to_string());
    assert_eq!(ready_with_added(&store), (settings.clone(), added.clone()));
    let account = "pi_0000000000000000";
    let removed = settings.instances.remove(&id(account)).unwrap();
    expected["instances"]
        .as_object_mut()
        .unwrap()
        .remove(account);
    assert_eq!(save(&settings), Ok(expected.clone()));

    // A changed one needs a place of its own.
    let new1 = settings.instances.get_mut(&id("new1")).unwrap();
    new1.enabled = false;
    expected["instances"]["new1"] = new_instance("new1");
    expected["instances"]["new1"]["enabled"] = json!(false);
    assert_eq!(save(&settings), Ok(expected));
    settings.instances.insert(id(account), removed);
    assert_eq!(save(&settings), Err(SettingsProblem::TooMany));
}

#[test]
fn a_new_drivers_instance_is_saved_once_a_role_uses_it() {
    let repository = MemoryRepository::with_row(4, new_document(BUILTINS).to_string());
    let mut drivers = drivers(&["other"]);
    let robot = TestProfile::full("robot").driver();
    drivers.register(robot).unwrap();
    let store = SettingsStore::new(host(drivers), repository);
    let (mut settings, added) = ready_with_added(&store);
    assert_eq!(added, BTreeSet::from([id("other"), id("robot")]));
    let save = |settings: &AgentSettings, added: &BTreeSet<InstanceId>| {
        parse(&store.json_to_save(settings, added).unwrap())
    };
    assert_eq!(save(&settings, &added), new_document(BUILTINS));
    settings.roles.insert(role("writer"), id("robot"));
    let mut expected = new_document(BUILTINS.into_iter().chain(["robot"]));
    expected["roles"]["writer"] = json!("robot");
    assert_eq!(save(&settings, &added), expected);
    // Instances that were already saved are never left out.
    let all = BUILTINS.into_iter().chain(["robot", "other"]);
    let mut expected = new_document(all);
    expected["roles"]["writer"] = json!("robot");
    assert_eq!(save(&settings, &BTreeSet::new()), expected);
}

#[test]
fn only_a_checked_current_document_gives_text_to_save() {
    let repository = MemoryRepository::empty();
    let store = upgrading(&repository, &STEPS);
    let (mut settings, added) = ready_with_added(&store);
    assert_eq!(added, BTreeSet::new());
    let saved = repository.row().unwrap().1;
    assert_eq!(store.json_to_save(&settings, &added), Ok(saved));
    // These steps' version 2.
    settings.schema_version = 2;
    let error = store.json_to_save(&settings, &added).unwrap_err();
    assert_eq!(error.problem, SettingsProblem::SchemaVersion);
    settings.schema_version = 3;
    settings.roles.insert(role("writer"), id("missing"));
    let error = store.json_to_save(&settings, &added).unwrap_err();
    assert_eq!(error.problem, SettingsProblem::NoInstance);
}

// Locked settings

/// Checks that a load reports this, and neither saves nor changes the row.
#[track_caller]
fn assert_locks(json: &str, schema_version: Option<u32>, reason: LockReason) {
    let repository = MemoryRepository::with_row(9, json);
    let shown = &json[..json.len().min(200)];
    for _ in 0..2 {
        let loaded = store(&repository).load().unwrap();
        assert_eq!(loaded, locked(schema_version, 9, reason), "{shown}");
    }
    assert_eq!(repository.row(), Some((9, json.to_owned())), "{shown}");
    assert_eq!(repository.writes(), [], "{shown}");
}

#[test]
fn invalid_json_locks_settings() {
    let good = full_document().to_string();
    assert_locks("", None, LockReason::InvalidJson);
    assert_locks(" ", None, LockReason::InvalidJson);
    assert_locks("nonsense", None, LockReason::InvalidJson);
    assert_locks(&good[..good.len() - 1], None, LockReason::InvalidJson);
    assert_locks(&format!("{good} {{}}"), None, LockReason::InvalidJson);
    assert_locks(&format!("\u{feff}{good}"), None, LockReason::InvalidJson);
    // This would be a newer version, but it isn't JSON.
    assert_locks(r#"{"schema_version":3"#, None, LockReason::InvalidJson);
}

#[test]
fn a_newer_schema_locks_settings_whatever_else_they_hold() {
    let newer = |version: u64| {
        let mut document = full_document();
        document["schema_version"] = version.into();
        document.to_string()
    };
    let max = u32::MAX;
    assert_locks(&newer(5), Some(5), LockReason::NewerSchema);
    assert_locks(&newer(max.into()), Some(max), LockReason::NewerSchema);
    // It's still newer, but it doesn't fit the type.
    let too_large = u64::from(max) + 1;
    assert_locks(&newer(too_large), None, LockReason::NewerSchema);
    assert_locks(&newer(u64::MAX), None, LockReason::NewerSchema);

    let unlike_ours = r#"{"agents":[{"a":1,"a":2}],"schema_version":5}"#;
    assert_locks(unlike_ours, Some(5), LockReason::NewerSchema);
    let deep = format!("{}{}", "[".repeat(500), "]".repeat(500));
    let deep = format!(r#"{{"deep":{deep},"schema_version":5}}"#);
    assert_locks(&deep, Some(5), LockReason::NewerSchema);
    let long = "x".repeat(MAX_DOCUMENT_BYTES);
    let long = format!(r#"{{"long":"{long}","schema_version":5}}"#);
    assert_locks(&long, Some(5), LockReason::NewerSchema);
}

#[test]
fn an_unusable_schema_version_locks_settings() {
    for version in [
        json!(null),
        json!("1"),
        json!(-1),
        json!(1.0),
        json!([1]),
        json!(true),
    ] {
        let mut document = full_document();
        document["schema_version"] = version;
        assert_locks(&document.to_string(), None, LockReason::Invalid);
    }
    let mut document = full_document();
    document["schema_version"] = json!(0);
    assert_locks(&document.to_string(), Some(0), LockReason::Invalid);
    document.as_object_mut().unwrap().remove("schema_version");
    assert_locks(&document.to_string(), None, LockReason::Invalid);
    for other in ["null", "1", "\"text\"", "[]", "{}"] {
        assert_locks(other, None, LockReason::Invalid);
    }
    // Whichever one was used, the other would be lost.
    let twice = full_document()
        .to_string()
        .replacen('{', r#"{"schema_version":1,"#, 1);
    assert_locks(&twice, None, LockReason::Invalid);
}

/// Every object in the document, as a JSON pointer.
fn objects(value: &Value, at: &str, found: &mut Vec<String>) {
    let children: Vec<_> = match value {
        Value::Object(map) => {
            found.push(at.to_owned());
            map.iter()
                .map(|(key, value)| (key.clone(), value))
                .collect()
        }
        Value::Array(items) => {
            let items = items.iter().enumerate();
            items.map(|(i, item)| (i.to_string(), item)).collect()
        }
        _ => vec![],
    };
    for (key, child) in children {
        objects(child, &format!("{at}/{key}"), found);
    }
}

/// Whether this object is a type that the schema owns. Others are maps from IDs, or a field's
/// own JSON, where any key can be added or left out.
fn is_schema_type(pointer: &str) -> bool {
    let parts: Vec<_> = pointer.split('/').skip(1).collect();
    match parts.as_slice() {
        [] => true,
        ["roles" | "instances" | "mcp_servers"] => false,
        ["instances", _, "driver_fields"] => false,
        ["instances", _, "driver_fields", _, "value", ..] => false,
        _ => true,
    }
}

#[test]
fn a_missing_or_unknown_field_in_any_schema_type_locks_settings() {
    let document = full_document();
    let mut found = Vec::new();
    objects(&document, "", &mut found);
    found.retain(|pointer| is_schema_type(pointer));
    // Both kinds of value, a secret reference and both transports must be among them.
    for needed in [
        "",
        "/instances/claude",
        &format!("/instances/{ACCOUNT}/model_choice"),
        &format!("/instances/{ACCOUNT}/environment/0"),
        &format!("/instances/{ACCOUNT}/environment/0/value"),
        &format!("/instances/{ACCOUNT}/environment/2/value"),
        &format!("/instances/{ACCOUNT}/environment/2/value/reference"),
        "/instances/robot/driver_fields/key/reference",
        "/mcp_servers/files",
        "/mcp_servers/files/transport",
        "/mcp_servers/search/transport",
        "/mcp_servers/search/transport/headers/0",
    ] {
        assert!(found.iter().any(|pointer| pointer == needed), "{needed}");
    }
    for pointer in &found {
        let mut unknown = document.clone();
        unknown.pointer_mut(pointer).unwrap()["unexpected"] = json!(null);
        assert_locks(&unknown.to_string(), Some(4), LockReason::Invalid);
        // The types refuse it too, and not only a load.
        assert!(serde_json::from_value::<AgentSettings>(unknown).is_err());

        let keys: Vec<_> = document
            .pointer(pointer)
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .collect();
        for key in keys {
            let mut missing = document.clone();
            let object = missing.pointer_mut(pointer).unwrap().as_object_mut();
            object.unwrap().remove(key);
            let version = (key != "schema_version").then_some(4);
            assert_locks(&missing.to_string(), version, LockReason::Invalid);
        }
    }
}

#[test]
fn a_secret_entry_cannot_contain_plain_text() {
    let secret = |extra: &str| {
        format!(
            r#"{{"kind":"secret","reference":{{"id":"key","backend":"os_keychain","store":null}}{extra}}}"#
        )
    };
    let document = |entry: &str| {
        let mut document = new_document(BUILTINS);
        document["instances"]["codex"]["environment"] =
            json!([{ "name": "TOKEN", "value": "ENTRY" }]);
        document.to_string().replace("\"ENTRY\"", entry)
    };
    let repository = MemoryRepository::with_row(1, document(&secret("")));
    ready(&store(&repository));
    for extra in [r#","value":"hidden-text""#, r#","value":null"#] {
        assert_locks(&document(&secret(extra)), Some(4), LockReason::Invalid);
    }
    for entry in [
        r#""hidden-text""#,
        r#"{"kind":"secret","reference":"hidden-text"}"#,
        r#"{"kind":"secret","value":"hidden-text"}"#,
        r#"{"kind":"plain","value":"x","reference":{"id":"key","backend":"os_keychain","store":null}}"#,
        r#"{"kind":"secret","reference":{"id":"hidden text","backend":"os_keychain","store":null}}"#,
        r#"{"kind":"secret","reference":{"id":"../key","backend":"os_keychain","store":null}}"#,
        r#"{"kind":"secret","reference":{"id":"key","backend":"elsewhere","store":null}}"#,
        r#"{"kind":"secret","reference":{"id":"key","backend":"os_keychain","store":"../st"}}"#,
        // Version 3 always saves the store, even when it isn't known.
        r#"{"kind":"secret","reference":{"id":"key","backend":"os_keychain"}}"#,
        r#"{"kind":"other","value":"x"}"#,
        r#"{"value":"x"}"#,
    ] {
        assert_locks(&document(entry), Some(4), LockReason::Invalid);
    }
}

#[test]
fn anything_that_saving_would_change_locks_settings() {
    let good = full_document().to_string();
    let replaced = |from: &str, to: &str| {
        let changed = good.replacen(from, to, 1);
        assert_ne!(changed, good, "{from}");
        changed
    };
    for (from, to) in [
        // Only the last of two equal keys would be kept.
        (r#""claude":{"#, r#""claude":{},"claude":{"#),
        (r#""writer":"#, r#""writer":"pi","writer":"#),
        (r#""enabled":"#, r#""enabled":true,"enabled":"#),
        (r#""effort":"high""#, r#""effort":"low","effort":"high""#),
        (r#""api_key":{"#, r#""api_key":null,"api_key":{"#),
        (r#""kind":"plain""#, r#""kind":"plain","kind":"plain""#),
        (r#""nested":{"#, r#""nested":{"x":1,"x":1,"#),
        // This object is in a list.
        (r#""name":"REGION""#, r#""name":"OTHER","name":"REGION""#),
        // Only one of them would be kept here too.
        (r#"["files"]"#, r#"["files","files"]"#),
        // It would become an object.
        (
            r#"{"backend":"os_keychain","id":"robot-key","store":null}"#,
            r#"["robot-key","os_keychain",null]"#,
        ),
        (r#"{"kind":"plain","value":null}"#, r#"["plain",null]"#),
    ] {
        assert_locks(&replaced(from, to), Some(4), LockReason::Invalid);
    }
    // The whole document, with its values in order.
    let list = r#"[1,{},{},{}]"#;
    let repository = MemoryRepository::with_row(1, list);
    let loaded = store(&repository).load().unwrap();
    let LoadedSettings::Locked(loaded) = loaded else {
        panic!("{loaded:?}");
    };
    assert_eq!(loaded.reason, LockReason::Invalid);
}

#[test]
fn json_that_is_nested_too_deeply_locks_settings() {
    let deep = |depth| {
        let value = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        let mut document = full_document();
        document["instances"]["robot"]["driver_fields"]["nothing"]["value"] = json!("DEEP");
        document.to_string().replace("\"DEEP\"", &value)
    };
    ready(&store(&MemoryRepository::with_row(1, deep(100))));
    for depth in [200, 10_000] {
        assert_locks(&deep(depth), Some(4), LockReason::Invalid);
    }
}

#[test]
fn invalid_ids_lock_settings() {
    let good = full_document().to_string();
    for (from, to) in [
        (r#""writer":"#, r#""Writer":"#),
        (r#""unknown_role":"#, r#""":"#),
        (r#""unknown_role":"codex""#, r#""unknown_role":"a b""#),
        (r#""codex":{"#, r#""Codex":{"#),
        (r#""files":{"#, r#""the files":{"#),
        (r#"["files"]"#, r#"["The files"]"#),
        (r#""search-token""#, r#""search/token""#),
    ] {
        let changed = good.replacen(from, to, 1);
        assert_ne!(changed, good, "{from}");
        assert_locks(&changed, Some(4), LockReason::Invalid);
    }
}

#[test]
fn the_saved_text_can_be_exactly_the_largest_size() {
    let mut text = new_document(BUILTINS).to_string();
    text.push_str(&" ".repeat(MAX_DOCUMENT_BYTES - text.len()));
    assert_eq!(text.len(), MAX_DOCUMENT_BYTES);
    ready(&store(&MemoryRepository::with_row(1, text.clone())));
    text.push(' ');
    assert_locks(&text, Some(4), LockReason::Invalid);
}

// Store errors and unknown results

#[test]
fn an_unreadable_row_or_store_is_an_error_and_never_a_first_start() {
    for error in [RepositoryError::Unreadable, RepositoryError::Unavailable] {
        let repository = MemoryRepository::empty();
        repository.next_load(Some(error));
        let store = store(&repository);
        assert_eq!(store.load(), Err(LoadError::Repository(error)));
        assert_eq!((repository.row(), repository.writes()), (None, vec![]));

        let repository = MemoryRepository::with_row(3, full_document().to_string());
        let row = repository.row();
        repository.next_load(Some(error));
        let result = SettingsStore::new(host(drivers(&[])), repository.clone()).load();
        assert_eq!(result, Err(LoadError::Repository(error)));
        assert_eq!((repository.row(), repository.writes()), (row, vec![]));
    }
}

#[test]
fn a_failed_first_save_is_an_error_and_a_later_load_can_try_again() {
    let repository = MemoryRepository::empty();
    let error = RepositoryError::Unavailable;
    repository.next_write(Some(Fault::Fails(error)));
    let store = store(&repository);
    assert_eq!(store.load(), Err(LoadError::Repository(error)));
    assert_eq!((repository.row(), repository.writes().len()), (None, 1));
    assert_eq!(ready(&store).0, 1);
}

#[test]
fn if_a_save_result_is_unknown_the_row_decides() {
    // It was saved.
    let repository = MemoryRepository::empty();
    repository.next_write(Some(Fault::UnknownSaved));
    assert_eq!(ready(&store(&repository)).0, 1);
    assert_eq!((repository.loads(), repository.writes().len()), (2, 1));

    // It wasn't, as far as anyone can tell. It might still be, so it isn't sent again.
    let repository = MemoryRepository::empty();
    repository.next_write(Some(Fault::UnknownNotSaved));
    let engine = store(&repository);
    assert_eq!(engine.load(), Err(LoadError::UnknownResult));
    assert_eq!((repository.loads(), repository.writes().len()), (2, 1));
    assert_eq!(repository.row(), None);
    assert_eq!(ready(&engine).0, 1);

    // It wasn't, but another engine's was.
    let repository = MemoryRepository::empty();
    repository.next_write(Some(Fault::UnknownNotSaved));
    let theirs = another_engines_document().to_string();
    repository.before_write({
        let repository = repository.clone();
        move || repository.put(1, theirs)
    });
    let (_, settings) = ready(&store(&repository));
    let name = settings.instances[&id("codex")].display_name.as_deref();
    assert_eq!(name, Some("From the other engine"));
    assert_eq!(repository.writes().len(), 1);

    // Nobody knows, because the row can't be read either.
    let repository = MemoryRepository::empty();
    let error = RepositoryError::Unreadable;
    repository.next_load(None);
    repository.next_load(Some(error));
    repository.next_write(Some(Fault::UnknownSaved));
    let engine = store(&repository);
    assert_eq!(engine.load(), Err(LoadError::Repository(error)));
    assert_eq!(repository.writes().len(), 1);
}

/// A row that another engine always changes first, so no save ever works.
struct Busy {
    row: Option<StoredSettings>,
    writes: AtomicUsize,
}

impl Busy {
    fn conflict(&self) -> Result<CommitOutcome, RepositoryError> {
        self.writes.fetch_add(1, Ordering::Relaxed);
        Ok(CommitOutcome::Conflict)
    }
}

impl SettingsRepository for Busy {
    fn load(&self) -> Result<Option<StoredSettings>, RepositoryError> {
        Ok(self.row.clone())
    }

    fn initialize(&self, _: &str) -> Result<CommitOutcome, RepositoryError> {
        self.conflict()
    }

    fn commit(&self, _: SettingsCommit<'_>) -> Result<CommitOutcome, RepositoryError> {
        self.conflict()
    }
}

#[test]
fn a_row_that_always_changes_is_an_error_after_a_few_saves() {
    let old = StoredSettings {
        revision: 6,
        json: step_document().to_string(),
    };
    for row in [None, Some(old)] {
        let writes = AtomicUsize::new(0);
        let busy = Arc::new(Busy { row, writes });
        let store = SettingsStore::new(host(drivers(&[])), busy.clone());
        let store = store.with_upgrades(STEPS.to_vec());
        assert_eq!(store.load(), Err(LoadError::Contended));
        let writes = busy.writes.load(Ordering::Relaxed);
        assert!((2..=5).contains(&writes), "{writes}");
    }
}

#[test]
fn hosts_can_read_only_the_revision_and_build_commits() {
    // By default, this reads the whole row. A host can do better.
    let row = Some(StoredSettings {
        revision: 6,
        json: "not even JSON".into(),
    });
    for (row, expected) in [(None, None), (row, Some(6))] {
        let writes = AtomicUsize::new(0);
        assert_eq!(Busy { row, writes }.revision(), Ok(expected));
    }
    let repository = MemoryRepository::with_row(6, "old");
    let error = RepositoryError::Unreadable;
    repository.next_load(Some(error));
    assert_eq!(repository.revision(), Err(error));

    let commit = SettingsCommit::new(6, "new");
    assert_eq!((commit.expected_revision, commit.json), (6, "new"));
    assert_eq!(repository.commit(commit), Ok(CommitOutcome::Saved));
    assert_eq!(repository.row(), Some((7, "new".into())));
    assert_eq!(repository.commit(commit), Ok(CommitOutcome::Conflict));
}

// How upgrades work. These tests replace the real steps with their own, and their version 1
// has the current fields. Version 2 calls `enabled` `on`, and version 3 calls it `enabled`
// again, so each step only works in its own place.

/// `full_document`, as these steps' version 1.
fn step_document() -> Value {
    let mut document = full_document();
    document["schema_version"] = json!(1);
    document
}

fn to_version_2(document: &mut Map<String, Value>) {
    rename_in_each_instance(document, "enabled", "on");
}

fn to_version_3(document: &mut Map<String, Value>) {
    rename_in_each_instance(document, "on", "enabled");
    let roles = document["roles"].as_object_mut().unwrap();
    // This shows how often the step ran.
    let steps = roles.keys().filter(|role| role.starts_with("step")).count();
    roles.insert(format!("step{steps}"), json!("claude"));
}

fn rename_in_each_instance(document: &mut Map<String, Value>, from: &str, to: &str) {
    for instance in document["instances"].as_object_mut().unwrap().values_mut() {
        let instance = instance.as_object_mut().unwrap();
        let value = instance.remove(from).unwrap_or("missing".into());
        instance.insert(to.into(), value);
    }
}

fn does_nothing(_: &mut Map<String, Value>) {}

fn breaks_the_document(document: &mut Map<String, Value>) {
    document.insert("unexpected".into(), json!(null));
}

fn breaks_a_rule(document: &mut Map<String, Value>) {
    document["instances"]["codex"]["program"] = json!("codex --private-argument");
}

const STEPS: [UpgradeStep; 2] = [to_version_2, to_version_3];

/// An engine whose current version is one more than the number of steps.
fn upgrading(repository: &Arc<MemoryRepository>, steps: &[UpgradeStep]) -> SettingsStore {
    store(repository).with_upgrades(steps.to_vec())
}

/// What `step_document` becomes in version 3.
fn upgraded_document() -> Value {
    let mut expected = step_document();
    expected["schema_version"] = json!(3);
    expected["roles"]["step0"] = json!("claude");
    expected
}

#[test]
fn older_settings_are_upgraded_one_version_at_a_time_and_saved_once() {
    let repository = MemoryRepository::with_row(6, step_document().to_string());
    let store = upgrading(&repository, &STEPS);
    let (revision, settings) = ready(&store);
    let expected = upgraded_document();
    assert_eq!((revision, settings.schema_version), (7, 3));
    assert_eq!(serde_json::to_value(&settings).unwrap(), expected);
    let (revision, saved) = repository.row().unwrap();
    assert_eq!((revision, parse(&saved)), (7, expected));
    assert_eq!(repository.writes(), [(Some(6), saved.clone())]);

    // The steps don't run again, and older engines now lock instead of saving.
    assert_eq!(ready(&store), (7, settings));
    assert_eq!(repository.writes().len(), 1);
    let older = MemoryRepository::with_row(9, saved);
    let loaded = upgrading(&older, &STEPS[..1]).load().unwrap();
    assert_eq!(loaded, locked(Some(3), 9, LockReason::NewerSchema));
    assert_eq!(older.writes(), []);
}

#[test]
fn an_upgrade_starts_at_the_saved_version() {
    let mut document = step_document();
    to_version_2(document.as_object_mut().unwrap());
    document["schema_version"] = json!(2);
    let repository = MemoryRepository::with_row(6, document.to_string());
    ready(&upgrading(&repository, &STEPS));
    assert_eq!(parse(&repository.row().unwrap().1), upgraded_document());
}

#[test]
fn a_first_start_saves_the_current_version_without_upgrading() {
    let repository = MemoryRepository::empty();
    let (revision, settings) = ready(&upgrading(&repository, &STEPS));
    assert_eq!((revision, settings.schema_version), (1, 3));
    let mut expected = new_document(BUILTINS);
    expected["schema_version"] = json!(3);
    assert_eq!(parse(&repository.row().unwrap().1), expected);
}

#[test]
fn an_upgrade_saves_only_the_drivers_that_were_already_there() {
    let repository = MemoryRepository::with_row(6, step_document().to_string());
    let store = store_with(&repository, &["newcomer"]).with_upgrades(STEPS.to_vec());
    let (_, settings) = ready(&store);
    assert!(settings.instances.contains_key(&id("newcomer")));
    assert_eq!(parse(&repository.row().unwrap().1), upgraded_document());
}

#[test]
fn a_failed_upgrade_keeps_the_old_row() {
    let document = step_document().to_string();
    let broken: [[UpgradeStep; 2]; 4] = [
        [does_nothing, breaks_the_document],
        [breaks_a_rule, does_nothing],
        // Version 2's names aren't valid in version 3.
        [to_version_2, does_nothing],
        // In the wrong order.
        [to_version_3, to_version_2],
    ];
    for steps in broken {
        let repository = MemoryRepository::with_row(6, document.clone());
        let loaded = upgrading(&repository, &steps).load().unwrap();
        assert_eq!(loaded, locked(Some(1), 6, LockReason::Invalid));
        assert_eq!(repository.row(), Some((6, document.clone())));
        assert_eq!(repository.writes(), []);
    }

    let repository = MemoryRepository::with_row(6, document.clone());
    let error = RepositoryError::Unavailable;
    repository.next_write(Some(Fault::Fails(error)));
    let store = upgrading(&repository, &STEPS);
    assert_eq!(store.load(), Err(LoadError::Repository(error)));
    assert_eq!(repository.row(), Some((6, document)));
    assert_eq!(repository.writes().len(), 1);
    assert_eq!(ready(&store).0, 7);
}

#[test]
fn if_another_engine_upgrades_first_its_row_is_used() {
    let repository = MemoryRepository::with_row(6, step_document().to_string());
    // The other engine does the same, and then saves a change.
    repository.before_write({
        let repository = repository.clone();
        move || {
            ready(&upgrading(&repository, &STEPS));
            let mut theirs = upgraded_document();
            theirs["instances"]["codex"]["display_name"] = json!("Later change");
            repository.put(8, theirs.to_string());
        }
    });
    let (revision, settings) = ready(&upgrading(&repository, &STEPS));
    let name = settings.instances[&id("codex")].display_name.as_deref();
    assert_eq!((revision, name), (8, Some("Later change")));
    let expected: Vec<_> = repository.writes().iter().map(|write| write.0).collect();
    assert_eq!(expected, [Some(6), Some(6)]);
    assert_eq!(repository.row().unwrap().0, 8);
}

#[test]
fn if_another_engine_changes_the_old_row_its_change_is_upgraded() {
    let repository = MemoryRepository::with_row(6, step_document().to_string());
    repository.before_write({
        let repository = repository.clone();
        move || {
            let mut theirs = step_document();
            theirs["instances"]["codex"]["display_name"] = json!("Older engine");
            repository.put(7, theirs.to_string());
        }
    });
    let (revision, settings) = ready(&upgrading(&repository, &STEPS));
    let mut expected = upgraded_document();
    expected["instances"]["codex"]["display_name"] = json!("Older engine");
    assert_eq!(revision, 8);
    assert_eq!(serde_json::to_value(&settings).unwrap(), expected);
    let (revision, saved) = repository.row().unwrap();
    assert_eq!((revision, parse(&saved)), (8, expected));
    let expected: Vec<_> = repository.writes().iter().map(|write| write.0).collect();
    assert_eq!(expected, [Some(6), Some(7)]);
}

#[test]
fn if_the_row_becomes_locked_during_an_upgrade_it_stays_locked() {
    let repository = MemoryRepository::with_row(6, step_document().to_string());
    repository.before_write({
        let repository = repository.clone();
        move || repository.put(7, r#"{"schema_version":4}"#)
    });
    let loaded = upgrading(&repository, &STEPS).load().unwrap();
    assert_eq!(loaded, locked(Some(4), 7, LockReason::NewerSchema));
    assert_eq!(repository.writes().len(), 1);
}

#[test]
fn if_an_upgrade_result_is_unknown_the_row_decides() {
    let repository = MemoryRepository::with_row(6, step_document().to_string());
    repository.next_write(Some(Fault::UnknownSaved));
    let (revision, settings) = ready(&upgrading(&repository, &STEPS));
    assert_eq!((revision, settings.schema_version), (7, 3));
    assert_eq!(repository.writes().len(), 1);

    let repository = MemoryRepository::with_row(6, step_document().to_string());
    let row = repository.row();
    repository.next_write(Some(Fault::UnknownNotSaved));
    let store = upgrading(&repository, &STEPS);
    assert_eq!(store.load(), Err(LoadError::UnknownResult));
    assert_eq!((repository.row(), repository.writes().len()), (row, 1));
}

// The real upgrade. Version 1 saved each instance's model and its options separately.

/// `full_document`, as version 1 saved it.
fn version_1_document() -> Value {
    let mut document = full_document();
    document["schema_version"] = json!(1);
    without_stores(&mut document);
    for instance in document["instances"].as_object_mut().unwrap().values_mut() {
        let instance = instance.as_object_mut().unwrap();
        instance.remove("model_choice");
        instance.insert("model".into(), Value::Null);
        instance.insert("model_options".into(), json!({}));
    }
    document["instances"][ACCOUNT]["model"] = json!("opus");
    document["instances"][ACCOUNT]["model_options"] = json!({ "effort": "high" });
    document
}

#[test]
fn version_1_settings_keep_every_model_and_effort() {
    let mut document = version_1_document();
    let mut expected = full_document();
    with_unknown_stores(&mut expected);
    // Without an effort, and for a driver that this version doesn't know.
    document["instances"]["codex"]["model"] = json!(" gpt ");
    expected["instances"]["codex"]["model_choice"] = json!({ "model": " gpt ", "effort": null });
    document["instances"]["robot"]["model"] = json!("any");
    document["instances"]["robot"]["model_options"] = json!({ "effort": "unknown" });
    expected["instances"]["robot"]["model_choice"] = json!({ "model": "any", "effort": "unknown" });

    let repository = MemoryRepository::with_row(6, document.to_string());
    let store = store(&repository);
    let (revision, settings) = ready(&store);
    assert_eq!((revision, settings.schema_version), (7, 4));
    assert_eq!(serde_json::to_value(&settings).unwrap(), expected);
    let (revision, saved) = repository.row().unwrap();
    assert_eq!((revision, parse(&saved)), (7, expected));
    assert_eq!(repository.writes(), [(Some(6), saved)]);

    // Later loads only read it.
    assert_eq!(ready(&store), (7, settings));
    assert_eq!(repository.writes().len(), 1);
}

#[test]
fn anything_that_version_1_would_have_locked_still_locks() {
    // It's the same instance as in `version_1_document`, except for these fields.
    for (remove, fields) in [
        (vec!["model"], json!({})),
        (vec!["model_options"], json!({})),
        (vec!["model", "model_options"], json!({})),
        // Only version 2 has this field.
        (vec![], json!({ "model_choice": null })),
        (
            vec![],
            json!({ "model_choice": { "model": "opus", "effort": "high" } }),
        ),
        (
            vec!["model", "model_options"],
            json!({ "model_choice": { "model": "opus", "effort": "high" } }),
        ),
        // An effort needs a model.
        (vec![], json!({ "model": null })),
        (vec![], json!({ "model": 1 })),
        (vec![], json!({ "model": "" })),
        (vec![], json!({ "model": " " })),
        (vec![], json!({ "model": "a\0" })),
        (
            vec![],
            json!({ "model": { "model": "opus", "effort": "high" } }),
        ),
        (vec![], json!({ "model_options": null })),
        (vec![], json!({ "model_options": [] })),
        (vec![], json!({ "model_options": { "effort": null } })),
        (vec![], json!({ "model_options": { "effort": 1 } })),
        (vec![], json!({ "model_options": { "effort": " " } })),
        (vec![], json!({ "model_options": { "speed": "fast" } })),
        (
            vec![],
            json!({ "model_options": { "effort": "high", "speed": "fast" } }),
        ),
        (
            vec![],
            json!({ "model": null, "model_options": { "speed": "fast" } }),
        ),
    ] {
        let mut document = version_1_document();
        let instance = document["instances"][ACCOUNT].as_object_mut().unwrap();
        for field in remove {
            instance.remove(field);
        }
        instance.extend(fields.as_object().unwrap().clone());
        assert_locks(&document.to_string(), Some(1), LockReason::Invalid);
    }
    for instances in [json!(null), json!([]), json!({ "codex": null })] {
        let mut document = version_1_document();
        document["instances"] = instances;
        assert_locks(&document.to_string(), Some(1), LockReason::Invalid);
    }
    let mut document = version_1_document();
    document.as_object_mut().unwrap().remove("instances");
    assert_locks(&document.to_string(), Some(1), LockReason::Invalid);
    // Version 2 doesn't have the old fields.
    let mut document = version_1_document();
    document["schema_version"] = json!(2);
    assert_locks(&document.to_string(), Some(2), LockReason::Invalid);
}

// Version 2 didn't save which store of its kind has a secret.

/// `full_document`, as version 2 saved it.
fn version_2_document() -> Value {
    let mut document = full_document();
    document["schema_version"] = json!(2);
    without_stores(&mut document);
    document
}

#[test]
fn version_2_secrets_keep_their_references_in_any_store_of_their_kind() {
    let mut expected = full_document();
    with_unknown_stores(&mut expected);
    let repository = MemoryRepository::with_row(6, version_2_document().to_string());
    let store = store(&repository);
    let (revision, settings) = ready(&store);
    assert_eq!((revision, settings.schema_version), (7, 4));
    // A plain value that looks like a secret is never changed.
    assert_eq!(serde_json::to_value(&settings).unwrap(), expected);
    let (revision, saved) = repository.row().unwrap();
    assert_eq!((revision, parse(&saved)), (7, expected));
    assert_eq!(repository.writes(), [(Some(6), saved)]);
    assert_eq!(ready(&store), (7, settings));
    assert_eq!(repository.writes().len(), 1);
}

#[test]
fn anything_that_version_2_would_have_locked_still_locks() {
    // Only version 3 has this field, so it's still unknown here.
    for store in [json!(null), json!("st_00112233445566778899aabbccddeeff")] {
        for pointer in references() {
            let mut document = version_2_document();
            document.pointer_mut(&pointer).unwrap()["store"] = store.clone();
            assert_locks(&document.to_string(), Some(2), LockReason::Invalid);
        }
    }
    let mut document = version_2_document();
    let reference = document.pointer_mut(&references()[0]).unwrap();
    reference.as_object_mut().unwrap().remove("backend");
    assert_locks(&document.to_string(), Some(2), LockReason::Invalid);
}

#[test]
fn a_saved_choice_always_has_a_model_and_an_effort_or_null() {
    let with = |choice: &Value| {
        let mut document = full_document();
        document["instances"]["codex"]["model_choice"] = choice.clone();
        document
    };
    for choice in [
        json!(null),
        json!({ "model": "m", "effort": null }),
        json!({ "model": "m", "effort": "high" }),
    ] {
        let document = with(&choice);
        let repository = MemoryRepository::with_row(1, document.to_string());
        let saved = serde_json::to_value(ready(&store(&repository)).1).unwrap();
        assert_eq!(saved, document);
    }
    for choice in wrong_choices() {
        let document = with(&choice);
        assert_locks(&document.to_string(), Some(4), LockReason::Invalid);
        // The types refuse it too, and not only a load.
        let read = serde_json::from_value::<AgentSettings>(document);
        assert!(read.is_err(), "{choice}");
    }
}

// Privacy

/// The `Debug` output of each server and its transport.
fn shown_servers(json: &str) -> String {
    let settings: AgentSettings = serde_json::from_str(json).unwrap();
    let servers = settings.mcp_servers.values();
    let shown = servers.map(|server| format!("{server:?} {:?}", server.transport));
    shown.collect()
}

#[test]
fn debug_output_and_errors_never_show_values() {
    let mut document = full_document();
    let private = |what: &str| json!(format!("private-{what}"));
    let account = &mut document["instances"][ACCOUNT];
    for field in ["display_name", "program", "extra_args"] {
        account[field] = private(field);
    }
    account["model_choice"] = json!({ "model": private("model"), "effort": private("effort") });
    account["config_dir"] = json!(folder("private-folder"));
    account["custom_models"] = json!([private("model")]);
    account["environment"][0]["value"]["value"] = private("variable");
    account["driver_fields"]["from_a_newer_release"]["value"] = private("field");
    document["instances"]["robot"]["driver_fields"]["options"]["value"] =
        json!({ "private-key": [private("nested")] });
    let files = &mut document["mcp_servers"]["files"];
    files["display_name"] = private("server");
    files["transport"]["executable"] = json!(folder("private-server"));
    files["transport"]["args"] = json!([private("argument")]);
    files["transport"]["environment"][0]["value"]["value"] = private("variable");
    let search = &mut document["mcp_servers"]["search"]["transport"];
    search["url"] = json!("https://example.com/private-path");
    search["headers"] = json!([
        { "name": "X-Key", "value": { "kind": "plain", "value": "private-header" } },
    ]);
    let text = document.to_string();
    assert!(text.matches("private-").count() >= 15);

    let repository = MemoryRepository::with_row(1, text.clone());
    let loaded = store(&repository).load().unwrap();
    let shown = format!("{loaded:?} {loaded:#?}");
    assert!(
        shown.contains(ACCOUNT) && shown.contains("claude"),
        "{shown}"
    );
    assert!(!shown.contains("private"), "{shown}");
    let row = format!("{:?}", repository.load().unwrap());
    assert!(
        row.contains("revision: 1") && !row.contains("private"),
        "{row}"
    );

    // An instance hides all of its values, so check them on their own too.
    let value = StoredValue::plain("private-value");
    let shown = format!("{value:?} {:?}", NamedValue::new("NAME", value.clone()));
    assert!(
        shown.contains("NAME") && !shown.contains("private"),
        "{shown}"
    );
    // Nothing has checked these yet, so a value may be in the wrong place.
    for name in ["KEY=private", "private key", "private\n", "private\u{e9}"] {
        let shown = format!("{:?}", NamedValue::new(name, value.clone()));
        assert!(!shown.contains("private"), "{shown}");
        let shown = format!("{:?}", AgentInstanceConfig::new(name));
        assert!(!shown.contains("private"), "{shown}");
    }
    let shown = format!("{:?}", AgentInstanceConfig::new("Private"));
    assert!(!shown.contains("Private"), "{shown}");
    let shown = format!("{:?}", NamedValue::new("X-Api_Key2", value));
    assert!(shown.contains("X-Api_Key2"), "{shown}");
    let shown = shown_servers(&text);
    assert!(shown.contains("Stdio") && shown.contains("Http"), "{shown}");
    assert!(!shown.contains("private"), "{shown}");

    // Each of these is invalid in a different way.
    for (pointer, value) in [
        ("/schema_version", private("version")),
        ("/instances", private("instances")),
        ("/roles/writer", json!("Private role-private")),
        ("/instances/codex/driver_id", private("driver")),
        ("/instances/codex/program", json!("private --argument")),
        ("/instances/codex/accent_color", private("color")),
        ("/instances/codex/enabled", private("enabled")),
        ("/mcp_servers/files/transport/type", private("type")),
    ] {
        let mut broken = document.clone();
        *broken.pointer_mut(pointer).unwrap() = value;
        let repository = MemoryRepository::with_row(1, broken.to_string());
        let loaded = store(&repository).load().unwrap();
        assert!(matches!(loaded, LoadedSettings::Locked(_)), "{pointer}");
        let shown = format!("{loaded:?}").to_lowercase();
        assert!(!shown.contains("private"), "{shown}");
        if let Ok(settings) = serde_json::from_value::<AgentSettings>(broken) {
            let error = settings.check().unwrap_err();
            let shown = format!("{error} {error:?}").to_lowercase();
            assert!(!shown.contains("private"), "{shown}");
        }
    }
    for error in [
        LoadError::Repository(RepositoryError::Unreadable),
        LoadError::Repository(RepositoryError::Unavailable),
        LoadError::UnknownResult,
        LoadError::Contended,
    ] {
        assert!(!error.to_string().is_empty());
    }
}
