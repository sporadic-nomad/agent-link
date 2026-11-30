//! Roles, turning instances on and off, removing and resetting them, their simple
//! settings, and models.

use agent_link_config::{DriverProblem, MAX_INSTANCES, MAX_VALUE_BYTES};

use super::*;

/// An account whose driver isn't registered.
const UNAVAILABLE_ACCOUNT: &str = "gone_fedcba9876543210";

fn assign(role_id: &str, instance: impl Into<Value>) -> Value {
    json!({ "type": "assign_role", "role_id": role_id, "instance_id": instance.into() })
}

fn unassign(role_id: &str) -> Value {
    assign(role_id, Value::Null)
}

fn enable(instance: &str, enabled: bool) -> Value {
    json!({ "type": "set_instance_enabled", "instance_id": instance, "enabled": enabled })
}

fn remove(instance: &str) -> Value {
    json!({ "type": "remove_instance", "instance_id": instance })
}

fn reset(instance: &str) -> Value {
    json!({ "type": "reset_instance", "instance_id": instance })
}

fn set(kind: &str, instance: &str, value: impl Into<Value>) -> Value {
    json!({
        "type": format!("set_instance_{kind}"), "instance_id": instance,
        "value": value.into(),
    })
}

/// These roles use the instance, in the host's order.
fn in_use(roles: &[&str]) -> ChangeProblem {
    ChangeProblem::InUse(roles.iter().map(|name| role(name)).collect())
}

fn bad_role(name: &str, problem: impl Into<ChangeProblem>) -> MutationError {
    MutationError::Rejected {
        place: SettingsPlace::Role(role(name)),
        problem: problem.into(),
    }
}

// Roles

#[test]
fn an_instance_stays_on_while_any_role_uses_it() {
    let engine = Engine::new();
    #[track_caller]
    fn assert_users(engine: &Engine, expected: &[(&str, &[&str])]) {
        for (instance, roles) in expected {
            let error = engine.refuse(enable(instance, false));
            assert_eq!(error, rejected(instance, "enabled", in_use(roles)));
        }
    }
    // Every role uses its default, directly or through other roles.
    let all = ["reviewer", "editor", "writer"];
    assert_users(&engine, &[("claude", &all), ("codex", &["pilot"])]);

    // Assigning the first role moves the ones that follow it.
    engine.change(assign("writer", "robot"));
    assert_users(&engine, &[("robot", &all), ("codex", &["pilot"])]);
    // One in the middle moves only itself and the last one.
    engine.change(assign("editor", "pi"));
    assert_users(
        &engine,
        &[("pi", &["reviewer", "editor"]), ("robot", &["writer"])],
    );
    engine.change(assign("reviewer", "claude"));
    assert_users(
        &engine,
        &[
            ("claude", &["reviewer"]),
            ("pi", &["editor"]),
            ("robot", &["writer"]),
            ("codex", &["pilot"]),
        ],
    );
    engine.change(assign("pilot", "claude"));
    assert_users(&engine, &[("claude", &["reviewer", "pilot"])]);
    // Nothing uses this one now.
    engine.change(enable("codex", false));
    assert_eq!(engine.instance("codex")["enabled"], json!(false));
    engine.change(enable("codex", true));

    // Back to each default.
    engine.change(unassign("reviewer"));
    assert_users(&engine, &[("pi", &["reviewer", "editor"])]);
    engine.change(unassign("editor"));
    assert_users(&engine, &[("robot", &all)]);
    engine.change(unassign("writer"));
    engine.change(unassign("pilot"));
    assert_users(&engine, &[("claude", &all), ("codex", &["pilot"])]);
    assert_eq!(engine.row().1["roles"], json!({ "unknown_role": "pi" }));
    // A missing field means the same as null, and there's nothing left to clear.
    engine.change(json!({ "type": "assign_role", "role_id": "writer" }));
}

