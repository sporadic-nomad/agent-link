//! Rules for changes and launches. Loads never use them, because their lists can grow.

use agent_link_config::{Driver, FieldDescriptor, FieldTarget};

use super::*;

const MANAGED: Result<(), SettingsProblem> = Err(SettingsProblem::ManagedVariable);

/// The result for one variable of a new instance with this ID. A document that has the
/// variable must still load, unless `locks` is set.
#[track_caller]
fn variable(
    instance: &str,
    driver: &str,
    name: &str,
    drivers: &DriverRegistry,
    locks: bool,
) -> Result<(), SettingsProblem> {
    let instance = id(instance);
    let mut config = AgentInstanceConfig::new(driver);
    config.config_dir = Some(folder("account"));
    let value = StoredValue::plain("value");
    config.environment = vec![NamedValue::new(name, value)];
    let result = config.check_variable(&instance, name, drivers);
    let mut settings = AgentSettings::new(drivers);
    settings.instances.insert(instance, config);
    assert_eq!(settings.check(drivers).is_err(), locks, "{name}");
    let json = serde_json::to_string(&settings).unwrap();
    let repository = MemoryRepository::with_row(1, json);
    let loaded = SettingsStore::new(host(drivers.clone()), repository).load();
    let is_locked = matches!(loaded, Ok(LoadedSettings::Locked(_)));
    assert_eq!(is_locked, locks, "{name}");
    result
}

#[test]
fn builtin_drivers_refuse_the_variables_that_the_app_manages() {
    let drivers = drivers(&[]);
    let account = "codex_0123456789abcdef";
    let on = |instance, name| {
        let driver = instance_driver(instance);
        variable(instance, driver, name, &drivers, false)
    };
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
    // The config folder variable is also refused when settings load.
    let name = "CODEX_HOME";
    let result = variable("codex", "codex", name, &drivers, true);
    assert_eq!(result, MANAGED);
}

fn instance_driver(instance: &str) -> &str {
    instance.split('_').next().unwrap()
}

/// A driver with a different variable for each rule.
fn robot() -> Driver {
    let profile = TestProfile {
        config_dir: Some("ROBOT_CONFIG"),
        login_storage: &["ROBOT_LOGIN"],
        refused: &["ROBOT_REFUSED"],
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
fn every_rule_covers_host_drivers() {
    let mut drivers = drivers(&[]);
    drivers.register(robot()).unwrap();
    let account = "robot_0123456789abcdef";
    for instance in ["robot", account] {
        let on = |name| variable(instance, "robot", name, &drivers, false);
        for name in ["ROBOT_FIELD", "ROBOT_RESERVED", "ROBOT_REFUSED"] {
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
        // Its profile doesn't refuse this one itself.
        let config = variable(instance, "robot", "ROBOT_CONFIG", &drivers, true);
        assert_eq!(config, MANAGED);
    }
}

#[test]
fn nothing_is_known_about_an_unknown_drivers_rules() {
    let drivers = drivers(&[]);
    for instance in ["robot", "robot_0123456789abcdef"] {
        for name in ["HOME", "ROBOT_LOGIN", "CODEX_HOME"] {
            let result = variable(instance, "robot", name, &drivers, false);
            assert_eq!(result, Ok(()), "{instance} {name}");
        }
    }
    let mut config = AgentInstanceConfig::new("robot");
    config.config_dir = Some(folder("robot"));
    assert_eq!(config.check_config_dir(&drivers), Ok(()));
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
        config.config_dir = Some(folder("chosen"));
        let expected = match supported {
            true => Ok(()),
            false => Err(SettingsProblem::NoConfigDir),
        };
        assert_eq!(config.check_config_dir(&drivers), expected, "{driver}");
        // It never locks settings.
        let mut settings = AgentSettings::new(&drivers);
        settings.instances.insert(id(driver), config);
        assert_eq!(settings.check(&drivers), Ok(()), "{driver}");
    }
}
