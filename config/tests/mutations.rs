//! Changes to the saved settings: their exact JSON, revisions, and save results. The
//! modules have the rules for each kind of change. Nothing here starts a process, except
//! one test that runs itself again with another umask.

mod common;

#[path = "mutations/accounts.rs"]
mod accounts;
#[path = "mutations/folders.rs"]
mod folders;
#[path = "mutations/instances.rs"]
mod instances;
#[path = "mutations/values.rs"]
mod values;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use agent_link::agent::SeparationEvidence;
use agent_link_config::{
    AgentInstanceConfig, ChangeProblem, Driver, DriverRegistry, FieldDescriptor, FieldTarget, Host,
    HostConfig, InstanceId, InvalidSettings, LoadError, LockReason, MissingItem, MutationContext,
    MutationError, MutationOutcome, MutationRequest, Platform, RepositoryError, RoleDefault,
    RoleDescriptor, RoleId, SecretBackendConfig, SelectOption, SettingsMutation, SettingsPlace,
    SettingsProblem, SettingsStore, ValueChange,
};
use common::repository::{Fault, MemoryRepository};
use common::{TestProfile, wrong_choices};
use serde_json::{Value, json};
use tempfile::TempDir;

/// An extra account of `robot`, with its own folder.
const ACCOUNT: &str = "robot_0123456789abcdef";

/// Must never be in an error or `Debug` output.
const PRIVATE: &str = "private-value";

/// The version that passed on the test platform.
const PASSED: &str = "2.0.0";

const EVIDENCE: &[SeparationEvidence] = &[
    SeparationEvidence::passed(PASSED, "macos", "aarch64", "2026-01-01"),
    SeparationEvidence::known_problem("3.0.0", Some("3.0.5")),
];

fn id(id: &str) -> InstanceId {
    InstanceId::new(id).unwrap()
}

fn role(id: &str) -> RoleId {
    RoleId::new(id).unwrap()
}

/// A driver with every kind of rule. It can have extra accounts.
fn robot() -> TestProfile {
    TestProfile {
        config_dir: Some("ROBOT_HOME"),
        default_config_dir: Some(".robot"),
        login_storage: &["ROBOT_LOGIN"],
        refused: &["ROBOT_ACCESS"],
        shared_logins: &[".shared/login"],
        listed_efforts: &["brisk", "deep"],
        evidence: EVIDENCE,
        ..TestProfile::full("robot")
    }
}

fn robot_driver() -> Driver {
    let env = FieldTarget::environment;
    let options = [
        SelectOption::new("near", "Near"),
        SelectOption::new("far", "Far"),
    ];
    robot()
        .driver()
        .with_field(FieldDescriptor::select(
            "region",
            "Region",
            env("ROBOT_REGION"),
            options,
        ))
        .with_field(
            FieldDescriptor::text("note", "Note", env("ROBOT_NOTE")).reserving_env(["ROBOT_MEMO"]),
        )
        .with_field(FieldDescriptor::password(
            "token",
            "Token",
            env("ROBOT_TOKEN"),
        ))
}

/// The built-in drivers and `robot`, on the platform that its evidence is for.
fn drivers() -> DriverRegistry {
    let mut drivers = DriverRegistry::builtin_on(Platform::new("macos", "aarch64"));
    drivers.register(robot_driver()).unwrap();
    drivers
}

/// `writer` uses `claude`. `editor` follows it, and `reviewer` follows `editor`. `pilot`
/// uses `codex`.
fn host(accounts_root: &Path, drivers: DriverRegistry) -> Host {
    let follows = |other| RoleDefault::FollowRole(role(other));
    let uses = |instance| RoleDefault::Instance(id(instance));
    let roles = [
        ("reviewer", follows("editor")),
        ("editor", follows("writer")),
        ("writer", uses("claude")),
        ("pilot", uses("codex")),
    ]
    .map(|(name, default)| RoleDescriptor::new(role(name), name, default));
    let secrets = SecretBackendConfig::OsKeychain {
        service: "test-service".into(),
    };
    let config = HostConfig::new(roles.into(), accounts_root.to_owned(), secrets);
    Host::new(config, drivers).unwrap()
}

fn test_store(host: Host, repository: Arc<MemoryRepository>) -> SettingsStore {
    SettingsStore::new(host, repository).with_secret_store(
        common::secret_store::memory(),
        Arc::new(agent_link_config::SystemSecretClock),
    )
}

fn new_instance(driver: &str) -> Value {
    serde_json::to_value(AgentInstanceConfig::new(driver)).unwrap()
}

fn plain(value: impl Into<Value>) -> Value {
    json!({ "kind": "plain", "value": value.into() })
}

fn secret(id: &str) -> Value {
    json!({ "kind": "secret", "reference": { "id": id, "backend": "os_keychain", "store": null } })
}

/// Every file, folder and link in `folder`, with its permissions on Unix. Links aren't
/// followed.
fn tree(folder: &Path) -> BTreeMap<PathBuf, String> {
    let mut found = BTreeMap::new();
    let mut left = vec![folder.to_owned()];
    while let Some(path) = left.pop() {
        let about = path.symlink_metadata().unwrap();
        #[cfg(unix)]
        let mode = std::os::unix::fs::MetadataExt::mode(&about);
        #[cfg(not(unix))]
        let mode = 0;
        if about.is_dir() {
            let entries = path.read_dir().unwrap();
            left.extend(entries.map(|entry| entry.unwrap().path()));
        }
        found.insert(path, format!("{:?} {mode:o}", about.file_type()));
    }
    found
}