#[test]
fn a_role_needs_an_instance_that_it_can_use() {
    let engine = Engine::new();
    for (instance, problem) in [
        ("gone", ChangeProblem::Unavailable),
        ("gone_fedcba9876543210", ChangeProblem::Unavailable),
        ("cursor", DriverProblem::NoAppSessions.into()),
    ] {
        let error = engine.refuse(assign("editor", instance));
        assert_eq!(error, bad_role("editor", problem), "{instance}");
    }
    // Only a role that the host doesn't have uses this one, so it can be turned off.
    engine.change(enable("pi", false));
    let disabled = bad_role("editor", ChangeProblem::Disabled);
    assert_eq!(engine.refuse(assign("editor", "pi")), disabled);
    engine.change(enable("pi", true));
    engine.change(assign("editor", "pi"));
    engine.change(assign("editor", ACCOUNT));

    let missing = engine.refuse(assign("editor", "robot_ffffffffffffffff"));
    assert_eq!(missing, MutationError::NotFound(MissingItem::Instance));
    // Even one that's saved.
    for unknown in ["missing", "unknown_role"] {
        for mutation in [assign(unknown, "codex"), unassign(unknown)] {
            let error = engine.refuse(mutation);
            assert_eq!(error, MutationError::NotFound(MissingItem::Role));
        }
    }
}

#[test]
fn a_role_cannot_go_back_to_a_default_that_is_off() {
    let engine = Engine::new();
    engine.change(assign("writer", "pi"));
    engine.change(assign("editor", "codex"));
    engine.change(enable("claude", false));
    let disabled = bad_role("writer", ChangeProblem::Disabled);
    assert_eq!(engine.refuse(unassign("writer")), disabled);
    // This one follows the writer's current instance, which is on.
    engine.change(unassign("editor"));
    engine.change(enable("claude", true));
    engine.change(unassign("writer"));
}

#[test]
fn an_existing_role_problem_never_stops_other_changes() {
    // The writer's default is off, and the pilot can't use its instance.
    let engine = Engine::with(|saved| {
        saved["instances"]["claude"]["enabled"] = json!(false);
        saved["roles"]["pilot"] = json!("cursor");
    });
    engine.change(rename("claude", "Name"));
    engine.change(enable("codex", false));
    engine.change(enable("codex", true));
    // Each one can be fixed alone.
    engine.change(assign("pilot", "codex"));
    engine.change(enable("claude", true));
}

// Removing and resetting

#[test]
fn an_account_can_be_removed_once_no_role_uses_it() {
    let engine = Engine::new();
    engine.change(assign("editor", ACCOUNT));
    let error = engine.refuse(remove(ACCOUNT));
    assert_eq!(error, whole(ACCOUNT, in_use(&["reviewer", "editor"])));
    engine.change(assign("reviewer", ACCOUNT));
    engine.change(unassign("editor"));
    let error = engine.refuse(remove(ACCOUNT));
    assert_eq!(error, whole(ACCOUNT, in_use(&["reviewer"])));
    engine.change(unassign("reviewer"));
    engine.change(remove(ACCOUNT));
    assert!(engine.instance(ACCOUNT).is_null());
}

#[test]
fn removing_an_account_also_clears_roles_that_the_host_does_not_have() {
    let engine = Engine::with(|saved| {
        saved["roles"] = json!({
            "old_role": ACCOUNT, "older_role": ACCOUNT, "unknown_role": "pi", "writer": "pi",
        });
    });
    engine.change(remove(ACCOUNT));
    let left = json!({ "unknown_role": "pi", "writer": "pi" });
    assert_eq!(engine.row().1["roles"], left);
}

#[test]
fn builtins_are_only_reset_and_accounts_are_only_removed() {
    let engine = Engine::new();
    for builtin in ["robot", "claude", "antigravity"] {
        let error = engine.refuse(remove(builtin));
        assert_eq!(error, whole(builtin, ChangeProblem::BuiltIn));
    }
    let error = engine.refuse(reset(ACCOUNT));
    assert_eq!(error, whole(ACCOUNT, ChangeProblem::ExtraAccount));
}

#[test]
fn a_reset_clears_everything_except_roles() {
    let engine = Engine::with(|saved| {
        saved["roles"] = json!({ "writer": "robot", "unknown_role": "robot" });
        let folder = std::env::temp_dir();
        saved["instances"]["robot"] = json!({
            "driver_id": "robot",
            "display_name": "Name",
            "accent_color": "#123456",
            "enabled": false,
            "program": "other",
            "config_dir": folder,
            "model": "model",
            "model_options": { "effort": "deep" },
            "custom_models": ["mine"],
            "extra_args": "--flag",
            "inherit_credentials": false,
            "environment": [{ "name": "NAME", "value": plain("value") }],
            "driver_fields": { "note": plain("text"), "from_a_newer_release": plain(1) },
            "disabled_mcp_servers": ["files"],
        });
    });
    engine.change(reset("robot"));
    assert_eq!(engine.instance("robot"), new_instance("robot"));
    assert_eq!(new_instance("robot")["enabled"], json!(true));
    let roles = json!({ "writer": "robot", "unknown_role": "robot" });
    assert_eq!(engine.row().1["roles"], roles);
    engine.change(reset("robot"));
}

