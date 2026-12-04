//! What a document can hold. Each case is checked directly, and by loading it.

use agent_link::agent::DirectLaunchBuilder;
use agent_link_config::{
    MAX_ENVIRONMENT, MAX_MCP_SERVERS, MAX_VALUE_BYTES, MAX_VALUE_DEPTH, McpServerConfig,
    McpServerId, McpTransport, ModelChoice,
};

use super::*;

/// A valid document with every kind of value.
fn settings() -> AgentSettings {
    serde_json::from_value(full_document()).unwrap()
}

/// Checks `settings` directly and by loading it, which must agree. A document that breaks a
/// rule is locked, and never saved. **The registered drivers make no difference.**
#[track_caller]
fn check(settings: &AgentSettings) -> Result<(), Problem> {
    let result = settings.check();
    let json = serde_json::to_string(settings).unwrap();
    for drivers in [drivers(&[]), drivers(&["robot", "gone", "other"])] {
        let repository = MemoryRepository::with_row(1, json.clone());
        let store = SettingsStore::new(host(drivers), repository.clone());
        match store.load().unwrap() {
            LoadedSettings::Ready { .. } => assert_eq!(result, Ok(())),
            LoadedSettings::Locked(locked) => {
                assert_eq!(locked.reason, LockReason::Invalid);
                assert!(result.is_err(), "only a load refuses this");
            }
        }
        assert_eq!(repository.writes(), []);
    }
    result.map_err(|error| {
        assert!(!error.to_string().is_empty());
        (error.place, error.problem)
    })
}

type Problem = (SettingsPlace, SettingsProblem);

/// The result after `change` is made to a valid document.
#[track_caller]
fn after(change: impl FnOnce(&mut AgentSettings)) -> Result<(), Problem> {
    let mut settings = settings();
    change(&mut settings);
    check(&settings)
}

/// The result after `change` is made to one valid instance.
#[track_caller]
fn after_instance(
    instance: &str,
    change: impl FnOnce(&mut AgentInstanceConfig),
) -> Result<(), Problem> {
    after(|settings| change(settings.instances.get_mut(&id(instance)).unwrap()))
}

fn in_instance(
    instance: &str,
    field: &'static str,
    problem: SettingsProblem,
) -> Result<(), Problem> {
    let id = id(instance);
    Err((SettingsPlace::Instance { id, field }, problem))
}

fn in_server(server: &str, field: &'static str, problem: SettingsProblem) -> Result<(), Problem> {
    let id = server_id(server);
    Err((SettingsPlace::McpServer { id, field }, problem))
}

