//! What each part of a snapshot says, and what it must never say.

use std::collections::BTreeMap;

use super::examples::*;
use agent_link::probe::{ModelProbeError, SignInMethod};
use agent_link::program::ProgramError;
use agent_link_config::*;
use serde_json::{Value, json};

/// Must never be in a snapshot or its `Debug` output.
const PRIVATE: &str = "private-value";

fn json_of(row: &InstanceSnapshot) -> Value {
    serde_json::to_value(row).unwrap()
}

#[test]
fn a_row_has_exactly_the_agreed_fields() {
    let mut check = checked(Ok(CheckEvidence {
        method: SignInMethod::ChatGpt,
        ..evidence("2.0.0")
    }));
    check.models = Some(models(Ok(json!({
        "source": "cli",
        "models": [{ "id": "swift", "label": "Swift", "efforts": ["deep"] }],
    }))));
    let row = robot_row(
        |robot| {
            robot.display_name = Some("Work".into());
            robot.model_choice = choice("swift", Some("deep"));
            robot.extra_args = Some("--loud".into());
            robot.environment = vec![
                NamedValue::new("PLAIN", StoredValue::plain("eu")),
                NamedValue::new("SECRET", secret("secret-id")),
            ];
            robot.driver_fields = [("limit".into(), StoredValue::plain("5"))].into();
        },
        check,
    );
    let chips = json!([
        {
            "text": "Model swift",
            "tooltip": "Remove the instance model and its effort",
            "remove": {
                "type": "set_instance_model_choice", "instance_id": "robot", "value": null,
            },
        },
        {
            "text": "Effort deep",
            "tooltip": "Remove the instance effort",
            "remove": {
                "type": "set_instance_model_choice", "instance_id": "robot",
                "value": { "model": "swift", "effort": null },
            },
        },
    ]);
    assert_eq!(
        json_of(&row),
        json!({
            "id": "robot",
            "driver_id": "robot",
            "label": "Work",
            "display_name": "Work",
            "accent_color": null,
            "enabled": true,
            "customized": true,
            "program": null,
            "config_dir": null,
            "model_choice": { "model": "swift", "effort": "deep" },
            "custom_models": [],
            "extra_args": "--loud",
            "inherit_credentials": null,
            "inherits_credentials": true,
            "environment": [
                { "name": "PLAIN", "value": { "kind": "plain", "value": "eu" } },
                { "name": "SECRET", "value": { "kind": "secret", "has_value": true } },
            ],
            "driver_fields": {
                "limit": { "kind": "plain", "value": "5" },
                "token": { "kind": "secret", "has_value": false },
            },
            "disabled_mcp_servers": [],
            "state": "ready",
            "checking": false,
            "installed": true,
            "signed_in": true,
            "sign_in_method": "chatgpt",
            "cli_version": "2.0.0",
            "executable": "/fixture/bin/agent",
            "account": null,
            "driver_problems": [],
            "errors": [],
            "previews": {
                "app_session": {
                    "status": "ready",
                    "program": "robot",
                    "args": ["--rpc", "--limit", "5"],
                    "env_keys": ["PLAIN", "SECRET"],
                    "chips": chips,
                },
                "terminal": {
                    "status": "ready",
                    "program": "robot",
                    "args": ["--model", "swift", "--limit", "5"],
                    "env_keys": ["PLAIN", "SECRET"],
                    "chips": chips,
                },
            },
            "models": {
                "status": "listed",
                "checking": false,
                "models": [{
                    "id": "swift", "label": "Swift", "efforts": ["deep"],
                    "default_effort": null, "is_default": false,
                }],
                "error": null,
            },
        })
    );
}

/// The × sends exactly this as its mutation.
#[test]
fn a_chip_has_the_whole_change_that_removes_it() {
    let row = robot_row(
        |robot| {
            robot.model_choice = choice("swift", Some("deep"));
        },
        ObservedInstance::default(),
    );
    let PreviewSnapshot::Ready { chips, .. } = &row.previews[&TransportKind::Terminal] else {
        panic!("expected a preview");
    };
    let kinds: Vec<_> = chips
        .iter()
        .map(|chip| {
            let mutation = serde_json::to_value(&chip.remove).unwrap();
            let request = json!({ "expected_revision": 3, "mutation": mutation });
            MutationRequest::from_json(request).unwrap().mutation.kind()
        })
        .collect();
    assert_eq!(kinds, ["set_instance_model_choice"; 2]);
}

type Facts = (InstanceState, Option<bool>, Option<bool>);

fn facts(row: &InstanceSnapshot) -> Facts {
    (row.state, row.installed, row.signed_in)
}

fn found(program: ProgramState, signed_in: Option<bool>) -> Result<CheckEvidence, CheckFailure> {
    Ok(CheckEvidence {
        program,
        signed_in,
        executable: None,
        ..evidence("2.0.0")
    })
}