#[cfg(unix)]
fn set_mode(path: impl AsRef<Path>, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// A temporary folder that only this user can change, whatever the umask is. If its group
/// could change it too, no account could be created in it.
fn temp_folder() -> TempDir {
    let temp = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    set_mode(temp.path(), 0o700);
    temp
}

/// One engine, with its own home and accounts folders.
struct Engine {
    /// Removed at the end.
    _temp: Option<TempDir>,
    /// Holds `home` and `accounts`.
    folder: PathBuf,
    repository: Arc<MemoryRepository>,
    store: SettingsStore,
    context: MutationContext,
}

impl Engine {
    /// The defaults, [`ACCOUNT`], two unknown instances, and a role that the host doesn't
    /// have. The accounts folder holds the account's own folder.
    fn new() -> Self {
        Self::with(|_| ())
    }

    /// The same, after `edit` has changed the saved document.
    fn with(edit: impl FnOnce(&mut Value)) -> Self {
        let engine = Self::without_accounts();
        let folder = engine.account_folder(ACCOUNT);
        std::fs::create_dir_all(&folder).unwrap();
        // Whatever the umask is, so that new accounts can be created here.
        #[cfg(unix)]
        set_mode(engine.path("accounts"), 0o700);
        engine.edit(|saved| {
            saved["instances"][ACCOUNT] = new_instance("robot");
            saved["instances"][ACCOUNT]["config_dir"] = json!(folder);
            edit(saved);
        });
        engine
    }

    /// The same as [`new`](Self::new), but with no account. The accounts folder doesn't
    /// exist.
    fn without_accounts() -> Self {
        let temp = temp_folder();
        let mut engine = Self::at(temp.path());
        engine._temp = Some(temp);
        engine
    }

    fn at(folder: &Path) -> Self {
        let home = folder.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let repository = MemoryRepository::empty();
        let drivers = drivers();
        let context = MutationContext::new(&drivers, Some(home), |_| None).with_cli_version(PASSED);
        let host = host(&folder.join("accounts"), drivers);
        let store = test_store(host, repository.clone());
        let engine = Self {
            _temp: None,
            folder: folder.to_owned(),
            repository,
            store,
            context,
        };
        engine.store.load().unwrap();
        engine.edit(|saved| {
            saved["roles"] = json!({ "unknown_role": "pi" });
            saved["instances"]["gone"] = new_instance("gone");
            saved["instances"]["gone"]["driver_fields"] = json!({
                "anything": plain(json!({ "b": [1, 0.5, null], "a": {} })),
                "key": secret("gone-key"),
            });
            saved["instances"]["gone_fedcba9876543210"] = new_instance("gone");
            saved["instances"]["gone_fedcba9876543210"]["config_dir"] =
                json!(engine.path("gone account"));
            saved["mcp_servers"]["files"] = json!({
                "display_name": "Files",
                "enabled": true,
                "transport": {
                    "type": "stdio",
                    // Agents need a full path.
                    "executable": if cfg!(windows) { r"C:\server.exe" } else { "/opt/server" },
                    "args": [],
                    "environment": [{ "name": "KEY", "value": secret("files-key") }],
                },
            });
        });
        engine
    }

    /// Another engine with the same settings and folders.
    fn another(&self) -> Self {
        let drivers = drivers();
        let home = Some(self.folder.join("home"));
        let context = MutationContext::new(&drivers, home, |_| None).with_cli_version(PASSED);
        let host = host(&self.folder.join("accounts"), drivers);
        let repository = self.repository.clone();
        Self {
            _temp: None,
            folder: self.folder.clone(),
            store: test_store(host, repository.clone()),
            repository,
            context,
        }
    }

    /// Changes the accounts folder to this exact path.
    #[cfg(unix)]
    fn set_root(&mut self, root: &str) {
        let host = host(Path::new(root), drivers());
        self.store = test_store(host, self.repository.clone());
    }

    /// Changes the saved document, as an earlier save. It must still load.
    #[track_caller]
    fn edit(&self, edit: impl FnOnce(&mut Value)) {
        let (revision, mut saved) = self.row();
        edit(&mut saved);
        self.repository.put(revision + 1, saved.to_string());
        let loaded = self.store.load().unwrap();
        let ready = matches!(loaded, agent_link_config::LoadedSettings::Ready { .. });
        assert!(ready, "{loaded:?}");
    }

    fn row(&self) -> (u64, Value) {
        let (revision, json) = self.repository.row().unwrap();
        (revision, serde_json::from_str(&json).unwrap())
    }

    fn revision(&self) -> u64 {
        self.row().0
    }

    /// A saved instance.
    #[track_caller]
    fn instance(&self, id: &str) -> Value {
        let mut saved = self.row().1;
        saved["instances"][id].take()
    }

    /// A path in this engine's folder, as text. It's joined one part at a time, so that it
    /// has the system's own separators.
    fn path(&self, name: &str) -> String {
        let path = name
            .split('/')
            .fold(self.folder.clone(), |path, part| path.join(part));
        path.to_str().unwrap().to_owned()
    }

    fn account_folder(&self, account: &str) -> String {
        let root = self.folder.join("accounts");
        root.join(account).to_str().unwrap().to_owned()
    }

    fn request(&self, mutation: Value) -> MutationRequest {
        request(self.revision(), mutation)
    }

    fn try_change(&self, mutation: Value) -> Result<MutationOutcome, MutationError> {
        self.store.mutate(self.request(mutation), &self.context)
    }

    /// Makes a change that must be saved once. **Nothing else can change**, including
    /// unknown drivers' settings.
    #[track_caller]
    fn change(&self, mutation: Value) -> MutationOutcome {
        let (revision, before) = self.row();
        let writes = self.repository.writes().len();
        let outcome = self
            .try_change(mutation.clone())
            .unwrap_or_else(|error| panic!("{mutation}: {error:?}"));
        let (new_revision, after) = self.row();
        assert_eq!(
            (new_revision, outcome.revision),
            (revision + 1, revision + 1)
        );
        assert_eq!(self.repository.writes().len(), writes + 1);

        let created = outcome.created_instance.as_ref().map(InstanceId::as_str);
        let changed = mutation["instance_id"].as_str().or(created);
        let is_role = mutation["type"] == "assign_role";
        for (id, instance) in before["instances"].as_object().unwrap() {
            if is_role || changed != Some(id) {
                assert_eq!(*instance, after["instances"][id], "{id}");
            }
        }
        assert_eq!(before["mcp_servers"], after["mcp_servers"]);
        if !is_role && mutation["type"] != "remove_instance" {
            assert_eq!(before["roles"], after["roles"]);
        }
        // What's returned is what was saved, and possibly new drivers' instances.
        let returned = serde_json::to_value(&outcome.settings).unwrap();
        for (id, instance) in after["instances"].as_object().unwrap() {
            assert_eq!(*instance, returned["instances"][id], "{id}");
        }
        assert_eq!(after["roles"], returned["roles"]);
        outcome
    }

    /// Tries a change that must be refused before anything is written, anywhere.
    #[track_caller]
    fn refuse(&self, mutation: Value) -> MutationError {
        let writes = self.repository.writes().len();
        let error = self.fail(mutation);
        assert_eq!(self.repository.writes().len(), writes);
        error
    }

    /// Tries a change that must fail, and leave the row and every file as they are.
    #[track_caller]
    fn fail(&self, mutation: Value) -> MutationError {
        let before = (self.repository.row(), tree(&self.folder));
        let error = self
            .try_change(mutation.clone())
            .expect_err(&mutation.to_string());
        assert_eq!((self.repository.row(), tree(&self.folder)), before);
        assert_private(&error);
        error
    }

    /// Checks the files after a save was tried, which must be as they were `before`. If the
    /// change creates an account, only its empty folder is new, even if the save failed.
    #[track_caller]
    fn assert_files(&self, before: &BTreeMap<PathBuf, String>, creates: bool) {
        let mut after = tree(&self.folder);
        for (path, about) in before {
            assert_eq!(after.remove(path).as_ref(), Some(about), "{path:?}");
        }
        assert_eq!(after.len(), usize::from(creates), "{after:?}");
        let root = self.folder.join("accounts");
        for path in after.keys() {
            assert!(path.is_dir() && path.parent() == Some(&root), "{path:?}");
        }
    }
}

fn creates(mutation: &Value) -> bool {
    mutation["type"] == "create_instance"
}

/// Errors are shown to users, and can be logged.
#[track_caller]
fn assert_private(error: &MutationError) {
    let shown = format!("{error:?} {error}");
    assert!(!shown.contains(PRIVATE), "{shown}");
    let temp = std::env::temp_dir();
    assert!(!shown.contains(temp.to_str().unwrap()), "{shown}");
}

#[track_caller]
fn request(expected_revision: u64, mutation: Value) -> MutationRequest {
    let json = json!({ "expected_revision": expected_revision, "mutation": mutation });
    MutationRequest::from_json(json).unwrap_or_else(|error| panic!("{mutation}: {error}"))
}

fn at(instance: &str, field: &'static str) -> SettingsPlace {
    SettingsPlace::Instance {
        id: id(instance),
        field,
    }
}

/// A change refused for this setting.
fn rejected(
    instance: &str,
    field: &'static str,
    problem: impl Into<ChangeProblem>,
) -> MutationError {
    MutationError::Rejected {
        place: at(instance, field),
        problem: problem.into(),
    }
}

/// A change refused for the instance as a whole.
fn whole(instance: &str, problem: ChangeProblem) -> MutationError {
    MutationError::Rejected {
        place: SettingsPlace::WholeInstance(id(instance)),
        problem,
    }
}

/// A change that would make the document invalid here.
fn invalid(instance: &str, field: &'static str, problem: SettingsProblem) -> MutationError {
    MutationError::Invalid(InvalidSettings {
        place: at(instance, field),
        problem,
    })
}

fn rename(instance: &str, name: &str) -> Value {
    json!({ "type": "set_instance_display_name", "instance_id": instance, "value": name })
}

fn create(name: &str) -> Value {
    json!({ "type": "create_instance", "driver_id": "robot", "display_name": name })
}

// JSON

/// Every change in full, with its optional fields.
fn forms() -> Vec<(Value, &'static [&'static str])> {
    let value = |kind: &str, value: Value| {
        let form = json!({ "type": kind, "instance_id": "robot", "value": value });
        (form, ["value"].as_slice())
    };
    let set = || json!({ "op": "set", "value": "text" });
    vec![
        (
            json!({ "type": "assign_role", "role_id": "writer", "instance_id": "robot" }),
            &["instance_id"],
        ),
        (
            json!({ "type": "set_instance_enabled", "instance_id": "robot", "enabled": true }),
            &[],
        ),
        (
            json!({
                "type": "create_instance", "driver_id": "robot", "display_name": "Second",
                "accent_color": "#123456",
            }),
            &["accent_color"],
        ),
        (
            json!({ "type": "remove_instance", "instance_id": "robot" }),
            &[],
        ),
        (
            json!({ "type": "reset_instance", "instance_id": "robot" }),
            &[],
        ),
        value("set_instance_display_name", json!("Name")),
        value("set_instance_accent_color", json!("#123456")),
        value("set_instance_program", json!("program")),
        value("set_instance_config_dir", json!("~/folder")),
        value("set_instance_extra_args", json!("--flag")),
        value("set_instance_credential_inheritance", json!(true)),
        value(
            "set_instance_model_choice",
            json!({ "model": "model", "effort": "deep" }),
        ),
        (
            json!({ "type": "add_custom_model", "instance_id": "robot", "model": "mine" }),
            &[],
        ),
        (
            json!({ "type": "remove_custom_model", "instance_id": "robot", "model": "mine" }),
            &[],
        ),
        (
            json!({
                "type": "set_instance_env", "instance_id": "robot", "name": "NAME",
                "new_name": "OTHER", "secret": false, "value": set(),
            }),
            &["new_name"],
        ),
        (
            json!({ "type": "remove_instance_env", "instance_id": "robot", "name": "NAME" }),
            &[],
        ),
        (
            json!({
                "type": "set_instance_driver_field", "instance_id": "robot", "key": "note",
                "value": set(),
            }),
            &[],
        ),
        (
            json!({
                "type": "clear_instance_driver_field", "instance_id": "robot", "key": "note",
            }),
            &[],
        ),
    ]
}

