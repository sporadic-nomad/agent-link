//! Environment variables, drivers' own fields and secrets, and problems that were already
//! saved.

use agent_link_config::{DriverProblem, MAX_ENVIRONMENT, MAX_VALUE_BYTES};

use super::*;
use agent_link_config::{SecretError, SecretRef, SecretValue, SystemSecretClock};

fn keep() -> Value {
    json!({ "op": "keep" })
}

fn to(value: impl Into<Value>) -> Value {
    json!({ "op": "set", "value": value.into() })
}

fn env(instance: &str, name: &str, secret: bool, value: Value) -> Value {
    json!({
        "type": "set_instance_env", "instance_id": instance, "name": name,
        "secret": secret, "value": value,
    })
}

/// Also renames it.
fn rename_env(name: &str, new_name: &str, secret: bool, value: Value) -> Value {
    let mut mutation = env("robot", name, secret, value);
    mutation["new_name"] = json!(new_name);
    mutation
}

fn remove_env(name: &str) -> Value {
    json!({ "type": "remove_instance_env", "instance_id": "robot", "name": name })
}

fn field(instance: &str, key: &str, value: Value) -> Value {
    json!({
        "type": "set_instance_driver_field", "instance_id": instance, "key": key,
        "value": value,
    })
}

fn clear_field(instance: &str, key: &str) -> Value {
    json!({ "type": "clear_instance_driver_field", "instance_id": instance, "key": key })
}

fn entry(name: &str, value: Value) -> Value {
    json!({ "name": name, "value": value })
}

fn with_env(entries: Value) -> Engine {
    Engine::with(|saved| saved["instances"]["robot"]["environment"] = entries)
}

fn with_fields(fields: Value) -> Engine {
    Engine::with(|saved| saved["instances"]["robot"]["driver_fields"] = fields)
}

/// Populate the backend for references already present in an imported fixture.
fn seed_secrets(engine: &mut Engine, ids: &[&str]) -> Vec<SecretRef> {
    let backend = common::secret_store::memory();
    engine.store = engine
        .store
        .clone()
        .with_secret_store(backend.clone(), Arc::new(SystemSecretClock));
    ids.iter()
        .map(|id| {
            let r: SecretRef = serde_json::from_value(secret(id)["reference"].clone()).unwrap();
            backend.put(&r.id, &SecretValue::new(PRIVATE)).unwrap();
            r
        })
        .collect()
}
fn bad_env(problem: impl Into<ChangeProblem>) -> MutationError {
    rejected("robot", "environment", problem)
}

// Variables

#[test]
fn variables_are_added_changed_renamed_and_removed_in_place() {
    let engine = Engine::new();
    let assert_saved = |expected: Value| {
        assert_eq!(engine.instance("robot")["environment"], expected);
    };
    // Values are kept exactly as they are.
    engine.change(env("robot", "FIRST", false, to(" one ")));
    engine.change(env("robot", "SECOND", false, to("")));
    engine.change(env("robot", "THIRD", false, to("three\nlines\n")));
    let third = || entry("THIRD", plain("three\nlines\n"));
    assert_saved(json!([
        entry("FIRST", plain(" one ")),
        entry("SECOND", plain("")),
        third()
    ]));

    engine.change(env("robot", "FIRST", false, to("1")));
    engine.change(rename_env("SECOND", "OTHER", false, keep()));
    assert_saved(json!([
        entry("FIRST", plain("1")),
        entry("OTHER", plain("")),
        third()
    ]));
    engine.change(rename_env("OTHER", "LAST", false, to("2")));
    engine.change(rename_env("LAST", "LAST", false, keep()));
    engine.change(env("robot", "FIRST", false, keep()));
    assert_saved(json!([
        entry("FIRST", plain("1")),
        entry("LAST", plain("2")),
        third()
    ]));

    engine.change(remove_env("FIRST"));
    engine.change(remove_env("THIRD"));
    assert_saved(json!([entry("LAST", plain("2"))]));
}