#[test]
fn each_check_gives_the_agreed_state() {
    use InstanceState as State;
    let unchanged = |_: &mut AgentInstanceConfig| {};
    let missing = found(ProgramState::Missing, None);
    let cannot_start = found(ProgramState::CannotStart, None);
    for (observed, expected) in [
        (ObservedInstance::default(), (State::Checking, None, None)),
        (
            checked(found(ProgramState::Available, Some(true))),
            (State::Ready, Some(true), Some(true)),
        ),
        // Many agents can't say if they're signed in, so this isn't a warning.
        (
            checked(found(ProgramState::Available, None)),
            (State::Ready, Some(true), None),
        ),
        // A main account can still launch when it's signed out.
        (
            checked(found(ProgramState::Available, Some(false))),
            (State::Warning, Some(true), Some(false)),
        ),
        (
            checked(found(ProgramState::LookupFailed, None)),
            (State::Warning, None, None),
        ),
        (
            checked(found(ProgramState::Unknown, None)),
            (State::Warning, None, None),
        ),
        (
            checked(Err(CheckFailure::Worker)),
            (State::Warning, None, None),
        ),
        (
            checked(Err(CheckFailure::Settings)),
            (State::Error, None, None),
        ),
        (
            checked(Err(CheckFailure::Secret(SecretError::Missing))),
            (State::Error, None, None),
        ),
        (
            blocked(missing, CheckFailure::MissingProgram, None),
            (State::Missing, Some(false), None),
        ),
        (
            blocked(cannot_start, CheckFailure::CannotStart, None),
            (State::Error, Some(true), None),
        ),
        (
            blocked(
                found(ProgramState::Available, Some(false)),
                CheckFailure::SignedOut,
                None,
            ),
            (State::Error, Some(true), Some(false)),
        ),
    ] {
        let result = observed.status.as_ref().map(|it| it.result.clone());
        assert_eq!(
            facts(&robot_row(unchanged, observed)),
            expected,
            "{result:?}"
        );
    }
    // An inconclusive version check still found a program.
    let mut unknown = evidence("2.0.0");
    unknown.program = ProgramState::Unknown;
    let row = robot_row(unchanged, checked(Ok(unknown)));
    assert_eq!(row.installed, Some(true));
}

#[test]
fn a_recheck_keeps_the_last_state() {
    let mut observed = checked(found(ProgramState::Available, Some(true)));
    observed.checking = true;
    let row = robot_row(|_| {}, observed);
    assert_eq!((row.state, row.checking), (InstanceState::Ready, true));

    let host = robot_host();
    let check = |checking, looking_up| {
        let observed = ObservedInstance {
            checking,
            looking_up,
            ..Default::default()
        };
        let observed = ready(AgentSettings::new(host.drivers())).with_instance(id("pi"), observed);
        settings_of(snapshot(&host, observed)).checking
    };
    assert_eq!(
        [check(false, false), check(true, false), check(false, true)],
        [false, true, true]
    );
}

#[test]
fn a_disabled_instance_has_no_check_but_keeps_its_preview() {
    let row = robot_row(|robot| robot.enabled = false, ObservedInstance::default());
    assert_eq!(facts(&row), (InstanceState::Disabled, None, None));
    assert!(!row.customized);
    for preview in row.previews.values() {
        assert!(matches!(preview, PreviewSnapshot::Ready { .. }));
    }
}

/// Deliberate decision for v1: these plain values are shown, although nothing says which
/// are secrets.
#[test]
fn an_unknown_driver_keeps_its_row_and_shows_its_plain_fields() {
    let host = builtin_host();
    let mut settings = AgentSettings::new(host.drivers());
    let mut gone = AgentInstanceConfig::new("retired");
    gone.driver_fields = [
        ("plain".into(), StoredValue::plain(json!({ "a": [1] }))),
        ("secret".into(), secret("retired-key")),
    ]
    .into();
    let extra = "retired_0123456789abcdef";
    settings.instances.insert(id("retired"), gone.clone());
    gone.config_dir = Some("/fixture/retired".into());
    settings.instances.insert(id(extra), gone);
    let snapshot = snapshot(&host, ready(settings));
    let text = serde_json::to_string(&snapshot).unwrap();
    assert!(!text.contains("retired-key"), "{text}");
    for (name, is_account) in [("retired", false), (extra, true)] {
        let row = row(snapshot.clone(), name);
        assert_eq!(facts(&row), (InstanceState::Unavailable, None, None));
        assert_eq!(row.label, "retired");
        assert_eq!(
            serde_json::to_value(&row.driver_fields).unwrap(),
            json!({
                "plain": { "kind": "plain", "value": { "a": [1] } },
                "secret": { "kind": "secret", "has_value": true },
            })
        );
        assert!(row.previews.is_empty());
        assert_eq!(row.account.is_some(), is_account);
    }
}

