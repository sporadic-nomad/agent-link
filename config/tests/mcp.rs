//! MCP servers: their changes, shared limits, secrets, each instance's servers and
//! conflicts, and what a snapshot shows. `materialize/mcp.rs` has the attachments.
//! Nothing here starts a process.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use agent_link_config::*;
use common::TestProfile;
use common::repository::{Fault, MemoryRepository};
use common::secret_store::MemorySecrets;
use serde_json::{Value, json};

/// Must never be in an error, a snapshot or `Debug` output.
const PRIVATE: &str = "private-value";

fn instance(id: &str) -> InstanceId {
    InstanceId::new(id).unwrap()
}

fn server_id(id: &str) -> McpServerId {
    McpServerId::new(id).unwrap()
}

/// An absolute program on every platform. Nothing starts it.
fn program() -> &'static str {
    if cfg!(windows) {
        r"C:\tools\server.exe"
    } else {
        "/opt/tools/server"
    }
}

/// The built-in drivers, and `robot`, which has no MCP mapping.
fn host() -> Host {
    let mut drivers = DriverRegistry::builtin_on(Platform::new("macos", "aarch64"));
    drivers
        .register(TestProfile::full("robot").driver())
        .unwrap();
    let writer = RoleId::new("writer").unwrap();
    let roles = vec![RoleDescriptor::new(
        writer,
        "Writer",
        RoleDefault::Instance(instance("claude")),
    )];
    let secrets = SecretBackendConfig::OsKeychain {
        service: "test-service".into(),
    };
    let accounts = std::env::temp_dir().join("agent-link-config-mcp-unused");
    Host::new(HostConfig::new(roles, accounts, secrets), drivers).unwrap()
}

struct Fixture {
    repository: Arc<MemoryRepository>,
    secrets: Arc<MemorySecrets>,
    store: SettingsStore,
    context: MutationContext,
}

impl Fixture {
    fn new() -> Self {
        let repository = MemoryRepository::empty();
        let secrets = Arc::new(MemorySecrets::default());
        let host = host();
        let context = MutationContext::new(host.drivers(), None, |_| None);
        let store = SettingsStore::new(host, repository.clone())
            .with_secret_store(secrets.clone(), Arc::new(SystemSecretClock));
        store.load().unwrap();
        Self {
            repository,
            secrets,
            store,
            context,
        }
    }

    fn row(&self) -> (u64, Value) {
        let (revision, json) = self.repository.row().unwrap();
        (revision, serde_json::from_str(&json).unwrap())
    }

    fn settings(&self) -> AgentSettings {
        match self.store.load().unwrap() {
            LoadedSettings::Ready { settings, .. } => settings,
            locked => panic!("{locked:?}"),
        }
    }

    fn try_change(&self, mutation: Value) -> Result<MutationOutcome, MutationError> {
        let request = json!({ "expected_revision": self.row().0, "mutation": mutation });
        let request = MutationRequest::from_json(request).unwrap();
        self.store.mutate(request, &self.context)
    }

    #[track_caller]
    fn change(&self, mutation: Value) -> MutationOutcome {
        let revision = self.row().0;
        let outcome = self
            .try_change(mutation.clone())
            .unwrap_or_else(|error| panic!("{mutation}: {error:?}"));
        assert_eq!(self.row().0, revision + 1);
        outcome
    }

    /// A change that must fail before anything is written, with a private error.
    #[track_caller]
    fn refuse(&self, mutation: Value) -> MutationError {
        let before = (self.repository.row(), self.repository.writes().len());
        let values = self.secrets.values.lock().unwrap().clone();
        let error = self
            .try_change(mutation.clone())
            .expect_err(&mutation.to_string());
        let after = (self.repository.row(), self.repository.writes().len());
        assert_eq!(after, before, "{mutation}");
        assert_eq!(*self.secrets.values.lock().unwrap(), values, "{mutation}");
        assert_private(&error);
        error
    }

    /// Adds a server, and returns its new ID.
    #[track_caller]
    fn add(&self, mut mutation: Value) -> McpServerId {
        mutation.as_object_mut().unwrap().remove("server_id");
        let outcome = self.change(mutation);
        outcome.created_mcp_server.expect("a new server has an ID")
    }

    fn server(&self, id: &McpServerId) -> Value {
        self.row().1["mcp_servers"][id.as_str()].clone()
    }

    fn resolve(
        &self,
        id: &str,
        transport: Transport,
        subset: Option<Option<Vec<McpServerId>>>,
    ) -> Result<ResolvedLaunch, ResolveError> {
        // Node settings are only for app sessions, so a terminal gets none.
        let patch = subset.map(|subset| LaunchPatch {
            mcp_servers: Some(subset),
            ..LaunchPatch::default()
        });
        let changes = LaunchOverrides {
            saved: patch.as_slice(),
            once: None,
        };
        resolve(
            self.store.host(),
            &self.settings(),
            LaunchTarget::Instance(instance(id)),
            transport,
            changes,
            &BTreeMap::new(),
        )
    }

    /// The servers that a launch of the instance's own choice gets.
    #[track_caller]
    fn servers(&self, id: &str, transport: Transport) -> Vec<McpServerId> {
        let launch = self.resolve(id, transport, None);
        let launch = launch.unwrap_or_else(|error| panic!("{id}: {error:?}"));
        launch.record().mcp_server_ids.clone()
    }

    fn snapshot(&self) -> Value {
        let publisher = SnapshotPublisher::with_epoch("epoch");
        let snapshot = publisher.publish(self.store.host(), || {
            let loaded = self.store.load().unwrap();
            Ok::<_, ()>(ObservedSettings::new(loaded, true))
        });
        let snapshot = snapshot.unwrap();
        let shown = format!("{snapshot:?}");
        assert!(!shown.contains(PRIVATE), "{shown}");
        let json = serde_json::to_value(&snapshot).unwrap();
        assert!(!json.to_string().contains(PRIVATE), "{json}");
        json
    }