#[test]
fn an_unavailable_instance_can_never_change() {
    let engine = Engine::new();
    for instance in ["gone", UNAVAILABLE_ACCOUNT] {
        for (mut form, _) in forms() {
            let is_role = form["type"] == "assign_role";
            // The next test covers this.
            let removes_account =
                form["type"] == "remove_instance" && instance == UNAVAILABLE_ACCOUNT;
            if is_role || removes_account || form.get("instance_id").is_none() {
                continue;
            }
            form["instance_id"] = json!(instance);
            let error = engine.refuse(form.clone());
            let unavailable = whole(instance, ChangeProblem::Unavailable);
            assert_eq!(error, unavailable, "{form}");
        }
    }
}

#[test]
fn an_unavailable_account_can_be_removed_once_no_role_uses_it() {
    let engine = Engine::with(|saved| {
        saved["roles"] = json!({
            "editor": UNAVAILABLE_ACCOUNT, "old_role": UNAVAILABLE_ACCOUNT,
            "unknown_role": "pi",
        });
    });
    let own = engine.account_folder(UNAVAILABLE_ACCOUNT);
    std::fs::create_dir(&own).unwrap();
    let error = engine.refuse(remove(UNAVAILABLE_ACCOUNT));
    let users = in_use(&["reviewer", "editor"]);
    assert_eq!(error, whole(UNAVAILABLE_ACCOUNT, users));
    engine.change(unassign("editor"));

    let before = tree(&engine.folder);
    // This also checks that its driver's built-in instance stays the same.
    let outcome = engine.change(remove(UNAVAILABLE_ACCOUNT));
    assert_eq!(outcome.kept_folders, [engine.path("gone account"), own]);
    assert!(engine.instance(UNAVAILABLE_ACCOUNT).is_null());
    assert_eq!(engine.row().1["roles"], json!({ "unknown_role": "pi" }));
    assert_eq!(tree(&engine.folder), before);

    // A built-in instance can't be reset either, so this is the reason.
    let error = engine.refuse(remove("gone"));
    assert_eq!(error, whole("gone", ChangeProblem::Unavailable));
}

#[test]
fn removing_an_unavailable_account_makes_room_for_a_new_one() {
    let engine = Engine::with(|saved| {
        let instances = saved["instances"].as_object_mut().unwrap();
        for n in instances.len()..MAX_INSTANCES {
            let mut account = new_instance("gone");
            account["config_dir"] = json!(std::env::temp_dir().join(n.to_string()));
            instances.insert(format!("gone_{n:016x}"), account);
        }
    });
    let too_many = InvalidSettings {
        place: SettingsPlace::Document,
        problem: SettingsProblem::TooMany,
    };
    let error = engine.refuse(create("Second"));
    assert_eq!(error, MutationError::Invalid(too_many));
    engine.change(remove(UNAVAILABLE_ACCOUNT));
    engine.change(create("Second"));
}

// Simple settings

#[test]
fn simple_settings_can_be_set_and_cleared() {
    let engine = Engine::new();
    let program = engine.path("my agent");
    for (kind, text, field, saved) in [
        (
            "display_name",
            json!("  My agent\n"),
            "display_name",
            json!("My agent"),
        ),
        (
            "accent_color",
            json!(" #3366fF"),
            "accent_color",
            json!("#3366fF"),
        ),
        ("program", json!(" robot2 "), "program", json!("robot2")),
        ("program", json!(program), "program", json!(program)),
        // A space at the end can be part of an argument.
        (
            "extra_args",
            json!(" --a b\\ "),
            "extra_args",
            json!(" --a b\\ "),
        ),
        (
            "credential_inheritance",
            json!(true),
            "inherit_credentials",
            json!(true),
        ),
        (
            "credential_inheritance",
            json!(false),
            "inherit_credentials",
            json!(false),
        ),
    ] {
        for instance in ["robot", ACCOUNT] {
            let before = engine.instance(instance);
            engine.change(set(kind, instance, text.clone()));
            let mut expected = before.clone();
            expected[field] = saved.clone();
            assert_eq!(engine.instance(instance), expected);
            engine.change(set(kind, instance, Value::Null));
            expected[field] = Value::Null;
            assert_eq!(engine.instance(instance), expected);
        }
    }
}