/// MCP changes, which `tests/mcp.rs` makes.
fn mcp_forms() -> Vec<(Value, &'static [&'static str])> {
    vec![
        (
            json!({
                "type": "upsert_mcp_server", "server_id": "files", "display_name": "Files",
                "enabled": true,
                "transport": { "type": "http", "url": "http://localhost", "headers": [] },
            }),
            &["server_id"],
        ),
        (
            json!({ "type": "remove_mcp_server", "server_id": "files" }),
            &[],
        ),
        (
            json!({
                "type": "set_instance_mcp_enabled", "instance_id": "robot",
                "server_id": "files", "enabled": true,
            }),
            &[],
        ),
    ]
}

/// Whether this is a change's exact form. Errors are always the same.
#[track_caller]
fn is_valid(mutation: &Value) -> bool {
    let json = json!({ "expected_revision": 1, "mutation": mutation });
    match MutationRequest::from_json(json) {
        Ok(request) => {
            assert_eq!(request.expected_revision, 1);
            assert_eq!(request.mutation.kind(), mutation["type"], "{mutation}");
            true
        }
        Err(error) => {
            assert_eq!(error, MutationError::InvalidRequest, "{mutation}");
            false
        }
    }
}

#[test]
fn every_change_has_one_exact_form() {
    let forms = forms();
    assert_eq!(forms.len(), 18);
    for (form, optional) in forms.into_iter().chain(mcp_forms()) {
        assert!(is_valid(&form), "{form}");
        for key in form.as_object().unwrap().keys() {
            let mut without = form.clone();
            without.as_object_mut().unwrap().remove(key);
            let mut null = form.clone();
            null[key] = Value::Null;
            let mut wrong_type = form.clone();
            wrong_type[key] = json!(5);
            let is_optional = optional.contains(&key.as_str());
            assert_eq!(is_valid(&without), is_optional, "{without}");
            assert_eq!(is_valid(&null), is_optional, "{null}");
            assert!(!is_valid(&wrong_type), "{wrong_type}");
        }
        let mut extra = form.clone();
        extra["extra"] = Value::Null;
        assert!(!is_valid(&extra), "{extra}");

        // Serde can also read a list as an object.
        let list: Vec<_> = form.as_object().unwrap().values().cloned().collect();
        assert!(!is_valid(&json!(list)));
        let mut list = vec![form["type"].clone()];
        let fields = form.as_object().unwrap().iter();
        list.extend(
            fields
                .filter(|(key, _)| *key != "type")
                .map(|(_, v)| v.clone()),
        );
        assert!(!is_valid(&json!(list)));
    }
    for (kind, fields) in [
        ("unknown", json!({})),
        (
            "SetInstanceEnabled",
            json!({ "instance_id": "a", "enabled": true }),
        ),
    ] {
        let mut mutation = fields;
        mutation["type"] = json!(kind);
        assert!(!is_valid(&mutation), "{mutation}");
    }
}