    fn row_errors(&self, id: &str) -> Vec<Value> {
        let snapshot = self.snapshot();
        let rows = snapshot["instances"].as_array().unwrap();
        let row = rows.iter().find(|row| row["id"] == id).unwrap();
        row["errors"].as_array().unwrap().clone()
    }
}

#[track_caller]
fn assert_private(error: &MutationError) {
    let shown = format!("{error:?} {error}");
    assert!(!shown.contains(PRIVATE), "{shown}");
}

// Mutation JSON

fn stdio(name: &str, args: &[&str], environment: Value) -> Value {
    json!({
        "type": "upsert_mcp_server", "display_name": name, "enabled": true,
        "transport": {
            "type": "stdio", "executable": program(), "args": args, "environment": environment,
        },
    })
}

fn http(name: &str, url: &str, headers: Value) -> Value {
    json!({
        "type": "upsert_mcp_server", "display_name": name, "enabled": true,
        "transport": { "type": "http", "url": url, "headers": headers },
    })
}

/// The same change for an existing server.
fn of(id: &McpServerId, mut mutation: Value) -> Value {
    mutation["server_id"] = json!(id);
    mutation
}

fn set(name: &str, secret: bool, value: &str) -> Value {
    json!({ "name": name, "secret": secret, "value": { "op": "set", "value": value } })
}

fn keep(name: &str, secret: bool) -> Value {
    json!({ "name": name, "secret": secret, "value": { "op": "keep" } })
}

fn from(previous: &str, mut entry: Value) -> Value {
    entry["previous_name"] = json!(previous);
    entry
}

fn remove(id: &McpServerId) -> Value {
    json!({ "type": "remove_mcp_server", "server_id": id })
}

fn turn(instance: &str, id: &McpServerId, enabled: bool) -> Value {
    json!({
        "type": "set_instance_mcp_enabled", "instance_id": instance, "server_id": id,
        "enabled": enabled,
    })
}

/// The saved value of a variable or header: its text, or its secret's ID.
fn saved_value(entries: &Value, name: &str) -> Value {
    let entries = entries.as_array().unwrap();
    let entry = entries.iter().find(|entry| entry["name"] == name);
    let value = &entry.unwrap_or_else(|| panic!("{name}"))["value"];
    match value["kind"].as_str() {
        Some("plain") => value["value"].clone(),
        _ => json!({ "secret": value["reference"]["id"] }),
    }
}

fn names(entries: &Value) -> Vec<&str> {
    let entries = entries.as_array().unwrap().iter();
    entries
        .map(|entry| entry["name"].as_str().unwrap())
        .collect()
}

fn invalid(field: &'static str, problem: SettingsProblem, error: MutationError) {
    match error {
        MutationError::Invalid(InvalidSettings {
            place: SettingsPlace::McpServer { field: found, .. },
            problem: found_problem,
        }) => assert_eq!((found, found_problem), (field, problem)),
        error => panic!("expected {field}: {problem:?}, got {error:?}"),
    }
}

fn rejected(field: &'static str, problem: ChangeProblem, error: MutationError) {
    match error {
        MutationError::Rejected {
            place: SettingsPlace::McpServer { field: found, .. },
            problem: found_problem,
        } => assert_eq!((found, found_problem), (field, problem)),
        error => panic!("expected {field}: {problem:?}, got {error:?}"),
    }
}

// Adding, replacing and removing servers

#[test]
fn servers_are_added_replaced_and_removed_exactly() {
    let f = Fixture::new();
    let files = f.add(stdio(
        "files",
        &["--root", " /data "],
        json!([set("MODE", false, "read")]),
    ));
    let other = f.add(http("search", "https://search.example/mcp?x=1", json!([])));
    assert_ne!(files, other);
    for id in [&files, &other] {
        let text = id.as_str();
        let hex = text.strip_prefix("mcp_").unwrap();
        assert!(
            hex.len() == 16 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
            "{text}"
        );
    }
    assert_eq!(
        f.server(&files),
        json!({
            "display_name": "files", "enabled": true,
            "transport": {
                "type": "stdio", "executable": program(), "args": ["--root", " /data "],
                "environment": [{ "name": "MODE", "value": { "kind": "plain", "value": "read" } }],
            },
        })
    );
    assert_eq!(
        f.server(&other)["transport"]["url"],
        "https://search.example/mcp?x=1"
    );

    // A replacement is the whole server, so left-out entries are removed. The ID stays.
    let mut replaced = stdio("files-2", &[], json!([set("OTHER", false, "x")]));
    replaced["enabled"] = json!(false);
    let outcome = f.change(of(&files, replaced));
    assert_eq!(outcome.created_mcp_server, None);
    let saved = f.server(&files);
    assert_eq!(saved["display_name"], "files-2");
    assert_eq!(saved["enabled"], false);
    assert_eq!(names(&saved["transport"]["environment"]), ["OTHER"]);
    // It can change its transport too.
    f.change(of(
        &files,
        http("files-2", "http://127.0.0.1:9000", json!([])),
    ));
    assert_eq!(f.server(&files)["transport"]["type"], "http");

    // Removing it also removes it from every instance's list, and changes nothing else.
    f.change(turn("claude", &files, false));
    f.change(turn("codex", &files, false));
    f.change(turn("codex", &other, false));
    f.change(remove(&files));
    let saved = f.row().1;
    assert!(saved["mcp_servers"].get(files.as_str()).is_none());
    assert_eq!(
        saved["instances"]["claude"]["disabled_mcp_servers"],
        json!([])
    );
    assert_eq!(
        saved["instances"]["codex"]["disabled_mcp_servers"],
        json!([other])
    );
}

