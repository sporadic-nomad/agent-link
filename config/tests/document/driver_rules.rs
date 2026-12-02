//! A driver's own rules, for changes and launches. **They never lock settings**, so each
//! case here is also loaded.

use agent_link_config::{Driver, DriverProblem, DriverSetting, FieldDescriptor, FieldTarget};

use super::*;

const MANAGED: Result<(), DriverProblem> = Err(DriverProblem::ManagedVariable);

/// The default settings and this instance. They must load unchanged, whatever its driver
/// thinks of it.
#[track_caller]
fn load_with(
    instance: &InstanceId,
    config: &AgentInstanceConfig,
    drivers: &DriverRegistry,
) -> AgentSettings {
    let mut settings = AgentSettings::new(drivers);
    settings.instances.insert(instance.clone(), config.clone());
    assert_eq!(settings.check(), Ok(()));
    let json = serde_json::to_string(&settings).unwrap();
    let repository = MemoryRepository::with_row(1, json);
    let store = SettingsStore::new(host(drivers.clone()), repository);
    let (loaded, added) = ready_with_added(&store);
    assert_eq!((&loaded, &added), (&settings, &BTreeSet::new()));
    assert!(store.json_to_save(&loaded, &added).is_ok());
    loaded
}

/// The driver's ID in an instance's ID. None of the drivers here has a `_` in it.
fn driver_of(instance: &str) -> &str {
    instance.split('_').next().unwrap()
}

/// An instance with a config folder, as extra accounts need.
fn instance(instance: &str) -> AgentInstanceConfig {
    let mut config = AgentInstanceConfig::new(driver_of(instance));
    config.config_dir = Some(folder("account"));
    config
}

/// The result for a variable that this instance sets.
#[track_caller]
fn variable(on: &str, name: &str, drivers: &DriverRegistry) -> Result<(), DriverProblem> {
    let mut config = instance(on);
    let value = StoredValue::plain("value");
    config.environment = vec![NamedValue::new(name, value)];
    load_with(&id(on), &config, drivers);
    let result = config.check_variable(&id(on), name, drivers);
    let problems = config.driver_problems(&id(on), drivers);
    let setting = DriverSetting::Variable(name.into());
    let listed = problems.iter().find(|(it, _)| *it == setting);
    assert_eq!(listed.map(|(_, problem)| *problem), result.err(), "{name}");
    result
}

/// The result for a field that this instance sets.
#[track_caller]
fn field(
    on: &str,
    key: &str,
    value: StoredValue,
    drivers: &DriverRegistry,
) -> Result<(), DriverProblem> {
    let mut config = instance(on);
    config.driver_fields.insert(key.into(), value);
    load_with(&id(on), &config, drivers);
    let result = config.check_field(key, drivers);
    let problems = config.driver_problems(&id(on), drivers);
    let setting = DriverSetting::Field(key.into());
    let listed = problems.iter().find(|(it, _)| *it == setting);
    assert_eq!(listed.map(|(_, problem)| *problem), result.err(), "{key}");
    result
}

fn secret() -> StoredValue {
    StoredValue::Secret {
        reference: SecretRef {
            id: SecretId::new("secret").unwrap(),
            backend: SecretBackendKind::OsKeychain,
            store: None,
        },
    }
}

// Variables and config folders