#[test]
fn a_choice_in_a_change_always_has_a_model_and_an_effort_or_null() {
    let set = |kind: &str, value: Value| json!({ "type": format!("set_instance_{kind}"), "instance_id": "robot", "value": value });
    for effort in [json!(null), json!("deep")] {
        let choice = json!({ "model": "model", "effort": effort });
        assert!(is_valid(&set("model_choice", choice.clone())), "{choice}");
        // There's no other way to set only one of them.
        assert!(!is_valid(&set("model", choice)));
    }
    for choice in wrong_choices() {
        let mutation = set("model_choice", choice);
        assert!(!is_valid(&mutation), "{mutation}");
    }
    assert!(!is_valid(&set("model", json!("model"))));
    let mut option = set("model_option", json!("deep"));
    option["option"] = json!("effort");
    assert!(!is_valid(&option));
}

#[test]
fn a_value_is_kept_or_set_and_never_both() {
    let env = |value: Value| {
        json!({
            "type": "set_instance_env", "instance_id": "robot", "name": "NAME",
            "secret": false, "value": value,
        })
    };
    let field = |value: Value| {
        json!({
            "type": "set_instance_driver_field", "instance_id": "robot", "key": "note",
            "value": value,
        })
    };
    let forms: [fn(Value) -> Value; 2] = [env, field];
    for form in forms {
        for good in [
            json!({ "op": "keep" }),
            json!({ "op": "set", "value": "" }),
            json!({ "op": "set", "value": true }),
            json!({ "op": "set", "value": null }),
        ] {
            assert!(is_valid(&form(good.clone())), "{good}");
        }
        for bad in [
            // This would lose the new value.
            json!({ "op": "keep", "value": "new" }),
            json!({ "op": "keep", "value": null }),
            json!({ "op": "keep", "extra": 1 }),
            json!({ "op": "set" }),
            json!({ "op": "set", "value": "new", "extra": 1 }),
            json!({ "op": "clear" }),
            json!({ "op": 0 }),
            json!({ "op": 1, "value": "new" }),
            json!({ "value": "new" }),
            json!({}),
            json!(["keep"]),
            json!(["set", "new"]),
            json!("keep"),
            json!("new"),
            json!(null),
        ] {
            assert!(!is_valid(&form(bad.clone())), "{bad}");
        }
    }
}