#[test]
fn changes_need_the_server_and_instance_to_exist() {
    let f = Fixture::new();
    let files = f.add(stdio("files", &[], json!([])));
    let missing = server_id("mcp_00000000000000ff");
    let not_found = |item| MutationError::NotFound(item);
    assert_eq!(
        f.refuse(of(&missing, stdio("other", &[], json!([])))),
        not_found(MissingItem::McpServer)
    );
    assert_eq!(
        f.refuse(remove(&missing)),
        not_found(MissingItem::McpServer)
    );
    assert_eq!(
        f.refuse(turn("claude", &missing, false)),
        not_found(MissingItem::McpServer)
    );
    assert_eq!(
        f.refuse(turn("nobody", &files, false)),
        not_found(MissingItem::Instance)
    );
    // A removed server's ID never comes back.
    f.change(remove(&files));
    assert_eq!(
        f.refuse(of(&files, stdio("files", &[], json!([])))),
        not_found(MissingItem::McpServer)
    );
    assert_ne!(f.add(stdio("files", &[], json!([]))), files);
}

#[test]
fn each_instance_turns_servers_on_and_off_for_itself() {
    let f = Fixture::new();
    let files = f.add(stdio("files", &[], json!([])));
    for _ in 0..2 {
        f.change(turn("claude", &files, false));
        let saved = f.row().1;
        assert_eq!(
            saved["instances"]["claude"]["disabled_mcp_servers"],
            json!([files])
        );
        assert_eq!(
            saved["instances"]["codex"]["disabled_mcp_servers"],
            json!([])
        );
    }
    // An agent without MCP can still have the setting.
    f.change(turn("robot", &files, false));
    for _ in 0..2 {
        f.change(turn("claude", &files, true));
        let saved = f.row().1;
        assert_eq!(
            saved["instances"]["claude"]["disabled_mcp_servers"],
            json!([])
        );
    }
    assert_eq!(
        f.servers("claude", Transport::AppSession),
        std::slice::from_ref(&files)
    );
    assert!(f.servers("robot", Transport::AppSession).is_empty());
}

// Shared limits

#[test]
fn schema_three_mcp_settings_upgrade_without_losing_data_and_can_be_repaired() {
    let f = Fixture::new();
    let files = f.add(stdio("files", &[], json!([set("TOKEN", true, PRIVATE)])));
    let search = f.add(http("search", "https://example.com", json!([])));
    let (revision, mut old) = f.row();
    old["schema_version"] = json!(3);
    old["mcp_servers"][files.as_str()]["display_name"] = json!("Local tools");
    old["mcp_servers"][search.as_str()]["transport"]["url"] = json!("ftp://example.com");
    f.repository.put(revision + 1, old.to_string());

    assert_eq!(f.settings().schema_version, 4);
    let mut expected = old;
    expected["schema_version"] = json!(4);
    assert_eq!(f.row(), (revision + 2, expected.clone()));
    let conflicts = |driver| f.row_errors(driver)[0]["mcp_server_ids"].clone();
    let mut both = [files.clone(), search.clone()];
    both.sort();
    assert_eq!(conflicts("claude"), json!(both));
    assert!(f.row_errors("robot").is_empty());

    invalid(
        "display_name",
        SettingsProblem::InvalidServerName,
        f.refuse(of(&files, stdio("Local tools", &[], json!([])))),
    );
    f.change(turn("claude", &search, false));
    assert_eq!(conflicts("claude"), json!([files]));
    let repair = stdio("local_tools", &[], json!([keep("TOKEN", true)]));
    f.change(of(&files, repair));
    assert!(f.row_errors("claude").is_empty());
    assert_eq!(conflicts("codex"), json!([search]));
    assert_eq!(
        f.server(&files)["transport"]["environment"],
        expected["mcp_servers"][files.as_str()]["transport"]["environment"],
    );
    assert_eq!(f.server(&search), expected["mcp_servers"][search.as_str()],);
    f.change(of(
        &search,
        http("search", "https://example.com", json!([])),
    ));
    assert!(f.row_errors("codex").is_empty());
}

#[test]
fn an_over_budget_legacy_group_can_be_repaired_in_stages() {
    let f = Fixture::new();
    let big = "x".repeat(24 * 1024);
    let first = f.add(stdio("first", &[&big], json!([])));
    let second = f.add(stdio("second", &[&big], json!([])));
    let third = f.add(stdio("third", &[], json!([])));
    let (revision, mut old) = f.row();
    old["schema_version"] = json!(3);
    old["mcp_servers"][third.as_str()]["transport"]["args"] = json!([big]);
    f.repository.put(revision + 1, old.to_string());
    f.settings();
    let ids = |driver| f.row_errors(driver)[0]["mcp_server_ids"].clone();
    let mut all = [first.clone(), second.clone(), third.clone()];
    all.sort();
    assert_eq!(ids("claude"), json!(all));
    invalid(
        "transport",
        SettingsProblem::TooLarge,
        f.refuse(stdio("fourth", &[], json!([]))),
    );
    f.change(of(&first, stdio("first", &[&big[1024..]], json!([]))));
    assert_eq!(ids("claude"), json!(all));
    f.change(of(&second, stdio("second", &[], json!([]))));
    assert!(f.row_errors("claude").is_empty());
}