#[test]
fn a_variable_must_exist_to_be_kept_renamed_or_removed() {
    let engine = with_env(json!([entry("NAME", plain("value"))]));
    let missing = MutationError::NotFound(MissingItem::Variable);
    for mutation in [
        env("robot", "OTHER", false, keep()),
        env("robot", "OTHER", true, keep()),
        rename_env("OTHER", "NEW", false, keep()),
        rename_env("OTHER", "NEW", false, to("value")),
        rename_env("OTHER", "OTHER", false, to("value")),
        remove_env("OTHER"),
        remove_env("private-value"),
    ] {
        assert_eq!(engine.refuse(mutation.clone()), missing, "{mutation}");
    }
    if cfg!(not(windows)) {
        assert_eq!(engine.refuse(remove_env("name")), missing);
    }
}

#[test]
fn two_variables_never_have_the_same_name() {
    let engine = with_env(json!([
        entry("FIRST", plain("1")),
        entry("SECOND", plain("2")),
    ]));
    let error = engine.refuse(rename_env("FIRST", "SECOND", false, keep()));
    assert_eq!(
        error,
        invalid("robot", "environment", SettingsProblem::Duplicate)
    );
}

#[test]
fn names_and_values_must_be_valid() {
    let engine = with_env(json!([entry("NAME", plain("value"))]));
    let bad = |problem| invalid("robot", "environment", problem);
    for name in [
        "",
        "1ST",
        "MY-KEY",
        "A B",
        " NAME2",
        "KEY=private-value",
        "Ä",
    ] {
        // A secret is checked first too, before anything would be written.
        for secret in [false, true] {
            let error = engine.refuse(env("robot", name, secret, to("value")));
            assert_eq!(error, bad(SettingsProblem::InvalidName), "{name:?}");
            let error = engine.refuse(rename_env("NAME", name, secret, keep()));
            assert_eq!(error, bad(SettingsProblem::InvalidName), "{name:?}");
        }
    }
    let long = "a".repeat(MAX_VALUE_BYTES + 1);
    for (value, problem) in [
        (json!("private-value\0"), SettingsProblem::Nul),
        (json!(long), SettingsProblem::TooLarge),
        (json!(5), SettingsProblem::NotText),
        (json!(true), SettingsProblem::NotText),
        (json!(null), SettingsProblem::NotText),
        (json!([PRIVATE]), SettingsProblem::NotText),
        (json!({ "kind": PRIVATE }), SettingsProblem::NotText),
    ] {
        for secret in [false, true] {
            for name in ["NAME", "NEW"] {
                let error = engine.refuse(env("robot", name, secret, to(value.clone())));
                assert_eq!(error, bad(problem), "{name} {secret} {problem:?}");
            }
        }
    }
}

#[test]
fn an_instance_can_set_only_so_many_variables() {
    let entries: Vec<_> = (0..MAX_ENVIRONMENT - 1)
        .map(|n| entry(&format!("NAME{n}"), plain("value")))
        .collect();
    let engine = with_env(json!(entries));
    engine.change(env("robot", "LAST", false, to("value")));
    let error = engine.refuse(env("robot", "MORE", false, to("value")));
    assert_eq!(
        error,
        invalid("robot", "environment", SettingsProblem::TooMany)
    );
    engine.change(env("robot", "LAST", false, to("other")));
}

/// Some of the names that shells can't keep, on any platform.
const SHELL_NAMES: [&str; 9] = [
    "UID", "PPID", "RANDOM", "SECONDS", "LINENO", "OPTIND", "SHLVL", "GID", "IFS",
];

#[test]
fn names_that_shells_cannot_keep_are_refused_for_every_agent() {
    let shell = |instance| rejected(instance, "environment", ChangeProblem::ShellVariable);
    let engine = with_env(json!([entry("NAME", plain("value"))]));
    for name in SHELL_NAMES {
        for instance in ["robot", ACCOUNT, "claude", "cursor", "antigravity"] {
            for secret in [false, true] {
                let error = engine.refuse(env(instance, name, secret, to("5")));
                assert_eq!(error, shell(instance), "{name} on {instance}");
            }
        }
        for value in [keep(), to("5")] {
            let error = engine.refuse(rename_env("NAME", name, false, value));
            assert_eq!(error, shell("robot"), "{name}");
        }
    }
}