#[test]
fn builtin_drivers_refuse_the_variables_that_the_app_manages() {
    let drivers = drivers(&[]);
    let account = "codex_0123456789abcdef";
    let on = |instance, name| variable(instance, name, &drivers);
    // Fields, and the variables they reserve.
    assert_eq!(on("cursor", "CURSOR_API_KEY"), MANAGED);
    let reserved = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";
    assert_eq!(on("claude", reserved), MANAGED);
    assert_eq!(on(ACCOUNT, reserved), MANAGED);
    assert_eq!(on("codex", reserved), Ok(()));
    assert_eq!(on("codex", "CURSOR_API_KEY"), Ok(()));
    // What the profile refuses.
    for instance in BUILTINS {
        for name in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"] {
            assert_eq!(on(instance, name), MANAGED, "{instance} {name}");
        }
        assert_eq!(on(instance, "MY_VARIABLE"), Ok(()), "{instance}");
    }
    // Each driver's own config folder variable.
    for (instance, name) in [
        ("claude", "CLAUDE_CONFIG_DIR"),
        (ACCOUNT, "CLAUDE_CONFIG_DIR"),
        ("codex", "CODEX_HOME"),
        ("cursor", "CURSOR_CONFIG_DIR"),
        ("opencode", "OPENCODE_CONFIG_DIR"),
        ("pi", "PI_CODING_AGENT_DIR"),
    ] {
        assert_eq!(on(instance, name), MANAGED, "{instance} {name}");
    }
    assert_eq!(on("codex", "CLAUDE_CONFIG_DIR"), Ok(()));
    // Where logins are kept, but only for extra accounts.
    assert_eq!(on(account, "CODEX_SQLITE_HOME"), MANAGED);
    assert_eq!(on("codex", "CODEX_SQLITE_HOME"), Ok(()));
    // Keys are allowed, and Antigravity has no field for this one.
    for (instance, name) in [
        ("antigravity", "GEMINI_API_KEY"),
        ("codex", "OPENAI_API_KEY"),
        (account, "OPENAI_API_KEY"),
    ] {
        assert_eq!(on(instance, name), Ok(()), "{instance} {name}");
    }
}

/// A driver with a different variable for each rule.
fn robot() -> Driver {
    let profile = TestProfile {
        config_dir: Some("ROBOT_CONFIG"),
        login_storage: &["ROBOT_LOGIN"],
        refused: &["ROBOT_REFUSED", "KEY=private"],
        ..TestProfile::full("robot")
    };
    let in_variable = FieldTarget::environment("ROBOT_FIELD");
    let in_argument = FieldTarget::argument("--limit");
    profile
        .driver()
        .with_field(FieldDescriptor::text("one", "One", in_variable))
        .with_field(
            FieldDescriptor::text("two", "Two", in_argument).reserving_env(["ROBOT_RESERVED"]),
        )
}

#[test]
fn every_variable_rule_covers_host_drivers() {
    let mut drivers = drivers(&[]);
    drivers.register(robot()).unwrap();
    let account = "robot_0123456789abcdef";
    for instance in ["robot", account] {
        let on = |name| variable(instance, name, &drivers);
        for name in [
            "ROBOT_FIELD",
            "ROBOT_RESERVED",
            "ROBOT_REFUSED",
            // Its profile doesn't refuse this one itself.
            "ROBOT_CONFIG",
        ] {
            assert_eq!(on(name), MANAGED, "{instance} {name}");
        }
        for name in ["OTHER", "ROBOT", "ROBOT_FIELD2"] {
            assert_eq!(on(name), Ok(()), "{instance} {name}");
        }
        let login = on("ROBOT_LOGIN");
        let expected = if instance == account { MANAGED } else { Ok(()) };
        assert_eq!(login, expected, "{instance}");
        // As in launches, only Windows ignores case.
        let by_case = on("Robot_Field");
        let expected = if cfg!(windows) { MANAGED } else { Ok(()) };
        assert_eq!(by_case, expected);
    }
}

#[test]
fn a_config_folder_needs_a_driver_that_can_use_one() {
    let drivers = drivers(&["plain"]);
    for (driver, supported) in [
        ("antigravity", false),
        ("plain", false),
        ("claude", true),
        ("codex", true),
        ("cursor", true),
        ("opencode", true),
        ("pi", true),
    ] {
        let mut config = AgentInstanceConfig::new(driver);
        assert_eq!(config.check_config_dir(&drivers), Ok(()), "{driver}");
        assert_eq!(config.driver_problems(&id(driver), &drivers), []);
        config.config_dir = Some(folder("chosen"));
        load_with(&id(driver), &config, &drivers);
        let problem = DriverProblem::NoConfigDir;
        let (result, problems) = match supported {
            true => (Ok(()), vec![]),
            false => (Err(problem), vec![(DriverSetting::ConfigDir, problem)]),
        };
        assert_eq!(config.check_config_dir(&drivers), result, "{driver}");
        let listed = config.driver_problems(&id(driver), &drivers);
        assert_eq!(listed, problems, "{driver}");
    }
}