#[test]
fn every_shared_limit_stops_a_save() {
    use SettingsProblem as P;
    let f = Fixture::new();
    f.add(stdio("taken", &[], json!([])));
    let many =
        |count: usize, make: &dyn Fn(usize) -> Value| (0..count).map(make).collect::<Vec<_>>();
    let env = |count| json!(many(count, &|i| set(&format!("K{i}"), false, "v")));
    let headers = |count| json!(many(count, &|i| set(&format!("H{i}"), false, "v")));
    let args = |count| many(count, &|i| json!(format!("{i}")));
    let with_args = |args: Vec<Value>| {
        let mut mutation = stdio("server", &[], json!([]));
        mutation["transport"]["args"] = json!(args);
        mutation
    };
    let mut relative = stdio("server", &[], json!([]));
    relative["transport"]["executable"] = json!("server");
    let name = |len: usize| "n".repeat(len);
    for (mutation, field, problem) in [
        (
            stdio("two words", &[], json!([])),
            "display_name",
            P::InvalidServerName,
        ),
        (
            stdio(" spaced", &[], json!([])),
            "display_name",
            P::InvalidServerName,
        ),
        (
            stdio("dotted.name", &[], json!([])),
            "display_name",
            P::InvalidServerName,
        ),
        (
            stdio(&name(65), &[], json!([])),
            "display_name",
            P::InvalidServerName,
        ),
        (stdio("taken", &[], json!([])), "display_name", P::Duplicate),
        (relative, "executable", P::InvalidProgram),
        (with_args(args(129)), "args", P::TooMany),
        (stdio("server", &["a\0"], json!([])), "args", P::Nul),
        (stdio("server", &[], env(65)), "environment", P::TooMany),
        (
            stdio("server", &[], json!([set("1KEY", false, "v")])),
            "environment",
            P::InvalidName,
        ),
        (
            stdio(
                "server",
                &[],
                json!([set("AGENT_LINK_MCP_KEY", false, "v")]),
            ),
            "environment",
            P::Reserved,
        ),
        (
            stdio("server", &[], json!([set("agent_link_mcp_key", true, "v")])),
            "environment",
            P::Reserved,
        ),
        (
            stdio(
                "server",
                &[],
                json!([set("KEY", false, "v"), set("key", false, "w")]),
            ),
            "environment",
            P::Duplicate,
        ),
        (
            http("server", "https://example.com", headers(65)),
            "headers",
            P::TooMany,
        ),
        (
            http(
                "server",
                "https://example.com",
                json!([set("Bad:Name", false, "v")]),
            ),
            "headers",
            P::InvalidName,
        ),
        (
            http(
                "server",
                "https://example.com",
                json!([set("H", false, "a\nb")]),
            ),
            "headers",
            P::LineBreak,
        ),
        (
            http(
                "server",
                "https://example.com",
                json!([set("H", true, "a\rb")]),
            ),
            "headers",
            P::LineBreak,
        ),
        (
            http(
                "server",
                "https://example.com",
                json!([set("H", false, "a\u{1}b")]),
            ),
            "headers",
            P::ControlCharacter,
        ),
        (
            http(
                "server",
                "https://example.com",
                json!([set("H", false, "a"), set("h", false, "b")]),
            ),
            "headers",
            P::Duplicate,
        ),
        (
            http("server", "ftp://example.com", json!([])),
            "url",
            P::InvalidUrl,
        ),
        (
            http("server", "https://user@example.com", json!([])),
            "url",
            P::InvalidUrl,
        ),
        (
            http("server", "https://example.com/#top", json!([])),
            "url",
            P::InvalidUrl,
        ),
        (
            http("server", " https://example.com", json!([])),
            "url",
            P::InvalidUrl,
        ),
        (
            http("server", "https://exa mple.com", json!([])),
            "url",
            P::InvalidUrl,
        ),
        (
            http("server", "https://example.com:65536", json!([])),
            "url",
            P::InvalidUrl,
        ),
    ] {
        let error = f.refuse(mutation.clone());
        invalid(field, problem, error);
    }
    // Exactly at the limits is fine.
    f.add(stdio(&name(64), &[], env(64)));
    f.add(with_args(args(128)));
    f.add(http("headers", "https://example.com", headers(64)));
    f.add(http(
        "tab",
        "https://example.com",
        json!([set("H", false, "a\tb")]),
    ));
}

#[test]
fn all_servers_together_stay_within_the_shared_size_and_count() {
    let f = Fixture::new();
    let budget = 64 * 1024;
    // Each server counts its name and program too.
    let size = |name: &str| budget / 2 - name.len() - program().len();
    let big = |name: &str, len: usize| stdio(name, &[&"x".repeat(len)], json!([]));
    let first = f.add(big("first", size("first")));
    // Together, they're one byte over.
    let error = f.refuse(big("second", size("second") + 1));
    invalid("transport", SettingsProblem::TooLarge, error);
    let second = f.add(big("second", size("second")));
    // A replacement counts only once.
    f.change(of(&first, big("first", size("first"))));
    // Disabled servers count too, because an instance can turn them on.
    let mut off = big("second", size("second") + 1);
    off["enabled"] = json!(false);
    invalid(
        "transport",
        SettingsProblem::TooLarge,
        f.refuse(of(&second, off)),
    );

    let f = Fixture::new();
    for i in 0..64 {
        f.add(stdio(&format!("s{i}"), &[], json!([])));
    }
    let error = f.refuse(stdio("s64", &[], json!([])));
    let too_many = InvalidSettings {
        place: SettingsPlace::Document,
        problem: SettingsProblem::TooMany,
    };
    assert_eq!(error, MutationError::Invalid(too_many));
}

#[test]
fn a_new_secret_value_counts_towards_the_shared_size_but_not_the_document() {
    let f = Fixture::new();
    // Each value is at most 32 KiB, so it takes two to go over 64 KiB.
    let first = "x".repeat(32 * 1024);
    let fixed = "server".len() + program().len() + "K1".len() + "K2".len() + first.len();
    let second = "y".repeat(64 * 1024 - fixed + 1);
    for secret in [false, true] {
        let entries = json!([set("K1", secret, &first), set("K2", secret, &second)]);
        let mutation = stdio("server", &[], entries);
        invalid("transport", SettingsProblem::TooLarge, f.refuse(mutation));
    }
    let entries = json!([set("K1", true, &first), set("K2", true, &second[1..])]);
    let id = f.add(stdio("server", &[], entries));
    let saved = f.row().1.to_string();
    assert!(saved.len() < 8 * 1024, "the secrets aren't in the document");
    // Kept, they can't be checked here. Launches check them again.
    let kept = json!([keep("K1", true), keep("K2", true)]);
    f.change(of(&id, stdio("server", &["more"], kept)));
}