#[test]
fn a_saved_name_that_shells_cannot_keep_never_locks_and_can_be_fixed() {
    for name in SHELL_NAMES {
        // This checks that it loads.
        let engine = with_env(json!(
            [entry(name, plain("5")), entry("OTHER", plain("6")),]
        ));
        engine.change(rename("robot", "Name"));
        engine.change(env("robot", "OTHER", false, to("7")));
        engine.change(remove_env("OTHER"));
        for mutation in [
            env("robot", name, false, to("8")),
            env("robot", name, false, keep()),
            env("robot", name, true, keep()),
        ] {
            let error = engine.refuse(mutation);
            assert_eq!(error, bad_env(ChangeProblem::ShellVariable), "{name}");
        }
        engine.change(rename_env(name, "GOOD", false, keep()));
        let saved = engine.instance("robot");
        assert_eq!(saved["environment"], json!([entry("GOOD", plain("5"))]));
    }
    let engine = with_env(json!([entry("UID", plain("5"))]));
    engine.change(remove_env("UID"));
}

#[test]
fn variables_that_the_app_manages_are_refused() {
    let managed = |instance| rejected(instance, "environment", DriverProblem::ManagedVariable);
    let engine = with_env(json!([entry("NAME", plain("value"))]));
    for name in [
        // Refused by the profile, the config folder, two fields, and a reserved name.
        "ROBOT_ACCESS",
        "ROBOT_HOME",
        "ROBOT_REGION",
        "ROBOT_TOKEN",
        "ROBOT_MEMO",
    ] {
        for instance in ["robot", ACCOUNT] {
            for secret in [false, true] {
                let error = engine.refuse(env(instance, name, secret, to(PRIVATE)));
                assert_eq!(error, managed(instance), "{name} on {instance}");
            }
        }
        let error = engine.refuse(rename_env("NAME", name, false, keep()));
        assert_eq!(error, managed("robot"), "{name}");
    }
    let error = engine.refuse(env("cursor", "CURSOR_API_KEY", true, to(PRIVATE)));
    assert_eq!(error, managed("cursor"));
    // Only an extra account's login has to stay where it is.
    let error = engine.refuse(env(ACCOUNT, "ROBOT_LOGIN", false, to("place")));
    assert_eq!(error, managed(ACCOUNT));
    engine.change(env("robot", "ROBOT_LOGIN", false, to("place")));
    // Another agent's variables aren't special.
    engine.change(env("pi", "ROBOT_HOME", false, to("place")));
}

// Secrets in variables

#[test]
fn secret_variable_mutations_commit_through_the_store() {
    let entries = json!([
        entry("PLAIN", plain(PRIVATE)),
        entry("SECRET", secret("secret-1")),
    ]);
    for mutation in [
        // Writing a new one, and moving a plain one to the store.
        env("robot", "NEW", true, to(PRIVATE)),
        env("robot", "PLAIN", true, to(PRIVATE)),
        env("robot", "PLAIN", true, keep()),
        rename_env("PLAIN", "OTHER", true, keep()),
        // Replacing or removing a saved one.
        env("robot", "SECRET", true, to(PRIVATE)),
        rename_env("SECRET", "OTHER", true, to(PRIVATE)),
        env("robot", "SECRET", false, to(PRIVATE)),
        remove_env("SECRET"),
        json!({ "type": "reset_instance", "instance_id": "robot" }),
    ] {
        with_env(entries.clone()).change(mutation);
    }
    let engine = with_env(entries);
    // Other changes still work.
    engine.change(rename("robot", "Name"));
    engine.change(env("robot", "PLAIN", false, to("other")));
    engine.change(remove_env("PLAIN"));
}

#[test]
fn a_kept_secret_stays_the_same_and_never_becomes_plain() {
    let engine = with_env(json!([
        entry("FIRST", plain("1")),
        entry("SECRET", secret("secret-1")),
    ]));
    for mutation in [
        env("robot", "SECRET", false, keep()),
        rename_env("SECRET", "OTHER", false, keep()),
    ] {
        let error = engine.refuse(mutation);
        assert_eq!(error, bad_env(ChangeProblem::SecretNeedsValue));
    }
    engine.change(env("robot", "SECRET", true, keep()));
    engine.change(rename_env("SECRET", "RENAMED", true, keep()));
    let expected = json!([
        entry("FIRST", plain("1")),
        entry("RENAMED", secret("secret-1")),
    ]);
    assert_eq!(engine.instance("robot")["environment"], expected);
}