#[test]
fn invalid_simple_settings_are_refused() {
    use SettingsProblem::{Blank, InvalidColor, InvalidProgram, Nul, TooLarge};
    let engine = Engine::new();
    let long = "a".repeat(MAX_VALUE_BYTES + 1);
    for (kind, text, problem) in [
        ("display_name", "", Blank),
        ("display_name", " \t", Blank),
        ("display_name", "a\0", Nul),
        ("display_name", long.as_str(), TooLarge),
        ("accent_color", "", InvalidColor),
        ("accent_color", "red; private-value", InvalidColor),
        ("program", " ", Blank),
        ("program", "robot --flag private-value", InvalidProgram),
        ("program", "./robot", InvalidProgram),
        ("program", "~/robot", InvalidProgram),
        ("extra_args", " ", Blank),
        ("extra_args", "--key private-value\0", Nul),
        ("model", " ", Blank),
        ("model", "private-value\0", Nul),
    ] {
        let error = engine.refuse(set(kind, "robot", text));
        assert_eq!(error, invalid("robot", kind, problem), "{kind} {problem:?}");
    }
}

// Models

fn set_effort(instance: &str, value: impl Into<Value>) -> Value {
    json!({
        "type": "set_instance_model_option", "instance_id": instance, "option": "effort",
        "value": value.into(),
    })
}

/// An engine with these saved model details, where `robot` uses `old` with this effort.
fn with_models(effort: &str, models: &[(&str, &[&str])]) -> Engine {
    let mut engine = Engine::with(|saved| {
        saved["instances"]["robot"]["model"] = json!("old");
        saved["instances"]["robot"]["model_options"] = json!({ "effort": effort });
    });
    let models = models
        .iter()
        .map(|(model, efforts)| (*model, efforts.iter().copied()));
    engine.context = engine.context.with_model_efforts(models);
    engine
}

#[test]
fn a_new_model_keeps_only_an_effort_that_it_is_known_to_support() {
    let models: &[(&str, &[&str])] = &[
        ("both", &["brisk", "deep", "extreme"]),
        ("brisk only", &["brisk"]),
        ("none", &[]),
    ];
    for (model, effort, kept) in [
        ("both", "brisk", true),
        ("both", "deep", true),
        ("brisk only", "brisk", true),
        ("brisk only", "deep", false),
        ("none", "brisk", false),
        // Nothing is known about this one.
        ("unknown", "brisk", false),
        // The model supports it, but launches don't.
        ("both", "extreme", false),
        // It's the same model, so nothing changes.
        ("old", "brisk", true),
        (" old ", "brisk", true),
    ] {
        let engine = with_models(effort, models);
        engine.change(set("model", "robot", model));
        let saved = engine.instance("robot");
        assert_eq!(saved["model"], json!(model.trim()));
        let expected = if kept {
            json!({ "effort": effort })
        } else {
            json!({})
        };
        assert_eq!(saved["model_options"], expected, "{model} {effort}");
    }
}

#[test]
fn clearing_the_model_clears_its_options() {
    let engine = with_models("brisk", &[("old", &["brisk"])]);
    engine.change(set("model", "robot", Value::Null));
    let saved = engine.instance("robot");
    assert_eq!(
        (&saved["model"], &saved["model_options"]),
        (&Value::Null, &json!({}))
    );
}

