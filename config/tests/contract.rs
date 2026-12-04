//! The JSON that a host shares with a settings UI. `contract/examples.rs` builds every
//! example, and `fixtures/contract/` has the exact text. Only `UPDATE_CONTRACT=1` changes
//! those files. Expected values in this file come from the contract, not from the files.

mod common;

#[path = "contract/coverage.rs"]
mod coverage;
#[path = "contract/examples.rs"]
mod examples;
#[path = "contract/live.rs"]
mod live;
#[path = "contract/rows.rs"]
mod rows;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use agent_link_config::*;
use examples::{Example, Kind, examples};
use serde_json::{Value, json};

fn folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/contract")
}

/// Every JSON file, as a path with `/` from the fixture folder.
fn files() -> BTreeSet<String> {
    fn visit(folder: &Path, prefix: &str, found: &mut BTreeSet<String>) {
        for entry in fs::read_dir(folder).unwrap().map(Result::unwrap) {
            let name = format!("{prefix}{}", entry.file_name().to_str().unwrap());
            if entry.file_type().unwrap().is_dir() {
                visit(&entry.path(), &format!("{name}/"), found);
            } else {
                found.insert(name);
            }
        }
    }
    let mut found = BTreeSet::new();
    visit(&folder(), "", &mut found);
    found
}

#[test]
fn every_example_matches_its_file() {
    let examples = examples();
    let update = std::env::var_os("UPDATE_CONTRACT").is_some_and(|value| value == "1");
    for (name, example) in &examples {
        let path = folder().join(name);
        if update {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, &example.text).unwrap();
        }
        let saved = fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{name}: {error}. Update with UPDATE_CONTRACT=1"));
        assert!(saved == example.text, "{name} differs from its example");
    }
    let expected: BTreeSet<_> = examples.into_keys().collect();
    assert_eq!(files(), expected, "there's a file without an example");
}

/// Reading with the real type and writing again must give the same text. Requests can hold
/// secrets, so they're only read.
#[test]
fn every_file_is_read_and_all_but_requests_are_written_unchanged() {
    for (name, Example { kind, text }) in examples() {
        let saved = fs::read_to_string(folder().join(&name)).unwrap();
        assert_eq!(saved, text, "{name}");
        let json: Value = serde_json::from_str(&saved).unwrap();
        match kind {
            Kind::Mutation(kind) => {
                let request = MutationRequest::from_json(json.clone()).unwrap();
                assert_eq!(request.mutation.kind(), kind, "{name}");
                assert_eq!(json["mutation"]["type"], kind, "{name}");
                assert_eq!(coverage::mutation_kind(&request.mutation), kind, "{name}");
            }
            Kind::Refresh => drop(RefreshRequest::from_json(json).unwrap()),
            Kind::Snapshot => same::<AgentSettingsSnapshot>(&name, &saved),
            Kind::Response => same::<MutationResponse>(&name, &saved),
            Kind::Error => same::<AgentSettingsError>(&name, &saved),
            Kind::Accounts => same::<Vec<AccountSnapshot>>(&name, &saved),
            Kind::Instances => same::<Vec<InstanceSnapshot>>(&name, &saved),
            Kind::Roles => same::<Vec<RoleSnapshot>>(&name, &saved),
            Kind::Models => same::<Vec<ModelsSnapshot>>(&name, &saved),
            Kind::InstanceErrors => same::<Vec<InstanceErrorSnapshot>>(&name, &saved),
            Kind::Previews => same::<Vec<PreviewSnapshot>>(&name, &saved),
        }
    }
}

#[track_caller]
fn same<T: serde::Serialize + serde::de::DeserializeOwned>(name: &str, text: &str) {
    let value: T = serde_json::from_str(text).unwrap_or_else(|error| panic!("{name}: {error}"));
    assert_eq!(examples::write(&value), text, "{name}");
}