#[test]
fn a_request_needs_a_revision_and_one_change() {
    let mutation = rename("robot", "Name");
    let good = json!({ "expected_revision": 3, "mutation": mutation });
    assert_eq!(
        MutationRequest::from_json(good).unwrap().expected_revision,
        3
    );
    for bad in [
        json!({ "mutation": mutation }),
        json!({ "expected_revision": 3 }),
        json!({ "expected_revision": 3, "mutation": null }),
        json!({ "expected_revision": 3, "mutation": [mutation] }),
        json!({ "expected_revision": 3, "mutation": mutation, "extra": 1 }),
        json!({ "expected_revision": null, "mutation": mutation }),
        json!({ "expected_revision": -1, "mutation": mutation }),
        json!({ "expected_revision": 1.5, "mutation": mutation }),
        json!({ "expected_revision": "3", "mutation": mutation }),
        json!([3, mutation]),
        json!("text"),
        json!(null),
    ] {
        let result = MutationRequest::from_json(bad.clone());
        assert_eq!(result.unwrap_err(), MutationError::InvalidRequest, "{bad}");
    }
}

#[test]
fn requests_and_their_errors_never_show_values() {
    // Serde's own errors would repeat each of these.
    for bad in [
        json!({
            "type": "set_instance_env", "instance_id": "robot", "name": "NAME",
            "secret": PRIVATE, "value": { "op": "keep" },
        }),
        json!({
            "type": "set_instance_env", "instance_id": "robot", "name": "NAME",
            "secret": true, "value": PRIVATE,
        }),
        json!({
            "type": "set_instance_driver_field", "instance_id": "robot", "key": "token",
            "value": { "op": PRIVATE },
        }),
        json!({ "type": PRIVATE }),
        json!({ "type": "remove_instance", "instance_id": "robot", "private-value": 1 }),
        json!({ "type": "set_instance_enabled", "instance_id": "robot", "enabled": PRIVATE }),
    ] {
        let json = json!({ "expected_revision": 1, "mutation": bad });
        assert_private(&MutationRequest::from_json(json).unwrap_err());
    }
    for (mut form, _) in forms() {
        let is_free_text = |key: &str| !["type", "instance_id", "role_id", "op"].contains(&key);
        for (key, value) in form.as_object_mut().unwrap() {
            match value {
                Value::String(text) if is_free_text(key) => *text = PRIVATE.into(),
                Value::Object(value) if value.contains_key("op") => {
                    value["value"] = json!(PRIVATE);
                }
                // A model choice.
                Value::Object(choice) => {
                    for text in choice.values_mut() {
                        *text = json!(PRIVATE);
                    }
                }
                _ => {}
            }
        }
        let request = request(1, form.clone());
        let shown = format!("{request:?} {:?}", request.mutation);
        assert!(!shown.contains(PRIVATE), "{shown}");
        assert!(shown.contains(request.mutation.kind()), "{shown}");
    }
}

/// Doesn't compile if the type has the trait, because then both implementations fit.
macro_rules! assert_not_impl {
    ($type:ty: $($trait:tt)+) => {{
        trait Either<T> {
            fn check() {}
        }
        impl<T> Either<()> for T {}
        impl<T: $($trait)+> Either<u8> for T {}
        <$type as Either<_>>::check();
    }};
}

#[test]
fn a_request_cannot_be_copied_or_saved() {
    assert_not_impl!(MutationRequest: Clone);
    assert_not_impl!(MutationRequest: serde::Serialize);
    assert_not_impl!(SettingsMutation: Clone);
    assert_not_impl!(SettingsMutation: serde::Serialize);
    assert_not_impl!(agent_link_config::SecretValue: Clone);
    assert_not_impl!(agent_link_config::SecretValue: serde::Serialize);
    assert_not_impl!(ValueChange: Clone);
    assert_not_impl!(ValueChange: serde::Serialize);
}