/// The document's own limit still applies, but only to what it holds.
#[test]
fn the_settings_document_stays_within_one_mib() {
    let f = Fixture::new();
    let (revision, mut saved) = f.row();
    // Variables on one instance, until there's less than one more's room left.
    let value = "v".repeat(30 * 1024);
    let mut variables = Vec::new();
    loop {
        let name = format!("VARIABLE_{}", variables.len());
        let variable = json!({ "name": name, "value": { "kind": "plain", "value": value } });
        saved["instances"]["robot"]["environment"] = json!(variables);
        let len = saved.to_string().len() + variable.to_string().len() + 1;
        if len > 1024 * 1024 - 2 * 1024 {
            break;
        }
        variables.push(variable);
    }
    assert!(variables.len() <= 100);
    f.repository.put(revision + 1, saved.to_string());
    f.store.load().unwrap();
    let room = 1024 * 1024 - f.row().1.to_string().len();
    assert!((1024..32 * 1024).contains(&room), "{room}");

    let big = stdio("server", &[], json!([set("KEY", false, &"x".repeat(room))]));
    let error = f.refuse(big);
    let too_large = InvalidSettings {
        place: SettingsPlace::Document,
        problem: SettingsProblem::TooLarge,
    };
    assert_eq!(error, MutationError::Invalid(too_large));
    // A secret isn't saved in the document.
    f.add(stdio(
        "server",
        &[],
        json!([set("KEY", true, &"x".repeat(room))]),
    ));
}

/// The settings API refuses bodies over 2 MB. The largest change that the limits allow,
/// with values that JSON makes six times longer, must still fit.
#[test]
fn the_largest_change_fits_in_a_request() {
    let f = Fixture::new();
    let fixed = "server".len() + program().len();
    let mut left = 64 * 1024 - fixed;
    let mut environment = Vec::new();
    for i in 0..64 {
        let name = format!("K{i:02}");
        let len = if i == 63 { left - name.len() } else { 1000 };
        left -= name.len() + len;
        let value = "\u{1}".repeat(len);
        environment.push(json!({
            "name": name, "previous_name": name, "secret": i % 2 == 0,
            "value": { "op": "set", "value": value },
        }));
    }
    let mut mutation = stdio("server", &[], json!(environment));
    let request = json!({ "expected_revision": u64::MAX, "mutation": mutation.clone() });
    let body = serde_json::to_string(&request).unwrap();
    assert!(body.len() < 2_000_000, "{}", body.len());
    for entry in mutation["transport"]["environment"].as_array_mut().unwrap() {
        entry.as_object_mut().unwrap().remove("previous_name");
    }
    f.add(mutation);
}

// Values and secrets

#[test]
fn values_are_kept_replaced_renamed_and_removed() {
    let f = Fixture::new();
    let entries = json!([
        set("PLAIN", false, "plain"),
        set("SECRET", true, PRIVATE),
        set("OTHER", true, PRIVATE),
        set("GONE", true, PRIVATE),
    ]);
    let id = f.add(stdio("server", &[], entries));
    let saved = f.server(&id)["transport"]["environment"].clone();
    let secret = saved_value(&saved, "SECRET");
    let other = saved_value(&saved, "OTHER");
    assert_ne!(secret, other);
    assert_eq!(f.secrets.values.lock().unwrap().len(), 3);
    let read = |value: &Value| {
        let id = SecretId::new(value["secret"].as_str().unwrap()).unwrap();
        f.secrets.values.lock().unwrap().get(&id).cloned()
    };
    assert_eq!(read(&secret).as_deref(), Some(PRIVATE));

    let entries = json!([
        // The same reference, under its name or a new one.
        keep("SECRET", true),
        from("OTHER", keep("RENAMED", true)),
        // A plain value can move to the store, and back with a new value.
        keep("PLAIN", true),
        set("NEW", false, "new"),
    ]);
    f.change(of(&id, stdio("server", &[], entries)));
    let saved = f.server(&id)["transport"]["environment"].clone();
    assert_eq!(names(&saved), ["SECRET", "RENAMED", "PLAIN", "NEW"]);
    assert_eq!(saved_value(&saved, "SECRET"), secret);
    assert_eq!(saved_value(&saved, "RENAMED"), other);
    let moved = saved_value(&saved, "PLAIN");
    assert_eq!(read(&moved).as_deref(), Some("plain"));
    assert_eq!(saved_value(&saved, "NEW"), "new");
    let settings = f.settings();
    let refs = settings.mcp_servers[&id].transport.clone();
    let McpTransport::Stdio { environment, .. } = refs else {
        panic!()
    };
    assert_eq!(environment.len(), 4);

    // Replacing gives a new reference. A secret becomes plain only with a new value.
    let entries = json!([
        set("SECRET", true, "replaced"),
        set("RENAMED", false, "visible")
    ]);
    f.change(of(&id, stdio("server", &[], entries)));
    let saved = f.server(&id)["transport"]["environment"].clone();
    let replaced = saved_value(&saved, "SECRET");
    assert_ne!(replaced, secret);
    assert_eq!(read(&replaced).as_deref(), Some("replaced"));
    assert_eq!(saved_value(&saved, "RENAMED"), "visible");
}