#[test]
fn responses_refuse_unknown_and_missing_fields() {
    let locked = r#"{"version":{"epoch":"e","seq":1},"revision":1,"lock":"invalid"}"#;
    assert!(serde_json::from_str::<AgentSettingsSnapshot>(locked).is_ok());
    for bad in [
        locked.replace("\"revision\":1,", ""),
        locked.replace("\"lock\":\"invalid\"", "\"lock\":null"),
        locked.replace("\"revision\":1,", "\"revision\":1,\"schema_version\":2,"),
    ] {
        assert!(
            serde_json::from_str::<AgentSettingsSnapshot>(&bad).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn a_locked_snapshot_has_no_settings() {
    for (reason, name) in [
        (LockReason::InvalidJson, "invalid_json"),
        (LockReason::Invalid, "invalid"),
        (LockReason::NewerSchema, "newer_schema"),
    ] {
        let observed = ObservedSettings::new(
            LoadedSettings::Locked(LockedSettings {
                schema_version: Some(9),
                revision: 12,
                reason,
            }),
            true,
        );
        let snapshot = examples::snapshot(&examples::builtin_host(), observed);
        assert_eq!(
            serde_json::to_value(snapshot).unwrap(),
            json!({
                "version": { "epoch": examples::EPOCH, "seq": 1 },
                "revision": 12,
                "lock": name,
            })
        );
    }
}

#[test]
fn a_normal_snapshot_has_every_agreed_field_and_driver() {
    let text = &examples()["snapshots/healthy.json"].text;
    let json: Value = serde_json::from_str(text).unwrap();
    let keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
    assert_eq!(
        BTreeSet::from_iter(keys.iter().map(String::as_str)),
        BTreeSet::from([
            "version",
            "revision",
            "lock",
            "roles",
            "drivers",
            "instances",
            "mcp_servers",
            "secret_backend",
            "checking",
        ])
    );
    assert!(json["lock"].is_null());
    assert_eq!(
        json["secret_backend"],
        json!({ "kind": "os_keychain", "available": true })
    );
    let ids = |field: &str| -> BTreeSet<String> {
        let items = json[field].as_array().unwrap().iter();
        items
            .map(|item| item["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let builtin: BTreeSet<_> = ["claude", "codex", "opencode", "cursor", "pi", "antigravity"]
        .map(String::from)
        .into();
    assert_eq!(ids("drivers"), builtin);
    assert!(ids("instances").is_superset(&builtin));
    // Shown and changed, and offered only where the agent supports them.
    assert_eq!(json["mcp_servers"]["available"], true);
    assert_eq!(json["mcp_servers"]["servers"].as_array().unwrap().len(), 2);
    let mut offered = BTreeMap::new();
    for driver in json["drivers"].as_array().unwrap() {
        for (transport, support) in driver["transports"].as_object().unwrap() {
            let key = format!("{}/{transport}", driver["id"].as_str().unwrap());
            offered.insert(key, support["mcp"].as_bool().unwrap());
        }
    }
    let with = |driver: &str| {
        [
            format!("{driver}/app_session"),
            format!("{driver}/terminal"),
        ]
    };
    for (key, mcp) in &offered {
        let expected = ["claude", "codex", "pi"]
            .iter()
            .flat_map(|d| with(d))
            .any(|k| &k == key)
            || key == "opencode/app_session";
        assert_eq!(*mcp, expected, "{key}");
    }
    assert!(offered.contains_key("opencode/app_session"));
}

// Requests

#[test]
fn every_mcp_change_example_is_saved() {
    use common::repository::MemoryRepository;
    use common::secret_store::MemorySecrets;
    use std::sync::Arc;

    // The saved samples use Unix paths, which aren't absolute on Windows.
    let program = if cfg!(windows) {
        r"C:\fixture\bin\files"
    } else {
        "/fixture/bin/files"
    };
    let host = examples::builtin_host();
    let mut settings = AgentSettings::new(host.drivers());
    // The server that the examples change, with the entry that one renames.
    let token = NamedValue::new("OLD_TOKEN", examples::secret("files-token"));
    // Another name, because the HTTP example adds a server named `Files`.
    let files = McpServerConfig {
        display_name: "Archive".into(),
        enabled: true,
        transport: McpTransport::Stdio {
            executable: program.into(),
            args: vec![],
            environment: vec![token],
        },
    };
    let id = McpServerId::new("files").unwrap();
    settings.mcp_servers.insert(id.clone(), files);
    let text = serde_json::to_string(&settings).unwrap();
    let mut tried = 0;
    for (name, example) in examples() {
        let Kind::Mutation(kind) = example.kind else {
            continue;
        };
        if !kind.contains("mcp") {
            continue;
        }
        tried += 1;
        let repository = MemoryRepository::with_row(3, text.clone());
        // Never the system's store: the examples replace and remove saved secrets.
        let secrets = Arc::new(MemorySecrets::default());
        let store = SettingsStore::new(examples::builtin_host(), repository.clone())
            .with_secret_store(secrets, Arc::new(SystemSecretClock));
        let context = MutationContext::new(store.host().drivers(), None, |_| None);
        let mut json: Value = serde_json::from_str(&example.text).unwrap();
        let transport = json["mutation"].get_mut("transport");
        if let Some(transport) = transport.filter(|it| it["type"] == "stdio") {
            transport["executable"] = program.into();
        }
        // Only an upsert without an ID adds a server.
        let adds = json["mutation"]["type"] == "upsert_mcp_server"
            && json["mutation"]["server_id"].is_null();
        let request = MutationRequest::from_json(json).unwrap();
        let outcome = store.mutate(request, &context).unwrap();
        assert_eq!(outcome.revision, 4, "{name}");
        assert_eq!(outcome.created_mcp_server.is_some(), adds, "{name}");
    }
    assert!(tried >= 4);
}

#[test]
fn mcp_values_have_one_exact_form_and_stay_private() {
    let request = |entry: Value| {
        MutationRequest::from_json(json!({
            "expected_revision": 1,
            "mutation": {
                "type": "upsert_mcp_server", "server_id": "files",
                "display_name": "private-value", "enabled": true,
                "transport": {
                    "type": "stdio", "executable": "/private-value", "args": ["private-value"],
                    "environment": [entry],
                },
            },
        }))
    };
    let good = json!({
        "name": "KEY", "previous_name": "OLD", "secret": true,
        "value": { "op": "set", "value": "private-value" },
    });
    let read = request(good.clone()).unwrap();
    let SettingsMutation::UpsertMcpServer { transport, .. } = &read.mutation else {
        panic!("expected an MCP change");
    };
    let McpTransportChange::Stdio { environment, .. } = transport else {
        panic!("expected stdio");
    };
    let shown = format!("{read:?} {transport:?} {environment:?}");
    assert!(!shown.contains("private-value"), "{shown}");

    let mut optional = good.clone();
    optional.as_object_mut().unwrap().remove("previous_name");
    assert!(request(optional).is_ok());
    for (key, value) in [
        ("extra", json!(1)),
        ("secret", json!("private-value")),
        ("value", json!(["set", "private-value"])),
        ("value", json!({ "op": "keep", "value": "private-value" })),
    ] {
        let mut bad = good.clone();
        bad[key] = value;
        let error = request(bad).unwrap_err();
        assert_eq!(error, MutationError::InvalidRequest);
    }
    // Serde alone reads a list as an object.
    let list = json!(["KEY", "OLD", true, { "op": "keep" }]);
    assert_eq!(request(list).unwrap_err(), MutationError::InvalidRequest);
}

/// The app creates each new server's ID, so an ID always means an existing server.
#[test]
fn only_an_existing_mcp_server_has_an_id_in_a_request() {
    let read = |id: Option<Value>| {
        let mut mutation = json!({
            "type": "upsert_mcp_server", "display_name": "Files", "enabled": true,
            "transport": { "type": "http", "url": "https://files.example", "headers": [] },
        });
        if let Some(id) = id {
            mutation["server_id"] = id;
        }
        let request = json!({ "expected_revision": 1, "mutation": mutation });
        match MutationRequest::from_json(request)?.mutation {
            SettingsMutation::UpsertMcpServer { server_id, .. } => Ok(server_id),
            _ => panic!("expected an MCP change"),
        }
    };
    assert_eq!(read(None), Ok(None));
    assert_eq!(read(Some(Value::Null)), Ok(None));
    let files = McpServerId::new("files").unwrap();
    assert_eq!(read(Some(json!("files"))), Ok(Some(files)));
    let invalid = read(Some(json!("Not valid")));
    assert_eq!(invalid, Err(MutationError::InvalidRequest));
}

#[test]
fn a_refresh_request_has_one_exact_form() {
    let read = |json| RefreshRequest::from_json(json);
    assert_eq!(read(json!({})).unwrap().instance_id, None);
    let null = read(json!({ "instance_id": null })).unwrap();
    assert_eq!(null.instance_id, None);
    let one = read(json!({ "instance_id": "claude" })).unwrap();
    assert_eq!(one.instance_id.unwrap().as_str(), "claude");
    for bad in [
        json!([]),
        json!(["claude"]),
        json!(null),
        json!({ "instance_id": "Not valid" }),
        json!({ "extra": 1 }),
        // A manual refresh always requests a new lookup, so there's no choice.
        json!({ "refresh_models": true }),
        json!({ "refresh_models": false }),
    ] {
        assert_eq!(read(bad).unwrap_err(), MutationError::InvalidRequest);
    }
}

// Responses and errors

#[test]
fn kept_folders_are_only_returned_after_a_removal() {
    let responses: BTreeMap<_, _> = examples()
        .into_iter()
        .filter(|(_, example)| matches!(example.kind, Kind::Response))
        .map(|(name, example)| {
            let json: Value = serde_json::from_str(&example.text).unwrap();
            (name, json)
        })
        .collect();
    let keys = |name: &str| -> BTreeSet<&str> {
        let response = responses[name].as_object().unwrap();
        response.keys().map(String::as_str).collect()
    };
    assert_eq!(keys("responses/changed.json"), ["snapshot"].into());
    assert_eq!(
        keys("responses/created.json"),
        ["snapshot", "created_instance_id"].into()
    );
    assert_eq!(
        keys("responses/created_mcp_server.json"),
        ["snapshot", "created_mcp_server_id"].into()
    );
    assert_eq!(
        keys("responses/removed.json"),
        ["snapshot", "kept_folders"].into()
    );
    // A UI opens the new item, so its own snapshot must have it.
    for (name, created, items) in [
        ("created", "created_instance_id", "/instances"),
        (
            "created_mcp_server",
            "created_mcp_server_id",
            "/mcp_servers/servers",
        ),
    ] {
        let response = &responses[&format!("responses/{name}.json")];
        let items = response["snapshot"].pointer(items).unwrap();
        let mut items = items.as_array().unwrap().iter();
        let found = items.any(|item| item["id"] == response[created]);
        assert!(found, "{name}");
    }
    // The folder that the account used comes first.
    assert_eq!(
        responses["responses/removed.json"]["kept_folders"],
        json!([
            "/fixture/chosen",
            "/fixture/accounts/robot_0123456789abcdef"
        ])
    );
    let removed = responses["responses/removed.json"].clone();
    let removed: MutationResponse = serde_json::from_value(removed).unwrap();
    let shown = format!("{removed:?}");
    assert!(!shown.contains("/fixture"), "{shown}");
}

/// A host's own API can add fields to an error, such as an older `error` field.
#[test]
fn an_error_can_have_a_hosts_own_fields() {
    let error = json!({ "error": "text", "code": "not_found", "message": "text" });
    let error: AgentSettingsError = serde_json::from_value(error).unwrap();
    assert_eq!(error, AgentSettingsError::new(ErrorCode::NotFound, "text"));
    let shown = serde_json::to_value(&error).unwrap();
    assert_eq!(shown, json!({ "code": "not_found", "message": "text" }));
}

#[test]
fn every_change_error_has_its_agreed_code() {
    use ErrorCode as Code;
    let claude = || InstanceId::new("claude").unwrap();
    let place = |field| SettingsPlace::Instance {
        id: claude(),
        field,
    };
    let code = |error: MutationError| AgentSettingsError::from_mutation(&error);

    let conflict = code(MutationError::Conflict {
        current_revision: 8,
    });
    let conflict = serde_json::to_value(conflict.unwrap()).unwrap();
    assert_eq!(conflict["code"], "revision_conflict");
    assert_eq!(conflict["current_revision"], 8);
    assert!(conflict.get("field").is_none());

    let rejected = code(MutationError::Rejected {
        place: place("extra_args"),
        problem: ArgumentProblem::Quoting.into(),
    });
    assert_eq!(
        serde_json::to_value(rejected.unwrap()).unwrap(),
        json!({
            "code": "invalid",
            "message": "extra_args of the claude instance: unfinished quote in extra arguments",
            "field": "extra_args",
        })
    );
    for (error, expected, field) in [
        (MutationError::InvalidRequest, Code::Invalid, None),
        (
            MutationError::NotFound(MissingItem::McpServer),
            Code::NotFound,
            None,
        ),
        (
            MutationError::Rejected {
                place: SettingsPlace::McpServer {
                    id: McpServerId::new("files").unwrap(),
                    field: "headers",
                },
                problem: ChangeProblem::NewOrigin,
            },
            Code::Invalid,
            Some("headers"),
        ),
        (
            MutationError::NotFound(MissingItem::Instance),
            Code::NotFound,
            None,
        ),
        (
            MutationError::Invalid(InvalidSettings {
                place: place("model_choice"),
                problem: SettingsProblem::Blank,
            }),
            Code::Invalid,
            Some("model_choice"),
        ),
        (
            MutationError::Rejected {
                place: SettingsPlace::WholeInstance(claude()),
                problem: ChangeProblem::BuiltIn,
            },
            Code::Invalid,
            None,
        ),
        (
            MutationError::Locked(LockedSettings {
                schema_version: Some(9),
                revision: 1,
                reason: LockReason::NewerSchema,
            }),
            Code::SettingsLocked,
            None,
        ),
        (
            MutationError::SecretStoreUnavailable,
            Code::SecretStoreUnavailable,
            None,
        ),
        (
            MutationError::AccountBlocked(AccountBlock::TooOld),
            Code::AgentUnavailable,
            None,
        ),
        (
            MutationError::AccountFolder(FolderProblem::UnsafeRoot),
            Code::AgentUnavailable,
            None,
        ),
    ] {
        let shown = error.to_string();
        let error = code(error).unwrap_or_else(|| panic!("no code: {shown}"));
        assert_eq!((error.code, error.field.as_deref()), (expected, field));
        assert_eq!((error.message, error.current_revision), (shown, None));
    }
    // These were definitely not saved.
    for error in [
        MutationError::RandomUnavailable,
        MutationError::Repository(RepositoryError::Unavailable),
        MutationError::Load(LoadError::Contended),
    ] {
        let expected = AgentSettingsError::new(Code::Internal, error.to_string());
        assert_eq!(code(error), Some(expected));
    }
    // Loading may have saved the first or upgraded document, but not this change. So its
    // own message would be wrong here.
    let load = code(MutationError::Load(LoadError::UnknownResult));
    let message = "the settings couldn't be loaded, so this change wasn't saved";
    assert_eq!(load, Some(AgentSettingsError::new(Code::Internal, message)));
    // Only an unknown result has no code, so a code always means that it wasn't saved.
    assert_eq!(code(MutationError::UnknownResult), None);
}