/// A launch can't tell an empty secret from a missing one, so saving one would retire a
/// working value and stop every launch. It's refused before anything is written.
#[test]
fn an_empty_secret_is_refused_and_the_old_one_is_kept() {
    let mut engine = Engine::with(|saved| {
        let robot = &mut saved["instances"]["robot"];
        robot["environment"] = json!([
            entry("SECRET", secret("secret-1")),
            entry("EMPTY", plain("")),
        ]);
        robot["driver_fields"] = json!({ "token": secret("secret-2") });
    });
    let backend = Arc::new(common::secret_store::MemorySecrets::default());
    let clock = Arc::new(SystemSecretClock);
    engine.store = engine
        .store
        .clone()
        .with_secret_store(backend.clone(), clock);
    for id in ["secret-1", "secret-2"] {
        let r: SecretRef = serde_json::from_value(secret(id)["reference"].clone()).unwrap();
        backend.values.lock().unwrap().insert(r.id, PRIVATE.into());
    }
    let before = backend.values.lock().unwrap().clone();
    let saved = engine.instance("robot");
    let blank = invalid("robot", "environment", SettingsProblem::Blank);
    for (mutation, expected) in [
        (env("robot", "SECRET", true, to("")), blank.clone()),
        (rename_env("SECRET", "OTHER", true, to("")), blank.clone()),
        (env("robot", "NEW", true, to("")), blank.clone()),
        (env("robot", "EMPTY", true, to("")), blank.clone()),
        // An empty plain value can't move to the store either.
        (env("robot", "EMPTY", true, keep()), blank),
        // A password field's own rule refuses it first.
        (
            field("robot", "token", to("")),
            rejected("robot", "driver_fields", DriverProblem::NotAccepted),
        ),
    ] {
        assert_eq!(engine.refuse(mutation.clone()), expected, "{mutation}");
        assert_eq!(*backend.values.lock().unwrap(), before, "{mutation}");
    }
    assert_eq!(engine.instance("robot"), saved);
    // An empty plain value is still allowed, and so is a secret with a value.
    engine.change(env("robot", "EMPTY", false, to("")));
    engine.change(env("robot", "SECRET", true, to("new")));
}

#[test]
fn a_secret_that_is_still_used_elsewhere_is_not_removed() {
    // One is used by an MCP server, one by an unknown driver, and one by another instance.
    let shared = [("A", "files-key"), ("B", "gone-key"), ("C", "account-key")];
    let mut engine = Engine::with(|saved| {
        let entries = shared.map(|(name, id)| entry(name, secret(id)));
        saved["instances"]["robot"]["environment"] = json!(entries);
        let account = json!([entry("KEY", secret("account-key"))]);
        saved["instances"][ACCOUNT]["environment"] = account;
    });
    let references = seed_secrets(&mut engine, &shared.map(|(_, id)| id));
    for (name, _) in shared {
        engine.change(remove_env(name));
    }
    for r in references {
        assert_eq!(engine.store.read_secret(&r).unwrap().expose(), PRIVATE);
    }
    assert!(engine.repository.journal_rows().is_empty());
    // The same ID in another store is another secret.
    let mut other_store = secret("files-key");
    other_store["reference"]["backend"] = json!("plaintext_file");
    let retired: SecretRef = serde_json::from_value(other_store["reference"].clone()).unwrap();
    let engine = with_env(json!([entry("A", other_store)]));
    engine.change(remove_env("A"));
    assert_eq!(engine.repository.journal_rows(), vec![retired]);
}

#[test]
fn removing_an_account_retires_secrets_including_unknown_fields() {
    for (place, saved) in [
        ("environment", json!([entry("KEY", secret("secret-1"))])),
        ("driver_fields", json!({ "token": secret("secret-1") })),
        // Even if this version doesn't know the field.
        ("driver_fields", json!({ "newer": secret("secret-1") })),
    ] {
        // Even if this version doesn't know the driver.
        for account in [ACCOUNT, "gone_fedcba9876543210"] {
            let mut engine = Engine::with(|document| {
                document["instances"][account][place] = saved.clone();
            });
            let remove = json!({ "type": "remove_instance", "instance_id": account });
            let references = seed_secrets(&mut engine, &["secret-1"]);
            engine.change(remove);
            assert_eq!(
                engine.store.read_secret(&references[0]).unwrap_err(),
                SecretError::Missing
            );
            assert!(engine.repository.journal_rows().is_empty());
        }
    }
}

// Driver fields