#[test]
fn a_kept_value_needs_exactly_one_saved_entry() {
    let f = Fixture::new();
    let id = f.add(stdio(
        "server",
        &[],
        json!([set("ONE", true, PRIVATE), set("TWO", false, "two")]),
    ));
    let change = |entries: Value| of(&id, stdio("server", &[], entries));
    let not_found = MutationError::NotFound(MissingItem::McpValue);
    for entries in [
        json!([keep("MISSING", true)]),
        json!([from("MISSING", keep("ONE", true))]),
        json!([from("MISSING", set("ONE", true, "new"))]),
    ] {
        assert_eq!(f.refuse(change(entries)), not_found);
    }
    // A new server has nothing to keep.
    let new = stdio("other", &[], json!([keep("ONE", true)]));
    assert_eq!(f.refuse(new), not_found);
    // Each saved entry can be used once.
    for entries in [
        json!([from("ONE", keep("A", true)), from("ONE", keep("B", true))]),
        json!([keep("ONE", true), from("ONE", keep("B", true))]),
        json!([
            from("TWO", set("A", false, "a")),
            from("TWO", keep("B", false))
        ]),
    ] {
        let error = f.refuse(change(entries));
        rejected("environment", ChangeProblem::RepeatedPreviousName, error);
    }
    // A secret never becomes plain without a new value.
    let error = f.refuse(change(json!([keep("ONE", false)])));
    rejected("environment", ChangeProblem::SecretNeedsValue, error);
    // An empty secret could never be used.
    let error = f.refuse(change(json!([set("ONE", true, "")])));
    invalid("environment", SettingsProblem::Blank, error);
    // Values must be text.
    let mut number = set("ONE", false, "x");
    number["value"]["value"] = json!(5);
    let error = f.refuse(change(json!([number])));
    invalid("environment", SettingsProblem::NotText, error);
    // Swapping two names keeps both values.
    f.change(change(json!([
        from("ONE", keep("TWO", true)),
        from("TWO", keep("ONE", false))
    ])));
    let saved = f.server(&id)["transport"]["environment"].clone();
    assert_eq!(saved_value(&saved, "ONE"), "two");
}

#[test]
fn a_new_origin_needs_every_secret_header_again() {
    let f = Fixture::new();
    let headers = json!([set("Token", true, PRIVATE), set("Plain", false, "plain")]);
    let id = f.add(http("server", "https://api.example.com/mcp", headers));
    let kept = json!([keep("Token", true), keep("Plain", false)]);
    let to = |url: &str, headers: &Value| of(&id, http("server", url, headers.clone()));
    // The same origin, even written differently.
    for url in [
        "https://api.example.com/other?query",
        "https://API.Example.com:443/mcp",
    ] {
        f.change(to(url, &kept));
    }
    // A new scheme, host or port.
    for url in [
        "http://api.example.com/mcp",
        "https://other.example.com/mcp",
        "https://api.example.com:8443/mcp",
        "https://api.example.com.evil.test/mcp",
    ] {
        let error = f.refuse(to(url, &kept));
        rejected("headers", ChangeProblem::NewOrigin, error);
        // A plain value can't move into the store there either.
        let moved = json!([set("Token", true, "new"), keep("Plain", true)]);
        rejected(
            "headers",
            ChangeProblem::NewOrigin,
            f.refuse(to(url, &moved)),
        );
    }
    // With every secret entered again, it can move. Plain headers can stay.
    let entered = json!([set("Token", true, "new"), keep("Plain", false)]);
    f.change(to("https://other.example.com/mcp", &entered));
    // Default ports are the same as no port.
    let id2 = f.add(http(
        "plain",
        "http://example.com",
        json!([set("T", true, PRIVATE)]),
    ));
    f.change(of(
        &id2,
        http("plain", "http://example.com:80/x", json!([keep("T", true)])),
    ));
}

#[test]
fn a_failed_save_never_shows_or_loses_the_old_secrets() {
    let f = Fixture::new();
    let id = f.add(stdio("server", &[], json!([set("KEY", true, PRIVATE)])));
    let before = f.row();
    let settings = f.settings();
    let McpTransport::Stdio { environment, .. } = &settings.mcp_servers[&id].transport else {
        panic!("expected stdio");
    };
    let old: Vec<_> = environment
        .iter()
        .filter_map(|entry| match &entry.value {
            StoredValue::Secret { reference } => Some(reference.clone()),
            StoredValue::Plain { .. } => None,
        })
        .collect();
    assert_eq!(old.len(), 1);
    for fault in [
        Some(Fault::Fails(RepositoryError::Unavailable)),
        Some(Fault::UnknownNotSaved),
    ] {
        f.repository.next_write(fault);
        let change = of(&id, stdio("server", &[], json!([set("KEY", true, "new")])));
        let error = f.try_change(change).unwrap_err();
        assert_private(&error);
        assert_eq!(f.row(), before);
        for reference in &old {
            let value = f.store.read_secret(reference).unwrap();
            assert_eq!(value.expose(), PRIVATE);
        }
    }
}

// Each instance's servers

#[test]
fn mcp_is_offered_only_where_agents_support_it() {
    let host = host();
    let support = |driver: &str, transport| {
        let driver = host.drivers().get(driver).unwrap();
        driver.transport(transport).map(|support| support.mcp)
    };
    use Transport::{AppSession, Terminal};
    for (driver, app, terminal) in [
        ("claude", Some(true), Some(true)),
        ("codex", Some(true), Some(true)),
        ("pi", Some(true), Some(true)),
        ("opencode", Some(true), Some(false)),
        ("cursor", None, Some(false)),
        ("antigravity", Some(false), Some(false)),
        ("robot", Some(false), Some(false)),
    ] {
        assert_eq!(
            (support(driver, AppSession), support(driver, Terminal)),
            (app, terminal),
            "{driver}"
        );
    }
}