// Fields

#[test]
fn a_known_field_needs_a_value_that_it_accepts() {
    let drivers = drivers(&[]);
    let key = "auto_compact_window";
    let on = |instance, value| field(instance, key, value, &drivers);
    for instance in ["claude", ACCOUNT] {
        for value in ["100000", "1000000", "654321"] {
            let result = on(instance, StoredValue::plain(value));
            assert_eq!(result, Ok(()), "{value}");
        }
        for value in [
            json!("99999"),
            json!("1000001"),
            json!(""),
            json!("0100000"),
            json!(300_000),
            json!(true),
            json!(null),
        ] {
            let result = on(instance, StoredValue::plain(value.clone()));
            assert_eq!(result, Err(DriverProblem::NotAccepted), "{value}");
        }
        let result = on(instance, secret());
        assert_eq!(result, Err(DriverProblem::NotSecret));
    }
    // Other drivers don't have this field, so they know nothing about it.
    for value in [StoredValue::plain("1"), secret()] {
        assert_eq!(on("codex", value.clone()), Ok(()));
        assert_eq!(on("robot", value), Ok(()));
    }
    let unset = AgentInstanceConfig::new("claude");
    assert_eq!(unset.check_field(key, &drivers), Ok(()));
}

#[test]
fn a_secret_field_never_has_plain_text() {
    let drivers = drivers(&[]);
    let on = |value| field("cursor", "api_key", value, &drivers);
    assert_eq!(on(secret()), Ok(()));
    for value in [
        json!("text"),
        json!(""),
        json!(null),
        json!({ "kind": "secret" }),
    ] {
        let result = on(StoredValue::plain(value));
        assert_eq!(result, Err(DriverProblem::PlainSecret));
    }
}

// App sessions

#[test]
fn roles_need_an_instance_that_can_run_app_sessions() {
    let mut drivers = drivers(&["plain"]);
    let robot = TestProfile::full("robot").driver();
    drivers.register(robot).unwrap();
    for (driver, runs) in [
        ("antigravity", true),
        ("claude", true),
        ("codex", true),
        ("opencode", true),
        ("pi", true),
        ("robot", true),
        ("cursor", false),
        ("plain", false),
        // Nothing is known about an unknown driver.
        ("unknown", true),
    ] {
        let config = AgentInstanceConfig::new(driver);
        let mut settings = load_with(&id(driver), &config, &drivers);
        settings.roles.insert(role("writer"), id(driver));
        assert_eq!(settings.check(), Ok(()), "{driver}");
        let expected = match runs {
            true => Ok(()),
            false => Err(DriverProblem::NoAppSessions),
        };
        let result = config.check_app_sessions(&drivers);
        assert_eq!(result, expected, "{driver}");
        // Terminals still work, so this isn't a problem with the instance itself.
        assert_eq!(config.driver_problems(&id(driver), &drivers), []);
    }
}

// All of them together

#[test]
fn nothing_is_known_about_an_unknown_drivers_rules() {
    let drivers = drivers(&[]);
    for on in ["robot", "robot_0123456789abcdef"] {
        for name in ["HOME", "ROBOT_LOGIN", "CODEX_HOME"] {
            assert_eq!(variable(on, name, &drivers), Ok(()), "{on} {name}");
        }
        let config = instance(on);
        assert_eq!(config.check_config_dir(&drivers), Ok(()));
        assert_eq!(config.check_app_sessions(&drivers), Ok(()));
        assert_eq!(config.driver_problems(&id(on), &drivers), []);
    }
}

/// `robot` as a new release knows it. It's only for terminals, and has no config folder.
fn strict_robot() -> Driver {
    let key = FieldTarget::environment("ROBOT_KEY");
    let limit = FieldTarget::argument("--limit");
    TestProfile::new("robot")
        .driver()
        .with_field(FieldDescriptor::password("key", "Key", key))
        .with_field(FieldDescriptor::integer("limit", "Limit", limit, 1, 10))
}