/// Deliberate decision for v1: the plain value is shown, but only with the fields. A field
/// that's known to be a secret is still hidden, even if it was saved as a plain value.
#[test]
fn an_unknown_field_of_a_known_driver_is_only_shown_with_the_fields() {
    let row = robot_row(
        |robot| {
            robot.driver_fields = [
                ("newer".into(), StoredValue::plain("newer-value")),
                ("newer_secret".into(), secret("newer-key")),
                ("token".into(), StoredValue::plain(PRIVATE)),
            ]
            .into();
        },
        checked(Err(CheckFailure::Settings)),
    );
    let mut json = json_of(&row);
    assert_eq!(
        json["driver_fields"],
        json!({
            "newer": { "kind": "plain", "value": "newer-value" },
            "newer_secret": { "kind": "secret", "has_value": true },
            "token": { "kind": "secret", "has_value": true },
        })
    );
    json["driver_fields"] = Value::Null;
    let text = format!("{json} {row:?} {:?}", row.driver_fields);
    for hidden in ["newer-value", "newer-key", PRIVATE] {
        assert!(!text.contains(hidden), "{text}");
    }
}

#[test]
fn a_blocked_account_says_why() {
    let failure = CheckFailure::MissingFolder;
    for (problem, reason) in [
        (Some(FolderProblem::Missing), "folder_missing"),
        (Some(FolderProblem::Link), "folder_link"),
        (Some(FolderProblem::Shared), "folder_shared"),
        (Some(FolderProblem::SharedLogin), "shared_login"),
        (Some(FolderProblem::NotFolder), "folder_unavailable"),
        (None, "folder_unavailable"),
    ] {
        let row = account_row(account(), blocked(Err(failure), failure, problem));
        assert_eq!(row.state, InstanceState::Error);
        let json = json_of(&row);
        assert_eq!(json["account"]["status"], "blocked");
        assert_eq!(json["account"]["reason"], reason);
        let message = json["account"]["message"].as_str().unwrap();
        assert!(!message.is_empty() && !message.contains("/fixture"));
    }
    for (block, reason) in [
        (AccountBlock::UnreadableVersion, "unreadable_version"),
        (AccountBlock::TooOld, "too_old"),
        (AccountBlock::KnownProblem, "known_problem"),
    ] {
        let found = CheckEvidence {
            blocked: Some(block),
            cli_version: None,
            ..evidence("")
        };
        let observed = blocked(Ok(found), CheckFailure::Account(block), None);
        let row = account_row(account(), observed);
        assert_eq!(row.state, InstanceState::Error);
        assert_eq!(json_of(&row)["account"]["reason"], reason);
    }
}

#[test]
fn an_account_decision_needs_a_finished_check() {
    let decision = |observed| {
        let row = account_row(account(), observed);
        (row.state, row.account.unwrap())
    };
    // The version isn't known yet, which is different from unreadable.
    let unchecked = decision(ObservedInstance::default());
    assert_eq!(
        unchecked,
        (InstanceState::Checking, AccountSnapshot::Unknown {})
    );
    let tested = decision(checked(Ok(evidence("2.0.0"))));
    assert_eq!(tested, (InstanceState::Ready, AccountSnapshot::Tested {}));
    let untested = decision(checked(Ok(evidence("2.5.0"))));
    assert_eq!(
        untested,
        (InstanceState::Warning, AccountSnapshot::Untested {})
    );
    // After a check without a version, even a failed one, nothing allows the account.
    let mut no_version = evidence("");
    no_version.program = ProgramState::LookupFailed;
    for result in [
        Ok(evidence("")),
        Ok(no_version),
        Err(CheckFailure::Worker),
        Err(CheckFailure::Secret(SecretError::Missing)),
    ] {
        let (state, account) = decision(checked(result.clone()));
        assert_eq!(state, InstanceState::Error, "{result:?}");
        let account = serde_json::to_value(account).unwrap();
        assert_eq!(account["reason"], "unreadable_version", "{result:?}");
    }
    // There's no version to read, and the row already says why.
    let missing = found(ProgramState::Missing, None).map(|found| CheckEvidence {
        cli_version: None,
        ..found
    });
    let missing = blocked(missing, CheckFailure::MissingProgram, None);
    assert_eq!(
        decision(missing),
        (InstanceState::Missing, AccountSnapshot::Unknown {})
    );
    // Accounts don't inherit keys unless they're told to.
    let row = account_row(account(), ObservedInstance::default());
    assert!(!row.inherits_credentials);
}