#[test]
fn the_context_never_shows_paths_or_models() {
    let drivers = drivers();
    let home = std::env::temp_dir().join(PRIVATE);
    let context = MutationContext::new(&drivers, Some(home), |_| Some(PRIVATE.into()))
        .with_cli_version(PRIVATE)
        .with_model_efforts([(PRIVATE, [PRIVATE])]);
    let shown = format!("{context:?}");
    assert!(!shown.contains(PRIVATE), "{shown}");
}

// Revisions

#[test]
fn a_change_is_saved_once_as_the_next_revision() {
    let engine = Engine::new();
    let before = engine.row().1;
    let outcome = engine.change(rename("robot", "New name"));
    assert_eq!(outcome.created_instance, None);
    assert!(outcome.kept_folders.is_empty());
    let mut expected = before;
    expected["instances"]["robot"]["display_name"] = json!("New name");
    assert_eq!(engine.row().1, expected);
}

#[test]
fn another_revision_is_a_conflict_and_changes_nothing() {
    let engine = Engine::new();
    let current_revision = engine.revision();
    let before = (engine.repository.row(), tree(&engine.folder));
    for expected in [0, current_revision - 1, current_revision + 1, u64::MAX] {
        for mutation in [
            rename("robot", "Name"),
            create("Second"),
            rename("none", ""),
        ] {
            let request = request(expected, mutation);
            let result = engine.store.mutate(request, &engine.context);
            let conflict = MutationError::Conflict { current_revision };
            assert_eq!(result.unwrap_err(), conflict);
        }
    }
    assert_eq!(engine.repository.writes().len(), 1, "only the first start");
    assert_eq!((engine.repository.row(), tree(&engine.folder)), before);
}

#[test]
fn a_save_that_another_engine_beats_is_a_conflict() {
    let engine = Engine::new();
    for mutation in [rename("robot", "Mine"), create("Mine")] {
        let (revision, mut theirs) = engine.row();
        theirs["instances"]["pi"]["display_name"] = json!("Theirs");
        let before = tree(&engine.folder);
        engine.repository.before_write({
            let (repository, theirs) = (engine.repository.clone(), theirs.clone());
            move || repository.put(revision + 4, theirs.to_string())
        });
        let creates = creates(&mutation);
        let error = engine.try_change(mutation).unwrap_err();
        let current_revision = revision + 4;
        assert_eq!(error, MutationError::Conflict { current_revision });
        assert_eq!(engine.row(), (current_revision, theirs));
        engine.assert_files(&before, creates);
    }
}

/// Where two threads wait for each other. Unlike with `Barrier`, a thread that never comes
/// fails the test instead of making it hang.
#[derive(Default)]
struct Meeting {
    arrived: Mutex<usize>,
    changed: Condvar,
}

impl Meeting {
    fn wait(&self) {
        let mut arrived = self.arrived.lock().unwrap();
        *arrived += 1;
        self.changed.notify_all();
        let limit = Duration::from_secs(10);
        let waited = self
            .changed
            .wait_timeout_while(arrived, limit, |arrived| *arrived < 2);
        let timed_out = waited.unwrap().1.timed_out();
        assert!(!timed_out, "the other thread never saved anything");
    }
}

#[test]
fn only_one_of_two_simultaneous_saves_wins() {
    for mutations in [
        [rename("robot", "First"), rename("pi", "Second")],
        [create("First"), create("Second")],
    ] {
        let engine = Engine::new();
        let revision = engine.revision();
        let accounts = || tree(&engine.folder.join("accounts")).len();
        let folders = accounts();
        // Both have loaded the same revision before either one saves.
        let meeting = Arc::new(Meeting::default());
        for _ in 0..2 {
            let meeting = meeting.clone();
            engine.repository.before_write(move || meeting.wait());
        }
        let creates = creates(&mutations[0]);
        let (store, context) = (&engine.store, &engine.context);
        let results = std::thread::scope(|scope| {
            let threads = mutations.map(|mutation| {
                let request = request(revision, mutation);
                scope.spawn(move || store.mutate(request, context))
            });
            threads.map(|thread| thread.join().unwrap())
        });
        let (saved, refused): (Vec<_>, Vec<_>) = results.into_iter().partition(Result::is_ok);
        assert_eq!((saved.len(), refused.len()), (1, 1));
        let current_revision = revision + 1;
        let conflict = MutationError::Conflict { current_revision };
        assert_eq!(refused[0], Err(conflict));
        let saved = saved[0].as_ref().unwrap();
        assert_eq!(saved.revision, current_revision);
        assert_eq!(engine.revision(), current_revision);
        // Even the one that isn't saved.
        let new = if creates { 2 } else { 0 };
        assert_eq!(accounts(), folders + new);
        if let Some(created) = &saved.created_instance {
            assert!(Path::new(&engine.account_folder(created.as_str())).is_dir());
        }
    }
}

#[test]
fn a_row_that_is_removed_before_the_save_is_revision_0() {
    let engine = Engine::new();
    let before = tree(&engine.folder);
    let repository = engine.repository.clone();
    engine.repository.before_write(move || repository.remove());
    let error = engine.try_change(create("Second")).unwrap_err();
    let current_revision = 0;
    assert_eq!(error, MutationError::Conflict { current_revision });
    assert_eq!(engine.repository.row(), None);
    engine.assert_files(&before, true);
}

// Settings that can't be loaded