#[test]
fn a_field_accepts_only_its_own_values() {
    let engine = Engine::new();
    for (instance, key, value) in [
        ("robot", "region", "near"),
        ("robot", "region", "far"),
        ("robot", "note", " kept exactly "),
        (ACCOUNT, "note", "text"),
        ("claude", "auto_compact_window", "300000"),
    ] {
        engine.change(field(instance, key, to(value)));
        assert_eq!(
            engine.instance(instance)["driver_fields"][key],
            plain(value)
        );
        engine.change(field(instance, key, keep()));
        assert_eq!(
            engine.instance(instance)["driver_fields"][key],
            plain(value)
        );
    }
    for (instance, key, value) in [
        ("robot", "region", json!(PRIVATE)),
        ("robot", "region", json!("")),
        ("robot", "note", json!(" ")),
        ("robot", "note", json!(5)),
        ("robot", "note", json!(null)),
        ("robot", "note", json!({ "private-value": [] })),
        ("claude", "auto_compact_window", json!("99999")),
        ("claude", "auto_compact_window", json!(300_000)),
        // These are secrets, and they're checked before anything would be written.
        ("robot", "token", json!("")),
        ("robot", "token", json!(5)),
        ("cursor", "api_key", json!(" ")),
    ] {
        let error = engine.refuse(field(instance, key, to(value)));
        let expected = rejected(instance, "driver_fields", DriverProblem::NotAccepted);
        assert_eq!(error, expected, "{key}");
    }
    // The document's own limits come first, even for a secret.
    let long = "a".repeat(MAX_VALUE_BYTES + 1);
    for key in ["note", "token"] {
        for (value, problem) in [
            (long.as_str(), SettingsProblem::TooLarge),
            ("private-value\0", SettingsProblem::Nul),
        ] {
            let error = engine.refuse(field("robot", key, to(value)));
            assert_eq!(error, invalid("robot", "driver_fields", problem), "{key}");
        }
    }
}

#[test]
fn only_the_drivers_own_fields_can_change() {
    // This version doesn't know one of them, so it must stay.
    let engine = with_fields(json!({ "newer": plain(1), "note": plain("text") }));
    let missing = MutationError::NotFound(MissingItem::Field);
    for key in ["newer", "missing", "", "Not a key", PRIVATE, "api_key"] {
        for mutation in [
            field("robot", key, to("text")),
            field("robot", key, keep()),
            clear_field("robot", key),
        ] {
            assert_eq!(engine.refuse(mutation.clone()), missing, "{mutation}");
        }
    }
    // There's nothing to keep, but there can be nothing to clear.
    assert_eq!(engine.refuse(field("robot", "region", keep())), missing);
    assert_eq!(engine.refuse(field("robot", "token", keep())), missing);
    engine.change(clear_field("robot", "region"));
    engine.change(clear_field("robot", "note"));
    let saved = engine.instance("robot");
    assert_eq!(saved["driver_fields"], json!({ "newer": plain(1) }));
}

#[test]
fn secret_driver_fields_are_written_kept_replaced_and_cleared() {
    let engine = Engine::new();
    for (instance, key) in [("robot", "token"), ("cursor", "api_key")] {
        engine.change(field(instance, key, to(PRIVATE)));
        let saved = engine.instance(instance);
        assert!(!saved.to_string().contains(PRIVATE));
        let r = serde_json::from_value(saved["driver_fields"][key]["reference"].clone()).unwrap();
        assert_eq!(engine.store.read_secret(&r).unwrap().expose(), PRIVATE);
    }

    let engine = with_fields(json!({ "token": secret("secret-1") }));
    for mutation in [
        field("robot", "token", to(PRIVATE)),
        clear_field("robot", "token"),
        json!({ "type": "reset_instance", "instance_id": "robot" }),
    ] {
        let mut engine = with_fields(json!({ "token": secret("secret-1") }));
        let references = seed_secrets(&mut engine, &["secret-1"]);
        engine.change(mutation);
        assert_eq!(
            engine.store.read_secret(&references[0]).unwrap_err(),
            SecretError::Missing
        );
    }
    engine.change(field("robot", "token", keep()));
    let saved = engine.instance("robot");
    assert_eq!(saved["driver_fields"]["token"], secret("secret-1"));
}