fn server_id(id: &str) -> McpServerId {
    McpServerId::new(id).unwrap()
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

/// An instance with a config folder of its own, as extra accounts need.
fn account(driver: &str, name: &str) -> AgentInstanceConfig {
    let mut account = AgentInstanceConfig::new(driver);
    account.config_dir = Some(folder(name));
    account
}

/// Text at the size limit, counted in bytes. Each `é` has two.
fn longest() -> String {
    let text = "é".repeat(MAX_VALUE_BYTES / 2);
    assert_eq!(text.len(), MAX_VALUE_BYTES);
    text
}

#[test]
fn the_limits_are_the_agreed_ones() {
    assert_eq!(MAX_VALUE_BYTES, 32 * 1024);
    assert_eq!(MAX_ENVIRONMENT, 100);
    assert_eq!(MAX_INSTANCES, 100);
    assert_eq!(MAX_MCP_SERVERS, 64);
    assert_eq!(MAX_DOCUMENT_BYTES, 1024 * 1024);
    assert_eq!(check(&settings()), Ok(()));
    let defaults = AgentSettings::new(&drivers(&[]));
    assert_eq!(check(&defaults), Ok(()));
}

#[test]
fn only_the_current_version_can_be_saved() {
    for version in [0, SCHEMA_VERSION + 1] {
        let mut settings = settings();
        settings.schema_version = version;
        let error = settings.check().unwrap_err();
        assert_eq!(error.place, SettingsPlace::Document);
        assert_eq!(error.problem, SettingsProblem::SchemaVersion);
    }
}

// IDs and roles

#[test]
fn an_instance_id_is_its_drivers_id_or_an_accounts() {
    let add = |instance: &str, driver: &str| {
        after(|settings| {
            settings
                .instances
                .insert(id(instance), account(driver, "new"));
        })
    };
    let longest = "a".repeat(47);
    let longest_account = format!("{longest}_0123456789abcdef");
    for (instance, driver) in [
        ("pi_0123456789abcdef", "pi"),
        ("other", "other"),
        ("other_0123456789abcdef", "other"),
        // A driver's ID can look like an account's.
        ("other_0123456789abcdef", "other_0123456789abcdef"),
        ("a-b_c_0123456789abcdef", "a-b_c"),
        (&longest, &longest),
        (&longest_account, &longest),
    ] {
        assert_eq!(add(instance, driver), Ok(()), "{instance} {driver}");
    }
    for (instance, driver) in [
        ("pi", "codex"),
        ("pi2", "pi"),
        ("pi_work", "pi"),
        ("pi_0123456789abcde", "pi"),
        ("pi_0123456789abcdef0", "pi"),
        ("pi_0123456789abcdeg", "pi"),
        ("pi-0123456789abcdef", "pi"),
        ("pi0123456789abcdef", "pi"),
        ("codex_0123456789abcdef", "pi"),
    ] {
        let problem = SettingsProblem::WrongDriver;
        let expected = in_instance(instance, "driver_id", problem);
        assert_eq!(add(instance, driver), expected, "{instance} {driver}");
    }
    let too_long = "a".repeat(48);
    for driver in ["", "Other", "2other", "other driver", &too_long] {
        let expected = in_instance("other", "driver_id", SettingsProblem::InvalidId);
        assert_eq!(add("other", driver), expected, "{driver}");
    }
    let expected = in_instance(&too_long, "driver_id", SettingsProblem::InvalidId);
    assert_eq!(add(&too_long, &too_long), expected);
}

#[test]
fn roles_need_a_saved_instance() {
    let assign = |name: &'static str, instance: &'static str| {
        after(move |settings| {
            settings.roles.insert(role(name), id(instance));
        })
    };
    for name in ["writer", "role_the_host_does_not_have"] {
        // Everything else about an instance is only checked for changes and launches.
        for instance in ["codex", ACCOUNT, "robot", "cursor"] {
            assert_eq!(assign(name, instance), Ok(()), "{instance}");
        }
        let place = SettingsPlace::Role(role(name));
        let expected = Err((place, SettingsProblem::NoInstance));
        assert_eq!(assign(name, "pi_0123456789abcdef"), expected);
    }
}

// Text and programs

/// Sets one optional text field.
type SetText = fn(&mut AgentInstanceConfig, Option<String>);

#[test]
fn text_fields_are_missing_or_have_text_within_the_limit() {
    let fields: [(&str, SetText); 5] = [
        ("display_name", |it, text| it.display_name = text),
        ("model_choice", |it, text| {
            it.model_choice = text.map(|model| ModelChoice {
                model,
                effort: None,
            });
        }),
        ("model_choice", |it, text| {
            it.model_choice = Some(ModelChoice {
                model: "gpt".into(),
                effort: text,
            });
        }),
        ("extra_args", |it, text| it.extra_args = text),
        ("custom_models", |it, text| {
            it.custom_models = text.into_iter().collect();
        }),
    ];
    for (field, set) in fields {
        let result = |text: Option<&str>| {
            after_instance("codex", |codex| set(codex, text.map(String::from)))
        };
        assert_eq!(result(None), Ok(()), "{field}");
        assert_eq!(result(Some(" some text ")), Ok(()), "{field}");
        assert_eq!(result(Some(&longest())), Ok(()), "{field}");
        let too_long = longest() + "x";
        for (text, problem) in [
            ("", SettingsProblem::Blank),
            (" \n", SettingsProblem::Blank),
            ("a\0b", SettingsProblem::Nul),
            ("\0", SettingsProblem::Nul),
            (&too_long, SettingsProblem::TooLarge),
        ] {
            let expected = in_instance("codex", field, problem);
            assert_eq!(result(Some(text)), expected, "{field} {problem:?}");
        }
    }
    let result = after_instance("codex", |codex| {
        codex.custom_models = vec!["a".into(), "b".into(), "a".into()];
    });
    let expected = in_instance("codex", "custom_models", SettingsProblem::Duplicate);
    assert_eq!(result, expected);
}

#[test]
fn colors_are_six_hex_digits() {
    let result =
        |color: &str| after_instance("codex", |codex| codex.accent_color = Some(color.into()));
    for color in ["#000000", "#abcdef", "#ABCDEF", "#12aB9f"] {
        assert_eq!(result(color), Ok(()), "{color}");
    }
    for color in [
        "", "#", "000000", "#00000", "#0000000", "#00000g", "#fff", " #000000", "#000000 ",
        "#00000é", "red", "url(x)", "#0000\0",
    ] {
        let expected = in_instance("codex", "accent_color", SettingsProblem::InvalidColor);
        assert_eq!(result(color), expected, "{color:?}");
    }
}

#[test]
fn a_program_is_one_name_or_an_absolute_path_without_arguments() {
    let result =
        |program: &str| after_instance("codex", |codex| codex.program = Some(program.into()));
    let absolute = folder("my agent");
    let longest_path = folder(&"x".repeat(MAX_VALUE_BYTES - folder("").len()));
    for program in [
        "codex",
        "codex.exe",
        "my-agent_2",
        "~agent",
        "é",
        &absolute,
        &longest_path,
    ] {
        assert_eq!(result(program), Ok(()), "{program}");
        // Launches in `agent-link` must accept it too.
        let profile = TestProfile::full("robot");
        let builder = DirectLaunchBuilder::new(&profile, std::path::Path::new("."));
        let launch = builder.with_launcher_override(program).build();
        assert!(launch.is_ok(), "{program}");
    }
    let too_long = longest() + "x";
    for (program, problem) in [
        ("", SettingsProblem::Blank),
        (" ", SettingsProblem::Blank),
        ("a\0", SettingsProblem::Nul),
        (&too_long, SettingsProblem::TooLarge),
    ] {
        let expected = in_instance("codex", "program", problem);
        assert_eq!(result(program), expected, "{problem:?}");
    }
    for program in [
        "codex --model x",
        "codex exec",
        "codex\u{a0}exec",
        "codex\texec",
        " codex",
        "codex ",
        "codex\n",
        "-codex",
        "--help",
        ".",
        "..",
        "./codex",
        "../codex",
        "bin/codex",
        "codex/",
        "codex/.",
        "~/bin/codex",
        "/",
        "\u{1b}codex",
    ] {
        let expected = in_instance("codex", "program", SettingsProblem::InvalidProgram);
        assert_eq!(result(program), expected, "{program:?}");
    }
    let expected = in_instance("codex", "program", SettingsProblem::InvalidProgram);
    assert_eq!(result(&format!("{absolute}\n")), expected);
}

#[test]
fn config_folders_are_absolute_and_accounts_need_one() {
    for instance in ["codex", ACCOUNT] {
        let result = |dir: &str| after_instance(instance, |it| it.config_dir = Some(dir.into()));
        assert_eq!(result(&folder("other folder")), Ok(()));
        let too_long = folder(&"x".repeat(MAX_VALUE_BYTES));
        for (dir, problem) in [
            ("", SettingsProblem::Blank),
            ("a\0", SettingsProblem::Nul),
            (&too_long, SettingsProblem::TooLarge),
            ("folder", SettingsProblem::InvalidFolder),
            ("./folder", SettingsProblem::InvalidFolder),
            ("~", SettingsProblem::InvalidFolder),
            ("~/folder", SettingsProblem::InvalidFolder),
            ("/", SettingsProblem::InvalidFolder),
        ] {
            let expected = in_instance(instance, "config_dir", problem);
            assert_eq!(result(dir), expected, "{dir}");
        }
    }
    let without = |instance| after_instance(instance, |it| it.config_dir = None);
    assert_eq!(without("codex"), Ok(()));
    // Accounts of unknown drivers need one too.
    for instance in [ACCOUNT, "gone_fedcba9876543210"] {
        let expected = in_instance(instance, "config_dir", SettingsProblem::Missing);
        assert_eq!(without(instance), expected);
    }
}

#[test]
fn two_instances_of_one_driver_cannot_share_a_config_folder() {
    let shared = folder("shared");
    let same = folder("shared/");
    let other_driver = after(|settings| {
        for instance in ["codex", "claude", "robot"] {
            let instance = settings.instances.get_mut(&id(instance)).unwrap();
            instance.config_dir = Some(shared.clone());
        }
    });
    assert_eq!(other_driver, Ok(()));
    for (first, second, driver) in [
        ("claude", ACCOUNT, "claude"),
        ("pi_0000000000000000", "pi_0000000000000001", "pi"),
        ("gone_0000000000000000", "gone_fedcba9876543210", "gone"),
    ] {
        let result = after(|settings| {
            for (instance, dir) in [(first, &shared), (second, &same)] {
                let mut config = AgentInstanceConfig::new(driver);
                config.config_dir = Some(dir.clone());
                settings.instances.insert(id(instance), config);
            }
        });
        let expected = in_instance(second, "config_dir", SettingsProblem::SharedFolder);
        assert_eq!(result, expected, "{driver}");
    }
}

// Environment

#[track_caller]
fn after_env(instance: &str, entries: Vec<NamedValue>) -> Result<(), Problem> {
    after_instance(instance, |it| it.environment = entries)
}

fn variable(name: &str) -> NamedValue {
    NamedValue::new(name, StoredValue::plain("value"))
}

#[test]
fn environment_names_are_valid_and_unique() {
    for name in ["A", "_", "_a1", "lower_Case9", "CODEX_HOME_2", "HOME2"] {
        assert_eq!(after_env("codex", vec![variable(name)]), Ok(()), "{name}");
    }
    let longest = "A".repeat(MAX_VALUE_BYTES);
    assert_eq!(after_env("codex", vec![variable(&longest)]), Ok(()));
    let expected = |problem| in_instance("codex", "environment", problem);
    for name in [
        "", "1A", "A-B", "A B", " A", "A ", "A=B", "A.B", "É", "A\n", "A\0",
    ] {
        let result = after_env("codex", vec![variable("OK"), variable(name)]);
        assert_eq!(result, expected(SettingsProblem::InvalidName), "{name:?}");
    }
    let too_long = after_env("codex", vec![variable(&(longest + "A"))]);
    assert_eq!(too_long, expected(SettingsProblem::TooLarge));

    let twice = vec![variable("A"), variable("B"), variable("A")];
    let problem = SettingsProblem::Duplicate;
    assert_eq!(after_env("codex", twice), expected(problem));
    // As in launches, only Windows ignores case.
    let by_case = after_env(
        "codex",
        vec![variable("http_proxy"), variable("HTTP_PROXY")],
    );
    let on_windows = cfg!(windows);
    let duplicate = if on_windows {
        expected(problem)
    } else {
        Ok(())
    };
    assert_eq!(by_case, duplicate);

    // Whether the app manages a variable never locks settings.
    for (instance, name) in [
        ("claude", "CLAUDE_CONFIG_DIR"),
        (ACCOUNT, "CLAUDE_CONFIG_DIR"),
        ("codex", "CODEX_HOME"),
        ("robot", "CODEX_HOME"),
        ("cursor", "CURSOR_API_KEY"),
    ] {
        let result = after_env(instance, vec![variable(name)]);
        assert_eq!(result, Ok(()), "{instance}");
    }
}

#[test]
fn saved_names_that_shells_cannot_keep_never_lock_settings() {
    for name in ["UID", "PPID", "RANDOM", "SECONDS", "LINENO", "SHLVL"] {
        assert!(agent_link::final_env::check_name(name).is_err(), "{name}");
        assert_eq!(after_env("codex", vec![variable(name)]), Ok(()), "{name}");
    }
}

#[test]
fn environment_values_are_text_within_the_limit_or_secrets() {
    let result = |value| after_env("codex", vec![NamedValue::new("NAME", value)]);
    for text in ["", " ", "two\nlines", "a\r\tb", &longest()] {
        assert_eq!(result(StoredValue::plain(text)), Ok(()));
    }
    assert_eq!(result(secret()), Ok(()));
    let expected = |problem| in_instance("codex", "environment", problem);
    for value in [json!(1), json!(true), json!(null), json!(["a"]), json!({})] {
        let problem = SettingsProblem::NotText;
        let value = StoredValue::Plain { value };
        assert_eq!(result(value.clone()), expected(problem), "{value:?}");
    }
    let nul = result(StoredValue::plain("a\0b"));
    assert_eq!(nul, expected(SettingsProblem::Nul));
    let too_long = result(StoredValue::plain(longest() + "x"));
    assert_eq!(too_long, expected(SettingsProblem::TooLarge));
}

// Driver fields

#[track_caller]
fn after_field(instance: &str, key: &str, value: StoredValue) -> Result<(), Problem> {
    after_instance(instance, |it| {
        it.driver_fields.insert(key.into(), value);
    })
}

#[test]
fn known_fields_follow_the_same_rules_as_unknown_ones() {
    let too_long = longest() + "x";
    for (instance, key) in [
        ("claude", "auto_compact_window"),
        (ACCOUNT, "auto_compact_window"),
        ("cursor", "api_key"),
    ] {
        let result = |value| after_field(instance, key, value);
        // Whether the driver accepts a value never locks settings.
        for value in [json!("text"), json!(""), json!(1), json!(null), json!([{}])] {
            assert_eq!(result(StoredValue::plain(value)), Ok(()), "{instance}");
        }
        assert_eq!(result(secret()), Ok(()), "{instance}");
        for (value, problem) in [
            (json!("a\0"), SettingsProblem::Nul),
            (json!(too_long), SettingsProblem::TooLarge),
            (
                nested(MAX_VALUE_DEPTH + 1, |inner| json!([inner])),
                SettingsProblem::TooDeep,
            ),
        ] {
            let expected = in_instance(instance, "driver_fields", problem);
            assert_eq!(result(StoredValue::plain(value)), expected, "{instance}");
        }
    }
}

#[test]
fn unknown_fields_can_hold_any_json_within_the_limit() {
    // Two brackets and two quotes.
    let in_list = |size: usize| json!(["x".repeat(size - 4)]);
    for (instance, key) in [("robot", "any"), ("codex", "any"), ("claude", "any")] {
        let result = |value| after_field(instance, key, StoredValue::Plain { value });
        for value in [
            json!(""),
            json!(longest()),
            in_list(MAX_VALUE_BYTES),
            json!({ "a": [1.5, null, { "b": false }] }),
        ] {
            assert_eq!(result(value), Ok(()), "{instance}");
        }
        assert_eq!(after_field(instance, key, secret()), Ok(()));
        for (value, problem) in [
            (json!(longest() + "x"), SettingsProblem::TooLarge),
            (in_list(MAX_VALUE_BYTES + 1), SettingsProblem::TooLarge),
            (json!("a\0"), SettingsProblem::Nul),
            (json!([{ "a": ["b\0"] }]), SettingsProblem::Nul),
            (json!({ "a": { "b\0": 1 } }), SettingsProblem::Nul),
        ] {
            let expected = in_instance(instance, "driver_fields", problem);
            assert_eq!(result(value), expected, "{instance} {problem:?}");
        }
    }
    for key in ["", "Key", "a key", "a\0", &"k".repeat(65)] {
        for instance in ["robot", "claude"] {
            let result = after_field(instance, key, StoredValue::plain("text"));
            let problem = SettingsProblem::InvalidId;
            let expected = in_instance(instance, "driver_fields", problem);
            assert_eq!(result, expected, "{key:?}");
        }
    }
    let longest_key = "k".repeat(64);
    let result = after_field("robot", &longest_key, StoredValue::plain("text"));
    assert_eq!(result, Ok(()));
}

/// JSON where `depth` lists or objects are inside each other.
fn nested(depth: usize, wrap: fn(Value) -> Value) -> Value {
    (0..depth).fold(json!(1), |inner, _| wrap(inner))
}

#[test]
fn unknown_fields_can_be_100_levels_deep() {
    assert_eq!(MAX_VALUE_DEPTH, 100);
    let in_list: fn(Value) -> Value = |inner| json!([0, inner]);
    let in_object: fn(Value) -> Value = |inner| json!({ "a": 0, "b": inner });
    for wrap in [in_list, in_object] {
        let result = |depth| {
            let value = nested(depth, wrap);
            after_field("codex", "any", StoredValue::Plain { value })
        };
        assert_eq!(result(MAX_VALUE_DEPTH), Ok(()));
        let problem = SettingsProblem::TooDeep;
        let expected = in_instance("codex", "driver_fields", problem);
        assert_eq!(result(MAX_VALUE_DEPTH + 1), expected);
    }
}

#[test]
fn checking_a_value_that_is_much_too_deep_never_overflows_the_stack() {
    let value = nested(100_000, |inner| Value::Array(vec![inner]));
    let mut settings = AgentSettings::new(&drivers(&[]));
    let codex = settings.instances.get_mut(&id("codex")).unwrap();
    let value = StoredValue::Plain { value };
    codex.driver_fields.insert("any".into(), value);
    let problem = settings.check().unwrap_err().problem;
    // Here, an instance is also left out of the text.
    let store = store_with(&MemoryRepository::empty(), &["newcomer"]);
    let newcomer = AgentInstanceConfig::new("newcomer");
    settings.instances.insert(id("newcomer"), newcomer);
    let added = BTreeSet::from([id("newcomer")]);
    let error = store.json_to_save(&settings, &added).unwrap_err();
    // Dropping it would overflow the stack too, whatever this crate does.
    std::mem::forget(settings);
    assert_eq!(problem, SettingsProblem::TooDeep);
    assert_eq!(error.problem, SettingsProblem::TooDeep);
}

// Counts and size

#[test]
fn an_instance_can_have_100_environment_entries() {
    let entries = |count| (0..count).map(|n| variable(&format!("V{n}"))).collect();
    for instance in ["codex", "robot"] {
        assert_eq!(after_env(instance, entries(MAX_ENVIRONMENT)), Ok(()));
        let result = after_env(instance, entries(MAX_ENVIRONMENT + 1));
        let problem = SettingsProblem::TooMany;
        assert_eq!(result, in_instance(instance, "environment", problem));
    }
}

#[test]
fn there_can_be_100_instances_and_64_servers() {
    let instances = |count| {
        after(|settings| {
            for n in settings.instances.len()..count {
                let name = format!("codex_{n:016x}");
                let account = account("codex", &name);
                settings.instances.insert(id(&name), account);
            }
            assert_eq!(settings.instances.len(), count);
        })
    };
    let servers = |count| {
        after(|settings| {
            let server = settings.mcp_servers[&server_id("files")].clone();
            for n in settings.mcp_servers.len()..count {
                let id = server_id(&format!("server{n}"));
                // Agents tell them apart by name.
                let mut server = server.clone();
                server.display_name = format!("server{n}");
                settings.mcp_servers.insert(id, server);
            }
            assert_eq!(settings.mcp_servers.len(), count);
        })
    };
    assert_eq!(instances(MAX_INSTANCES), Ok(()));
    assert_eq!(servers(MAX_MCP_SERVERS), Ok(()));
    let expected = Err((SettingsPlace::Document, SettingsProblem::TooMany));
    assert_eq!(instances(MAX_INSTANCES + 1), expected);
    assert_eq!(servers(MAX_MCP_SERVERS + 1), expected);
}

#[test]
fn the_whole_document_has_a_size_limit() {
    // Each value is within its own limit, and the last one sets the exact size.
    let sized = |size: usize| {
        let mut settings = settings();
        let robot = settings.instances.get_mut(&id("robot")).unwrap();
        for n in 0..41 {
            let value = StoredValue::plain("x".repeat(25_000));
            robot
                .environment
                .push(NamedValue::new(format!("V{n}"), value));
        }
        robot.environment.push(variable("LAST"));
        let length = serde_json::to_string(&settings).unwrap().len();
        let value = StoredValue::plain("x".repeat(size - length + "value".len()));
        let robot = settings.instances.get_mut(&id("robot")).unwrap();
        robot.environment.last_mut().unwrap().value = value;
        assert_eq!(serde_json::to_string(&settings).unwrap().len(), size);
        settings
    };
    assert_eq!(check(&sized(MAX_DOCUMENT_BYTES)), Ok(()));
    let expected = Err((SettingsPlace::Document, SettingsProblem::TooLarge));
    assert_eq!(check(&sized(MAX_DOCUMENT_BYTES + 1)), expected);
}

// MCP servers. The document's own rules come first, then `agent-link`'s limits for all
// servers together. One agent's own rules never make a document invalid.

#[track_caller]
fn after_server(server: &str, change: impl FnOnce(&mut McpServerConfig)) -> Result<(), Problem> {
    after(|settings| change(settings.mcp_servers.get_mut(&server_id(server)).unwrap()))
}

#[track_caller]
fn after_stdio(
    change: impl FnOnce(&mut String, &mut Vec<String>, &mut Vec<NamedValue>),
) -> Result<(), Problem> {
    after_server("files", |server| match &mut server.transport {
        McpTransport::Stdio {
            executable,
            args,
            environment,
        } => change(executable, args, environment),
        McpTransport::Http { .. } => panic!("not a stdio server"),
    })
}

#[track_caller]
fn after_http(change: impl FnOnce(&mut String, &mut Vec<NamedValue>)) -> Result<(), Problem> {
    after_server("search", |server| match &mut server.transport {
        McpTransport::Http { url, headers } => change(url, headers),
        McpTransport::Stdio { .. } => panic!("not an HTTP server"),
    })
}

#[test]
fn server_text_is_within_the_limit() {
    // The longest of each that `agent-link` also accepts: a name has its own limit, a
    // program is a full path, and an address has a host.
    let padded = |start: &str| start.to_owned() + &"x".repeat(MAX_VALUE_BYTES - start.len());
    let name = "x".repeat(agent_link::tools::MAX_MCP_NAME_BYTES);
    assert_eq!(
        after_server("files", |server| server.display_name = name),
        Ok(())
    );
    let longest_program = padded(if cfg!(windows) { r"C:\" } else { "/" });
    assert_eq!(
        after_stdio(|executable, _, _| *executable = longest_program),
        Ok(())
    );
    let longest_url = padded("https://example.com/");
    assert_eq!(after_http(|url, _| *url = longest_url), Ok(()));
    let too_long = longest() + "x";
    for (text, problem) in [
        (longest().as_str(), None),
        ("", Some(SettingsProblem::Blank)),
        ("a\0", Some(SettingsProblem::Nul)),
        (&too_long, Some(SettingsProblem::TooLarge)),
    ] {
        // The document's own limits come first. Within them, these break `agent-link`'s.
        let expected =
            |server, field, otherwise| in_server(server, field, problem.unwrap_or(otherwise));
        let name = after_server("files", |server| server.display_name = text.into());
        let invalid = SettingsProblem::InvalidServerName;
        assert_eq!(name, expected("files", "display_name", invalid));
        let executable = after_stdio(|executable, _, _| *executable = text.into());
        let invalid = SettingsProblem::InvalidProgram;
        assert_eq!(executable, expected("files", "executable", invalid));
        let url = after_http(|url, _| *url = text.into());
        assert_eq!(url, expected("search", "url", SettingsProblem::InvalidUrl));
        // An argument can be blank.
        let args = after_stdio(|_, args, _| *args = vec!["--ok".into(), text.into()]);
        let problem = problem.filter(|problem| *problem != SettingsProblem::Blank);
        let expected = problem.map_or(Ok(()), |it| in_server("files", "args", it));
        assert_eq!(args, expected);
    }
}

#[test]
fn server_variables_follow_the_usual_rules() {
    let result = |entries| after_stdio(|_, _, environment| *environment = entries);
    let expected = |problem| in_server("files", "environment", problem);
    // No driver manages a server's variables.
    let entries = vec![variable("CODEX_HOME"), NamedValue::new("KEY", secret())];
    assert_eq!(result(entries), Ok(()));
    for (entries, problem) in [
        (vec![variable("A-B")], SettingsProblem::InvalidName),
        (
            vec![variable("A"), variable("A")],
            SettingsProblem::Duplicate,
        ),
        (
            vec![NamedValue::new("A", StoredValue::plain(1))],
            SettingsProblem::NotText,
        ),
        (
            vec![NamedValue::new("A", StoredValue::plain("\0"))],
            SettingsProblem::Nul,
        ),
    ] {
        assert_eq!(result(entries), expected(problem));
    }
}

#[test]
fn headers_are_text_on_one_line() {
    let result = |name: &str, value| {
        after_http(|_, headers| {
            headers.push(NamedValue::new(name, value));
        })
    };
    let expected = |problem| in_server("search", "headers", problem);
    for text in ["", "a b\tc", &longest()] {
        assert_eq!(result("X-Key", StoredValue::plain(text)), Ok(()));
    }
    assert_eq!(result("X-Key", secret()), Ok(()));
    let too_long = longest() + "x";
    for (text, problem) in [
        ("a\nb", SettingsProblem::LineBreak),
        ("a\r", SettingsProblem::LineBreak),
        ("a\0", SettingsProblem::Nul),
        (&too_long, SettingsProblem::TooLarge),
    ] {
        let value = result("X-Key", StoredValue::plain(text));
        assert_eq!(value, expected(problem));
        assert_eq!(result(text, secret()), expected(problem));
    }
    assert_eq!(result(" ", secret()), expected(SettingsProblem::Blank));
    let not_text = result("X-Key", StoredValue::plain(1));
    assert_eq!(not_text, expected(SettingsProblem::NotText));
}

#[test]
fn an_instance_can_only_turn_off_servers_that_exist() {
    for instance in ["codex", "robot"] {
        let turn_off = |server| {
            after_instance(instance, |it| {
                it.disabled_mcp_servers.insert(server_id(server));
            })
        };
        assert_eq!(turn_off("search"), Ok(()));
        let problem = SettingsProblem::NoServer;
        let expected = in_instance(instance, "disabled_mcp_servers", problem);
        assert_eq!(turn_off("missing"), expected);
    }
}