#[test]
fn a_node_uses_all_none_or_some_of_its_instances_enabled_servers() {
    let f = Fixture::new();
    let one = f.add(stdio("one", &[], json!([])));
    let two = f.add(stdio("two", &[], json!([])));
    let mut off = stdio("off", &[], json!([]));
    off["enabled"] = json!(false);
    let off = f.add(off);
    f.change(turn("claude", &two, false));
    let mut ids = vec![one.clone(), two.clone()];
    ids.sort();
    use Transport::{AppSession, Terminal};
    // Missing uses every enabled one, and an empty list uses none.
    assert_eq!(f.servers("claude", AppSession), std::slice::from_ref(&one));
    assert_eq!(f.servers("claude", Terminal), std::slice::from_ref(&one));
    assert_eq!(f.servers("codex", AppSession), ids);
    let get = |id: &str, subset: Vec<McpServerId>| {
        f.resolve(id, AppSession, Some(Some(subset)))
            .map(|launch| launch.record().mcp_server_ids.clone())
    };
    assert_eq!(get("claude", vec![]), Ok(vec![]));
    assert_eq!(get("codex", vec![two.clone()]), Ok(vec![two.clone()]));
    assert_eq!(
        get("codex", vec![two.clone(), one.clone(), two.clone()]),
        Ok(ids.clone())
    );
    // A null saved layer inherits.
    let inherited = f.resolve("claude", AppSession, Some(None)).unwrap();
    let own = f.resolve("claude", AppSession, None).unwrap();
    assert_eq!(
        own.record().mcp_server_ids,
        inherited.record().mcp_server_ids
    );
    assert_eq!(
        inherited.record().mcp_server_ids,
        std::slice::from_ref(&one)
    );
    // Only enabled ones, and only existing ones.
    assert_eq!(
        get("claude", vec![two.clone()]),
        Err(ResolveError::DisabledMcpServer(two.clone()))
    );
    assert_eq!(
        get("codex", vec![one.clone(), off.clone()]),
        Err(ResolveError::DisabledMcpServer(off.clone()))
    );
    f.change(remove(&one));
    assert_eq!(
        get("codex", vec![one.clone()]),
        Err(ResolveError::MissingMcpServer(one.clone()))
    );
    // Agents without MCP get none, and can't be given any.
    for (id, transport) in [
        ("opencode", Terminal),
        ("cursor", Terminal),
        ("antigravity", Terminal),
        ("robot", Terminal),
        ("robot", AppSession),
    ] {
        assert!(f.servers(id, transport).is_empty(), "{id}");
    }
    // Only an app session has node settings.
    let some = f.resolve("robot", AppSession, Some(Some(vec![two.clone()])));
    assert_eq!(some.unwrap_err(), ResolveError::UnsupportedMcp);
    assert!(f.resolve("robot", AppSession, Some(Some(vec![]))).is_ok());
    assert_eq!(
        f.servers("opencode", AppSession),
        std::slice::from_ref(&two)
    );
}

#[test]
fn conflicts_with_one_agent_never_stop_a_save_or_another_agent() {
    let f = Fixture::new();
    // Claude and Pi would expand this. Codex and ACP use it as it is.
    let template = f.add(stdio("template", &["${HOME}"], json!([])));
    use Transport::{AppSession, Terminal};
    // Resolving still works, so checks and sign-in do too. Sessions and terminals check
    // again when they're made (`tests/materialize/mcp.rs`).
    for id in ["claude", "pi"] {
        for transport in [AppSession, Terminal] {
            let servers = f.servers(id, transport);
            assert_eq!(servers, std::slice::from_ref(&template), "{id}");
        }
    }
    let conflict = |id: &str| f.row_errors(id)[0]["mcp_server_ids"].clone();
    assert_eq!(
        f.servers("codex", AppSession),
        std::slice::from_ref(&template)
    );
    assert_eq!(
        f.servers("opencode", AppSession),
        std::slice::from_ref(&template)
    );
    assert!(f.servers("robot", AppSession).is_empty());
    // Each affected row names the server. Others have no error.
    let named = json!([{
        "code": "mcp_conflict",
        "message": "these MCP servers can't be used together with this agent",
        "mcp_server_ids": [template],
    }]);
    assert_eq!(json!(f.row_errors("claude")), named);
    assert_eq!(json!(f.row_errors("pi")), named);
    for id in ["codex", "opencode", "robot", "cursor", "antigravity"] {
        assert_eq!(f.row_errors(id), Vec::<Value>::new(), "{id}");
    }
    // Turning it off for one instance fixes only that one.
    f.change(turn("claude", &template, false));
    assert!(f.servers("claude", AppSession).is_empty());
    assert!(f.row_errors("claude").is_empty());
    assert_eq!(json!(f.row_errors("pi")), named);
    // An empty subset avoids it too.
    assert!(f.resolve("pi", AppSession, Some(Some(vec![]))).is_ok());
    f.change(remove(&template));

    // Only Pi treats `-` as `_`.
    let first = f.add(stdio("one-two", &[], json!([])));
    let second = f.add(stdio("one_two", &[], json!([])));
    let mut both = vec![first.clone(), second.clone()];
    both.sort();
    assert_eq!(conflict("pi"), json!(both));
    assert_eq!(f.servers("claude", AppSession), both);
    f.change(remove(&second));

    // Only Codex shares one environment between servers.
    let shared = f.add(stdio("shared", &[], json!([set("SHARED", false, "2")])));
    let mut ids = vec![first.clone(), shared.clone()];
    ids.sort();
    f.change(of(
        &first,
        stdio("one-two", &[], json!([set("SHARED", false, "1")])),
    ));
    assert_eq!(f.servers("codex", Terminal), ids);
    assert_eq!(conflict("codex"), json!(ids));
    // A secret's value isn't known yet, so only a launch can check it.
    f.change(of(
        &first,
        stdio("one-two", &[], json!([set("SHARED", true, "1")])),
    ));
    assert_eq!(f.servers("codex", Terminal), ids);
    let secret = f.add(stdio("secret", &[], json!([set("TOKEN", true, "${HOME}")])));
    let mut all = vec![first, shared, secret];
    all.sort();
    assert_eq!(f.servers("claude", AppSession), all);
    assert!(f.row_errors("claude").is_empty());
    // Every server that conflicts is named, not only the first.
    let one = f.add(stdio("one", &["${A}"], json!([])));
    let two = f.add(stdio("two", &["${B}"], json!([])));
    let mut both = vec![one, two];
    both.sort();
    assert_eq!(conflict("claude"), json!(both));
}