#[test]
fn new_accounts_use_only_the_default_programs_version() {
    let with_check = |edit: fn(&mut AgentInstanceConfig), check: ObservedInstance| {
        let host = robot_host();
        let mut settings = AgentSettings::new(host.drivers());
        edit(settings.instances.get_mut(&id("robot")).unwrap());
        let observed = ready(settings).with_instance(id("robot"), check);
        let snapshot = settings_of(snapshot(&host, observed));
        let find = |name: &str| {
            let mut drivers = snapshot.drivers.iter();
            let driver = drivers.find(|driver| driver.id == name).unwrap();
            serde_json::to_value(&driver.new_accounts).unwrap()
        };
        assert_eq!(find("claude")["reason"], "no_evidence");
        find("robot")
    };
    let support = |edit, version: Option<&str>| {
        let mut found = evidence("");
        found.cli_version = version.map(Into::into);
        with_check(edit, checked(Ok(found)))
    };
    let same = |_: &mut AgentInstanceConfig| {};
    assert_eq!(support(same, Some("2.0.0"))["status"], "tested");
    assert_eq!(support(same, Some("2.5.0"))["status"], "untested");
    assert_eq!(support(same, Some("1.9.0"))["reason"], "too_old");
    assert_eq!(support(same, Some("3.0.0"))["reason"], "known_problem");
    // A finished check without a version doesn't allow new accounts.
    assert_eq!(support(same, None)["reason"], "unreadable_version");
    for program in [ProgramState::Missing, ProgramState::LookupFailed] {
        let check = checked(Ok(CheckEvidence {
            program,
            ..Default::default()
        }));
        assert_eq!(with_check(same, check)["reason"], "unreadable_version");
    }
    // Without a check of the default program, it's checked when an account is created.
    let unchecked = with_check(same, ObservedInstance::default());
    assert_eq!(unchecked["status"], "unknown");
    let failed = with_check(same, checked(Err(CheckFailure::Worker)));
    assert_eq!(failed["status"], "unknown");
    let other_program = |it: &mut AgentInstanceConfig| it.program = Some("other".into());
    assert_eq!(support(other_program, Some("3.0.0"))["status"], "unknown");
    // A variable such as PATH could choose another program.
    let other_path = |it: &mut AgentInstanceConfig| {
        it.environment = vec![NamedValue::new("PATH", StoredValue::plain("/other"))];
    };
    assert_eq!(support(other_path, Some("3.0.0"))["status"], "unknown");
    // So could the login shell's startup files, which see its folder and variable fields.
    let folder = |it: &mut AgentInstanceConfig| it.config_dir = Some("/accounts/main".into());
    assert_eq!(support(folder, Some("3.0.0"))["status"], "unknown");
    let note = |it: &mut AgentInstanceConfig| {
        let note = StoredValue::plain("private");
        it.driver_fields.insert("note".into(), note);
    };
    assert_eq!(support(note, Some("3.0.0"))["status"], "unknown");
    // Argument fields never reach the lookup.
    let arguments = |it: &mut AgentInstanceConfig| {
        it.driver_fields
            .insert("fast".into(), StoredValue::plain(true));
        it.driver_fields
            .insert("region".into(), StoredValue::plain("eu"));
    };
    assert_eq!(support(arguments, Some("3.0.0"))["reason"], "known_problem");
}