#[test]
fn an_effort_needs_a_model_and_launch_that_support_it() {
    let models: &[(&str, &[&str])] = &[("brisk only", &["brisk"]), ("none", &[])];
    let engine = with_models("brisk", models);
    let unsupported = rejected("robot", "model_options", ChangeProblem::UnsupportedEffort);
    for (model, effort, allowed) in [
        ("brisk only", "brisk", true),
        ("brisk only", " brisk ", true),
        ("brisk only", "deep", false),
        ("none", "brisk", false),
        // The agent doesn't say, so launches decide.
        ("unknown", "brisk", true),
        ("unknown", "deep", true),
        ("unknown", "extreme", false),
        ("unknown", "", false),
    ] {
        engine.change(set("model", "robot", model));
        if allowed {
            engine.change(set_effort("robot", effort));
            let saved = engine.instance("robot");
            assert_eq!(saved["model_options"], json!({ "effort": effort.trim() }));
        } else {
            let error = engine.refuse(set_effort("robot", effort));
            assert_eq!(error, unsupported, "{model} {effort}");
        }
        engine.change(set_effort("robot", Value::Null));
        assert_eq!(engine.instance("robot")["model_options"], json!({}));
        engine.change(set_effort("robot", Value::Null));
    }

    engine.change(set("model", "robot", Value::Null));
    let error = engine.refuse(set_effort("robot", "brisk"));
    let no_model = invalid("robot", "model_options", SettingsProblem::NeedsModel);
    assert_eq!(error, no_model);
    for value in [json!("text"), Value::Null] {
        let error = engine.refuse(json!({
            "type": "set_instance_model_option", "instance_id": "robot",
            "option": "private-value", "value": value,
        }));
        let unknown = invalid("robot", "model_options", SettingsProblem::UnknownOption);
        assert_eq!(error, unknown);
    }
}

#[test]
fn a_model_needs_a_launch_that_can_use_it() {
    let engine = Engine::with(|saved| {
        saved["instances"]["opencode"]["model"] = json!("saved");
        saved["instances"]["opencode"]["custom_models"] = json!(["saved"]);
    });
    for driver in ["opencode", "antigravity", "cursor"] {
        let problem = ChangeProblem::NoModelChoice;
        let error = engine.refuse(set("model", driver, "model"));
        assert_eq!(error, rejected(driver, "model", problem.clone()));
        let add = json!({ "type": "add_custom_model", "instance_id": driver, "model": "m" });
        let error = engine.refuse(add);
        assert_eq!(error, rejected(driver, "custom_models", problem));
    }
    // Saved ones can still be cleared.
    engine.change(set("model", "opencode", Value::Null));
    engine.change(json!({
        "type": "remove_custom_model", "instance_id": "opencode", "model": "saved",
    }));
    assert_eq!(engine.instance("opencode"), new_instance("opencode"));
}

#[test]
fn custom_models_can_be_added_and_removed_without_changing_the_model() {
    let engine = Engine::new();
    let custom = |kind: &str, model: &str| {
        json!({
            "type": format!("{kind}_custom_model"), "instance_id": "robot", "model": model,
        })
    };
    engine.change(custom("add", "first"));
    engine.change(custom("add", " other/second "));
    let saved = engine.instance("robot");
    assert_eq!(saved["custom_models"], json!(["first", "other/second"]));
    assert_eq!(saved["model"], Value::Null);
    for (model, problem) in [
        ("first", SettingsProblem::Duplicate),
        (" first", SettingsProblem::Duplicate),
        (" ", SettingsProblem::Blank),
        ("private-value\0", SettingsProblem::Nul),
    ] {
        let error = engine.refuse(custom("add", model));
        assert_eq!(error, invalid("robot", "custom_models", problem));
    }

    engine.change(set("model", "robot", "first"));
    engine.change(set_effort("robot", "deep"));
    engine.change(custom("remove", "first"));
    let saved = engine.instance("robot");
    assert_eq!(saved["custom_models"], json!(["other/second"]));
    assert_eq!(saved["model"], json!("first"));
    assert_eq!(saved["model_options"], json!({ "effort": "deep" }));
    for missing in ["first", "second", "private-value"] {
        let error = engine.refuse(custom("remove", missing));
        assert_eq!(error, MutationError::NotFound(MissingItem::CustomModel));
    }
}

#[test]
fn a_custom_model_with_spaces_from_an_earlier_save_can_be_removed() {
    let engine = Engine::with(|saved| {
        saved["instances"]["robot"]["custom_models"] = json!([" mine ", "mine"]);
    });
    let remove = |model: &str| json!({ "type": "remove_custom_model", "instance_id": "robot", "model": model });
    engine.change(remove(" mine "));
    assert_eq!(engine.instance("robot")["custom_models"], json!(["mine"]));

    let engine = Engine::with(|saved| {
        saved["instances"]["robot"]["custom_models"] = json!([" mine ", "mine"]);
    });
    engine.change(remove("mine"));
    let saved = engine.instance("robot");
    assert_eq!(saved["custom_models"], json!([" mine "]));
}