/// With nothing else, a pair of servers that each break a rule reports only the first.
#[test]
fn servers_that_each_break_a_rule_alone_are_all_named() {
    let f = Fixture::new();
    let mut both =
        [("one", "${A}"), ("two", "${B}")].map(|(name, arg)| f.add(stdio(name, &[arg], json!([]))));
    both.sort();
    let errors = f.row_errors("claude");
    assert_eq!(errors[0]["mcp_server_ids"], json!(both));
}

#[test]
fn codex_servers_cant_change_what_its_launch_decides() {
    let f = Fixture::new();
    // Codex gives a server's variables to its own process.
    let home = f.add(stdio(
        "home",
        &[],
        json!([set("CODEX_HOME", false, "/elsewhere")]),
    ));
    let key = f.add(stdio(
        "key",
        &[],
        json!([set("OPENAI_API_KEY", true, PRIVATE)]),
    ));
    let mut ids = vec![home.clone(), key.clone()];
    ids.sort();
    let conflict = |id: &str| f.row_errors(id)[0]["mcp_server_ids"].clone();
    assert_eq!(conflict("codex"), json!(ids));
    // Others give them only to the server.
    for id in ["claude", "pi", "opencode"] {
        assert!(f.row_errors(id).is_empty(), "{id}");
    }
    f.change(remove(&home));
    f.change(remove(&key));
    // Nor can it change one of the instance's own variables.
    let region = f.add(stdio("region", &[], json!([set("REGION", false, "us")])));
    assert!(f.row_errors("codex").is_empty());
    let mutation = json!({
        "type": "set_instance_env", "instance_id": "codex", "name": "REGION",
        "secret": false, "value": { "op": "set", "value": "eu" },
    });
    f.change(mutation);
    assert_eq!(conflict("codex"), json!([region]));
    f.change(remove(&region));
    // A login shell manages `UID`, so a launch would refuse it.
    let uid = f.add(stdio("uid", &[], json!([set("UID", false, "0")])));
    assert_eq!(conflict("codex"), json!([uid]));
    f.change(remove(&uid));
    // Every server that gives a variable another value, not just the first pair.
    let mut shared: Vec<_> = ["one", "two", "three"]
        .map(|value| f.add(stdio(value, &[], json!([set("SHARED", false, value)]))))
        .into();
    shared.sort();
    // A server without a conflict isn't named.
    f.add(stdio("other", &[], json!([set("OTHER", false, "1")])));
    assert_eq!(conflict("codex"), json!(shared));
}

#[test]
fn launch_keys_use_server_and_secret_ids_and_records_hold_no_values() {
    let f = Fixture::new();
    let key = || f.resolve("codex", Transport::AppSession, None).unwrap();
    let none = key().launch_key().to_owned();
    let id = f.add(http(
        "server",
        "https://api.example.com",
        json!([set("T", true, PRIVATE)]),
    ));
    let first = key();
    assert_ne!(first.launch_key(), none);
    assert_eq!(first.record().mcp_server_ids, std::slice::from_ref(&id));
    let record = serde_json::to_string(first.record()).unwrap();
    assert!(
        !record.contains(PRIVATE) && !record.contains("api.example.com"),
        "{record}"
    );
    // Keeping the secret keeps the key. A new value, path or name changes it.
    f.change(of(
        &id,
        http(
            "server",
            "https://api.example.com",
            json!([keep("T", true)]),
        ),
    ));
    assert_eq!(key().launch_key(), first.launch_key());
    let mut keys = vec![first.launch_key().to_owned()];
    for change in [
        http(
            "server",
            "https://api.example.com",
            json!([set("T", true, PRIVATE)]),
        ),
        http(
            "server",
            "https://api.example.com/v2",
            json!([keep("T", true)]),
        ),
        http(
            "renamed",
            "https://api.example.com/v2",
            json!([keep("T", true)]),
        ),
    ] {
        f.change(of(&id, change));
        let launch = key();
        assert!(!keys.contains(&launch.launch_key().to_owned()));
        keys.push(launch.launch_key().to_owned());
        // The binding never depends on servers.
        assert_eq!(launch.binding(), first.binding());
    }
    // Turning the server off for the instance gives the key without it.
    f.change(turn("codex", &id, false));
    assert_eq!(key().launch_key(), none);
}

// Snapshots

#[test]
fn a_snapshot_shows_servers_without_secret_values() {
    let f = Fixture::new();
    let id = f.add(http(
        "server",
        "https://api.example.com",
        json!([set("Token", true, PRIVATE), set("Plain", false, "plain")]),
    ));
    let snapshot = f.snapshot();
    assert_eq!(snapshot["mcp_servers"]["available"], true);
    assert_eq!(
        snapshot["mcp_servers"]["servers"],
        json!([{
            "id": id, "display_name": "server", "enabled": true,
            "transport": {
                "type": "http", "url": "https://api.example.com",
                "headers": [
                    { "name": "Token", "value": { "kind": "secret", "has_value": true } },
                    { "name": "Plain", "value": { "kind": "plain", "value": "plain" } },
                ],
            },
        }])
    );
    let drivers = snapshot["drivers"].as_array().unwrap();
    let claude = drivers
        .iter()
        .find(|driver| driver["id"] == "claude")
        .unwrap();
    assert_eq!(claude["transports"]["app_session"]["mcp"], true);
    let response = MutationResponse::new(serde_json::from_value(snapshot).unwrap(), None, vec![])
        .with_created_mcp_server_id(id.clone());
    let json = serde_json::to_value(&response).unwrap();
    assert_eq!(json["created_mcp_server_id"], json!(id));
}