#[test]
fn locked_settings_are_never_changed() {
    for (json, reason) in [
        ("not JSON", LockReason::InvalidJson),
        (r#"{ "schema_version": 1 }"#, LockReason::Invalid),
        (r#"{ "schema_version": 2 }"#, LockReason::Invalid),
        (r#"{ "schema_version": 3 }"#, LockReason::Invalid),
        (r#"{ "schema_version": 4 }"#, LockReason::Invalid),
        (r#"{ "schema_version": 5 }"#, LockReason::NewerSchema),
    ] {
        let engine = Engine::without_accounts();
        engine.repository.put(7, json);
        let before = (engine.repository.row(), tree(&engine.folder));
        let writes = engine.repository.writes().len();
        for (expected, mutation) in [
            (7, rename("robot", "Name")),
            (7, create("A")),
            (1, create("A")),
        ] {
            let result = engine
                .store
                .mutate(request(expected, mutation), &engine.context);
            let Err(MutationError::Locked(locked)) = result else {
                panic!("{result:?}");
            };
            assert_eq!((locked.reason, locked.revision), (reason, 7));
        }
        assert_eq!((engine.repository.row(), tree(&engine.folder)), before);
        assert_eq!(engine.repository.writes().len(), writes);
    }
}

#[test]
fn a_row_that_cannot_be_read_is_an_error_and_never_replaced() {
    for error in [RepositoryError::Unreadable, RepositoryError::Unavailable] {
        let engine = Engine::without_accounts();
        for mutation in [rename("robot", "Name"), create("Second")] {
            engine.repository.next_load(Some(error));
            let request = engine.request(mutation);
            let before = (engine.repository.row(), tree(&engine.folder));
            let writes = engine.repository.writes().len();
            let result = engine.store.mutate(request, &engine.context);
            let expected = MutationError::Load(LoadError::Repository(error));
            assert_eq!(result.unwrap_err(), expected);
            assert_eq!((engine.repository.row(), tree(&engine.folder)), before);
            assert_eq!(engine.repository.writes().len(), writes);
        }
    }
}

// Saves that fail, or whose result isn't known

#[test]
fn a_failed_save_changes_no_settings() {
    for error in [RepositoryError::Unreadable, RepositoryError::Unavailable] {
        let engine = Engine::new();
        for mutation in [rename("robot", "Name"), create("Second")] {
            let (row, files) = (engine.repository.row(), tree(&engine.folder));
            let writes = engine.repository.writes().len();
            engine.repository.next_write(Some(Fault::Fails(error)));
            let creates = creates(&mutation);
            let result = engine.try_change(mutation).unwrap_err();
            assert_eq!(result, MutationError::Repository(error));
            assert_private(&result);
            assert_eq!(engine.repository.writes().len(), writes + 1, "sent once");
            assert_eq!(engine.repository.row(), row);
            engine.assert_files(&files, creates);
        }
    }
}

#[test]
fn if_the_revision_cannot_be_read_after_a_conflict_that_is_the_error() {
    let engine = Engine::new();
    for mutation in [rename("robot", "Name"), create("Second")] {
        let (revision, theirs) = engine.row();
        let before = tree(&engine.folder);
        engine.repository.before_write({
            let repository = engine.repository.clone();
            move || repository.put(revision + 1, theirs.to_string())
        });
        engine.repository.next_load(None);
        let unreadable = RepositoryError::Unreadable;
        engine.repository.next_load(Some(unreadable));
        let creates = creates(&mutation);
        let error = engine.try_change(mutation).unwrap_err();
        assert_eq!(error, MutationError::Repository(unreadable));
        engine.assert_files(&before, creates);
    }
}

/// What another engine does after an unknown save, before this one reads the row again.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Then {
    Nothing,
    /// It makes this many saves of its own document, with or without this change.
    Saves(u64, &'static str),
    NewerRelease,
    Older,
    Unreadable,
}

/// What this engine must make of it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Expected {
    SavedAt(u64),
    ConflictAt(u64),
    Unknown,
}

/// Runs one change with an unknown result.
#[track_caller]
fn assert_unknown_save(mutation: Value, fault: Fault, then: Then, expected: Expected) {
    let engine = Engine::new();
    let (revision, before) = engine.row();
    let folders = tree(&engine.folder);
    let writes = engine.repository.writes().len();
    let creates = creates(&mutation);
    engine.repository.next_write(Some(fault));
    engine.repository.before_load(2, {
        let repository = engine.repository.clone();
        let before = before.clone();
        move || match then {
            Then::Nothing => {}
            Then::Saves(count, base) => {
                let mut theirs = match base {
                    "with it" => serde_json::from_str(&repository.row().unwrap().1).unwrap(),
                    _ => before,
                };
                theirs["instances"]["pi"]["display_name"] = json!("Theirs");
                repository.put(revision + count, theirs.to_string());
            }
            Then::NewerRelease => repository.put(revision + 2, r#"{ "schema_version": 9 }"#),
            Then::Older => repository.put(revision - 1, before.to_string()),
            Then::Unreadable => {}
        }
    });
    if then == Then::Unreadable {
        engine.repository.next_load(None);
        engine
            .repository
            .next_load(Some(RepositoryError::Unavailable));
    }

    let what = format!("{fault:?} {then:?} {creates}");
    let result = engine.try_change(mutation);
    let written = engine.repository.writes().len();
    assert_eq!(written, writes + 1, "{what}: never sent again");
    match (&result, expected) {
        (Ok(outcome), Expected::SavedAt(later)) => {
            assert_eq!(outcome.revision, revision + later, "{what}");
            assert_eq!(outcome.created_instance.is_some(), creates, "{what}");
            let returned = serde_json::to_value(&outcome.settings).unwrap();
            assert_eq!(returned["instances"], engine.row().1["instances"], "{what}");
        }
        (Err(error), Expected::ConflictAt(later)) => {
            let current_revision = revision + later;
            assert_eq!(
                *error,
                MutationError::Conflict { current_revision },
                "{what}"
            );
        }
        (Err(error), Expected::Unknown) => {
            assert_eq!(*error, MutationError::UnknownResult, "{what}");
        }
        _ => panic!("{what}: {result:?}"),
    }
    engine.assert_files(&folders, creates);
}

#[test]
fn an_unknown_account_save_always_keeps_its_folder() {
    use Expected::{ConflictAt, SavedAt, Unknown};
    use Fault::{UnknownNotSaved, UnknownSaved};
    for (fault, then, expected) in [
        (UnknownSaved, Then::Nothing, SavedAt(1)),
        // It can still be saved later.
        (UnknownNotSaved, Then::Nothing, Unknown),
        // Another save took its place, so it never will be.
        (UnknownNotSaved, Then::Saves(1, "without it"), ConflictAt(1)),
        // Its random ID proves it.
        (UnknownSaved, Then::Saves(2, "with it"), SavedAt(2)),
        (UnknownSaved, Then::Saves(5, "with it"), SavedAt(5)),
        // It may have been saved and then removed.
        (UnknownSaved, Then::Saves(2, "without it"), Unknown),
        (UnknownNotSaved, Then::Saves(2, "without it"), Unknown),
        (UnknownSaved, Then::NewerRelease, Unknown),
        (UnknownNotSaved, Then::Older, Unknown),
        (UnknownSaved, Then::Unreadable, Unknown),
        (UnknownNotSaved, Then::Unreadable, Unknown),
    ] {
        assert_unknown_save(create("Second"), fault, then, expected);
    }
}

#[test]
fn only_the_next_revision_shows_what_happened_to_another_unknown_save() {
    use Expected::{ConflictAt, SavedAt, Unknown};
    use Fault::{UnknownNotSaved, UnknownSaved};
    for (fault, then, expected) in [
        (UnknownSaved, Then::Nothing, SavedAt(1)),
        (UnknownNotSaved, Then::Nothing, Unknown),
        (UnknownNotSaved, Then::Saves(1, "without it"), ConflictAt(1)),
        // Nothing in the settings could only have come from this save.
        (UnknownSaved, Then::Saves(2, "with it"), Unknown),
        (UnknownNotSaved, Then::Saves(2, "without it"), Unknown),
        (UnknownSaved, Then::NewerRelease, Unknown),
        (UnknownSaved, Then::Unreadable, Unknown),
    ] {
        assert_unknown_save(rename("robot", "Name"), fault, then, expected);
    }
}

#[test]
fn a_missing_row_after_an_unknown_save_proves_nothing() {
    let engine = Engine::new();
    let repository = engine.repository.clone();
    engine.repository.next_write(Some(Fault::UnknownNotSaved));
    engine
        .repository
        .before_load(2, move || repository.remove());
    let before = tree(&engine.folder);
    let error = engine.try_change(create("Second")).unwrap_err();
    assert_eq!(error, MutationError::UnknownResult);
    engine.assert_files(&before, true);
    // It was read, but never started again.
    assert_eq!(engine.repository.row(), None);
}

// Other engines' and releases' data

#[test]
fn a_new_drivers_instance_is_saved_only_once_it_changes_or_is_used() {
    let without_robot = |saved: &mut Value| {
        let instances = saved["instances"].as_object_mut().unwrap();
        instances.remove("robot");
        instances.remove(ACCOUNT);
    };
    let is_saved = |engine: &Engine| !engine.instance("robot").is_null();

    let engine = Engine::with(without_robot);
    let outcome = engine.change(rename("pi", "Name"));
    assert!(outcome.settings.instances.contains_key(&id("robot")));
    assert!(!is_saved(&engine));
    engine.change(rename("robot", "Name"));
    assert!(is_saved(&engine));

    let engine = Engine::with(without_robot);
    engine.change(json!({ "type": "assign_role", "role_id": "pilot", "instance_id": "robot" }));
    assert!(is_saved(&engine));
}

#[test]
fn settings_from_a_later_save_also_have_new_drivers_instances() {
    let engine = Engine::with(|saved| {
        saved["instances"].as_object_mut().unwrap().remove("pi");
        saved["roles"] = json!({});
    });
    let revision = engine.revision();
    engine.repository.next_write(Some(Fault::UnknownSaved));
    engine.repository.before_load(2, {
        let repository = engine.repository.clone();
        move || {
            let (_, saved) = repository.row().unwrap();
            repository.put(revision + 2, saved);
        }
    });
    let outcome = engine.try_change(create("Second")).unwrap();
    assert_eq!(outcome.revision, revision + 2);
    assert!(outcome.settings.instances.contains_key(&id("pi")));
    assert!(engine.instance("pi").is_null());
}

#[test]
fn errors_say_what_is_missing() {
    let engine = Engine::new();
    let missing = "robot_ffffffffffffffff";
    for (form, _) in forms() {
        let mut form = form;
        if form.get("instance_id").is_none() {
            continue;
        }
        form["instance_id"] = json!(missing);
        let error = engine.refuse(form.clone());
        assert_eq!(
            error,
            MutationError::NotFound(MissingItem::Instance),
            "{form}"
        );
    }
}