#[test]
fn a_plain_value_in_a_secret_field_can_be_cleared_or_moved() {
    let engine = with_fields(json!({ "token": plain(PRIVATE) }));
    engine.change(rename("robot", "Name"));
    // Both of these would put it in the store, and neither keeps it as it is.
    for value in [keep(), to("other")] {
        with_fields(json!({ "token": plain(PRIVATE) })).change(field("robot", "token", value));
    }
    engine.change(clear_field("robot", "token"));
    assert_eq!(engine.instance("robot")["driver_fields"], json!({}));

    // This one can't be a secret's value, so it can only be replaced or cleared.
    let engine = with_fields(json!({ "token": plain(5) }));
    let error = engine.refuse(field("robot", "token", keep()));
    let bad = rejected("robot", "driver_fields", DriverProblem::NotAccepted);
    assert_eq!(error, bad);
    engine.change(clear_field("robot", "token"));
}

#[test]
fn a_secret_in_an_ordinary_field_cannot_be_kept_as_plain() {
    let engine = with_fields(json!({ "note": secret("secret-1") }));
    let error = engine.refuse(field("robot", "note", keep()));
    let expected = rejected("robot", "driver_fields", ChangeProblem::SecretNeedsValue);
    assert_eq!(error, expected);
    // These would remove the secret.
    engine.change(field("robot", "note", to("text")));
    with_fields(json!({ "note": secret("secret-1") })).change(clear_field("robot", "note"));
}

// Problems that were already saved

#[test]
fn saved_problems_never_stop_other_changes_and_are_fixed_one_at_a_time() {
    let engine = Engine::with(|saved| {
        let robot = &mut saved["instances"]["robot"];
        robot["environment"] = json!([
            entry("ROBOT_HOME", plain("1")),
            entry("ROBOT_ACCESS", plain("2")),
            entry("UID", plain("3")),
            entry("FINE", plain("4")),
        ]);
        robot["driver_fields"] = json!({
            "region": plain("nowhere"), "note": plain(5), "token": plain(PRIVATE),
        });
        let antigravity = &mut saved["instances"]["antigravity"];
        antigravity["config_dir"] = json!(std::env::temp_dir());
        saved["roles"]["pilot"] = json!("cursor");
    });
    let drivers = engine.store.host().drivers();
    let problems = |outcome: &MutationOutcome| {
        let count = |name: &str| {
            let instance = &outcome.settings.instances[&id(name)];
            instance.driver_problems(&id(name), drivers).len()
        };
        (count("robot"), count("antigravity"))
    };

    // None of them stops changes to the same instance, another one, or a role.
    let outcome = engine.change(rename("robot", "Name"));
    assert_eq!(problems(&outcome), (5, 1));
    engine.change(env("robot", "FINE", false, to("5")));
    engine.change(env("robot", "ANOTHER", false, to("6")));
    engine.change(rename("antigravity", "Name"));
    let role =
        |id: &str, to: &str| json!({ "type": "assign_role", "role_id": id, "instance_id": to });
    engine.change(role("writer", "robot"));
    engine.change(create("Second"));

    // Changing a setting without fixing it is refused.
    let managed = bad_env(DriverProblem::ManagedVariable);
    let bad_field = rejected("robot", "driver_fields", DriverProblem::NotAccepted);
    for (mutation, expected) in [
        (env("robot", "ROBOT_HOME", false, to("7")), &managed),
        (env("robot", "ROBOT_HOME", false, keep()), &managed),
        (field("robot", "region", keep()), &bad_field),
        (field("robot", "note", keep()), &bad_field),
    ] {
        assert_eq!(engine.refuse(mutation), *expected);
    }

    // Each one is fixed while the others are still there.
    for (mutation, left) in [
        (rename_env("ROBOT_ACCESS", "ALLOWED", false, keep()), (4, 1)),
        (field("robot", "region", to("near")), (3, 1)),
        (
            json!({ "type": "set_instance_config_dir", "instance_id": "antigravity" }),
            (3, 0),
        ),
        (remove_env("ROBOT_HOME"), (2, 0)),
        (clear_field("robot", "token"), (1, 0)),
        (field("robot", "note", to("text")), (0, 0)),
        (remove_env("UID"), (0, 0)),
        (role("pilot", "codex"), (0, 0)),
    ] {
        let outcome = engine.change(mutation.clone());
        assert_eq!(problems(&outcome), left, "{mutation}");
    }
}