#[test]
fn driver_problems_name_the_setting_and_never_the_value() {
    let row = robot_row(
        |robot| {
            robot.environment = vec![NamedValue::new("ROBOT_HOME", StoredValue::plain("eu"))];
            robot.driver_fields = [
                ("limit".into(), StoredValue::plain("100")),
                ("note".into(), secret("note-id")),
                ("token".into(), StoredValue::plain(PRIVATE)),
            ]
            .into();
        },
        checked(Err(CheckFailure::Settings)),
    );
    assert_eq!(row.state, InstanceState::Error);
    let json = json_of(&row);
    let problems: Vec<_> = json["driver_problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|it| (it["setting"].clone(), it["code"].as_str().unwrap()))
        .collect();
    let field = |key: &str| json!({ "type": "driver_field", "key": key });
    assert_eq!(
        problems,
        [
            (
                json!({ "type": "environment", "name": "ROBOT_HOME" }),
                "managed_variable"
            ),
            (field("limit"), "not_accepted"),
            (field("note"), "not_secret"),
            (field("token"), "plain_secret"),
        ]
    );
    assert_eq!(
        json["driver_fields"]["token"],
        json!({ "kind": "secret", "has_value": true })
    );
    let text = json.to_string();
    assert!(!text.contains(PRIVATE), "{text}");
    assert!(!json["driver_problems"].to_string().contains("100"));
}

#[test]
fn each_role_shows_its_inherited_choice_and_whether_it_works() {
    let host = robot_host();
    let roles = |assigned: &[(&str, &str)]| {
        let mut settings = AgentSettings::new(host.drivers());
        settings
            .instances
            .insert(id("retired"), AgentInstanceConfig::new("retired"));
        settings.instances.get_mut(&id("pi")).unwrap().enabled = false;
        for (role, instance) in assigned {
            settings
                .roles
                .insert(RoleId::new(*role).unwrap(), id(instance));
        }
        let roles = settings_of(snapshot(&host, ready(settings))).roles;
        serde_json::to_value(roles).unwrap()
    };
    assert_eq!(
        roles(&[("writer", "codex")]),
        json!([
            {
                "id": "writer", "label": "Writer", "description": "Writes drafts",
                "default": { "type": "instance", "instance_id": "claude" },
                "assigned_instance_id": "codex",
                "default_instance_id": "claude",
                "instance_id": "codex",
                "can_run_app_sessions": true,
                "problem": null,
            },
            {
                "id": "reviewer", "label": "Reviewer", "description": "",
                "default": { "type": "follow_role", "role_id": "writer" },
                "assigned_instance_id": null,
                "default_instance_id": "codex",
                "instance_id": "codex",
                "can_run_app_sessions": true,
                "problem": null,
            },
        ])
    );
    for (instance, can_run, problem) in [
        ("cursor", false, "no_app_sessions"),
        ("pi", true, "disabled"),
        ("retired", false, "unavailable"),
        ("gone", false, "missing_instance"),
    ] {
        let roles = roles(&[("reviewer", instance)]);
        assert_eq!(roles[0]["problem"], Value::Null);
        assert_eq!(roles[1]["instance_id"], instance);
        // What it would use without its own choice.
        assert_eq!(roles[1]["default_instance_id"], "claude");
        assert_eq!(roles[1]["can_run_app_sessions"], can_run, "{instance}");
        assert_eq!(roles[1]["problem"], problem);
    }
}

// Models

#[test]
fn only_a_current_model_result_is_used() {
    let read = |fingerprint: Option<&str>| {
        let mut observed = checked(Ok(evidence("2.0.0")));
        observed.status.as_mut().unwrap().model_fingerprint = fingerprint.map(Into::into);
        observed.models = Some(models(Ok(listed())));
        robot_row(|_| {}, observed).models
    };
    assert_eq!(read(Some("current")).status, ModelsStatus::Listed);
    for other in [Some("older"), None] {
        let models = read(other);
        assert_eq!(models.status, ModelsStatus::Unknown);
        assert!(models.models.is_empty());
    }
    let unchecked = ObservedInstance {
        models: Some(models(Ok(listed()))),
        ..Default::default()
    };
    let unchecked = robot_row(|_| {}, unchecked).models;
    assert_eq!(unchecked.status, ModelsStatus::Unknown);
}

/// An entry that the profile says means its default repeats the app's own default choice,
/// unless it was chosen. Only Claude has one, and other agents' lists never change.
#[test]
fn only_a_profiles_default_entry_is_hidden_unless_it_was_chosen() {
    let ids_on = |host: Host, driver: &str, model: Option<&str>| -> Vec<String> {
        let mut settings = AgentSettings::new(host.drivers());
        let instance = settings.instances.get_mut(&id(driver)).unwrap();
        instance.model_choice = model.and_then(|model| choice(model, None));
        let mut observed = checked(Ok(evidence("2.0.0")));
        observed.models = Some(models(Ok(listed())));
        let observed = ready(settings).with_instance(id(driver), observed);
        let models = row(snapshot(&host, observed), driver).models.models;
        models.into_iter().map(|model| model.id).collect()
    };
    let ids = |driver: &str, model| ids_on(robot_host(), driver, model);
    let all = ["default", "swift", "plain"];
    assert_eq!(ids("claude", None), ["swift", "plain"]);
    assert_eq!(ids("claude", Some("swift")), ["swift", "plain"]);
    assert_eq!(ids("claude", Some("default")), all);
    for driver in ["codex", "robot"] {
        assert_eq!(ids(driver, None), all, "{driver}");
        assert_eq!(ids(driver, Some("swift")), all, "{driver}");
    }
    // The name comes from the profile.
    assert_eq!(ids_on(split_host(), "split", None), ["default", "swift"]);
    assert_eq!(ids_on(split_host(), "split", Some("plain")), all);
}

#[test]
fn lookup_errors_have_fixed_codes_and_useful_text() {
    let mut texts = BTreeMap::new();
    for name in LOOKUP_ERRORS {
        let error: ModelProbeError = serde_json::from_value(json!(name)).unwrap();
        let mut observed = checked(Ok(evidence("2.0.0")));
        observed.models = Some(models(Err(error)));
        let row = robot_row(|_| {}, observed);
        // A lookup never changes whether the agent works.
        assert_eq!(row.state, InstanceState::Ready);
        assert_eq!(row.models.status, ModelsStatus::Failed);
        let error = serde_json::to_value(row.models.error.unwrap()).unwrap();
        assert_eq!(error["code"], name);
        texts.insert(name, error["message"].as_str().unwrap().to_owned());
    }
    assert!(texts["unreadable"].contains("startup file"));
    assert!(texts["no_models"].contains("sign"));
    assert!(texts["folder_unavailable"].contains("TMPDIR"));
    assert!(texts["folder_unavailable"].contains("XDG_RUNTIME_DIR"));
}

/// A list that's still current stays usable when the cache fails.
#[test]
fn a_cache_failure_keeps_a_current_list() {
    let mut observed = checked(Ok(evidence("2.0.0")));
    observed.models = Some(models(Ok(listed())));
    observed.model_error = Some(CheckFailure::Cache);
    let models = robot_row(|_| {}, observed).models;
    assert_eq!(models.status, ModelsStatus::Listed);
    assert_eq!(models.error.unwrap().code, ModelErrorCode::CacheUnavailable);
    assert_eq!(models.models.len(), 3);
}

// Secrets and private text

/// Every input that can hold private text has the marker in it, except for values that
/// editors show, and plain values in fields that this version doesn't know (a
/// deliberate decision for v1).
#[test]
fn private_text_never_leaves() {
    let host = robot_host();
    let mut settings = AgentSettings::new(host.drivers());
    let robot = settings.instances.get_mut(&id("robot")).unwrap();
    robot.environment = vec![NamedValue::new("SECRET", secret(PRIVATE))];
    robot.driver_fields = [
        ("token".into(), StoredValue::plain(PRIVATE)),
        ("newer".into(), secret(PRIVATE)),
    ]
    .into();
    let cursor = settings.instances.get_mut(&id("cursor")).unwrap();
    cursor.driver_fields = [("api_key".into(), secret(PRIVATE))].into();
    let mut gone = AgentInstanceConfig::new("retired");
    gone.driver_fields = [("any".into(), secret(PRIVATE))].into();
    settings.instances.insert(id("retired"), gone);
    let private_secret = || NamedValue::new("KEY", secret(PRIVATE));
    for (name, transport) in [
        (
            "files",
            McpTransport::Stdio {
                executable: "/fixture/bin/files".into(),
                args: vec![],
                environment: vec![private_secret()],
            },
        ),
        (
            "search",
            McpTransport::Http {
                url: "https://search.example".into(),
                headers: vec![private_secret()],
            },
        ),
    ] {
        let server = McpServerConfig {
            display_name: name.into(),
            enabled: true,
            transport,
        };
        settings
            .mcp_servers
            .insert(McpServerId::new(name).unwrap(), server);
    }
    // The driver gives free text here, and this isn't a version number.
    let lookup = |text: &str| CheckEvidence {
        program: ProgramState::LookupFailed,
        lookup_error: Some(ProgramError::InvalidInput(text.into())),
        cli_version: Some(format!("2.0.0 {text}")),
        program_key: Some(text.into()),
        ..Default::default()
    };
    let mut check = checked(Ok(lookup(PRIVATE)));
    check.status.as_mut().unwrap().model_fingerprint = Some(PRIVATE.into());
    check.models = Some(StoredModelCache {
        fingerprint: PRIVATE.into(),
        revision: 3,
        result: Err(ModelProbeError::Refused),
    });
    let observed = ready(settings).with_instance(id("robot"), check);
    let shown = format!("{observed:?}");
    assert!(!shown.contains(PRIVATE), "{shown}");
    let snapshot = snapshot(&host, observed);
    let text = serde_json::to_string(&snapshot).unwrap();
    assert!(!text.contains(PRIVATE), "{text}");
    let row = row(snapshot, "robot");
    assert_eq!(row.cli_version, None);
    assert_eq!(row.errors[0].code, InstanceErrorCode::ProgramLookupFailed);
}

/// Extra arguments and plain values are for the editors, and never in a preview, an error
/// or `Debug` output.
#[test]
fn previews_errors_and_debug_hide_editable_values() {
    for args in [
        PRIVATE.to_owned(),
        // The profile's own error repeats this argument.
        format!("--private={PRIVATE}"),
        format!("'{PRIVATE}"),
    ] {
        let edit = |robot: &mut AgentInstanceConfig| {
            robot.extra_args = Some(args.clone());
            robot.environment = vec![NamedValue::new("NAME", StoredValue::plain(PRIVATE))];
        };
        let row = robot_row(edit, checked(Err(CheckFailure::Settings)));
        let json = json_of(&row);
        assert_eq!(json["extra_args"], json!(args));
        for part in ["previews", "errors", "driver_problems"] {
            let text = json[part].to_string();
            assert!(!text.contains(PRIVATE), "{text}");
        }
        let shown = format!("{row:?} {:?} {:?}", row.previews, row.environment);
        assert!(!shown.contains(PRIVATE), "{shown}");
    }
}

#[test]
fn sign_in_is_only_a_fixed_type() {
    let method = |signed_in, method| {
        let found = CheckEvidence {
            signed_in,
            method,
            ..evidence("2.0.0")
        };
        json_of(&robot_row(|_| {}, checked(Ok(found))))["sign_in_method"].clone()
    };
    assert_eq!(method(Some(true), SignInMethod::ClaudeAi), "claude_ai");
    assert_eq!(method(Some(true), SignInMethod::ChatGpt), "chatgpt");
    assert_eq!(method(Some(true), SignInMethod::Unknown), Value::Null);
    assert_eq!(method(Some(false), SignInMethod::ClaudeAi), Value::Null);
}

#[test]
fn a_secret_in_another_store_names_that_store() {
    let host = plaintext_host();
    let mut settings = AgentSettings::new(host.drivers());
    let pi = settings.instances.get_mut(&id("pi")).unwrap();
    pi.environment = vec![NamedValue::new("KEY", secret("pi-key"))];
    let observed = ready(settings).with_instance(id("pi"), checked(Ok(evidence("1.7.0"))));
    let snapshot = snapshot(&host, observed);
    let row = row(snapshot.clone(), "pi");
    assert_eq!(row.state, InstanceState::Error);
    assert_eq!(row.errors.len(), 1);
    assert_eq!(row.errors[0].code, InstanceErrorCode::SecretWrongStore);
    assert!(row.errors[0].message.contains("keychain"));
    let backend = settings_of(snapshot).secret_backend;
    assert_eq!(
        serde_json::to_value(backend).unwrap(),
        json!({ "kind": "plaintext_file", "available": true })
    );
}

/// A server's secrets count for each instance that uses it, and only for those.
#[test]
fn a_server_secret_in_another_store_stops_only_the_instances_that_use_it() {
    let host = plaintext_host();
    let pi_row = |enabled: bool| {
        let mut settings = AgentSettings::new(host.drivers());
        let server = McpServerConfig {
            display_name: "Files".into(),
            enabled: true,
            transport: McpTransport::Stdio {
                executable: "/fixture/bin/files".into(),
                args: vec![],
                environment: vec![NamedValue::new("TOKEN", secret("files-token"))],
            },
        };
        let files = McpServerId::new("files").unwrap();
        settings.mcp_servers.insert(files.clone(), server);
        let pi = settings.instances.get_mut(&id("pi")).unwrap();
        if !enabled {
            pi.disabled_mcp_servers.insert(files);
        }
        let observed = ready(settings).with_instance(id("pi"), checked(Ok(evidence("1.7.0"))));
        row(snapshot(&host, observed), "pi")
    };
    let row = pi_row(true);
    assert_eq!(row.state, InstanceState::Error);
    assert_eq!(row.errors.len(), 1);
    assert_eq!(row.errors[0].code, InstanceErrorCode::SecretWrongStore);
    assert!(row.errors[0].message.contains("keychain"));
    assert_eq!(pi_row(false).errors, []);
}

/// Another folder or Keychain service is another store, even of the same kind.
#[test]
fn a_secret_in_another_folder_of_the_same_kind_is_in_another_store() {
    let host = plaintext_host();
    let row_with = |store: Option<SecretStoreId>| {
        let mut settings = AgentSettings::new(host.drivers());
        let reference = SecretRef {
            id: SecretId::new("pi-key").unwrap(),
            backend: SecretBackendKind::PlaintextFile,
            store,
        };
        let pi = settings.instances.get_mut(&id("pi")).unwrap();
        pi.environment = vec![NamedValue::new("KEY", StoredValue::Secret { reference })];
        let observed = ready(settings).with_instance(id("pi"), checked(Ok(evidence("1.7.0"))));
        row(snapshot(&host, observed), "pi")
    };
    let folder = std::env::temp_dir().join("other-secrets");
    let elsewhere = SecretBackendConfig::PlaintextFile { folder }.store_id();
    let row = row_with(Some(elsewhere));
    assert_eq!(row.state, InstanceState::Error);
    assert_eq!(row.errors.len(), 1);
    assert_eq!(row.errors[0].code, InstanceErrorCode::SecretWrongStore);
    let message = &row.errors[0].message;
    assert!(message.contains("another folder"), "{message}");
    assert!(!message.contains("other-secrets"), "{message}");
    // Its own folder, or any one for a secret saved before version 3.
    let own = host.config().secret_backend.store_id();
    for store in [Some(own), None] {
        assert_eq!(row_with(store.clone()).errors, [], "{store:?}");
    }
}

/// Only this transport's preview fails, so the instance can still be used.
#[test]
fn a_failure_on_one_transport_is_a_warning() {
    let host = split_host();
    let mut settings = AgentSettings::new(host.drivers());
    let split = settings.instances.get_mut(&id("split")).unwrap();
    split.model_choice = choice("app-only", None);
    let observed = ready(settings).with_instance(id("split"), checked(Ok(evidence("2.0.0"))));
    let row = row(snapshot(&host, observed), "split");
    let is_ready = |kind| matches!(row.previews[&kind], PreviewSnapshot::Ready { .. });
    assert!(is_ready(TransportKind::AppSession) && !is_ready(TransportKind::Terminal));
    assert_eq!(row.state, InstanceState::Warning);
}

// Exact values, so the first generated files can't hide a wrong mapping.

#[test]
fn a_driver_has_exactly_its_registered_values() {
    let host = robot_host();
    let observed = ready(AgentSettings::new(host.drivers()));
    let drivers = settings_of(snapshot(&host, observed)).drivers;
    let robot = drivers.iter().find(|driver| driver.id == "robot").unwrap();
    let both = json!(["app_session", "terminal"]);
    let support =
        json!({ "model": true, "efforts": ["brisk", "deep"], "extra_args": true, "mcp": false });
    let environment = |name: &str| json!({ "type": "environment", "name": name });
    let argument = |option: &str| json!({ "type": "argument", "option": option });
    let field = |key: &str, label: &str, control: Value, target: Value| {
        json!({
            "key": key, "label": label, "description": null, "control": control,
            "target": target, "default": null, "visible_when": null, "secret": false,
            "routing": false, "reserved_env": [], "transports": both,
        })
    };
    let note = field(
        "note",
        "Note",
        json!({ "type": "text", "format": { "type": "any" }, "placeholder": null }),
        environment("ROBOT_NOTE"),
    );
    let mut limit = field(
        "limit",
        "Limit",
        json!({
            "type": "text", "format": { "type": "integer", "min": 1, "max": 9 },
            "placeholder": "e.g. 5",
        }),
        argument("--limit"),
    );
    limit["description"] = json!("From 1 to 9");
    limit["reserved_env"] = json!(["ROBOT_LIMIT"]);
    let password = json!({ "type": "password" });
    let mut token = field("token", "Token", password, environment("ROBOT_TOKEN"));
    token["secret"] = json!(true);
    let mut region = field(
        "region",
        "Region",
        json!({
            "type": "select",
            "options": [
                { "value": "eu", "label": "Europe" },
                { "value": "us", "label": "United States" },
            ],
        }),
        argument("--region"),
    );
    region["default"] = json!("eu");
    region["visible_when"] = json!({ "field": "fast", "values": [true] });
    region["routing"] = json!(true);
    let switch = json!({ "type": "switch" });
    let mut fast = field("fast", "Fast", switch, argument("--fast"));
    fast["default"] = json!(false);
    assert_eq!(
        serde_json::to_value(robot).unwrap(),
        json!({
            "id": "robot",
            "display_name": "robot",
            "homepage": null,
            "launchers": ["robot"],
            "config_dir_env": "ROBOT_HOME",
            "transports": { "app_session": support, "terminal": support },
            "sign_in": "none",
            "new_accounts": { "status": "unknown" },
            "untested": true,
            "fields": [note, limit, token, region, fast],
        })
    );
}

#[test]
fn an_mcp_server_has_exactly_its_saved_values() {
    let host = builtin_host();
    let mut settings = AgentSettings::new(host.drivers());
    let values = || {
        vec![
            NamedValue::new("PLAIN", StoredValue::plain("eu")),
            NamedValue::new("SECRET", secret("secret-id")),
        ]
    };
    let mut add = |name: &str, enabled, transport| {
        let display_name = format!("Server {name}");
        let server = McpServerConfig {
            display_name,
            enabled,
            transport,
        };
        let id = McpServerId::new(name).unwrap();
        settings.mcp_servers.insert(id, server);
    };
    let stdio = McpTransport::Stdio {
        executable: "/fixture/bin/files".into(),
        args: vec!["--one".into(), "two".into()],
        environment: values(),
    };
    add("files", true, stdio);
    let http = McpTransport::Http {
        url: "https://search.example/mcp".into(),
        headers: values(),
    };
    add("search", false, http);
    let shown = settings_of(snapshot(&host, ready(settings))).mcp_servers;
    let values = json!([
        { "name": "PLAIN", "value": { "kind": "plain", "value": "eu" } },
        { "name": "SECRET", "value": { "kind": "secret", "has_value": true } },
    ]);
    assert_eq!(
        serde_json::to_value(shown).unwrap(),
        json!({
            "available": true,
            "servers": [
                {
                    "id": "files", "display_name": "Server files", "enabled": true,
                    "transport": {
                        "type": "stdio", "executable": "/fixture/bin/files",
                        "args": ["--one", "two"], "environment": values,
                    },
                },
                {
                    "id": "search", "display_name": "Server search", "enabled": false,
                    "transport": {
                        "type": "http", "url": "https://search.example/mcp",
                        "headers": values,
                    },
                },
            ],
        })
    );
}