#[test]
fn registering_an_unknown_driver_never_locks_and_each_problem_can_be_fixed_alone() {
    let mut document = new_document(BUILTINS.into_iter().chain(["robot"]));
    document["roles"]["writer"] = json!("robot");
    let robot = &mut document["instances"]["robot"];
    robot["config_dir"] = json!(folder("private-folder"));
    let plain = |value: Value| json!({ "kind": "plain", "value": value });
    robot["environment"] = json!([
        { "name": "FINE", "value": plain(json!("private-value")) },
        { "name": "ROBOT_KEY", "value": plain(json!("private-value")) },
    ]);
    robot["driver_fields"] = json!({
        "key": plain(json!("private-value")),
        "limit": plain(json!("11")),
        "unknown": plain(json!({ "private-value": 1 })),
    });
    let repository = MemoryRepository::with_row(4, document.to_string());
    let (_, before) = ready(&store(&repository));
    let robot = id("robot");
    let problems = |settings: &AgentSettings, drivers: &DriverRegistry| {
        settings.instances[&robot].driver_problems(&robot, drivers)
    };
    assert_eq!(problems(&before, &drivers(&[])), []);

    let mut drivers = drivers(&[]);
    drivers.register(strict_robot()).unwrap();
    let store = SettingsStore::new(host(drivers.clone()), repository.clone());
    let (mut settings, added) = ready_with_added(&store);
    assert_eq!(settings, before);
    let mut expected = vec![
        (DriverSetting::ConfigDir, DriverProblem::NoConfigDir),
        (
            DriverSetting::Variable("ROBOT_KEY".into()),
            DriverProblem::ManagedVariable,
        ),
        (
            DriverSetting::Field("key".into()),
            DriverProblem::PlainSecret,
        ),
        (
            DriverSetting::Field("limit".into()),
            DriverProblem::NotAccepted,
        ),
    ];
    let found = problems(&settings, &drivers);
    assert_eq!(found, expected);
    for (setting, problem) in &found {
        let shown = format!("{setting} {setting:?} {problem} {problem:?}");
        assert!(!shown.contains("private"), "{shown}");
    }
    let runs = settings.instances[&robot].check_app_sessions(&drivers);
    assert_eq!(runs, Err(DriverProblem::NoAppSessions));

    // Fixing each one can be saved, even while there are others. So can another change.
    let fixes: [fn(&mut AgentInstanceConfig); 4] = [
        |robot| robot.config_dir = None,
        |robot| robot.environment.truncate(1),
        |robot| drop(robot.driver_fields.insert("key".into(), secret())),
        |robot| drop(robot.driver_fields.remove("limit")),
    ];
    for fix in fixes {
        let codex = settings.instances.get_mut(&id("codex")).unwrap();
        codex.enabled = !codex.enabled;
        assert!(store.json_to_save(&settings, &added).is_ok());
        fix(settings.instances.get_mut(&robot).unwrap());
        assert!(store.json_to_save(&settings, &added).is_ok());
        expected.remove(0);
        assert_eq!(problems(&settings, &drivers), expected);
    }
    // Unknown fields and other variables are never a problem.
    let robot = &settings.instances[&robot];
    assert!(robot.driver_fields.contains_key("unknown"));
    assert_eq!(robot.environment[0].name, "FINE");
}

#[test]
fn problems_never_name_a_variable_that_is_not_valid() {
    let mut drivers = drivers(&[]);
    drivers.register(robot()).unwrap();
    let mut config = AgentInstanceConfig::new("robot");
    let value = StoredValue::plain("private-value");
    config.environment = vec![
        // The profile refuses this one, but `check` does too.
        NamedValue::new("KEY=private", value.clone()),
        NamedValue::new("ROBOT_REFUSED", value),
    ];
    let problems = config.driver_problems(&id("robot"), &drivers);
    let setting = DriverSetting::Variable("ROBOT_REFUSED".into());
    let expected = [(setting, DriverProblem::ManagedVariable)];
    assert_eq!(problems, expected);
    let result = config.check_variable(&id("robot"), "KEY=private", &drivers);
    assert_eq!(result, MANAGED);
    let mut settings = AgentSettings::new(&drivers);
    settings.instances.insert(id("robot"), config);
    assert!(settings.check().is_err());
}
